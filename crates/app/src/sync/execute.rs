//! Sync execution engine: plan ordering, concurrent transfers, Recycle Bin batching, and folder cache.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use openexplorer_gdrive::Drive;
use openexplorer_i18n::{t, tr};
use openexplorer_remote::{Pool, Server};

use super::compare::{Setup, drive_link};
use super::model::{
    CompareRow, FolderPair, RowStatus, SideMeta, SyncAction, SyncLocation, find_drive, find_server,
    local_join_rel,
};
use super::state::{Answer, SyncPhase, task_running};
use crate::{Msg, State, background, catch_panic, servers};

pub fn start_sync(s: &mut State) {
    if s.sync.is_busy() || task_running(s) {
        return;
    }
    let planned: Vec<CompareRow> = s.sync.rows.iter().filter(|r| to_run(r)).cloned().collect();
    if planned.is_empty() {
        s.status = t!("sync.no_pending_actions_to_run").into();
        return;
    }

    s.sync.job_seq += 1;
    let job = s.sync.job_seq;
    let cancel = Arc::new(AtomicBool::new(false));
    s.sync.cancel = Some(cancel.clone());
    s.sync.phase = SyncPhase::Running;
    s.sync.done_count = 0;
    s.sync.bytes_done = 0;
    s.sync.total_count = planned.len();
    s.sync.progress_text = tr!("sync.syncing_0_of_planned_count", planned_count = planned.len());
    s.sync.open_menu = None;

    let pairs = s.sync.pairs.clone();
    let mut setup = Setup::of(s, &pairs);
    let known = Known::from_comparison(&s.sync.rows, &pairs);
    let local_roots: Vec<PathBuf> = pairs
        .iter()
        .flat_map(|p| [p.left.as_ref(), p.right.as_ref()])
        .flatten()
        .filter_map(|side| match side {
            SyncLocation::Local(dir) => Some(dir.clone()),
            _ => None,
        })
        .collect();
    let (watch_guard, release) = s.local_watch.suspend_subtrees(local_roots);

    background(s, move |emit| {
        let _watch_guard = watch_guard;
        release.wait();
        if let Err(e) = setup.open(emit) {
            for r in &planned {
                emit(Msg::Sync(Answer::RowStatus {
                    job,
                    row_id: r.id,
                    status: RowStatus::Failed(e.clone()),
                    done: 0,
                    total: planned.len(),
                }));
            }
            emit(Msg::Sync(Answer::SyncFinished { job, ok: 0, failed: planned.len(), cancelled: false, undated: 0, kept: 0 }));
            return;
        }
        let total = planned.len();
        let end = run_known(&setup, &pairs, &known, planned, false, &cancel, &mut |changes, done| emit(Msg::Sync(Answer::RowStatuses { job, changes, done, total })));
        let RunEnd { ok, failed, cancelled, undated, kept, .. } = end;
        emit(Msg::Sync(Answer::SyncFinished { job, ok, failed, cancelled, undated, kept }));
    });
}

/// Whether a row of a comparison is to run: switched on, with something to do, and not done
/// already.
fn to_run(r: &CompareRow) -> bool {
    r.enabled && r.action != SyncAction::None && !matches!(r.status, RowStatus::Done)
}

/// How a run ended.
#[derive(Debug, Default)]
pub struct RunEnd {
    /// Each row that ran, by its id, and how it ended: [`RowStatus::Done`],
    /// [`RowStatus::Failed`], or [`RowStatus::Skipped`] for a folder to delete that stayed, for
    /// something was still in it. A row a cancel stopped before it started isn't here.
    #[cfg_attr(not(test), expect(dead_code, reason = "read by the tests; a scheduled task counts from what `told` hears, as the run goes"))]
    pub rows: Vec<(usize, RowStatus)>,
    pub ok: usize,
    pub failed: usize,
    pub cancelled: bool,
    /// Files a server dated itself, for want of a way to keep theirs.
    pub undated: usize,
    /// Folders to delete that stayed, for something was still in them.
    pub kept: usize,
    /// Files a move copied whose original couldn't then be deleted: failed rows too.
    #[cfg_attr(not(test), expect(dead_code, reason = "read by the tests; a scheduled task counts from what `told` hears, as the run goes"))]
    pub move_failed: usize,
}

/// Runs the rows of `rows` (a whole comparison of `pairs`, as [`compare`] gave it) that are
/// switched on, have something to do and aren't done yet, on the calling thread, in the order
/// and as many at a time as the Sync tab's Start does. `told` hears which rows changed status
/// (a few at a time) and how many are done. Stops early when `cancel` is set.
///
/// With `moving`, it is a move: each file copied to the right is deleted from the left once all
/// of its copy is there (never one whose copy failed or was cancelled), and then each folder of
/// the left those files were in goes if nothing is left in it, the deepest first. The left
/// side's own folder always stays.
pub fn run(setup: &Setup, pairs: &[FolderPair], rows: &[CompareRow], moving: bool, cancel: &AtomicBool, told: &mut dyn FnMut(Vec<(usize, RowStatus)>, usize)) -> RunEnd {
    let known = Known::from_comparison(rows, pairs);
    let planned = rows.iter().filter(|r| to_run(r)).cloned().collect();
    run_known(setup, pairs, &known, planned, moving, cancel, told)
}

/// [`run`] of the rows `planned`, with the folders the comparison saw in `known`.
fn run_known(setup: &Setup, pairs: &[FolderPair], known: &Known, planned: Vec<CompareRow>, moving: bool, cancel: &AtomicBool, told: &mut dyn FnMut(Vec<(usize, RowStatus)>, usize)) -> RunEnd {
    let run = Run {
        pairs,
        skip_recycle_bin: setup.skip_recycle_bin,
        segmented: setup.segmented,
        pool: &setup.pool,
        servers: &setup.servers,
        drives: &setup.drives,
        cancel,
        known,
        at_once: setup.at_once,
    };
    // The files a move takes from the left: their row, pair and path.
    let moves: Vec<(usize, usize, String)> = match moving {
        true => planned.iter().filter(|r| r.action == SyncAction::CopyRight && !r.is_dir).map(|r| (r.id, r.pair_index, r.rel_path.clone())).collect(),
        false => Vec::new(),
    };
    let mut rows = Vec::new();
    let (ok, failed, cancelled) = run_plan_moving(&run, planned, moving, &mut |changes, done| {
        rows.extend(changes.iter().filter(|(_, status)| *status != RowStatus::Running).cloned());
        told(changes, done);
    });
    if !moves.is_empty() {
        let moved: std::collections::HashSet<usize> = rows.iter().filter(|(_, status)| *status == RowStatus::Done).map(|(id, _)| *id).collect();
        remove_emptied(&run, moves.into_iter().filter(|(id, _, _)| moved.contains(id)).map(|(_, pair, rel)| (pair, rel)));
    }
    RunEnd {
        rows,
        ok,
        failed,
        cancelled,
        undated: known.undated.load(Ordering::Relaxed),
        kept: known.kept.load(Ordering::Relaxed),
        move_failed: known.move_failed.load(Ordering::Relaxed),
    }
}

/// After a move: each folder of the left the files `moved` (by pair and path) were in, and
/// those above it, goes if nothing is left in it, the deepest first ([`delete_item`] leaves a
/// folder that holds something). Not the left side's own folder. One that won't go stays, and
/// says nothing: no file is lost by it.
fn remove_emptied(run: &Run, moved: impl Iterator<Item = (usize, String)>) {
    let mut folders = std::collections::BTreeSet::new();
    for (pair, rel) in moved {
        let mut at = rel.as_str();
        while let Some((parent, _)) = at.rsplit_once('/') {
            if !folders.insert((pair, parent.to_string())) {
                break;
            }
            at = parent;
        }
    }
    let mut folders: Vec<(usize, String)> = folders.into_iter().collect();
    folders.sort_by_key(|(_, rel)| std::cmp::Reverse(rel.matches('/').count()));
    for (pair, rel) in folders {
        let Some(left) = run.pairs.get(pair).and_then(|p| p.left.as_ref()) else { continue };
        // On Drive a folder goes by its id, which the comparison read; one it didn't see stays.
        let meta = match drive_side(left) {
            Some((side, _)) => match run.known.drive.lock().unwrap().get(&(side, rel.clone())) {
                Some(id) => Some(SideMeta { id: id.clone(), size: None, modified: None, md5: None, drive_file: None }),
                None => continue,
            },
            None => None,
        };
        let _ = catch_panic(t!("sync.sync_item"), || run.delete_item(left, &rel, true, meta.as_ref()));
    }
}

/// How many files a run copies at the same time, by where they go.
#[derive(Clone, Copy, Debug)]
pub struct AtOnce {
    /// To a cloud or a server: Opções' uploads at once.
    pub uploads: usize,
    /// From a cloud or a server to the computer: Opções' downloads at once.
    pub downloads: usize,
    /// From a folder of the computer to another.
    pub disk: usize,
    /// Files sent to the Recycle Bin in one request.
    pub bin: usize,
}

/// Files copied at once between two folders of the computer: many small files go several
/// times faster than one by one, and past this the disk is what holds them back.
pub(super) const DISK_AT_ONCE: usize = 4;

/// What a run works with, besides its rows.
pub(super) struct Run<'a> {
    pub(super) pairs: &'a [FolderPair],
    pub(super) skip_recycle_bin: bool,
    pub(super) segmented: bool,
    pub(super) pool: &'a Pool,
    pub(super) servers: &'a [Server],
    pub(super) drives: &'a HashMap<String, Arc<Drive>>,
    pub(super) cancel: &'a AtomicBool,
    pub(super) known: &'a Known,
    pub(super) at_once: AtOnce,
}

impl Run<'_> {
    /// The two sides of the pair `row` is of.
    pub(super) fn sides(&self, row: &CompareRow) -> Result<(&SyncLocation, &SyncLocation), String> {
        let pair = self.pairs.get(row.pair_index).ok_or_else(|| t!("sync.invalid_folder_pair").to_string())?;
        match (&pair.left, &pair.right) {
            (Some(left), Some(right)) => Ok((left, right)),
            _ => Err(t!("sync.incomplete_folder_pair").into()),
        }
    }

    /// Does what `row` says. `false` is a folder to delete left where it is, for something
    /// is still in it.
    pub(super) fn one(&self, row: &CompareRow) -> Result<bool, String> {
        catch_panic(t!("sync.sync_item"), || {
            let (left, right) = self.sides(row)?;
            self.execute_row(row, left, right)
        })
    }

    /// Does what `row` says, and of a move (`moving`, a file copied to the right) deletes the
    /// original too, only once all of the copy is there: a copy that failed or was cancelled
    /// leaves it. An original that won't go fails the row, said apart from a failed copy.
    /// A Google Docs, Sheets or Slides file (any of Google's own formats) always stays: what
    /// went is an export to another format, not the file itself.
    fn one_moving(&self, row: &CompareRow, moving: bool) -> Result<bool, String> {
        let done = self.one(row)?;
        let google = row.left.as_ref().and_then(|m| m.drive_file.as_deref()).is_some_and(|f| f.mime.starts_with("application/vnd.google-apps."));
        if !(moving && row.action == SyncAction::CopyRight && !row.is_dir) || google {
            return Ok(done);
        }
        catch_panic(t!("sync.sync_item"), || {
            let (left, _) = self.sides(row)?;
            self.delete_item(left, &row.rel_path, false, row.left.as_ref())
        })
        .map_err(|error| {
            self.known.move_failed.fetch_add(1, Ordering::Relaxed);
            tr!("sync.copied_but_the_original_error", error)
        })
    }

    /// How many of `rows`, all copies of files going `way`, run at once: Opções' count for
    /// that way, and for a server one connection fewer than it allows, so the panes can still
    /// list while a run goes on.
    pub(super) fn workers(&self, way: Way, rows: &[&CompareRow]) -> usize {
        let wanted = match way {
            Way::Disk => self.at_once.disk,
            Way::Up => self.at_once.uploads,
            Way::Down => self.at_once.downloads,
        };
        let mut most = wanted.max(1);
        for row in rows {
            let Ok((left, right)) = self.sides(row) else { continue };
            for side in [left, right] {
                if let SyncLocation::Server { server_id, .. } = side
                    && let Some(server) = self.servers.iter().find(|sv| sv.id == *server_id)
                {
                    most = most.min(server.limit().saturating_sub(1).max(1));
                }
            }
        }
        most.min(rows.len()).max(1)
    }
}

/// How many files go to the Recycle Bin in one request. One request for several files costs
/// less than half of one each; past ten or so more makes no difference, and a request can't
/// be stopped half way, so it is kept short enough for Cancelar to answer soon.
pub(super) const BIN_AT_ONCE: usize = 25;
/// How many of those requests go at the same time. Two take two thirds of the time of one;
/// four take as long as one.
pub(super) const BIN_REQUESTS: usize = 2;

impl Run<'_> {
    /// The folder of the computer `row`'s file is deleted from, when what is deleted there
    /// goes to the Recycle Bin: not with the Recycle Bin skipped in Opções, nor on a shared
    /// folder or a network drive, which have none.
    pub(super) fn bin_of(&self, row: &CompareRow) -> Option<&Path> {
        let (left, right) = self.sides(row).ok()?;
        let side = match row.action {
            SyncAction::DeleteRight => right,
            SyncAction::DeleteLeft => left,
            _ => return None,
        };
        match side {
            SyncLocation::Local(base) if !self.skip_recycle_bin && !crate::network::is_remote(base) => Some(base),
            _ => None,
        }
    }

    /// Sends the files of `rows` to the Recycle Bin in one request, and says how each ended.
    /// A file that is gone already is done. When the request fails, nothing says which file
    /// it was or how far it went, so each file is then deleted by itself and answers for itself.
    pub(super) fn recycle(&self, rows: &[&CompareRow]) -> Vec<Result<bool, String>> {
        let there: Vec<PathBuf> = rows.iter().filter_map(|row| Some(local_join_rel(self.bin_of(row)?, &row.rel_path))).filter(|path| path.exists()).collect();
        let together = catch_panic(t!("sync.move_to_the_recycle_bin"), || match there.is_empty() {
            true => Ok(()),
            false => crate::ops::trash_context().delete_all(&there).map_err(|e| e.to_string()),
        });
        match together {
            Ok(()) => rows.iter().map(|_| Ok(true)).collect(),
            Err(_) => rows.iter().map(|row| self.one(row)).collect(),
        }
    }
}


/// Which way a file is copied, which says how many go at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Way {
    /// Between two folders of the computer.
    Disk,
    /// To a cloud or a server (from the computer, or from another cloud or server).
    Up,
    /// From a cloud or a server to the computer.
    Down,
}

impl Way {
    pub(super) fn of(from: &SyncLocation, to: &SyncLocation) -> Way {
        match (from, to) {
            (SyncLocation::Local(_), SyncLocation::Local(_)) => Way::Disk,
            (_, SyncLocation::Local(_)) => Way::Down,
            _ => Way::Up,
        }
    }
}

/// How often a run tells the window what changed: often enough to follow, seldom enough that
/// thousands of small files a second don't each wake it.
const TOLD_EVERY: Duration = Duration::from_millis(40);

/// Runs `planned`, telling `told` which rows changed status (a few at a time) and how many are
/// done. Returns how many went well, how many failed, and whether it was cancelled.
///
/// The order is what keeps it safe: folders are made first (the shallowest first), then files
/// are copied, then files are deleted, then folders (the deepest first). The copies of files
/// go several at a time, each way by its own count, and so do the files sent to the Recycle
/// Bin, several in a request.
///
/// A folder to delete goes only if nothing is left in it once its rows have run; one that
/// stays ends as skipped, and is counted in `run.known.kept`, not as done nor as failed.
///
/// With `moving`, each file copied to the right is then deleted from the left (see
/// [`Run::one_moving`]).
pub(super) fn run_plan_moving(run: &Run, planned: Vec<CompareRow>, moving: bool, told: &mut dyn FnMut(Vec<(usize, RowStatus)>, usize)) -> (usize, usize, bool) {
    let depth = |r: &CompareRow| r.rel_path.matches('/').count();
    let copies = |r: &CompareRow| matches!(r.action, SyncAction::CopyRight | SyncAction::CopyLeft);
    let mut make: Vec<&CompareRow> = planned.iter().filter(|r| copies(r) && r.is_dir).collect();
    let copy: Vec<&CompareRow> = planned.iter().filter(|r| copies(r) && !r.is_dir).collect();
    // Files deleted from a folder of the computer that has a Recycle Bin go to it together;
    // whether a side has one is asked once, not of each file.
    let mut has_bin: HashMap<(usize, bool), bool> = HashMap::new();
    let (binned, delete): (Vec<&CompareRow>, Vec<&CompareRow>) = planned
        .iter()
        .filter(|r| !copies(r) && !r.is_dir && r.action != SyncAction::None)
        .partition(|r| *has_bin.entry((r.pair_index, r.action == SyncAction::DeleteRight)).or_insert_with(|| run.bin_of(r).is_some()));
    let mut unmake: Vec<&CompareRow> = planned.iter().filter(|r| !copies(r) && r.is_dir && r.action != SyncAction::None).collect();
    make.sort_by_key(|r| depth(r));
    unmake.sort_by_key(|r| std::cmp::Reverse(depth(r)));

    // Each way of copying is a group of its own, so each keeps to its count.
    let way = |r: &CompareRow| match (run.sides(r), r.action) {
        (Ok((left, right)), SyncAction::CopyRight) => Way::of(left, right),
        (Ok((left, right)), _) => Way::of(right, left),
        // No pair to go by: it fails when it runs, whichever group it is in.
        (Err(_), _) => Way::Disk,
    };
    // A job is the rows done in one go: one row, or the files of one request to the Recycle Bin.
    fn each(rows: Vec<&CompareRow>) -> Vec<Vec<&CompareRow>> {
        rows.into_iter().map(|r| vec![r]).collect()
    }
    let mut groups: Vec<(usize, Vec<Vec<&CompareRow>>)> = vec![(1, each(make))];
    for of in [Way::Disk, Way::Up, Way::Down] {
        let rows: Vec<&CompareRow> = copy.iter().copied().filter(|r| way(r) == of).collect();
        groups.push((run.workers(of, &rows), each(rows)));
    }
    let requests: Vec<Vec<&CompareRow>> = binned.chunks(run.at_once.bin.max(1)).map(|files| files.to_vec()).collect();
    groups.extend([(run.at_once.disk.clamp(1, BIN_REQUESTS), requests), (1, each(delete)), (1, each(unmake))]);

    let (mut ok, mut failed, mut done) = (0usize, 0usize, 0usize);
    for (workers, rows) in groups {
        if rows.is_empty() {
            continue;
        }
        if run.cancel.load(Ordering::Relaxed) {
            return (ok, failed, true);
        }
        let next = AtomicUsize::new(0);
        let (send, changes) = std::sync::mpsc::channel::<(usize, RowStatus)>();
        std::thread::scope(|sc| {
            for _ in 0..workers {
                let (send, next, rows) = (send.clone(), &next, &rows);
                sc.spawn(move || {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= rows.len() || run.cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        let job = &rows[i];
                        for row in job {
                            let _ = send.send((row.id, RowStatus::Running));
                        }
                        let ended = match job[..] {
                            [row] => vec![run.one_moving(row, moving)],
                            _ => run.recycle(job),
                        };
                        for (row, ended) in job.iter().zip(ended) {
                            let status = match ended {
                                Ok(true) => RowStatus::Done,
                                Ok(false) => RowStatus::Skipped,
                                Err(e) => RowStatus::Failed(e),
                            };
                            let _ = send.send((row.id, status));
                        }
                    }
                });
            }
            drop(send);
            // The window hears of the changes a few at a time, and at once of one that has
            // nothing after it for a while (a big file starting).
            let mut waiting = Vec::new();
            let mut last = std::time::Instant::now();
            loop {
                let change = changes.recv_timeout(TOLD_EVERY);
                let ended = matches!(change, Err(std::sync::mpsc::RecvTimeoutError::Disconnected));
                if let Ok((id, status)) = change {
                    match &status {
                        RowStatus::Done => (ok, done) = (ok + 1, done + 1),
                        RowStatus::Failed(_) => (failed, done) = (failed + 1, done + 1),
                        RowStatus::Skipped => {
                            done += 1;
                            run.known.kept.fetch_add(1, Ordering::Relaxed);
                        }
                        _ => {}
                    }
                    waiting.push((id, status));
                }
                if !waiting.is_empty() && (ended || last.elapsed() >= TOLD_EVERY) {
                    told(std::mem::take(&mut waiting), done);
                    last = std::time::Instant::now();
                }
                if ended {
                    break;
                }
            }
        });
    }
    (ok, failed, run.cancel.load(Ordering::Relaxed))
}

impl Run<'_> {
    pub(super) fn execute_row(&self, row: &CompareRow, left: &SyncLocation, right: &SyncLocation) -> Result<bool, String> {
        match row.action {
            SyncAction::CopyRight => self.copy_item(left, right, &row.rel_path, row.is_dir, row.left.as_ref(), row.right.as_ref()).map(|()| true),
            SyncAction::CopyLeft => self.copy_item(right, left, &row.rel_path, row.is_dir, row.right.as_ref(), row.left.as_ref()).map(|()| true),
            SyncAction::DeleteRight => self.delete_item(right, &row.rel_path, row.is_dir, row.right.as_ref()),
            SyncAction::DeleteLeft => self.delete_item(left, &row.rel_path, row.is_dir, row.left.as_ref()),
            SyncAction::None => Ok(true),
        }
    }

    fn upload_to_drive(&self, email: &str, dst_root: &SyncLocation, rel_path: &str, from: &Path, dst_meta: Option<&SideMeta>) -> Result<(), String> {
        let drive = find_drive(self.drives, email)?;
        if let Some(existing) = dst_meta {
            drive.upload_version(&existing.id, from, &mut |_| !self.cancel.load(Ordering::Relaxed))?;
        } else {
            let (folder, name) = rel_path.rsplit_once('/').unwrap_or(("", rel_path));
            let parent_id = self.known.drive_folder(drive, dst_root, folder)?;
            drive.upload(from, &parent_id, name, &mut |_| !self.cancel.load(Ordering::Relaxed))?;
        }
        Ok(())
    }

    fn download_from_drive(&self, email: &str, src_meta: Option<&SideMeta>, to: &Path) -> Result<(), String> {
        let drive = find_drive(self.drives, email)?;
        let df = src_meta
            .and_then(|m| m.drive_file.as_deref())
            .ok_or_else(|| t!("sync.missing_drive_file_metadata").to_string())?;
        drive.download(df, to, self.segmented, &mut |_| !self.cancel.load(Ordering::Relaxed)).map(|_| ())
    }

    fn upload_to_server(&self, server_id: &str, path: &[String], rel_path: &str, from: &Path, modified: Option<SystemTime>) -> Result<(), String> {
        let server = find_server(self.servers, server_id)?;
        let dst_remote = remote_join_rel(server, path, rel_path);
        servers::with(self.pool, server, |conn| {
            ensure_remote_parents(conn, server, &server.path(path), rel_path, self.known);
            match modified {
                Some(modified) => self.known.sent(conn.upload_file_dated(&dst_remote, from, modified, &mut |_| !self.cancel.load(Ordering::Relaxed))?),
                None => conn.upload_file(&dst_remote, from, &mut |_| !self.cancel.load(Ordering::Relaxed))?,
            }
            Ok(())
        })
    }

    pub(super) fn fetch_server_file(&self, conn: &mut dyn openexplorer_remote::Conn, src_remote: &str, to: &Path, modified: Option<SystemTime>) -> Result<(), String> {
        write_local(to, modified, |f| conn.download_file(src_remote, f, self.segmented, &mut |_| !self.cancel.load(Ordering::Relaxed)))
    }

    pub(super) fn fetch_server_temp(&self, conn: &mut dyn openexplorer_remote::Conn, src_remote: &str, tmp_file: &Path, modified: Option<SystemTime>) -> Result<(), String> {
        // Read+write so providers can read back written bytes to verify hashes after segmented downloads.
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(tmp_file)
            .map_err(|e| e.to_string())?;
        conn.download_file(src_remote, &f, self.segmented, &mut |_| !self.cancel.load(Ordering::Relaxed))?;
        // What is sent on reads its date off this file.
        if let Some(modified) = modified {
            let _ = f.set_modified(modified);
        }
        Ok(())
    }

    pub(super) fn copy_item(
        &self,
        src_root: &SyncLocation,
        dst_root: &SyncLocation,
        rel_path: &str,
        is_dir: bool,
        src_meta: Option<&SideMeta>,
        dst_meta: Option<&SideMeta>,
    ) -> Result<(), String> {
        if is_dir {
            return self.ensure_dir(dst_root, rel_path);
        }

        // Fast path: Local -> Local
        if let (SyncLocation::Local(src_base), SyncLocation::Local(dst_base)) = (src_root, dst_root) {
            let from = local_join_rel(src_base, rel_path);
            let to = local_join_rel(dst_base, rel_path);
            let failed = |e| tr!("sync.failed_to_copy_rel_path", rel_path, error = e);
            let known_size = resolve_local_known_size(&from, src_meta);
            // A big file, or one that replaces another, through a part file: a run cut short leaves
            // the old file whole, never a short one the next comparison could take for done (a
            // scheduled task runs unseen). A small new one goes without (see `PART_FROM`). A link is written through, as before,
            // whatever the size: the rename would put a file in its place.
            let link = std::fs::symlink_metadata(&to).is_ok_and(|m| m.file_type().is_symlink());
            let needs_part = !link
                && (dst_meta.is_some()
                    || known_size.map_or_else(
                        || std::fs::metadata(&from).is_ok_and(|m| m.len() >= crate::ops::PART_FROM),
                        |n| n >= crate::ops::PART_FROM,
                    ));
            let copy_plain = || -> std::io::Result<()> {
                std::fs::copy(&from, &to)?;
                // Windows copies a file with its date; elsewhere the copy is dated now, and would
                // read as newer than what it was copied from.
                #[cfg(not(windows))]
                crate::ops::keep_date(&to, std::fs::metadata(&from).and_then(|m| m.modified()).ok());
                Ok(())
            };
            let do_copy = || -> std::io::Result<()> {
                if needs_part {
                    let prog = crate::ops::Progress::new(None);
                    crate::ops::copy_file_to_stoppable(&from, &keep_name(to.clone()), true, known_size, &prog, Some(self.cancel))
                } else if !link && dst_meta.is_none() {
                    let prog = crate::ops::Progress::new(None);
                    match crate::ops::copy_file_to_stoppable(&from, &to, false, known_size, &prog, Some(self.cancel)) {
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                            if std::fs::symlink_metadata(&to).is_ok_and(|m| m.file_type().is_symlink()) {
                                copy_plain()
                            } else {
                                crate::ops::copy_file_to_stoppable(&from, &keep_name(to.clone()), true, None, &prog, Some(self.cancel))
                            }
                        }
                        other => other,
                    }
                } else {
                    copy_plain()
                }
            };
            let copied = match do_copy() {
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        && to.parent().is_some_and(|p| !p.exists()) =>
                {
                    if let Some(parent) = to.parent() {
                        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
                    }
                    do_copy()
                }
                other => other,
            };
            copied.map_err(failed)?;
            return Ok(());
        }

        // Fast path: Local -> Server
        if let (SyncLocation::Local(src_base), SyncLocation::Server { server_id, path, .. }) = (src_root, dst_root) {
            let from = local_join_rel(src_base, rel_path);
            // The date the file has now, not the one the comparison read: it may have changed.
            let modified = std::fs::metadata(&from)
                .and_then(|m| m.modified())
                .map_err(|e| tr!("sync.couldnt_read_from_error", from = from.display(), error = e))?;
            return self.upload_to_server(server_id, path, rel_path, &from, Some(modified));
        }

        // Fast path: Server -> Local
        if let (SyncLocation::Server { server_id, path, .. }, SyncLocation::Local(dst_base)) = (src_root, dst_root) {
            let to = keep_name(local_join_rel(dst_base, rel_path));
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let server = find_server(self.servers, server_id)?;
            let src_remote = remote_join_rel(server, path, rel_path);
            return servers::with(self.pool, server, |conn| {
                // The date the server lists, which is what the next comparison sets it against.
                let modified = src_meta.and_then(|m| m.modified);
                self.fetch_server_file(conn, &src_remote, &to, modified)
            });
        }

        // Fast path: Local -> Drive
        if let (SyncLocation::Local(src_base), SyncLocation::Drive { email, .. }) = (src_root, dst_root) {
            let from = local_join_rel(src_base, rel_path);
            return self.upload_to_drive(email, dst_root, rel_path, &from, dst_meta);
        }

        // Fast path: Drive -> Local
        if let (SyncLocation::Drive { email, .. }, SyncLocation::Local(dst_base)) = (src_root, dst_root) {
            let to = local_join_rel(dst_base, rel_path);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            return self.download_from_drive(email, src_meta, &to);
        }

        // General relay through a temporary file (Cloud/Server <-> Cloud/Server)
        let tmp_dir = std::env::temp_dir().join("openexplorer-sync");
        std::fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
        // Several files go at a time: each takes a name of its own, which the clock alone can't
        // promise.
        static RELAYED: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let tmp_file = tmp_dir.join(format!("relay-{}-{stamp}-{}.tmp", std::process::id(), RELAYED.fetch_add(1, Ordering::Relaxed)));
        let _cleanup = TempGuard(tmp_file.clone());

        // Download source -> tmp_file
        match src_root {
            SyncLocation::Drive { email, .. } => self.download_from_drive(email, src_meta, &tmp_file)?,
            SyncLocation::Server { server_id, path, .. } => {
                let server = find_server(self.servers, server_id)?;
                let src_remote = remote_join_rel(server, path, rel_path);
                servers::with(self.pool, server, |conn| self.fetch_server_temp(conn, &src_remote, &tmp_file, src_meta.and_then(|m| m.modified)))?;
            }
            SyncLocation::Local(_) => unreachable!(),
        }

        // Upload tmp_file -> destination
        match dst_root {
            SyncLocation::Drive { email, .. } => self.upload_to_drive(email, dst_root, rel_path, &tmp_file, dst_meta)?,
            SyncLocation::Server { server_id, path, .. } => {
                // The source's date: the temporary file has it (see above), unless the source
                // gave none.
                self.upload_to_server(server_id, path, rel_path, &tmp_file, src_meta.and_then(|m| m.modified))?;
            }
            SyncLocation::Local(_) => unreachable!(),
        }
        Ok(())
    }

    /// Deletes a file, or a folder that holds nothing, and says whether it did. A folder with
    /// something still in it stays, and the answer is `false`: what it holds is what this run
    /// didn't delete (a row switched off, an item the filter leaves out, a folder that was never
    /// read, a hidden item not shown, a file that came after the comparison, one whose own deletion
    /// failed), and deleting the folder would take that too. So it is asked of the folder itself,
    /// when its turn comes, not of the rows.
    fn delete_item(&self, root: &SyncLocation, rel_path: &str, is_dir: bool, meta: Option<&SideMeta>) -> Result<bool, String> {
        match root {
            SyncLocation::Local(base) => {
                let target = local_join_rel(base, rel_path);
                if !target.exists() {
                    return Ok(true);
                }
                // A link to a folder goes alone, as it did: what it points to stays.
                let whole = is_dir && !std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink());
                if whole && std::fs::read_dir(&target).map_err(|e| e.to_string())?.next().is_some() {
                    return Ok(false);
                }
                let gone = if !self.skip_recycle_bin && !crate::network::is_remote(&target) {
                    crate::ops::trash_context().delete(&target).map_err(|e| e.to_string())
                } else if whole {
                    // Not `remove_dir_all`: should something arrive after the look above, this fails.
                    std::fs::remove_dir(&target).map_err(|e| e.to_string())
                } else if is_dir {
                    std::fs::remove_dir_all(&target).map_err(|e| e.to_string())
                } else {
                    std::fs::remove_file(&target).map_err(|e| e.to_string())
                };
                gone.map(|()| true)
            }
            SyncLocation::Drive { email, shared_drive_id, .. } => {
                let drive = find_drive(self.drives, email)?;
                let id = meta
                    .map(|m| m.id.as_str())
                    .ok_or_else(|| t!("sync.missing_drive_file_id").to_string())?;
                if is_dir {
                    // What is in the bin isn't listed, so the files this run deleted don't count.
                    let mut holds = false;
                    drive.list(id, shared_drive_id.as_deref(), |page, _| {
                        holds |= !page.is_empty();
                        !holds
                    })?;
                    if holds {
                        return Ok(false);
                    }
                }
                drive.trash(id)?;
                Ok(true)
            }
            SyncLocation::Server { server_id, path, .. } => {
                let server = find_server(self.servers, server_id)?;
                let remote = remote_join_rel(server, path, rel_path);
                servers::with(self.pool, server, |conn| {
                    // A link to a folder goes alone, as it did.
                    if !is_dir || conn.is_link(&remote)? {
                        return conn.remove(&remote, is_dir).map(|()| true);
                    }
                    // The listing says whether the folder stays. `remove_dir` then takes no folder
                    // with something in it, except on WebDAV, whose DELETE takes all a folder
                    // holds: there the listing is the only check.
                    match conn.list(&remote) {
                        Ok(items) if !items.is_empty() => Ok(false),
                        Ok(_) => conn.remove_dir(&remote).map(|()| true),
                        // Gone already, as a folder of B2 goes with its last file: done.
                        Err(e) => match conn.stat(&remote) {
                            Ok(None) => Ok(true),
                            _ => Err(e),
                        },
                    }
                })
            }
        }
    }

    fn ensure_dir(&self, root: &SyncLocation, rel_path: &str) -> Result<(), String> {
        match root {
            SyncLocation::Local(base) => std::fs::create_dir_all(local_join_rel(base, rel_path)).map_err(|e| e.to_string()),
            SyncLocation::Drive { email, .. } => {
                let drive = find_drive(self.drives, email)?;
                self.known.drive_folder(drive, root, rel_path).map(|_| ())
            }
            SyncLocation::Server { server_id, path, .. } => {
                let server = find_server(self.servers, server_id)?;
                let base = server.path(path);
                if self.known.has_server_folders(&server.id, &base, rel_path) {
                    return Ok(());
                }
                servers::with(self.pool, server, |conn| {
                    // A folder that is already there fails to be made, and that is fine.
                    self.known.server_folders(&server.id, &base, rel_path, &mut |path| drop(conn.mkdir(path)));
                    Ok(())
                })
            }
        }
    }
}

/// The file `to` replaces on the computer, under the name it has there: where letter case isn't
/// told apart the source's spelling may differ, and a replacement written beside it and renamed
/// over it would take that spelling, where writing into it kept the file's own. A link is left
/// as named: its target's name is another file's.
fn keep_name(to: PathBuf) -> PathBuf {
    if !std::fs::symlink_metadata(&to).is_ok_and(|m| m.is_file()) {
        return to;
    }
    match std::fs::canonicalize(&to).ok().and_then(|real| real.file_name().map(|n| n.to_owned())) {
        Some(name) => to.with_file_name(name),
        None => to,
    }
}

/// Writes a file of the computer through `fill`, dated `modified`. Into a part file that takes
/// the name once whole, as a copy on the disk does, with the replaced file's permissions (an
/// executable stays one). A link is written through: the rename would put a file in its place.
pub(super) fn write_local(to: &Path, modified: Option<SystemTime>, fill: impl FnOnce(&mut std::fs::File) -> Result<(), String>) -> Result<(), String> {
    let link = std::fs::symlink_metadata(to).is_ok_and(|m| m.file_type().is_symlink());
    let part = if link { to.to_path_buf() } else { crate::ops::part_path(to) };
    let got = (|| {
        // Read+write so providers can read back written bytes to verify hashes after segmented downloads.
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&part)
            .map_err(|e| e.to_string())?;
        if !link && let Ok(old) = std::fs::metadata(to) {
            let _ = f.set_permissions(old.permissions());
        }
        fill(&mut f)?;
        if let Some(modified) = modified {
            let _ = f.set_modified(modified);
        }
        drop(f);
        if link { Ok(()) } else { std::fs::rename(&part, to).map_err(|e| e.to_string()) }
    })();
    if got.is_err() && !link {
        let _ = std::fs::remove_file(&part);
    }
    got
}

/// The folders a run knows are there, on Drive and on servers, so a file doesn't ask for its
/// folders again: before, each file sent to Drive listed every folder above it to find the
/// next one's id, and each file sent to a server tried to make every folder above it.
#[derive(Default)]
pub(super) struct Known {
    /// A Drive folder's id, by the side it's in (see [`drive_side`]) and its path from there.
    pub(super) drive: Mutex<HashMap<(String, String), String>>,
    /// The folders of a server, by the server's id and their path on it.
    pub(super) server: Mutex<std::collections::HashSet<(String, String)>>,
    /// Held while a folder not known yet is found or made.
    pub(super) making: Mutex<()>,
    /// Files sent to a server that couldn't keep their date (FTP without MFMT, plain WebDAV):
    /// the next comparison will read them as newer than what they were copied from.
    pub(super) undated: AtomicUsize,
    /// Folders to delete that stayed, for something was still in them (see [`delete_item`]).
    pub(super) kept: AtomicUsize,
    /// Files a move copied whose original couldn't then be deleted.
    pub(super) move_failed: AtomicUsize,
}

/// The account and folder a Drive side starts at, to tell one side's folders from another's,
/// and that folder's id.
pub(super) fn drive_side(loc: &SyncLocation) -> Option<(String, &str)> {
    let SyncLocation::Drive { email, shared_drive_id, path, .. } = loc else { return None };
    let root = path.last().map(|(id, _)| id.as_str()).or(shared_drive_id.as_deref()).unwrap_or("root");
    Some((format!("{email}\n{root}"), root))
}

impl Known {
    /// Notes a file sent to a server and whether the server kept its date, where that is
    /// known: only a file known to have lost its date is counted.
    pub(super) fn sent(&self, dated: Option<bool>) {
        if dated == Some(false) {
            self.undated.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The folders the comparison saw: each one's row holds its Drive id or its server path.
    pub(super) fn from_comparison(rows: &[CompareRow], pairs: &[FolderPair]) -> Known {
        let known = Known::default();
        let (mut drive, mut server) = (known.drive.lock().unwrap(), known.server.lock().unwrap());
        for row in rows.iter().filter(|r| r.is_dir) {
            let Some(pair) = pairs.get(row.pair_index) else { continue };
            for (loc, meta) in [(&pair.left, &row.left), (&pair.right, &row.right)] {
                match (loc, meta) {
                    // Not a shortcut: its id is no folder's, and nothing is sent through it.
                    (Some(loc @ SyncLocation::Drive { .. }), Some(meta)) if !meta.drive_file.as_ref().is_some_and(|f| drive_link(f.is_dir, f.target.as_deref())) => {
                        if let Some((side, _)) = drive_side(loc) {
                            drive.insert((side, row.rel_path.clone()), meta.id.clone());
                        }
                    }
                    (Some(SyncLocation::Server { server_id, .. }), Some(meta)) => {
                        server.insert((server_id.clone(), meta.id.clone()));
                    }
                    _ => {}
                }
            }
        }
        drop((drive, server));
        known
    }

    /// The id of the folder at `rel_dir` (`""` for the root) of the side `side`, whose root
    /// folder is `root`: `find` gives the id of the folder named so in the parent of that id,
    /// making it if need be, and is asked once for each folder not known yet.
    pub(super) fn folder(&self, side: &str, root: &str, rel_dir: &str, find: &mut dyn FnMut(&str, &str) -> Result<String, String>) -> Result<String, String> {
        if rel_dir.is_empty() {
            return Ok(root.to_string());
        }
        if let Some(id) = self.drive.lock().unwrap().get(&(side.to_string(), rel_dir.to_string())) {
            return Ok(id.clone());
        }
        // One at a time from here: files go several at once, and two that miss the same folder
        // would both make it (Google Drive keeps two folders of one name). The second finds
        // what the first made.
        let _one = self.making.lock().unwrap_or_else(|e| e.into_inner());
        self.folder_unknown(side, root, rel_dir, find)
    }

    /// [`Known::folder`] with `making` held.
    fn folder_unknown(&self, side: &str, root: &str, rel_dir: &str, find: &mut dyn FnMut(&str, &str) -> Result<String, String>) -> Result<String, String> {
        if rel_dir.is_empty() {
            return Ok(root.to_string());
        }
        let key = (side.to_string(), rel_dir.to_string());
        if let Some(id) = self.drive.lock().unwrap().get(&key) {
            return Ok(id.clone());
        }
        let (parent, name) = rel_dir.rsplit_once('/').unwrap_or(("", rel_dir));
        let parent = self.folder_unknown(side, root, parent, find)?;
        let id = find(&parent, name)?;
        self.drive.lock().unwrap().insert(key, id.clone());
        Ok(id)
    }

    /// [`Known::folder`] on Google Drive, for the folder at `rel_dir` of the side `root`.
    pub(super) fn drive_folder(&self, drive: &Drive, root: &SyncLocation, rel_dir: &str) -> Result<String, String> {
        let (SyncLocation::Drive { shared_drive_id, .. }, Some((side, root_id))) = (root, drive_side(root)) else {
            return Err(t!("sync.invalid_folder_pair").into());
        };
        self.folder(&side, root_id, rel_dir.trim_matches('/'), &mut |parent, name| find_or_create_drive_folder(drive, parent, shared_drive_id.as_deref(), name))
    }

    /// Has `make` make each folder of `rel_dir` under `base` on the server `server`, those not
    /// known to be there, from the top down.
    pub(super) fn server_folders(&self, server: &str, base: &str, rel_dir: &str, make: &mut dyn FnMut(&str)) {
        if self.has_server_folders(server, base, rel_dir) {
            return;
        }
        // One at a time, and a folder is known only once it is made: another file going at the
        // same time would otherwise be sent into a folder that isn't there yet.
        let _one = self.making.lock().unwrap_or_else(|e| e.into_inner());
        let mut cur = base.to_string();
        for seg in rel_dir.split('/').filter(|s| !s.is_empty()) {
            cur = servers::child(&cur, seg);
            let key = (server.to_string(), cur.clone());
            if !self.server.lock().unwrap().contains(&key) {
                make(&cur);
                self.server.lock().unwrap().insert(key);
            }
        }
    }

    /// Whether every folder of `rel_dir` under `base` is known to be there on the server.
    pub(super) fn has_server_folders(&self, server: &str, base: &str, rel_dir: &str) -> bool {
        let known = self.server.lock().unwrap();
        let mut cur = base.to_string();
        rel_dir.split('/').filter(|s| !s.is_empty()).all(|seg| {
            cur = servers::child(&cur, seg);
            known.contains(&(server.to_string(), cur.clone()))
        })
    }
}

/// Makes the folders above the file at `rel_path`, those not known to be there.
fn ensure_remote_parents(conn: &mut dyn openexplorer_remote::Conn, server: &Server, base: &str, rel_path: &str, known: &Known) {
    if let Some((folder, _)) = rel_path.rsplit_once('/') {
        known.server_folders(&server.id, base, folder, &mut |path| drop(conn.mkdir(path)));
    }
}

pub(super) fn resolve_local_known_size(from: &Path, src_meta: Option<&SideMeta>) -> Option<u64> {
    // On Windows, a file symlink's directory-entry size is 0 (not its target's size);
    // resolve the target's real size so large symlink targets still use `.openexplorer-part`
    // and keep CopyFile2's cancellation callback enabled.
    #[cfg(windows)]
    {
        let size = src_meta.and_then(|m| m.size);
        if size == Some(0) && std::fs::symlink_metadata(from).is_ok_and(|m| m.file_type().is_symlink()) {
            return std::fs::metadata(from).ok().map(|m| m.len());
        }
        size
    }
    // On Unix, `DirEntry::metadata()` does not follow symlinks so `src_meta.size` for a file
    // symlink is its target-path byte length, not its target's size. Returning `None` lets
    // `copy_file_to_inner` fall back to `std::fs::metadata` (following symlinks) without an
    // extra `lstat` per small file, and Unix `copy_bytes` ignores `known_size` anyway.
    #[cfg(not(windows))]
    {
        let _ = (from, src_meta);
        None
    }
}

fn remote_join_rel(server: &Server, base_path: &[String], rel_path: &str) -> String {
    let mut segs = base_path.to_vec();
    segs.extend(rel_path.split('/').filter(|s| !s.is_empty()).map(str::to_string));
    server.path(&segs)
}

/// The folder named `name` in `parent_id`, made when there is none. Drive is asked for that
/// name alone, not for everything the folder holds.
fn find_or_create_drive_folder(drive: &Drive, parent_id: &str, shared_drive: Option<&str>, name: &str) -> Result<String, String> {
    match drive.child_named(parent_id, shared_drive, name)? {
        Some(f) if f.is_dir && f.name == name => Ok(f.target.unwrap_or(f.id)),
        _ => Ok(drive.create_folder(name, parent_id)?.id),
    }
}

struct TempGuard(PathBuf);
impl Drop for TempGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
