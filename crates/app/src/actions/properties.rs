//! Propriedades: what the dialog shows and the background work that fills it in.

use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

use crate::pane::AccountRef;

use super::*;

/// How often live folder totals emit progress back to the dialog.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
/// Maximum concurrent worker threads for batched Google Drive folder listings.
const DRIVE_WORKERS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropTab {
    General,
    Details,
    Versions,
}

/// One local item's facts, read as Propriedades opens.
pub struct LocalInfo {
    pub path: PathBuf,
    pub created: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    pub attributes: Vec<&'static str>,
}

/// What a background task found for the open Propriedades.
pub enum PropUpdate {
    Details(Result<Details, String>),
    TotalsProgress(ops::Totals),
    Totals(Result<ops::Totals, String>),
    Md5(Result<String, String>),
    Revisions(Result<Vec<Revision>, String>),
    Sharing(Result<Sharing, String>),
    Media(Option<crate::media_probe::MediaMetadata>),
}

/// The open Propriedades: what it shows and what's still being worked out.
pub struct Props {
    pub pane: usize,
    /// The folder the items are in: the pane's, or a tree folder's parent.
    pub loc: Location,
    pub items: Vec<Entry>,
    pub tab: PropTab,
    /// Numbers this dialog, so answers meant for one closed since are dropped.
    pub id: u64,
    /// Cleared when the dialog closes, so a folder walk or a hash stops early.
    pub alive: Arc<AtomicBool>,
    pub local: Option<LocalInfo>,
    /// Folder contents adding up, for local, Google Drive, and server folders/selections.
    pub totals: Option<ops::Totals>,
    pub totals_running: bool,
    pub totals_error: Option<String>,
    pub md5: Option<Result<String, String>>,
    pub md5_running: bool,
    /// The Tipo row: the items' shared type, or "Vários tipos".
    pub kind: String,
    /// The listed sizes added up: files, and folders whose listing gave a size (OneDrive's, which
    /// can lag behind); other folders' contents not included.
    pub listed_bytes: u64,
    pub details: Option<Result<Details, String>>,
    pub revisions: Option<Result<Vec<Revision>, String>>,
    pub revisions_asked: bool,
    /// Who a Drive item is shared with.
    pub sharing: Option<Result<Sharing, String>>,
    /// Native media metadata probed off the UI thread for one local audio/video file.
    pub media: Option<crate::media_probe::MediaMetadata>,
    pub media_loading: bool,
}

impl Props {
    pub fn single(&self) -> Option<&Entry> {
        match self.items.as_slice() {
            [e] => Some(e),
            _ => None,
        }
    }

    /// Whether the name field renames: one item, somewhere names can change.
    pub fn renamable(&self) -> bool {
        self.single().is_some() && items_editable(&self.loc) && !holds_a_share(&self.loc, &self.items)
    }

    /// The Histórico de versões tab is for one Drive file (folders have no versions).
    pub fn has_versions(&self) -> bool {
        matches!(self.loc, Location::Drive { .. } | Location::DriveSearch(_)) && self.single().is_some_and(|e| !e.is_dir)
    }
}

pub(super) fn props_mut(s: &mut State) -> Option<&mut Props> {
    match &mut s.dialog {
        Some(Dialog::Properties(p)) => Some(p),
        _ => None,
    }
}

/// Runs local `work` for the open Propriedades (Drive's answers come through [`drive_task`]); its
/// answer lands only if that dialog is still open. `work` gives what the task found; a panic in
/// it ends that same task with the error (the hash row stops saying "Calculando…"), through
/// `failed`.
pub(super) fn props_job(s: &State, id: u64, failed: fn(String) -> PropUpdate, work: impl FnOnce() -> PropUpdate + Send + 'static) {
    background(s, move |emit| emit(Msg::Prop { id, update: crate::catch_panic(t!("actions.read_the_properties"), || Ok(work())).unwrap_or_else(failed) }));
}

pub fn properties(s: &mut State, p: usize) {
    match selected_single_group(s, p) {
        Ok(Some((loc, items))) => properties_of(s, p, loc, items),
        Ok(None) => {}
        Err(()) => s.status = t!("actions.multi_folder_not_supported").into(),
    }
}

/// Opens Propriedades for `items` belonging to `loc` (used both by the file list and by
/// right-clicking a folder in the navigation tree).
pub fn properties_of(s: &mut State, p: usize, loc: Location, items: Vec<Entry>) {
    if items.is_empty() {
        return;
    }
    close_properties(s);
    s.props_seq += 1;
    let id = s.props_seq;
    let alive = Arc::new(AtomicBool::new(true));
    let mut local = None;
    let mut totals_running = false;
    let mut media_loading = false;
    if loc.is_local() {
        // One item: its dates and attributes now (one metadata call). Folders and several
        // items: their contents add up in the background.
        if let [e] = items.as_slice()
            && let Some(path) = loc.local_path(e)
        {
            let meta = std::fs::symlink_metadata(&path).ok();
            local = Some(LocalInfo {
                created: meta.as_ref().and_then(|m| m.created().ok()),
                accessed: meta.as_ref().and_then(|m| m.accessed().ok()),
                attributes: meta.as_ref().map(ops::attributes).unwrap_or_default(),
                path: path.clone(),
            });
            if matches!(e.kind(), crate::model::Kind::Video | crate::model::Kind::Audio) {
                let alive = alive.clone();
                media_loading = true;
                props_job(s, id, |_| PropUpdate::Media(None), move || {
                    if !alive.load(Ordering::Relaxed) {
                        return PropUpdate::Media(None);
                    }
                    PropUpdate::Media(crate::media_probe::probe_local(&path))
                });
            }
        }
        if items.len() > 1 || items.iter().any(|e| e.is_dir) {
            let paths: Vec<PathBuf> = items.iter().filter_map(|e| loc.local_path(e)).collect();
            let alive = alive.clone();
            totals_running = true;
            props_job(s, id, |e| PropUpdate::Totals(Err(e)), move || PropUpdate::Totals(Ok(ops::totals(&paths, &|| !alive.load(Ordering::Relaxed)))));
        }
    } else if matches!(loc, Location::Drive { .. } | Location::DriveSearch(_)) {
        if items.iter().any(|e| e.is_dir && e.target.is_none()) {
            let groups = group_by_account(&loc, items.clone());
            if !groups.is_empty() {
                totals_running = true;
                let accounts: Vec<(AccountRef, Vec<Entry>)> = groups
                    .into_iter()
                    .map(|(email, list)| (AccountRef::of(s, &email), list))
                    .collect();
                let trashed = matches!(loc, Location::Drive { space: Space::Trash, .. });
                let count_roots = items.len() > 1;
                let alive = alive.clone();
                background(s, move |emit| {
                    let stop = || !alive.load(Ordering::Relaxed);
                    let result = crate::catch_panic(t!("actions.read_the_properties"), move || {
                        let mut totals = ops::Totals::default();
                        for (acc, group_items) in accounts {
                            if stop() {
                                return Ok(totals);
                            }
                            let drive = acc.open(emit)?;
                            drive_totals(&drive, &group_items, trashed, count_roots, &mut totals, &stop, &|t| {
                                emit(Msg::Prop { id, update: PropUpdate::TotalsProgress(t) });
                            })?;
                        }
                        Ok(totals)
                    });
                    if !stop() {
                        emit(Msg::Prop { id, update: PropUpdate::Totals(result) });
                    }
                });
            }
        }
    } else if let Location::Server { server, .. } = &loc
        && items.iter().any(|e| e.is_dir && e.size.is_none())
    {
        totals_running = true;
        let pool = s.servers.pool.clone();
        let server = (**server).clone();
        let roots: Vec<(Option<String>, bool, Option<u64>)> = items
            .iter()
            .map(|e| (crate::servers::path_of(&loc, e), e.is_dir, e.size))
            .collect();
        let count_roots = items.len() > 1;
        let alive = alive.clone();
        background(s, move |emit| {
            let stop = || !alive.load(Ordering::Relaxed);
            let result = crate::catch_panic(t!("actions.read_the_properties"), move || {
                server_totals(&pool, &server, &roots, count_roots, &stop, &|t| {
                    emit(Msg::Prop { id, update: PropUpdate::TotalsProgress(t) });
                })
            });
            if !stop() {
                emit(Msg::Prop { id, update: PropUpdate::Totals(result) });
            }
        });
    }
    // One Drive item: its owner, dates, description and checksum from Drive.
    if let [item] = items.as_slice()
        && let Some(email) = item_account(&loc, item)
    {
        let (details_id, sharing_id) = (item.id.clone(), item.id.clone());
        drive_task(s, email, t!("actions.read_the_properties"), move |d| d.details(&details_id), move |r| Msg::Prop { id, update: PropUpdate::Details(r) });
        drive_task(s, email, t!("actions.read_the_properties"), move |d| d.sharing(&sharing_id), move |r| Msg::Prop { id, update: PropUpdate::Sharing(r) });
    }
    if let [item] = items.as_slice() {
        s.name_edit = name_field(item);
    }
    let first = items[0].kind_label();
    let kind = if items.iter().all(|e| e.kind_label() == first) { first } else { t!("actions.various_types").into() };
    let listed_bytes = items.iter().filter_map(|e| e.size).sum();
    s.dialog = Some(Dialog::Properties(Box::new(Props {
        pane: p,
        loc,
        kind,
        listed_bytes,
        items,
        tab: PropTab::General,
        id,
        alive,
        local,
        totals: None,
        totals_running,
        totals_error: None,
        md5: None,
        md5_running: false,
        details: None,
        revisions: None,
        revisions_asked: false,
        sharing: None,
        media: None,
        media_loading,
    })));
}

/// Lists one batch of Drive folders (up to `api::MANY`). Falls back to per-folder `drive.list`
/// only if `list_many` fails before yielding any page, so items are never double-counted.
fn list_drive_chunk(
    drive: &Drive,
    chunk: &[String],
    stop: &(dyn Fn() -> bool + Sync),
    mut on_page: impl FnMut(Vec<DriveFile>) -> bool,
) -> Result<(), String> {
    if chunk.len() == 1 {
        return drive.list(&chunk[0], None, |page, _| on_page(page));
    }
    let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
    let mut any_page = false;
    match drive.list_many(&refs, |page| {
        any_page = true;
        on_page(page.into_iter().map(|(_, f)| f).collect())
    }) {
        Ok(()) => Ok(()),
        Err(err) => {
            if any_page || stop() {
                return Err(err);
            }
            let mut keep_going = true;
            for id in chunk {
                if stop() || !keep_going {
                    return Ok(());
                }
                drive.list(id, None, |page, _| {
                    keep_going = on_page(page);
                    keep_going
                })?;
            }
            Ok(())
        }
    }
}

/// Adds up Drive files and folders recursively, skipping folder shortcuts (`target.is_some()`).
fn drive_totals(
    drive: &Drive,
    items: &[Entry],
    trashed: bool,
    count_roots: bool,
    totals: &mut ops::Totals,
    stop: &(dyn Fn() -> bool + Sync),
    on_progress: &dyn Fn(ops::Totals),
) -> Result<(), String> {
    let mut seen_dirs: HashSet<String> = HashSet::new();
    let mut queue: Vec<String> = Vec::new();
    for e in items {
        if stop() {
            return Ok(());
        }
        if e.is_dir {
            if count_roots {
                totals.dirs += 1;
            }
            if e.target.is_none() && seen_dirs.insert(e.id.clone()) {
                queue.push(e.id.clone());
            }
        } else {
            if count_roots {
                totals.files += 1;
            }
            totals.bytes = totals.bytes.saturating_add(e.size.unwrap_or(0));
        }
    }
    let mut last_emit = Instant::now();
    if trashed {
        while let Some(dir_id) = queue.pop() {
            if stop() {
                return Ok(());
            }
            drive.list_trashed(&dir_id, |page, _| {
                if stop() {
                    return false;
                }
                accumulate_drive_page(page, totals, &mut seen_dirs, &mut queue);
                if last_emit.elapsed() >= PROGRESS_INTERVAL && !stop() {
                    last_emit = Instant::now();
                    on_progress(*totals);
                }
                true
            })?;
        }
        return Ok(());
    }

    while !queue.is_empty() && !stop() {
        let level = std::mem::take(&mut queue);
        let chunks: Vec<&[String]> = level.chunks(openexplorer_gdrive::api::MANY).collect();
        if chunks.len() == 1 {
            list_drive_chunk(drive, chunks[0], stop, |page| {
                if stop() {
                    return false;
                }
                accumulate_drive_page(page, totals, &mut seen_dirs, &mut queue);
                if last_emit.elapsed() >= PROGRESS_INTERVAL && !stop() {
                    last_emit = Instant::now();
                    on_progress(*totals);
                }
                true
            })?;
            continue;
        }

        let (next_queue, err) = walk_drive_chunks(drive, &chunks, totals, &mut seen_dirs, &mut last_emit, stop, on_progress);
        queue = next_queue;
        if let Some(err) = err {
            return Err(err);
        }
    }
    Ok(())
}

/// Walks multiple Drive `list_many` chunks in parallel (up to `DRIVE_WORKERS` threads),
/// returning the next BFS level of folder IDs and the first error if any chunk failed.
fn walk_drive_chunks(
    drive: &Drive,
    chunks: &[&[String]],
    totals: &mut ops::Totals,
    seen_dirs: &mut HashSet<String>,
    last_emit: &mut Instant,
    stop: &(dyn Fn() -> bool + Sync),
    on_progress: &dyn Fn(ops::Totals),
) -> (Vec<String>, Option<String>) {
    struct WalkState {
        totals: ops::Totals,
        next_queue: Vec<String>,
        seen_dirs: HashSet<String>,
        last_emit: Instant,
        first_err: Option<String>,
    }

    let state = Mutex::new(WalkState {
        totals: *totals,
        next_queue: Vec::new(),
        seen_dirs: std::mem::take(seen_dirs),
        last_emit: *last_emit,
        first_err: None,
    });
    let next_idx = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let cancelled = || stop() || failed.load(Ordering::Relaxed);
    let workers = DRIVE_WORKERS.min(chunks.len());

    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel::<ops::Totals>();
        for _ in 0..workers {
            let tx = tx.clone();
            let state = &state;
            let next_idx = &next_idx;
            let failed = &failed;
            let cancelled = &cancelled;
            scope.spawn(move || {
                loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= chunks.len() || cancelled() {
                        break;
                    }
                    let res = list_drive_chunk(drive, chunks[idx], cancelled, |page| {
                        if cancelled() {
                            return false;
                        }
                        let mut st = state.lock().unwrap();
                        if st.first_err.is_some() {
                            return false;
                        }
                        let WalkState { totals, seen_dirs, next_queue, last_emit, .. } = &mut *st;
                        accumulate_drive_page(page, totals, seen_dirs, next_queue);
                        if last_emit.elapsed() >= PROGRESS_INTERVAL && !cancelled() {
                            *last_emit = Instant::now();
                            let _ = tx.send(*totals);
                        }
                        true
                    });
                    if let Err(err) = res
                        && !stop()
                    {
                        failed.store(true, Ordering::Relaxed);
                        let mut st = state.lock().unwrap();
                        if st.first_err.is_none() {
                            st.first_err = Some(err);
                        }
                        break;
                    }
                }
            });
        }
        drop(tx);
        for snap in rx {
            if !stop() {
                on_progress(snap);
            }
        }
    });

    let st = state.into_inner().unwrap();
    *totals = st.totals;
    *seen_dirs = st.seen_dirs;
    *last_emit = st.last_emit;
    (st.next_queue, st.first_err)
}

fn accumulate_drive_page(
    page: Vec<DriveFile>,
    totals: &mut ops::Totals,
    seen_dirs: &mut HashSet<String>,
    next_queue: &mut Vec<String>,
) {
    for f in page {
        if f.is_dir {
            totals.dirs += 1;
            if f.target.is_none() && seen_dirs.insert(f.id.clone()) {
                next_queue.push(f.id);
            }
        } else {
            totals.files += 1;
            totals.bytes = totals.bytes.saturating_add(f.size.unwrap_or(0));
        }
    }
}

/// Adds up remote server files and folders recursively, skipping folder links (`item.link`).
fn server_totals(
    pool: &openexplorer_remote::Pool,
    server: &openexplorer_remote::Server,
    roots: &[(Option<String>, bool, Option<u64>)],
    count_roots: bool,
    stop: &dyn Fn() -> bool,
    on_progress: &dyn Fn(ops::Totals),
) -> Result<ops::Totals, String> {
    let mut seen_dirs: HashSet<String> = HashSet::new();
    let mut queue: Vec<String> = Vec::new();
    let mut totals = ops::Totals::default();
    for (path, is_dir, size) in roots {
        if stop() {
            return Ok(totals);
        }
        if *is_dir {
            if count_roots {
                totals.dirs += 1;
            }
            if let Some(path) = path
                && seen_dirs.insert(path.clone())
            {
                queue.push(path.clone());
            }
        } else {
            if count_roots {
                totals.files += 1;
            }
            totals.bytes = totals.bytes.saturating_add(size.unwrap_or(0));
        }
    }
    if queue.is_empty() {
        return Ok(totals);
    }
    crate::servers::with(pool, server, |conn| server_totals_on(conn, totals, queue, seen_dirs, stop, on_progress))
}

fn server_totals_on(
    conn: &mut dyn openexplorer_remote::Conn,
    mut totals: ops::Totals,
    mut queue: Vec<String>,
    mut seen_dirs: HashSet<String>,
    stop: &dyn Fn() -> bool,
    on_progress: &dyn Fn(ops::Totals),
) -> Result<ops::Totals, String> {
    let mut last_emit = Instant::now();
    // The folders asked for are the first ones in: one that is a link is gone through.
    let mut asked = queue.len();
    while let Some(dir) = queue.pop() {
        if stop() {
            return Ok(totals);
        }
        let listed = if queue.len() < asked { Some(conn.list(&dir)?) } else { conn.list_unless_link(&dir)? };
        asked = asked.min(queue.len());
        let Some(listed) = listed else { continue };
        if stop() {
            return Ok(totals);
        }
        if listed.iter().any(|it| it.is_dir && !it.link) {
            conn.read_ahead(&dir);
        }
        for item in listed {
            if item.is_dir {
                totals.dirs += 1;
                if !item.link {
                    let child_path = crate::servers::child(&dir, &item.name);
                    if !conn.passed_over(&child_path) && seen_dirs.insert(child_path.clone()) {
                        queue.push(child_path);
                    }
                }
            } else {
                totals.files += 1;
                totals.bytes = totals.bytes.saturating_add(item.size.unwrap_or(0));
            }
        }
        if last_emit.elapsed() >= PROGRESS_INTERVAL && !stop() {
            last_emit = Instant::now();
            on_progress(totals);
        }
    }
    Ok(totals)
}

/// An answer for Propriedades number `id`.
pub fn props_update(s: &mut State, id: u64, update: PropUpdate) {
    let Some(p) = props_mut(s).filter(|p| p.id == id) else { return };
    match update {
        PropUpdate::Details(d) => p.details = Some(d),
        PropUpdate::TotalsProgress(t) => {
            if p.totals_running {
                p.totals = Some(t);
            }
        }
        PropUpdate::Totals(Ok(t)) => {
            p.totals = Some(t);
            p.totals_running = false;
            p.totals_error = None;
        }
        PropUpdate::Totals(Err(e)) => {
            p.totals = None;
            p.totals_running = false;
            p.totals_error = Some(e);
        }
        PropUpdate::Md5(m) => {
            p.md5 = Some(m);
            p.md5_running = false;
        }
        PropUpdate::Revisions(r) => p.revisions = Some(r),
        PropUpdate::Sharing(r) => p.sharing = Some(r),
        PropUpdate::Media(m) => {
            p.media = m;
            p.media_loading = false;
        }
    }
}

pub fn props_tab(s: &mut State, tab: PropTab) {
    let Some(p) = props_mut(s) else { return };
    p.tab = tab;
    // Versions load the first time their tab opens.
    if tab != PropTab::Versions || p.revisions_asked {
        return;
    }
    p.revisions_asked = true;
    let id = p.id;
    let Some(item) = p.single() else { return };
    let item_id = item.id.clone();
    let Some(email) = item_account(&p.loc, item).map(str::to_string) else { return };
    let email = email.as_str();
    drive_task(s, email, t!("actions.read_the_versions"), move |d| d.revisions(&item_id), move |r| Msg::Prop { id, update: PropUpdate::Revisions(r) });
}

/// Works out a local file's MD5 on request: reading a large file takes a while.
pub fn props_md5(s: &mut State) {
    let Some(p) = props_mut(s) else { return };
    let Some(path) = p.local.as_ref().map(|l| l.path.clone()) else { return };
    p.md5_running = true;
    let (id, alive) = (p.id, p.alive.clone());
    props_job(s, id, |e| PropUpdate::Md5(Err(e)), move || PropUpdate::Md5(ops::md5_file(&path, &|| !alive.load(Ordering::Relaxed))));
}

/// OK: renames when the name was changed, then closes.
pub fn props_ok(s: &mut State) {
    let Some(Dialog::Properties(p)) = &s.dialog else { return };
    let rename = p.renamable().then(|| (p.pane, p.loc.clone(), p.single().cloned())).and_then(|(pane, loc, e)| e.map(|e| (pane, loc, e)));
    let name = s.name_edit.text.trim().to_string();
    if let Some((pane, loc, item)) = rename
        && name != shown(&item.name)
    {
        if let Some(why) = name_problem(&loc, &name) {
            s.status = why;
            return;
        }
        close_properties(s);
        apply_name_in(s, pane, loc, Some(item), name);
        return;
    }
    close_properties(s);
}

/// Closes Propriedades and stops what it still had running.
pub fn close_properties(s: &mut State) {
    if let Some(Dialog::Properties(p)) = &s.dialog {
        p.alive.store(false, Ordering::Relaxed);
        s.dialog = None;
    }
}

/// Opens the Compare modal for two selected files in `pane` or across dual panes.
pub fn compare(s: &mut State, pane: usize) {
    crate::compare::open_from_panes(s, pane);
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    use openexplorer_dropbox::fake::Fake as DropboxFake;
    use openexplorer_gdrive::api::{FOLDER_MIME, SHORTCUT_MIME};
    use openexplorer_remote::Server;

    use super::*;
    use crate::poll;

    #[derive(Clone)]
    struct FakeNode {
        id: String,
        name: String,
        mime: String,
        size: Option<u64>,
        target_id: Option<String>,
        target_mime: Option<String>,
    }

    impl FakeNode {
        fn file(id: &str, name: &str, size: u64) -> Self {
            Self { id: id.into(), name: name.into(), mime: "application/octet-stream".into(), size: Some(size), target_id: None, target_mime: None }
        }

        fn dir(id: &str, name: &str) -> Self {
            Self { id: id.into(), name: name.into(), mime: FOLDER_MIME.into(), size: None, target_id: None, target_mime: None }
        }

        fn dir_shortcut(id: &str, name: &str, target_id: &str) -> Self {
            Self { id: id.into(), name: name.into(), mime: SHORTCUT_MIME.into(), size: None, target_id: Some(target_id.into()), target_mime: Some(FOLDER_MIME.into()) }
        }

        fn to_json(&self, parents: &[String]) -> serde_json::Value {
            let mut obj = serde_json::json!({
                "id": self.id,
                "name": self.name,
                "mimeType": self.mime,
                "parents": parents,
            });
            if let Some(sz) = self.size {
                obj["size"] = serde_json::Value::String(sz.to_string());
            }
            if let Some(tid) = &self.target_id {
                obj["shortcutDetails"] = serde_json::json!({
                    "targetId": tid,
                    "targetMimeType": self.target_mime,
                });
            }
            obj
        }
    }

    fn percent_decode(s: &str) -> String {
        let mut out = Vec::with_capacity(s.len());
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'+' => {
                    out.push(b' ');
                    i += 1;
                }
                b'%' if i + 2 < bytes.len() => {
                    if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                        out.push(b);
                        i += 3;
                    } else {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
                b => {
                    out.push(b);
                    i += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn query_param(request_line: &str, key: &str) -> Option<String> {
        let path = request_line.split_whitespace().nth(1)?;
        let (_, query) = path.split_once('?')?;
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k == key
            {
                return Some(percent_decode(v));
            }
        }
        None
    }

    fn extract_parent_ids(q: &str) -> Vec<String> {
        let mut ids = Vec::new();
        let mut rest = q;
        while let Some(pos) = rest.find('\'') {
            let after = &rest[pos + 1..];
            let Some(end) = after.find('\'') else { break };
            let id = &after[..end];
            if after[end + 1..].trim_start().starts_with("in parents") {
                ids.push(id.to_string());
            }
            rest = &after[end + 1..];
        }
        ids
    }

    struct FakeDriveServer {
        base_url: String,
        stop: Arc<AtomicBool>,
        list_requests: Arc<Mutex<Vec<String>>>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl FakeDriveServer {
        fn start(
            children: HashMap<String, Vec<FakeNode>>,
            status_override: Option<u16>,
            page_size: usize,
            page_delay: Duration,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let base_url = format!("http://{}", listener.local_addr().unwrap());
            let stop = Arc::new(AtomicBool::new(false));
            let list_requests = Arc::new(Mutex::new(Vec::new()));
            let stop_c = stop.clone();
            let list_c = list_requests.clone();
            let handle = std::thread::spawn(move || {
                while !stop_c.load(Ordering::Relaxed) {
                    let (mut stream, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(_) => break,
                    };
                    stream.set_nonblocking(false).ok();
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    if reader.read_line(&mut first).unwrap_or(0) == 0 {
                        continue;
                    }
                    let mut content_len = 0usize;
                    let mut line = String::new();
                    loop {
                        line.clear();
                        if reader.read_line(&mut line).unwrap_or(0) <= 2 {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':')
                            && k.eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                    if content_len > 0 {
                        let mut buf = vec![0u8; content_len];
                        let _ = reader.read_exact(&mut buf);
                    }
                    let path_part = first.split_whitespace().nth(1).unwrap_or("");
                    if let Some(code) = status_override {
                        let body = r#"{"error":{"message":"boom"}}"#;
                        let _ = write!(
                            stream,
                            "HTTP/1.1 {code} Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        continue;
                    }
                    let body = if path_part.starts_with("/files?") || path_part == "/files" {
                        let q = query_param(&first, "q").unwrap_or_default();
                        list_c.lock().unwrap().push(q.clone());
                        if !page_delay.is_zero() {
                            std::thread::sleep(page_delay);
                        }
                        let parent_ids = extract_parent_ids(&q);
                        let mut matched: Vec<serde_json::Value> = Vec::new();
                        for pid in &parent_ids {
                            if let Some(kids) = children.get(pid) {
                                for k in kids {
                                    matched.push(k.to_json(std::slice::from_ref(pid)));
                                }
                            }
                        }
                        let start: usize = query_param(&first, "pageToken").and_then(|s| s.parse().ok()).unwrap_or(0);
                        let end = (start + page_size).min(matched.len());
                        let page = &matched[start..end];
                        if end < matched.len() {
                            serde_json::json!({ "files": page, "nextPageToken": end.to_string() }).to_string()
                        } else {
                            serde_json::json!({ "files": page }).to_string()
                        }
                    } else {
                        serde_json::json!({}).to_string()
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
            Self { base_url, stop, list_requests, handle: Some(handle) }
        }
    }

    impl Drop for FakeDriveServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn drive_entry(id: &str, name: &str, is_dir: bool, size: Option<u64>, target: Option<&str>) -> Entry {
        Entry {
            id: id.into(),
            name: name.into(),
            is_dir,
            size,
            modified: None,
            target: target.map(str::to_string),
            mime: is_dir.then(|| FOLDER_MIME.to_string()),
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    fn poll_props_done(s: &mut State) -> &Props {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            poll(s, 0.0, &mut Tx::default());
            if let Some(Dialog::Properties(p)) = &s.dialog
                && !p.totals_running
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        match &s.dialog {
            Some(Dialog::Properties(p)) => p,
            _ => panic!("expected open Properties dialog"),
        }
    }

    fn collected_text(rt: &mut rune::Runtime<State>) -> Vec<String> {
        rt.frame(1.0 / 60.0);
        // Settle exit transitions so removed rows are no longer present in the element list.
        rt.frame(0.5);
        rt.elements().into_iter().filter_map(|e| e.text).collect()
    }

    #[test]
    fn drive_properties_totals_50_folders_mixed_files_single_and_errors() {
        let mut tree: HashMap<String, Vec<FakeNode>> = HashMap::new();
        let mut expected_nested_bytes = 0u64;
        let mut expected_nested_files = 0u64;
        let mut expected_nested_dirs = 0u64;

        let mut folders = Vec::with_capacity(50);
        for i in 0..50 {
            let id = format!("dir_{i}");
            folders.push(drive_entry(&id, &format!("Folder {i}"), true, None, None));
            if i == 0 {
                // Nested subfolder + file + folder shortcut (shortcut target must NOT be walked).
                tree.insert(
                    id.clone(),
                    vec![
                        FakeNode::dir("sub_0", "Nested"),
                        FakeNode::file("f_0_a", "a.bin", 1000),
                        FakeNode::dir_shortcut("sc_0", "Shortcut", "target_hidden"),
                    ],
                );
                tree.insert("sub_0".into(), vec![FakeNode::file("f_sub_0", "deep.bin", 2500)]);
                tree.insert("target_hidden".into(), vec![FakeNode::file("f_hidden", "huge.bin", 9_999_999)]);
                expected_nested_dirs += 2; // sub_0 + sc_0
                expected_nested_files += 2; // f_0_a + f_sub_0
                expected_nested_bytes += 3500;
            } else if i % 2 == 0 {
                let sz = (i as u64) * 100;
                tree.insert(id, vec![FakeNode::file(&format!("f_{i}"), "data.bin", sz)]);
                expected_nested_files += 1;
                expected_nested_bytes += sz;
            }
        }
        let standalone_bytes = 42_000u64;
        let standalone = drive_entry("standalone_file", "readme.mkv", false, Some(standalone_bytes), None);

        let srv = FakeDriveServer::start(tree.clone(), None, 1000, Duration::ZERO);
        let email = "user@example.com";
        let loc = Location::drive(email, Space::MyDrive);

        // Case A: 50 folders only — batched in 1 list_many call, never shows 0 bytes while running.
        let mut s = crate::init();
        s.drives.insert(email.into(), Arc::new(Drive::for_test_server(srv.base_url.clone())));
        properties_of(&mut s, 0, loc.clone(), folders.clone());
        match &s.dialog {
            Some(Dialog::Properties(p)) => {
                assert!(p.totals_running);
                assert!(p.totals.is_none());
            }
            _ => panic!("expected Properties dialog"),
        }
        let p = poll_props_done(&mut s);
        assert_eq!(
            p.totals,
            Some(ops::Totals { bytes: expected_nested_bytes, files: expected_nested_files, dirs: 50 + expected_nested_dirs })
        );
        let queries = srv.list_requests.lock().unwrap().clone();
        assert_eq!(extract_parent_ids(&queries[0]).len(), 50, "50 root folders should batch into one list_many query: {queries:?}");

        // Case B: 50 folders + 1 standalone file (51 items).
        let mut mixed = folders.clone();
        mixed.push(standalone.clone());
        properties_of(&mut s, 0, loc.clone(), mixed);
        let p = poll_props_done(&mut s);
        assert_eq!(
            p.totals,
            Some(ops::Totals {
                bytes: expected_nested_bytes + standalone_bytes,
                files: expected_nested_files + 1,
                dirs: 50 + expected_nested_dirs,
            })
        );

        // Case C: 1 single Drive folder — counts only contents inside it (like local ops::totals).
        properties_of(&mut s, 0, loc.clone(), vec![folders[0].clone()]);
        let p = poll_props_done(&mut s);
        assert_eq!(p.totals, Some(ops::Totals { bytes: 3500, files: 2, dirs: 2 }));

        // Case D: multiple Drive files (no folders) — no background walk, listed_bytes used directly.
        srv.list_requests.lock().unwrap().clear();
        let files_only = vec![
            drive_entry("x1", "one.bin", false, Some(10), None),
            drive_entry("x2", "two.bin", false, Some(25), None),
        ];
        properties_of(&mut s, 0, loc.clone(), files_only);
        match &s.dialog {
            Some(Dialog::Properties(p)) => {
                assert!(!p.totals_running);
                assert!(p.totals.is_none());
                assert_eq!(p.listed_bytes, 35);
            }
            _ => panic!("expected Properties dialog"),
        }
        assert!(srv.list_requests.lock().unwrap().is_empty(), "files-only selection must not query /files");
        close_properties(&mut s);

        // Case D2: single Drive folder shortcut leaves totals unstarted (shows "—", not 0 bytes).
        properties_of(&mut s, 0, loc.clone(), vec![drive_entry("sc_only", "ShortcutOnly", true, None, Some("target_hidden"))]);
        match &s.dialog {
            Some(Dialog::Properties(p)) => {
                assert!(!p.totals_running);
                assert!(p.totals.is_none());
            }
            _ => panic!("expected Properties dialog"),
        }
        assert!(srv.list_requests.lock().unwrap().is_empty(), "shortcut-only selection must not query /files");
        close_properties(&mut s);

        // Case E: Drive HTTP 500 error reports totals_error instead of 0 bytes.
        let err_srv = FakeDriveServer::start(HashMap::new(), Some(500), 1000, Duration::ZERO);
        let mut s_err = crate::init();
        s_err.drives.insert(email.into(), Arc::new(Drive::for_test_server(err_srv.base_url.clone())));
        properties_of(&mut s_err, 0, loc.clone(), vec![folders[0].clone()]);
        let p = poll_props_done(&mut s_err);
        assert!(p.totals_error.is_some(), "expected error on HTTP 500");
        assert!(p.totals.is_none(), "must not show 0 bytes on HTTP 500");
        close_properties(&mut s_err);

        // Case F: closing Properties early clears alive and stops paging cleanly.
        let mut paged_tree = HashMap::new();
        paged_tree.insert("slow".into(), (0..5).map(|i| FakeNode::file(&format!("sf{i}"), "p.bin", 10)).collect());
        let slow_srv = FakeDriveServer::start(paged_tree, None, 1, Duration::from_millis(120));
        let mut s_slow = crate::init();
        s_slow.drives.insert(email.into(), Arc::new(Drive::for_test_server(slow_srv.base_url.clone())));
        properties_of(&mut s_slow, 0, loc, vec![drive_entry("slow", "Slow", true, None, None)]);
        let alive = match &s_slow.dialog {
            Some(Dialog::Properties(p)) => p.alive.clone(),
            _ => panic!("expected Properties dialog"),
        };
        let wait_start = Instant::now();
        while slow_srv.list_requests.lock().unwrap().is_empty() && wait_start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!slow_srv.list_requests.lock().unwrap().is_empty(), "expected initial /files request");
        close_properties(&mut s_slow);
        assert!(!alive.load(Ordering::Relaxed));
        let count_at_close = slow_srv.list_requests.lock().unwrap().len();
        std::thread::sleep(Duration::from_millis(350));
        let count_after = slow_srv.list_requests.lock().unwrap().len();
        assert!(count_after <= count_at_close + 1 && count_after < 5, "expected paging to stop after close (at_close={count_at_close}, after={count_after})");
    }

    #[test]
    fn drive_properties_edge_cases_workers_fallback_and_trash() {
        let email = "edge@example.com";

        // 1. 52 root folders (> api::MANY=50): exercises multi-worker std::thread::scope (2 chunks).
        let mut big_tree: HashMap<String, Vec<FakeNode>> = HashMap::new();
        let mut roots = Vec::with_capacity(52);
        let mut want_bytes = 0u64;
        for i in 0..52 {
            let id = format!("wdir_{i}");
            let sz = (i as u64 + 1) * 10;
            roots.push(drive_entry(&id, &format!("W{i}"), true, None, None));
            big_tree.insert(id, vec![FakeNode::file(&format!("wf_{i}"), "a.bin", sz)]);
            want_bytes += sz;
        }
        let srv = FakeDriveServer::start(big_tree, None, 1000, Duration::ZERO);
        let mut s = crate::init();
        s.drives.insert(email.into(), Arc::new(Drive::for_test_server(srv.base_url.clone())));
        properties_of(&mut s, 0, Location::drive(email, Space::MyDrive), roots);
        let p = poll_props_done(&mut s);
        assert_eq!(p.totals, Some(ops::Totals { bytes: want_bytes, files: 52, dirs: 52 }));
        assert!(srv.list_requests.lock().unwrap().len() >= 2, "expected 2+ chunked list_many requests");
        close_properties(&mut s);

        // 2. Space::Trash uses list_trashed (query omits trashed = false).
        let mut trash_tree = HashMap::new();
        trash_tree.insert("tr_root".into(), vec![FakeNode::file("tr_f", "old.bin", 777), FakeNode::dir("tr_sub", "Sub")]);
        trash_tree.insert("tr_sub".into(), vec![FakeNode::file("tr_f2", "older.bin", 223)]);
        let trash_srv = FakeDriveServer::start(trash_tree, None, 1000, Duration::ZERO);
        let mut s_trash = crate::init();
        s_trash.drives.insert(email.into(), Arc::new(Drive::for_test_server(trash_srv.base_url.clone())));
        properties_of(&mut s_trash, 0, Location::drive(email, Space::Trash), vec![drive_entry("tr_root", "TrashFolder", true, None, None)]);
        let p = poll_props_done(&mut s_trash);
        assert_eq!(p.totals, Some(ops::Totals { bytes: 1000, files: 2, dirs: 1 }));
        let tq = trash_srv.list_requests.lock().unwrap().clone();
        assert!(!tq.is_empty() && tq.iter().all(|q| !q.contains("trashed = false")), "expected list_trashed query: {tq:?}");
        close_properties(&mut s_trash);

        // 3. list_many fallback: fails before page 1 -> falls back to per-folder drive.list and succeeds.
        // 4. list_many partial failure: fails on page 2 -> returns Err without fallback/double-counting.
        let spawn_custom = |fail_after_first_page: bool| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let stop = Arc::new(AtomicBool::new(false));
            let list_count = Arc::new(AtomicUsize::new(0));
            let lc = list_count.clone();
            let st = stop.clone();
            listener.set_nonblocking(true).unwrap();
            let handle = std::thread::spawn(move || {
                while !st.load(Ordering::Relaxed) {
                    let (mut stream, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(_) => break,
                    };
                    stream.set_nonblocking(false).ok();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    if reader.read_line(&mut first).unwrap_or(0) == 0 {
                        continue;
                    }
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 2 {
                        line.clear();
                    }
                    let q = query_param(&first, "q").unwrap_or_default();
                    let is_batch = q.contains(" or ");
                    let has_tok = query_param(&first, "pageToken").is_some();
                    lc.fetch_add(1, Ordering::Relaxed);
                    let (code, body) = if !fail_after_first_page && is_batch {
                        (400, r#"{"error":{"message":"bad batch"}}"#.to_string())
                    } else if fail_after_first_page && is_batch && !has_tok {
                        (200, r#"{"files":[{"id":"f1","name":"a.bin","mimeType":"application/octet-stream","size":"100","parents":["d1"]}],"nextPageToken":"p2"}"#.to_string())
                    } else if fail_after_first_page && is_batch && has_tok {
                        (500, r#"{"error":{"message":"page 2 boom"}}"#.to_string())
                    } else {
                        let pids = extract_parent_ids(&q);
                        let sz = if pids.first().map(String::as_str) == Some("d1") { "100" } else { "200" };
                        let id = pids.first().cloned().unwrap_or_default();
                        (200, format!(r#"{{"files":[{{"id":"f_{id}","name":"x.bin","mimeType":"application/octet-stream","size":"{sz}","parents":["{id}"]}}]}}"#))
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {code} Status\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
            (base, stop, list_count, handle)
        };

        let (base_ok, stop_ok, count_ok, h_ok) = spawn_custom(false);
        let d_ok = Drive::for_test_server(base_ok);
        let mut tot = ops::Totals::default();
        let res = drive_totals(&d_ok, &[drive_entry("d1", "D1", true, None, None), drive_entry("d2", "D2", true, None, None)], false, true, &mut tot, &|| false, &|_| {});
        stop_ok.store(true, Ordering::Relaxed);
        let _ = h_ok.join();
        assert_eq!(res, Ok(()));
        assert_eq!(tot, ops::Totals { bytes: 300, files: 2, dirs: 2 });
        assert_eq!(count_ok.load(Ordering::Relaxed), 3, "1 failed batch + 2 per-folder fallback calls");

        let (base_err, stop_err, count_err, h_err) = spawn_custom(true);
        let d_err = Drive::for_test_server(base_err);
        let mut tot_err = ops::Totals::default();
        let res_err = drive_totals(&d_err, &[drive_entry("d1", "D1", true, None, None), drive_entry("d2", "D2", true, None, None)], false, true, &mut tot_err, &|| false, &|_| {});
        stop_err.store(true, Ordering::Relaxed);
        let _ = h_err.join();
        assert!(res_err.is_err(), "expected error on page 2 failure");
        assert_eq!(count_err.load(Ordering::Relaxed), 2, "must not fall back to per-folder listing after page 1");
    }

    #[test]
    fn server_totals_skips_links_and_passed_over_and_reports_errors() {
        struct MockConn {
            dirs: HashMap<String, Vec<openexplorer_remote::Item>>,
            passed: Vec<String>,
            fail_on: Option<String>,
            listed: Vec<String>,
            read_ahead_calls: usize,
        }

        impl openexplorer_remote::Conn for MockConn {
            fn list(&mut self, dir: &str) -> openexplorer_remote::Result<Vec<openexplorer_remote::Item>> {
                self.listed.push(dir.to_string());
                if self.fail_on.as_deref() == Some(dir) {
                    return Err("mock server failure".into());
                }
                Ok(self.dirs.get(dir).cloned().unwrap_or_default())
            }
            fn list_unless_link(&mut self, dir: &str) -> openexplorer_remote::Result<Option<Vec<openexplorer_remote::Item>>> {
                if dir.ends_with("untold") { Ok(None) } else { self.list(dir).map(Some) }
            }
            fn stat(&mut self, _: &str) -> openexplorer_remote::Result<Option<openexplorer_remote::Item>> { Ok(None) }
            fn mkdir(&mut self, _: &str) -> openexplorer_remote::Result<()> { Ok(()) }
            fn rename(&mut self, _: &str, _: &str) -> openexplorer_remote::Result<()> { Ok(()) }
            fn remove_file(&mut self, _: &str) -> openexplorer_remote::Result<()> { Ok(()) }
            fn remove_dir(&mut self, _: &str) -> openexplorer_remote::Result<()> { Ok(()) }
            fn download(&mut self, _: &str, _: &mut dyn Write, _: openexplorer_remote::Progress) -> openexplorer_remote::Result<()> { Ok(()) }
            fn upload(&mut self, _: &str, _: &mut dyn Read, _: u64, _: openexplorer_remote::Progress) -> openexplorer_remote::Result<()> { Ok(()) }
            fn home(&mut self) -> openexplorer_remote::Result<String> { Ok("/".into()) }
            fn is_link(&mut self, _: &str) -> openexplorer_remote::Result<bool> { Ok(false) }
            fn alive(&mut self) -> bool { true }
            fn passed_over(&mut self, path: &str) -> bool {
                self.passed.iter().any(|p| p == path)
            }
            fn read_ahead(&mut self, _: &str) {
                self.read_ahead_calls += 1;
            }
        }

        let item = |name: &str, is_dir: bool, link: bool, size: Option<u64>| openexplorer_remote::Item {
            name: name.into(),
            is_dir,
            link,
            size,
            modified: None,
        };
        let mut dirs = HashMap::new();
        dirs.insert(
            "/root".into(),
            vec![
                item("keep.bin", false, false, Some(100)),
                item("real_sub", true, false, None),
                item("sym_sub", true, true, None),
                item("chats", true, false, None),
            ],
        );
        dirs.insert("/root/real_sub".into(), vec![item("nested.bin", false, false, Some(250))]);
        dirs.insert("/root/sym_sub".into(), vec![item("huge.bin", false, false, Some(9999))]);
        dirs.insert("/root/chats".into(), vec![item("msg.bin", false, false, Some(8888))]);

        let mut conn = MockConn { dirs: dirs.clone(), passed: vec!["/root/chats".into()], fail_on: None, listed: Vec::new(), read_ahead_calls: 0 };
        let res = server_totals_on(&mut conn, ops::Totals::default(), vec!["/root".into()], HashSet::from(["/root".into()]), &|| false, &|_| {}).unwrap();
        assert_eq!(res, ops::Totals { bytes: 350, files: 2, dirs: 3 });
        assert_eq!(conn.listed, vec!["/root", "/root/real_sub"]);

        // A link the listing doesn't tell is gone through only when it's what was asked for.
        let untold = HashMap::from([
            ("/untold".into(), vec![item("a.bin", false, false, Some(10)), item("untold", true, false, None)]),
            ("/untold/untold".into(), vec![item("huge.bin", false, false, Some(9999))]),
        ]);
        let mut conn = MockConn { dirs: untold, passed: vec![], fail_on: None, listed: Vec::new(), read_ahead_calls: 0 };
        let asked = vec!["/real".to_string(), "/untold".to_string()];
        let res = server_totals_on(&mut conn, ops::Totals::default(), asked.clone(), asked.into_iter().collect(), &|| false, &|_| {}).unwrap();
        assert_eq!((res, conn.listed), (ops::Totals { bytes: 10, files: 1, dirs: 1 }, vec!["/untold".to_string(), "/real".to_string()]));

        // Error stops and returns Err.
        let mut err_conn = MockConn { dirs: dirs.clone(), passed: vec![], fail_on: Some("/root/real_sub".into()), listed: Vec::new(), read_ahead_calls: 0 };
        let err = server_totals_on(&mut err_conn, ops::Totals::default(), vec!["/root".into()], HashSet::from(["/root".into()]), &|| false, &|_| {});
        assert_eq!(err.unwrap_err(), "mock server failure");

        // Closing while conn.list is in flight skips conn.read_ahead.
        let stopped = AtomicBool::new(false);
        struct StopOnList<'a> {
            inner: MockConn,
            stopped: &'a AtomicBool,
        }
        impl openexplorer_remote::Conn for StopOnList<'_> {
            fn list(&mut self, dir: &str) -> openexplorer_remote::Result<Vec<openexplorer_remote::Item>> {
                self.stopped.store(true, Ordering::Relaxed);
                self.inner.list(dir)
            }
            fn stat(&mut self, _: &str) -> openexplorer_remote::Result<Option<openexplorer_remote::Item>> { Ok(None) }
            fn mkdir(&mut self, _: &str) -> openexplorer_remote::Result<()> { Ok(()) }
            fn rename(&mut self, _: &str, _: &str) -> openexplorer_remote::Result<()> { Ok(()) }
            fn remove_file(&mut self, _: &str) -> openexplorer_remote::Result<()> { Ok(()) }
            fn remove_dir(&mut self, _: &str) -> openexplorer_remote::Result<()> { Ok(()) }
            fn download(&mut self, _: &str, _: &mut dyn Write, _: openexplorer_remote::Progress) -> openexplorer_remote::Result<()> { Ok(()) }
            fn upload(&mut self, _: &str, _: &mut dyn Read, _: u64, _: openexplorer_remote::Progress) -> openexplorer_remote::Result<()> { Ok(()) }
            fn home(&mut self) -> openexplorer_remote::Result<String> { Ok("/".into()) }
            fn is_link(&mut self, _: &str) -> openexplorer_remote::Result<bool> { Ok(false) }
            fn alive(&mut self) -> bool { true }
            fn read_ahead(&mut self, dir: &str) {
                self.inner.read_ahead(dir);
            }
        }
        let mut sconn = StopOnList {
            inner: MockConn { dirs, passed: vec![], fail_on: None, listed: Vec::new(), read_ahead_calls: 0 },
            stopped: &stopped,
        };
        let _ = server_totals_on(&mut sconn, ops::Totals::default(), vec!["/root".into()], HashSet::from(["/root".into()]), &|| stopped.load(Ordering::Relaxed), &|_| {});
        assert_eq!(sconn.inner.read_ahead_calls, 0, "must not call read_ahead after stop()");
    }

    #[test]
    fn server_properties_totals_and_presized_skip() {
        let fake = DropboxFake::start();
        let email = "props-db@example.test";
        openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
        let server = Server::dropbox(email);
        let loc = Location::Server { server: Box::new(server.clone()), path: Vec::new(), find: None };

        let mut s = crate::init();
        s.servers.list = vec![server.clone()];
        // Upload nested folders and a standalone file through the server pool.
        crate::servers::with(&s.servers.pool, &server, |conn| {
            conn.mkdir("/A")?;
            conn.mkdir("/A/Sub")?;
            conn.mkdir("/B")?;
            let up = |c: &mut dyn openexplorer_remote::Conn, path: &str, data: &[u8]| -> Result<(), String> {
                let mut cursor = std::io::Cursor::new(data);
                c.upload(path, &mut cursor, data.len() as u64, &mut |_| true)
            };
            up(conn, "/A/one.bin", &[1u8; 120])?;
            up(conn, "/A/Sub/two.bin", &[2u8; 300])?;
            up(conn, "/B/three.bin", &[3u8; 80])?;
            up(conn, "/top.bin", &[4u8; 50])
        })
        .unwrap();

        let mk = |name: &str, is_dir: bool, size: Option<u64>| Entry {
            id: name.into(),
            name: name.into(),
            is_dir,
            size,
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        };

        properties_of(&mut s, 0, loc.clone(), vec![mk("A", true, None), mk("B", true, None), mk("top.bin", false, Some(50))]);
        let p = poll_props_done(&mut s);
        assert_eq!(p.totals, Some(ops::Totals { bytes: 550, files: 4, dirs: 3 }));
        close_properties(&mut s);

        // Pre-sized folders (OneDrive case) skip the remote walk and use listed_bytes.
        properties_of(&mut s, 0, loc, vec![mk("A", true, Some(420)), mk("B", true, Some(80))]);
        match &s.dialog {
            Some(Dialog::Properties(p)) => {
                assert!(!p.totals_running);
                assert!(p.totals.is_none());
                assert_eq!(p.listed_bytes, 500);
            }
            _ => panic!("expected Properties dialog"),
        }
        close_properties(&mut s);
    }

    #[test]
    fn properties_dialog_renders_calculating_live_final_and_error_states() {
        let mut s = crate::init();
        let loc = Location::drive("u@example.com", Space::MyDrive);
        let folders = vec![drive_entry("d1", "One", true, None, None), drive_entry("d2", "Two", true, None, None)];
        s.dialog = Some(Dialog::Properties(Box::new(Props {
            pane: 0,
            loc,
            items: folders,
            tab: PropTab::General,
            id: 1,
            alive: Arc::new(AtomicBool::new(true)),
            local: None,
            totals: None,
            totals_running: true,
            totals_error: None,
            md5: None,
            md5_running: false,
            kind: t!("model.file_folder").into(),
            listed_bytes: 0,
            details: None,
            media: None,
            media_loading: false,
            revisions: None,
            revisions_asked: false,
            sharing: None,
        })));
        let mut rt = rune::Runtime::new(s, crate::ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));

        // 1. Running with no progress yet: "Calculating…"
        let texts = collected_text(&mut rt);
        assert!(texts.iter().any(|x| x == t!("ui.calculating")), "expected calculating label in {texts:?}");

        // 2. Live progress: "{{size}} (calculating…)" + Contains row
        rt.update(|s, _| {
            props_update(s, 1, PropUpdate::TotalsProgress(ops::Totals { bytes: 2048, files: 3, dirs: 2 }));
        });
        let texts = collected_text(&mut rt);
        let want_live = tr!("ui.size_calculating", size = crate::model::format_bytes(2048));
        assert!(texts.iter().any(|x| x == &want_live), "expected {want_live:?} in {texts:?}");
        assert!(texts.iter().any(|x| x == t!("ui.contains")), "expected Contains row in {texts:?}");

        // 3. Final totals: exact size, no "(calculating…)"
        rt.update(|s, _| {
            props_update(s, 1, PropUpdate::Totals(Ok(ops::Totals { bytes: 4096, files: 5, dirs: 3 })));
        });
        let texts = collected_text(&mut rt);
        let want_done = crate::model::format_bytes(4096);
        assert!(texts.iter().any(|x| x == &want_done), "expected {want_done:?} in {texts:?}");
        assert!(!texts.iter().any(|x| x == &want_live));

        // 4. Error after live progress: clears stale partial totals, hides Contains, shows error instead of "0 bytes".
        rt.update(|s, _| {
            if let Some(p) = props_mut(s) {
                p.totals_running = true;
            }
            props_update(s, 1, PropUpdate::TotalsProgress(ops::Totals { bytes: 1234, files: 2, dirs: 1 }));
            props_update(s, 1, PropUpdate::Totals(Err("boom drive error".into())));
            let p = props_mut(s).unwrap();
            assert!(p.totals.is_none());
            assert!(!p.totals_running);
        });
        let texts = collected_text(&mut rt);
        assert!(texts.iter().any(|x| x == "boom drive error"), "expected error text in {texts:?}");
        assert!(!texts.iter().any(|x| x == t!("ui.contains")), "must not leave stale Contains row after error in {texts:?}");
        assert!(!texts.iter().any(|x| x == &crate::model::format_bytes(0)), "must not show 0 bytes on error");

        // 5. Multiple Drive folder shortcuts alone show "—" instead of "0 B".
        rt.update(|s, _| {
            s.dialog = Some(Dialog::Properties(Box::new(Props {
                pane: 0,
                loc: Location::drive("u@example.com", Space::MyDrive),
                items: vec![
                    drive_entry("sc1", "Shortcut 1", true, None, Some("target_1")),
                    drive_entry("sc2", "Shortcut 2", true, None, Some("target_2")),
                ],
                tab: PropTab::General,
                id: 2,
                alive: Arc::new(AtomicBool::new(false)),
                local: None,
                totals: None,
                totals_running: false,
                totals_error: None,
                md5: None,
                md5_running: false,
                kind: t!("model.folder_shortcut").into(),
                listed_bytes: 0,
                details: None,
                media: None,
                media_loading: false,
                revisions: None,
                revisions_asked: false,
                sharing: None,
            })));
        });
        let texts = collected_text(&mut rt);
        assert!(texts.iter().any(|x| x == "—"), "expected em dash for multi-shortcut selection in {texts:?}");
        assert!(!texts.iter().any(|x| x == &crate::model::format_bytes(0)), "must not show 0 bytes for folder shortcuts in {texts:?}");
    }
}
