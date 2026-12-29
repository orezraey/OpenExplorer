//! Folder tree scanning, content/MD5 comparison, and case-folding diff engine.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

use md5::{Digest, Md5};
use openexplorer_gdrive::Drive;
use openexplorer_i18n::{t, tn, tr};
use openexplorer_remote::{Pool, Server};

use super::execute::{AtOnce, BIN_AT_ONCE, DISK_AT_ONCE};
use super::model::{
    CompareRow, FolderPair, LeftOnlyAction, NewerAction, RightOnlyAction, RowStatus, SideMeta,
    SyncAction, SyncFilter, SyncLocation, SyncOptions, SyncRules, find_drive, find_server,
    local_join_rel,
};
use super::state::{Answer, Side, SyncPhase, lower_into, side_typed, task_running};
use super::{MAX_DEPTH, TIME_TOLERANCE};
use crate::{AccountRef, Msg, State, background, catch_panic, servers};

pub(crate) struct ScannedItem {
    pub(crate) is_dir: bool,
    /// A link to a folder: a symbolic link or a junction on the computer, a symbolic link on a
    /// server, a shortcut on Google Drive. It is a row, and what it points to is not read: that
    /// is somewhere else, and a deletion that went through the link would take it from there.
    pub(crate) link: bool,
    pub(crate) meta: SideMeta,
}

/// What one side of a pair holds, by path from its root.
pub(crate) type Scanned = BTreeMap<String, ScannedItem>;

/// Whether a side takes two names that differ only in case for one item: the disks of Windows
/// and macOS, OneDrive, Dropbox, Telegram and SMB. Google Drive, MEGA, B2 and the other servers
/// tell them apart, as far as can be known without asking them.
pub(super) fn ignores_case(loc: &SyncLocation, servers_list: &[Server]) -> bool {
    use openexplorer_remote::Protocol;
    match loc {
        SyncLocation::Local(_) => crate::ops::IGNORES_CASE,
        SyncLocation::Drive { .. } => false,
        SyncLocation::Server { server_id, .. } => servers_list
            .iter()
            .find(|sv| sv.id == *server_id)
            .is_some_and(|sv| matches!(sv.protocol, Protocol::OneDrive | Protocol::Dropbox | Protocol::Box | Protocol::Telegram | Protocol::Smb)),
    }
}

/// Whether the comparison pairs names that differ only in case, given whether the left and the
/// right side ignore case: only where `rules` can write to or delete from a side that does.
/// There a copy of `Docs/a.txt` lands on `docs/a.txt`, and a deletion of `docs/a.txt` then
/// takes it. Elsewhere names pair as written: a side that tells case apart gets a name renamed
/// only in case on the other side, as that side has it now. A row can only be switched off
/// after the comparison, never given another action, so the rules are all a run can do.
/// Returns what [`compare_maps`] takes: the two sides as they are, or neither ignoring case.
pub(super) fn case_folds((left_ignores, right_ignores): (bool, bool), rules: &SyncRules) -> (bool, bool) {
    let right_written = rules.left_only == LeftOnlyAction::CopyToRight
        || rules.right_only == RightOnlyAction::DeleteRight
        || rules.left_newer == NewerAction::CopyToRight
        || rules.right_newer == NewerAction::CopyToRight;
    let left_written = rules.left_only == LeftOnlyAction::DeleteLeft
        || rules.right_only == RightOnlyAction::CopyToLeft
        || rules.left_newer == NewerAction::CopyToLeft
        || rules.right_newer == NewerAction::CopyToLeft;
    if (left_ignores && left_written) || (right_ignores && right_written) { (left_ignores, right_ignores) } else { (false, false) }
}

/// An item of a side, in the order [`compare_maps`] pairs them: its key (its path, or the path
/// in lowercase where case is ignored), its own path when that differs from the key, and itself.
type Keyed = (String, Option<String>, ScannedItem);

/// The items of `side` by their key, in its order (see [`Keyed`]). Items whose paths differ only
/// in case keep the order they had.
pub(super) fn keyed(side: Scanned, fold: bool) -> Box<dyn Iterator<Item = Keyed>> {
    // A path with no capital (nor any letter past ASCII) is its own key. Each byte is looked at,
    // without stopping at the first capital, which runs three times as fast.
    let plain = |path: &str| !path.bytes().fold(false, |other, b| other | b.is_ascii_uppercase() | !b.is_ascii());
    // A side all of such paths is in its order already, as it is read.
    if !fold || side.keys().all(|path| plain(path)) {
        return Box::new(side.into_iter().map(|(path, item)| (path, None, item)));
    }
    let mut items: Vec<Keyed> = side
        .into_iter()
        .map(|(path, item)| {
            if plain(&path) {
                return (path, None, item);
            }
            let mut key = String::with_capacity(path.len());
            lower_into(&mut key, &path);
            let own = (key != path).then_some(path);
            (key, own, item)
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0));
    Box::new(items.into_iter())
}

/// What a comparison answers for a pair whose sides overlap (see [`SyncLocation::overlaps`]).
fn overlap_refused(left: &SyncLocation, right: &SyncLocation) -> String {
    tr!("sync.the_two_folders_of_a", left = left.display_label(), right = right.display_label())
}

pub fn start_compare(s: &mut State) {
    if s.sync.is_busy() || task_running(s) {
        return;
    }
    // A path typed in a folder field and not taken yet (with Enter, or by leaving the field)
    // is the folder compared.
    let typed: Vec<(u64, Side)> = s.sync.side_edits.keys().copied().collect();
    for (pair, side) in typed {
        side_typed(s, pair, side);
    }
    // One that isn't a folder stays in its field, which says so, to be fixed first.
    if !s.sync.side_edits.is_empty() {
        return;
    }
    if !s.sync.pairs.iter().any(|p| p.left.is_some() && p.right.is_some()) {
        crate::fail(s, t!("sync.select_at_least_one_folder").into());
        return;
    }

    s.sync.job_seq += 1;
    let job = s.sync.job_seq;
    let cancel = Arc::new(AtomicBool::new(false));
    s.sync.cancel = Some(cancel.clone());
    s.sync.phase = SyncPhase::Comparing;
    s.sync.clear_rows();
    s.sync.filtered_out_count = 0;
    s.sync.hit_max_depth = false;
    s.sync.progress_text = t!("sync.reading_folders").into();
    s.sync.open_menu = None;

    let options = s.sync.options.clone();
    let pairs = s.sync.pairs.clone();
    let mut setup = Setup::of(s, &pairs);

    background(s, move |emit| {
        let result = catch_panic(t!("sync.compare_folders"), || {
            setup.open(emit)?;
            let (rows, hit_max_depth) = compare(&setup, &pairs, &options, &cancel, &|text| emit(Msg::Sync(Answer::CompareProgress { job, text })))?;
            // What the filter left out is each row it made a filtered one.
            let filtered_out = rows.iter().filter(|r| r.status == RowStatus::Filtered).count();
            Ok((rows, filtered_out, hit_max_depth))
        });
        emit(Msg::Sync(Answer::CompareFinished { job, result }));
    });
}

/// What a comparison and a run take from the app, gathered on the window's thread (see
/// [`Setup::of`]) so that either can then go on any other: the one the Sync tab starts, or a
/// scheduled task's.
pub struct Setup {
    pub show_hidden: bool,
    pub skip_recycle_bin: bool,
    pub segmented: bool,
    pub at_once: AtOnce,
    pub pool: Arc<Pool>,
    pub servers: Vec<Server>,
    /// The Drive accounts the pairs use, as taken, until [`Setup::open`] opens them.
    pub(super) accounts: HashMap<String, AccountRef>,
    /// The Drive accounts opened, by e-mail.
    pub(super) drives: HashMap<String, Arc<Drive>>,
}

impl Setup {
    /// What `pairs` (those with both sides set) need from the app, and Opções' settings. On the
    /// window's thread; [`Setup::open`] then opens the Drive accounts off it.
    pub fn of(s: &State, pairs: &[FolderPair]) -> Setup {
        Setup::with(&s.settings, s.servers.pool.clone(), s.servers.list.clone(), pairs, |email| s.drives.get(email).cloned())
    }

    /// The same from values, for a run with no window (`tasks::run_in_background`): `kept` gives
    /// the Drive already open for an account, if any.
    pub fn with(settings: &crate::settings::Settings, pool: Arc<Pool>, servers: Vec<Server>, pairs: &[FolderPair], kept: impl Fn(&str) -> Option<Arc<Drive>>) -> Setup {
        let mut accounts = HashMap::new();
        for pair in pairs.iter().filter(|p| p.left.is_some() && p.right.is_some()) {
            for loc in [&pair.left, &pair.right].into_iter().flatten() {
                if let SyncLocation::Drive { email, .. } = loc {
                    accounts.entry(email.clone()).or_insert_with(|| AccountRef { email: email.clone(), kept: kept(email) });
                }
            }
        }
        Setup {
            show_hidden: settings.show_hidden,
            skip_recycle_bin: settings.skip_recycle_bin,
            segmented: settings.segmented_downloads,
            at_once: AtOnce { uploads: settings.uploads.into(), downloads: settings.downloads.into(), disk: DISK_AT_ONCE, bin: BIN_AT_ONCE },
            pool,
            servers,
            accounts,
            drives: HashMap::new(),
        }
    }

    /// Opens the Drive accounts the pairs use, those not opened yet: off the window's thread,
    /// before [`compare`] or [`run`]. The first that can't be opened is the error.
    pub fn open(&mut self, emit: &dyn Fn(Msg)) -> Result<(), String> {
        for (email, account) in std::mem::take(&mut self.accounts) {
            let drive = account.open(emit)?;
            self.drives.insert(email, drive);
        }
        Ok(())
    }
}

/// Compares each of `pairs` with both sides set, on the calling thread: reads the two sides and
/// says what the rules of `options` do with each item. The rows are numbered in order from 0.
/// `say` hears how far it got. A side whose folder isn't there, or whose account or server is
/// gone, is an error, as is a cancel: a comparison stopped half way says nothing true about what
/// is missing. With the rows, whether a side reached [`MAX_DEPTH`] and wasn't read deeper.
pub fn compare(setup: &Setup, pairs: &[FolderPair], options: &SyncOptions, cancel: &AtomicBool, say: &dyn Fn(String)) -> Result<(Vec<CompareRow>, bool), String> {
    catch_panic(t!("sync.compare_folders"), || {
        let valid_pairs: Vec<(usize, &SyncLocation, &SyncLocation)> =
            pairs.iter().enumerate().filter_map(|(i, p)| Some((i, p.left.as_ref()?, p.right.as_ref()?))).collect();
        if valid_pairs.is_empty() {
            return Err(t!("sync.select_at_least_one_folder").into());
        }
        let now = SystemTime::now();
        let mut all_rows = Vec::new();
        let hit_max_depth = AtomicBool::new(false);

        // Before any pair is read: asked here, off the window's thread, for it asks the disk.
        if let Some((_, left_loc, right_loc)) = valid_pairs.iter().find(|(_, left_loc, right_loc)| left_loc.overlaps_in(right_loc, &setup.servers)) {
            return Err(overlap_refused(left_loc, right_loc));
        }

        for (pair_index, left_loc, right_loc) in valid_pairs {
            if cancel.load(Ordering::Relaxed) {
                return Err(t!("sync.comparison_cancelled").into());
            }
            say(t!("sync.reading_folders").into());
            let reading = |seen: usize| say(tn!("sync.reading_folders_count", seen));
            let seen = AtomicUsize::new(0);
            let ctx = ScanCtx {
                filter: &options.filter,
                show_hidden: setup.show_hidden,
                depth_limit: MAX_DEPTH,
                pool: &setup.pool,
                servers: &setup.servers,
                drives: &setup.drives,
                cancel,
                seen: &seen,
                hit_max_depth: &hit_max_depth,
            };
            let (left_map, right_map) = scan_both_inner(left_loc, right_loc, &ctx, &reading)?;
            if cancel.load(Ordering::Relaxed) {
                return Err(t!("sync.comparison_cancelled").into());
            }

            say(t!("sync.comparing_differences").into());
            let checking = |done: usize, total: usize| say(tr!("sync.comparing_content_done_of_total", done, total));
            let folds = case_folds((ignores_case(left_loc, &setup.servers), ignores_case(right_loc, &setup.servers)), &options.effective_rules());
            let (mut rows, _) = compare_maps(pair_index, left_loc, right_loc, left_map, right_map, folds, options, now, cancel, &checking);
            if cancel.load(Ordering::Relaxed) {
                return Err(t!("sync.comparison_cancelled").into());
            }
            all_rows.append(&mut rows);
        }

        for (idx, row) in all_rows.iter_mut().enumerate() {
            row.id = idx;
        }
        Ok((all_rows, hit_max_depth.load(Ordering::Relaxed)))
    })
}

/// Shared parameters for walking and listing a sync side.
pub(super) struct ScanCtx<'a> {
    pub(super) filter: &'a SyncFilter,
    pub(super) show_hidden: bool,
    pub(super) depth_limit: usize,
    pub(super) pool: &'a Pool,
    pub(super) servers: &'a [Server],
    pub(super) drives: &'a HashMap<String, Arc<Drive>>,
    pub(super) cancel: &'a AtomicBool,
    pub(super) seen: &'a AtomicUsize,
    pub(super) hit_max_depth: &'a AtomicBool,
}

/// Scans `root` with an optional `max_depth` (`1` = direct children only, `None` =
/// [`MAX_DEPTH`]) so callers that only need shallow trees don't walk deeper folders. Returns the
/// scanned map and whether [`MAX_DEPTH`] was hit (deeper subfolders were skipped).
#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_location_limited(
    root: &SyncLocation,
    filter: &SyncFilter,
    show_hidden: bool,
    max_depth: Option<usize>,
    pool: &Pool,
    servers_list: &[Server],
    drives: &HashMap<String, Arc<Drive>>,
    cancel: &AtomicBool,
    seen: &AtomicUsize,
) -> Result<(Scanned, bool), String> {
    let hit = AtomicBool::new(false);
    let ctx = ScanCtx {
        filter,
        show_hidden,
        depth_limit: max_depth.map_or(MAX_DEPTH, |d| d.saturating_sub(1).min(MAX_DEPTH)),
        pool,
        servers: servers_list,
        drives,
        cancel,
        seen,
        hit_max_depth: &hit,
    };
    let scanned = scan_location_inner(root, &ctx)?;
    Ok((scanned, hit.load(Ordering::Relaxed)))
}

pub(super) fn scan_location_inner(root: &SyncLocation, ctx: &ScanCtx) -> Result<Scanned, String> {
    let mut out = BTreeMap::new();
    match root {
        SyncLocation::Local(dir) => {
            if !dir.is_dir() {
                return Err(tr!("sync.folder_not_found_dir", dir = dir.display()));
            }
            return scan_local(dir, ctx);
        }
        SyncLocation::Drive { email, shared_drive_id, path, .. } => {
            let drive = find_drive(ctx.drives, email)?;
            let folder_id = path
                .last()
                .map(|(id, _)| id.as_str())
                .or(shared_drive_id.as_deref())
                .unwrap_or("root");
            let found = scan_drive(drive, folder_id, shared_drive_id.as_deref(), ctx)?;
            // A folder deleted or in the trash lists as empty, and a mirror from it would
            // delete everything on the other side: asked of the folder itself, only then, so
            // the usual comparison pays nothing for it.
            if found.is_empty() && !path.is_empty() && !ctx.cancel.load(Ordering::Relaxed) && !drive.status(folder_id).is_ok_and(|st| !st.trashed) {
                return Err(tr!("sync.folder_not_found_dir", dir = root.display_label()));
            }
            return Ok(found);
        }
        SyncLocation::Server { server_id, path, .. } => {
            let server = find_server(ctx.servers, server_id)?;
            let base = server.path(path);
            servers::with(ctx.pool, server, |conn| {
                scan_server_dir_limited(conn, &base, "", 0, ctx, &mut out)?;
                // Some services list a folder that isn't there as empty (those that only know
                // the paths of files, like B2): asked of the folder itself, as on Drive above.
                // Only a clear "not there" is an error; a service that can't say leaves it be.
                if out.is_empty() && !path.is_empty() && !ctx.cancel.load(Ordering::Relaxed) && matches!(conn.stat(&base), Ok(None)) {
                    return Err(tr!("sync.folder_not_found_dir", dir = root.display_label()));
                }
                Ok(())
            })?;
        }
    }
    Ok(out)
}

/// Reads the two sides of a pair at the same time, each on its own thread, unless both are the
/// same server: that one is asked for one folder at a time. `tell` hears how many items were
/// seen so far, a few times a second.
pub(super) fn scan_both_inner(left: &SyncLocation, right: &SyncLocation, ctx: &ScanCtx, tell: &dyn Fn(usize)) -> Result<(Scanned, Scanned), String> {
    let scan = |loc: &SyncLocation| scan_location_inner(loc, ctx);
    let reading = || tell(ctx.seen.load(Ordering::Relaxed));
    let failed = || Err::<Scanned, String>(t!("sync.internal_error_reading_the_folder").into());
    let one_server = matches!((left, right), (SyncLocation::Server { server_id: a, .. }, SyncLocation::Server { server_id: b, .. }) if a == b);
    let done = (Mutex::new(if one_server { 1usize } else { 2usize }), Condvar::new());
    let (l, r) = std::thread::scope(|sc| {
        if one_server {
            let both = sc.spawn(|| {
                let _g = DoneGuard(&done);
                (scan(left), scan(right))
            });
            wait_telling(&done, reading);
            both.join().unwrap_or_else(|_| (failed(), failed()))
        } else {
            let (l, r) = (
                sc.spawn(|| {
                    let _g = DoneGuard(&done);
                    scan(left)
                }),
                sc.spawn(|| {
                    let _g = DoneGuard(&done);
                    scan(right)
                }),
            );
            wait_telling(&done, reading);
            (l.join().unwrap_or_else(|_| failed()), r.join().unwrap_or_else(|_| failed()))
        }
    });
    Ok((l?, r?))
}

struct DoneGuard<'a>(&'a (Mutex<usize>, Condvar));

impl Drop for DoneGuard<'_> {
    fn drop(&mut self) {
        let mut left = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        *left = left.saturating_sub(1);
        if *left == 0 {
            self.0.1.notify_all();
        }
    }
}

/// Waits until `done` reaches zero, waking immediately when the last worker finishes and calling
/// `tell` every ~150 ms meanwhile.
fn wait_telling(done: &(Mutex<usize>, Condvar), tell: impl Fn()) {
    let mut told = std::time::Instant::now();
    let mut left = done.0.lock().unwrap_or_else(|e| e.into_inner());
    while *left > 0 {
        let (next, _) = done.1.wait_timeout(left, Duration::from_millis(150)).unwrap_or_else(|e| e.into_inner());
        left = next;
        if *left > 0 && told.elapsed() >= Duration::from_millis(150) {
            drop(left);
            tell();
            told = std::time::Instant::now();
            left = done.0.lock().unwrap_or_else(|e| e.into_inner());
        }
    }
}

pub(super) fn join_rel(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

/// A folder still to be read: where it is (a path, a Drive id), its path from the root of its
/// side, and how deep it sits.
pub(super) struct Folder<A> {
    pub(super) at: A,
    pub(super) rel: String,
    pub(super) depth: usize,
}

/// What [`walk`] still has to read.
struct Walking<A> {
    queue: Vec<Folder<A>>,
    /// Folders being read now: with none, and an empty queue, the tree is read.
    reading: usize,
    error: Option<String>,
}

pub(super) fn walk_limited<A: Send>(
    root: A,
    readers: usize,
    depth_limit: usize,
    cancel: &AtomicBool,
    hit_max_depth: &AtomicBool,
    read: impl Fn(&Folder<A>, &mut Vec<(String, ScannedItem)>, &mut Vec<Folder<A>>) -> Result<(), String> + Sync,
) -> Result<Scanned, String> {
    let state = Mutex::new(Walking { queue: vec![Folder { at: root, rel: String::new(), depth: 0 }], reading: 0, error: None });
    let woken = Condvar::new();
    let work = || {
        let mut items = Vec::new();
        loop {
            let folder = {
                let mut w = state.lock().unwrap();
                loop {
                    if let Some(next) = w.queue.pop() {
                        w.reading += 1;
                        break next;
                    }
                    if w.reading == 0 {
                        return items;
                    }
                    w = woken.wait(w).unwrap();
                }
            };
            let mut inside = Vec::new();
            // A panic must still count the folder as read, or the other readers wait for ever.
            let done = if cancel.load(Ordering::Relaxed) { Ok(()) } else { catch_panic(t!("sync.read_the_folder"), || read(&folder, &mut items, &mut inside)) };
            let mut w = state.lock().unwrap();
            w.reading -= 1;
            match done {
                Ok(()) if w.error.is_none() && !cancel.load(Ordering::Relaxed) => {
                    for f in inside {
                        if f.depth <= depth_limit {
                            w.queue.push(f);
                        } else if f.depth > MAX_DEPTH {
                            hit_max_depth.store(true, Ordering::Relaxed);
                        }
                    }
                }
                Ok(()) => w.queue.clear(),
                Err(e) => {
                    w.error.get_or_insert(e);
                    w.queue.clear();
                }
            }
            drop(w);
            woken.notify_all();
        }
    };
    let found: Vec<_> = std::thread::scope(|sc| {
        let readers: Vec<_> = (0..readers.max(1)).map(|_| sc.spawn(work)).collect();
        readers.into_iter().flat_map(|r| r.join().unwrap_or_default()).collect()
    });
    match state.into_inner().unwrap().error {
        Some(e) => Err(e),
        None => Ok(found.into_iter().collect()),
    }
}

/// Whether the folder at `rel` is a row of the comparison, and whether what it holds is read.
fn folder_part(filter: &SyncFilter, rel: &str) -> (bool, bool) {
    if filter.root_only {
        return (false, false);
    }
    let excluded = filter.is_dir_excluded(rel);
    (!excluded, !(excluded && filter.skip_filtered_dirs))
}

/// How many folders of the computer (or of a share on the network) are read at a time.
fn local_readers() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).min(8)
}

/// How many Drive folders are listed at a time, as when items are dragged out of the app.
const DRIVE_READERS: usize = 6;

fn scan_local(root: &Path, ctx: &ScanCtx) -> Result<Scanned, String> {
    walk_limited(root.to_path_buf(), local_readers(), ctx.depth_limit, ctx.cancel, ctx.hit_max_depth, |folder, items, inside| {
        let mut entries = Vec::new();
        crate::model::read_local_each(&folder.at, ctx.show_hidden, |e, link| entries.push((e, link))).map_err(|e| e.to_string())?;
        ctx.seen.fetch_add(entries.len(), Ordering::Relaxed);
        for (e, link) in entries {
            let rel = join_rel(&folder.rel, &e.name);
            let meta = SideMeta { id: e.id, size: e.size, modified: e.modified, md5: None, drive_file: None };
            if link {
                // Always a row where folders are rows, whatever the filter says of its name:
                // it is what tells the comparison to leave that path alone on both sides.
                if !ctx.filter.root_only {
                    items.push((rel, ScannedItem { is_dir: true, link: true, meta: SideMeta { size: None, ..meta } }));
                }
            } else if e.is_dir {
                let (listed, read) = folder_part(ctx.filter, &rel);
                if read {
                    inside.push(Folder { at: folder.at.join(&e.name), rel: rel.clone(), depth: folder.depth + 1 });
                }
                if listed {
                    items.push((rel, ScannedItem { is_dir: true, link: false, meta }));
                }
            } else {
                items.push((rel, ScannedItem { is_dir: false, link: false, meta }));
            }
        }
        Ok(())
    })
}

/// Whether a Drive item is a shortcut to a folder: it lists as a folder, with the folder it
/// opens as its target.
pub(super) fn drive_link(is_dir: bool, target: Option<&str>) -> bool {
    is_dir && target.is_some()
}

fn scan_drive(drive: &Drive, root_id: &str, shared_drive: Option<&str>, ctx: &ScanCtx) -> Result<Scanned, String> {
    walk_limited(root_id.to_string(), DRIVE_READERS, ctx.depth_limit, ctx.cancel, ctx.hit_max_depth, |folder, items, inside| {
        let mut files = Vec::new();
        drive.list(&folder.at, shared_drive, |page, _| {
            ctx.seen.fetch_add(page.len(), Ordering::Relaxed);
            files.extend(page);
            !ctx.cancel.load(Ordering::Relaxed)
        })?;
        for f in files {
            let rel = join_rel(&folder.rel, &f.name);
            if drive_link(f.is_dir, f.target.as_deref()) {
                // A shortcut to a folder: a row by its own id, never the id of the folder it
                // points to, which a deletion would then send to the trash with all it holds.
                if !ctx.filter.root_only {
                    let meta = SideMeta { id: f.id.clone(), size: None, modified: f.modified, md5: None, drive_file: Some(Box::new(f)) };
                    items.push((rel, ScannedItem { is_dir: true, link: true, meta }));
                }
            } else if f.is_dir {
                let (listed, read) = folder_part(ctx.filter, &rel);
                if read {
                    inside.push(Folder { at: f.id.clone(), rel: rel.clone(), depth: folder.depth + 1 });
                }
                if listed {
                    let meta = SideMeta { id: f.id.clone(), size: None, modified: f.modified, md5: None, drive_file: Some(Box::new(f)) };
                    items.push((rel, ScannedItem { is_dir: true, link: false, meta }));
                }
            } else {
                let meta = SideMeta { id: f.id.clone(), size: f.size, modified: f.modified, md5: f.md5.clone(), drive_file: Some(Box::new(f)) };
                items.push((rel, ScannedItem { is_dir: false, link: false, meta }));
            }
        }
        Ok(())
    })
}

pub(super) fn scan_server_dir_limited(
    conn: &mut dyn openexplorer_remote::Conn,
    remote_dir: &str,
    prefix: &str,
    depth: usize,
    ctx: &ScanCtx,
    out: &mut BTreeMap<String, ScannedItem>,
) -> Result<(), String> {
    if depth > ctx.depth_limit || ctx.cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    let items = conn.list(remote_dir)?;
    scan_server_items(conn, items, remote_dir, prefix, depth, ctx, out)
}

/// The `items` of the folder `remote_dir`, and what's in the folders among them.
fn scan_server_items(
    conn: &mut dyn openexplorer_remote::Conn,
    items: Vec<openexplorer_remote::Item>,
    remote_dir: &str,
    prefix: &str,
    depth: usize,
    ctx: &ScanCtx,
    out: &mut BTreeMap<String, ScannedItem>,
) -> Result<(), String> {
    ctx.seen.fetch_add(items.len(), Ordering::Relaxed);
    // A server that lists many folders in one request reads the ones in here ahead.
    if !ctx.filter.root_only && depth < ctx.depth_limit && items.iter().any(|it| it.is_dir) {
        conn.read_ahead(remote_dir);
    }
    for item in items {
        if ctx.cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        if !ctx.show_hidden && item.name.starts_with('.') {
            continue;
        }
        let rel = join_rel(prefix, &item.name);
        let child_remote = servers::child(remote_dir, &item.name);
        if item.is_dir {
            if ctx.filter.root_only {
                continue;
            }
            // A link to a folder lists as the folder it points to. It is a row, whatever the
            // filter says of its name, and is not gone through: as the app's other walks, which
            // one back up would send round for ever, and for what is there to stay there.
            let row = |link| ScannedItem { is_dir: true, link, meta: SideMeta { id: child_remote.clone(), size: None, modified: item.modified, md5: None, drive_file: None } };
            if item.link {
                out.insert(rel, row(true));
                continue;
            }
            if ctx.filter.skip_filtered_dirs && ctx.filter.is_dir_excluded(&rel) {
                continue;
            }
            if !ctx.filter.is_dir_excluded(&rel) {
                out.insert(rel.clone(), row(false));
            }
            if depth < ctx.depth_limit {
                match conn.list_unless_link(&child_remote)? {
                    Some(inside) => scan_server_items(conn, inside, &child_remote, &rel, depth + 1, ctx, out)?,
                    None => {
                        out.insert(rel, row(true));
                    }
                }
            } else if depth >= MAX_DEPTH {
                ctx.hit_max_depth.store(true, Ordering::Relaxed);
            }
        } else {
            out.insert(
                rel,
                ScannedItem {
                    is_dir: false,
                    link: false,
                    meta: SideMeta { id: child_remote, size: item.size, modified: item.modified, md5: None, drive_file: None },
                },
            );
        }
    }
    Ok(())
}

/// How much of a file is read at a time to compare its content.
const CONTENT_CHUNK: usize = 256 << 10;

/// Reads until `buf` is full or the file ends.
fn fill(file: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match file.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

pub(super) fn compute_local_md5(path: &Path, buf: &mut [u8], cancel: &AtomicBool) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Md5::new();
    loop {
        let n = fill(&mut file, buf).ok()?;
        if n == 0 {
            break;
        }
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Some(digest.iter().map(|b| format!("{b:02x}")).collect())
}

fn resolve_md5(loc: &SyncLocation, rel_path: &str, meta: &SideMeta, buf: &mut [u8], cancel: &AtomicBool) -> Option<String> {
    if let Some(h) = &meta.md5 {
        return Some(h.to_ascii_lowercase());
    }
    if let SyncLocation::Local(root) = loc {
        return compute_local_md5(&local_join_rel(root, rel_path), buf, cancel);
    }
    None
}

/// Whether two files on the computer hold the same bytes. They are read side by side and the
/// reading stops at the first difference, so no hash is worked out.
fn same_bytes(a: &Path, b: &Path, bufs: &mut (Vec<u8>, Vec<u8>), cancel: &AtomicBool) -> std::io::Result<bool> {
    let (mut a, mut b) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    let chunk = bufs.0.len();
    loop {
        let (n, m) = (fill(&mut a, &mut bufs.0)?, fill(&mut b, &mut bufs.1)?);
        if n != m || bufs.0[..n] != bufs.1[..m] || cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        if n < chunk {
            return Ok(true);
        }
    }
}

/// Whether the file at `rel_path` holds the same content on both sides, as far as that can be
/// known: a side with no MD5 and not on the computer (a server) can't say.
pub(super) fn same_content(
    left_loc: &SyncLocation,
    right_loc: &SyncLocation,
    rel_path: &str,
    l: &SideMeta,
    r: &SideMeta,
    bufs: &mut (Vec<u8>, Vec<u8>),
    cancel: &AtomicBool,
) -> bool {
    if let (SyncLocation::Local(a), SyncLocation::Local(b)) = (left_loc, right_loc) {
        return same_bytes(&local_join_rel(a, rel_path), &local_join_rel(b, rel_path), bufs, cancel).unwrap_or(false);
    }
    let left = resolve_md5(left_loc, rel_path, l, &mut bufs.0, cancel);
    left.is_some() && left == resolve_md5(right_loc, rel_path, r, &mut bufs.0, cancel)
}

/// Which of `rows[which[i]]` hold the same content on both sides, checked on several threads
/// at once: reading the files is nearly all of what a comparison by content costs. `progress`
/// hears how many are done, of how many.
fn same_content_rows(
    rows: &[CompareRow],
    which: &[usize],
    left_loc: &SyncLocation,
    right_loc: &SyncLocation,
    cancel: &AtomicBool,
    progress: &dyn Fn(usize, usize),
) -> Vec<bool> {
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let check = || {
        let mut bufs = (vec![0u8; CONTENT_CHUNK], vec![0u8; CONTENT_CHUNK]);
        let mut same = Vec::new();
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= which.len() || cancel.load(Ordering::Relaxed) {
                return same;
            }
            let row = &rows[which[i]];
            if let (Some(l), Some(r)) = (&row.left, &row.right)
                && same_content(left_loc, right_loc, &row.rel_path, l, r, &mut bufs, cancel)
            {
                same.push(i);
            }
            done.fetch_add(1, Ordering::Relaxed);
        }
    };
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16).min(which.len());
    let mut out = vec![false; which.len()];
    let left = (Mutex::new(threads), Condvar::new());
    std::thread::scope(|sc| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                sc.spawn(|| {
                    let _g = DoneGuard(&left);
                    check()
                })
            })
            .collect();
        wait_telling(&left, || progress(done.load(Ordering::Relaxed), which.len()));
        for i in workers.into_iter().flat_map(|w| w.join().unwrap_or_default()) {
            out[i] = true;
        }
    });
    out
}


#[allow(clippy::too_many_arguments)]
pub(super) fn compare_maps(
    pair_index: usize,
    left_loc: &SyncLocation,
    right_loc: &SyncLocation,
    left: BTreeMap<String, ScannedItem>,
    right: BTreeMap<String, ScannedItem>,
    // Whether the left side and the right side ignore case (see [`ignores_case`]).
    (left_folds, right_folds): (bool, bool),
    options: &SyncOptions,
    now: SystemTime,
    cancel: &AtomicBool,
    progress: &dyn Fn(usize, usize),
) -> (Vec<CompareRow>, usize) {
    use std::cmp::Ordering::{Greater, Less};
    let rules = options.effective_rules();
    let mut rows = Vec::with_capacity(left.len().max(right.len()));
    let mut filtered_out = 0usize;
    // The rows of files with the same size on both sides, still to be told apart by content.
    let mut by_content = Vec::new();
    // The paths (keys) that are a link to a folder on either side. Nothing at one or under it
    // is copied or deleted on any side: the side with the link read nothing there, so what the
    // other side holds would pass for missing from it, and a mirror would delete it.
    let mut links: std::collections::HashSet<String> = std::collections::HashSet::new();
    let under_a_link = |links: &std::collections::HashSet<String>, path: &str| path.match_indices('/').any(|(at, _)| links.contains(&path[..at]));

    // Where a side ignores case, `Docs/a.txt` on one side and `docs/a.txt` on the other are one
    // file: taken for two, a mirror copies one onto the other and then deletes it. So the sides
    // pair by the path in lowercase, and a row goes by one path, which every action on both
    // sides is made of: the spelling of the side that tells case apart, which only that one
    // finds, or the right's when both ignore it. A side that ignores case finds it either way.
    let fold = left_folds || right_folds;
    let spell_left = right_folds && !left_folds;
    // A folder of both sides spelled otherwise on one, by its key: what is in it on one side
    // alone goes in it as the row spells it. Copied to a side that tells case apart as the
    // other side spells it, it would make a second folder next to it, for good.
    let mut respelled: HashMap<String, String> = HashMap::new();

    // Both sides come sorted by key: one pass takes the next key of either, or of both.
    let (mut left, mut right) = (keyed(left, fold).peekable(), keyed(right, fold).peekable());
    loop {
        let side = match (left.peek(), right.peek()) {
            (None, None) => break,
            (Some(_), None) => Less,
            (None, Some(_)) => Greater,
            (Some((l, ..)), Some((r, ..))) => l.cmp(r),
        };
        let (l_opt, r_opt) = (if side == Greater { None } else { left.next() }, if side == Less { None } else { right.next() });
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Some(key) = l_opt.as_ref().or(r_opt.as_ref()).map(|(key, ..)| key) else { break };

        // Two items of one side by one key (`a.txt` and `A.txt`, from a side that tells case
        // apart) are one on a side that doesn't: whichever were copied there would take the
        // other's place. A file spelled exactly as the other side's pairs with it, as it did
        // before case was ignored; the others are left alone as a link is. Folders are all left
        // alone, with all that is under them: what is in each would pair by one key too.
        let (l_opt, r_opt) = if fold && (left.peek().is_some_and(|(k, ..)| k == key) || right.peek().is_some_and(|(k, ..)| k == key)) {
            let key = key.clone();
            let mut twins: Vec<(bool, Keyed)> = l_opt.into_iter().map(|x| (true, x)).chain(r_opt.map(|x| (false, x))).collect();
            while let Some(x) = left.next_if(|(k, ..)| *k == key) {
                twins.push((true, x));
            }
            while let Some(x) = right.next_if(|(k, ..)| *k == key) {
                twins.push((false, x));
            }
            fn path((_, (key, own, _)): &(bool, Keyed)) -> &str {
                own.as_deref().unwrap_or(key)
            }
            let folders = twins.iter().any(|(_, (_, _, item))| item.is_dir) || under_a_link(&links, &key);
            let exact = (!folders)
                .then(|| twins.iter().enumerate().filter(|(_, t)| t.0).find_map(|(i, l)| twins.iter().position(|r| !r.0 && path(r) == path(l)).map(|j| (i, j))))
                .flatten();
            // Out of the list, the later first.
            let pair = exact.map(|(i, j)| {
                let (a, b) = if i > j { (twins.remove(i), twins.remove(j)) } else { (twins.remove(j), twins.remove(i)) };
                if a.0 { (a.1, b.1) } else { (b.1, a.1) }
            });
            for (on_left, (k, own, item)) in twins {
                let meta = Some(item.meta);
                let (left, right) = if on_left { (meta, None) } else { (None, meta) };
                let rel_path = own.unwrap_or(k);
                rows.push(CompareRow { id: 0, pair_index, rel_path, is_dir: item.is_dir, left, right, action: SyncAction::None, enabled: false, status: RowStatus::Filtered });
                filtered_out += 1;
            }
            match pair {
                Some((l, r)) => (Some(l), Some(r)),
                None => {
                    if folders {
                        links.insert(key);
                    }
                    continue;
                }
            }
        } else {
            (l_opt, r_opt)
        };

        let (key, (l_own, l_opt), (r_own, r_opt)) = match (l_opt, r_opt) {
            (Some((key, l_own, l)), Some((_, r_own, r))) => (key, (l_own, Some(l)), (r_own, Some(r))),
            (Some((key, l_own, l)), None) => (key, (l_own, Some(l)), (None, None)),
            (None, Some((key, r_own, r))) => (key, (None, None), (r_own, Some(r))),
            (None, None) => break,
        };
        let is_dir = l_opt.as_ref().map(|x| x.is_dir).or_else(|| r_opt.as_ref().map(|x| x.is_dir)).unwrap_or(false);
        // The path the row goes by, and the key it is paired by when that is another.
        let (rel_path, key) = if !fold {
            (key, None)
        } else {
            // The spelling the row takes (`None`: its key), and the other side's when both have it.
            let (own, other) = match (l_opt.is_some(), r_opt.is_some()) {
                (true, true) if spell_left => (l_own, Some(r_own)),
                (true, true) => (r_own, Some(l_own)),
                (true, false) => (l_own, None),
                _ => (r_own, None),
            };
            // On one side alone, in its folder as the row of that folder is spelled.
            let moved = match other {
                None => key.rsplit_once('/').and_then(|(parent, _)| respelled.get(parent)).map(|parent| {
                    let own = own.as_deref().unwrap_or(&key);
                    format!("{parent}/{}", own.rsplit_once('/').map_or(own, |(_, name)| name))
                }),
                Some(_) => None,
            };
            let moved_differs = moved.as_deref().is_some_and(|path| path != own.as_deref().unwrap_or(&key));
            let rel_path = moved.or(own);
            let spelled = rel_path.as_deref().unwrap_or(&key);
            if is_dir && (moved_differs || other.as_ref().is_some_and(|other| other.as_deref().unwrap_or(&key) != spelled)) {
                respelled.insert(key.clone(), spelled.to_string());
            }
            match rel_path {
                Some(rel_path) => (rel_path, Some(key)),
                None => (key, None),
            }
        };

        // What the filter leaves out is still a row, for the table to show as filtered: with
        // no action, so nothing copies or deletes it, and a folder it is in is not deleted
        // while it is there (see [`delete_item`]).
        let filtered = |rel_path: String, l_opt: Option<ScannedItem>, r_opt: Option<ScannedItem>| CompareRow {
            id: 0,
            pair_index,
            rel_path,
            is_dir,
            left: l_opt.map(|x| x.meta),
            right: r_opt.map(|x| x.meta),
            action: SyncAction::None,
            enabled: false,
            status: RowStatus::Filtered,
        };

        // A path comes after the folders above it, so a link above this one is noted already.
        // A link on one side is enough, whatever the other has by that name: a file there
        // would else be copied onto the link.
        let link = l_opt.as_ref().is_some_and(|x| x.link) || r_opt.as_ref().is_some_and(|x| x.link);
        let key = key.as_deref().unwrap_or(&rel_path);
        if link || (!links.is_empty() && under_a_link(&links, key)) {
            if link {
                links.insert(key.to_string());
            }
            filtered_out += 1;
            rows.push(filtered(rel_path, l_opt, r_opt));
            continue;
        }

        if is_dir {
            if options.filter.is_dir_excluded(&rel_path) {
                filtered_out += 1;
                rows.push(filtered(rel_path, l_opt, r_opt));
                continue;
            }
            let action = match (&l_opt, &r_opt) {
                (Some(_), None) => rules.left_only.to_sync_action(),
                (None, Some(_)) => rules.right_only.to_sync_action(),
                (Some(_), Some(_)) => SyncAction::None,
                (None, None) => SyncAction::None,
            };
            rows.push(CompareRow {
                id: 0,
                pair_index,
                rel_path,
                is_dir: true,
                left: l_opt.map(|x| x.meta),
                right: r_opt.map(|x| x.meta),
                action,
                enabled: action != SyncAction::None,
                status: RowStatus::of(action),
            });
            continue;
        }

        // The filter. A file on one side alone passes by its name, date and size. One on both
        // sides is a row with something to do if either passes; what may then be copied is
        // settled once the action is known.
        let filter = &options.filter;
        let passes = |x: &ScannedItem| filter.allows_date(x.meta.modified, now) && filter.allows_size(x.meta.size);
        let allowed = filter.allows_name(&rel_path)
            && match (&l_opt, &r_opt) {
                (Some(l), None) => passes(l),
                (None, Some(r)) => passes(r),
                (Some(l), Some(r)) => passes(l) || passes(r),
                (None, None) => false,
            };
        if !allowed {
            filtered_out += 1;
            rows.push(filtered(rel_path, l_opt, r_opt));
            continue;
        }

        let action = match (&l_opt, &r_opt) {
            (Some(_), None) => rules.left_only.to_sync_action(),
            (None, Some(_)) => rules.right_only.to_sync_action(),
            (Some(l), Some(r)) => decide_by_time(&l.meta, &r.meta, &rules),
            (None, None) => SyncAction::None,
        };
        // A copy over a file that is there takes one the filter lets through and replaces
        // one it lets through. By size, neither may be left out: the one copied is what the
        // filter said not to copy, and the one replaced is lost, as much as if it were
        // deleted. By date, the one copied decides: an old copy replaced by a file changed
        // since is what a filter of dates is for.
        if let (Some(l), Some(r)) = (&l_opt, &r_opt) {
            let copied = match action {
                SyncAction::CopyRight => Some((l, r)),
                SyncAction::CopyLeft => Some((r, l)),
                _ => None,
            };
            if copied.is_some_and(|(from, to)| !(filter.allows_date(from.meta.modified, now) && filter.allows_size(from.meta.size) && filter.allows_size(to.meta.size))) {
                filtered_out += 1;
                rows.push(filtered(rel_path, l_opt, r_opt));
                continue;
            }
            if options.compare_hash && l.meta.size == r.meta.size {
                by_content.push(rows.len());
            }
        }

        rows.push(CompareRow {
            id: 0,
            pair_index,
            rel_path,
            is_dir: false,
            left: l_opt.map(|x| x.meta),
            right: r_opt.map(|x| x.meta),
            action,
            enabled: action != SyncAction::None,
            status: RowStatus::of(action),
        });
    }

    // Optional comparison by content: two files that hold the same are equal, whatever their
    // dates say.
    if !by_content.is_empty() {
        let same = same_content_rows(&rows, &by_content, left_loc, right_loc, cancel, progress);
        for (&row, _) in by_content.iter().zip(same).filter(|(_, same)| *same) {
            rows[row].action = SyncAction::None;
            rows[row].enabled = false;
            rows[row].status = RowStatus::Idle;
        }
    }

    // The left side first, as Air Explorer lists them: what it holds (what goes to the right,
    // in a mirror), then what only the right holds (what goes from the right). Each part keeps
    // the order of its paths, so a folder still comes before what is in it; the run orders its
    // own work (see `run_plan`).
    let (mut rows, right_only): (Vec<CompareRow>, Vec<CompareRow>) = rows.into_iter().partition(|r| r.left.is_some());
    rows.extend(right_only);
    (rows, filtered_out)
}

/// What to do with a file both sides have, from its dates and sizes.
pub(crate) fn decide_by_time(l: &SideMeta, r: &SideMeta, rules: &SyncRules) -> SyncAction {
    match (l.modified, r.modified) {
        (Some(lm), Some(rm)) => {
            if lm > rm + TIME_TOLERANCE {
                rules.left_newer.to_sync_action()
            } else if rm > lm + TIME_TOLERANCE {
                rules.right_newer.to_sync_action()
            } else if l.size != r.size {
                // Same timestamp within tolerance, different size: prefer left_newer rule.
                rules.left_newer.to_sync_action()
            } else {
                SyncAction::None
            }
        }
        _ => {
            if l.size != r.size {
                rules.left_newer.to_sync_action()
            } else {
                SyncAction::None
            }
        }
    }
}
