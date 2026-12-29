//! Copying on the local disk: walking a tree, the shared thread pool, how many threads a disk
//! takes, and each system's one-file copy through a part file.

use super::*;

/// Copies a file or a whole folder into `dir`, under a free name there.
#[cfg(test)]
pub fn copy_into(src: &Path, dir: &Path, prog: &Progress) -> Result<PathBuf, String> {
    copy_into_capped(src, dir, prog, None)
}

pub(super) fn copy_into_capped(src: &Path, dir: &Path, prog: &Progress, max_threads: Option<usize>) -> Result<PathBuf, String> {
    let name = src.file_name().ok_or(t!("ops.item_has_no_name"))?.to_string_lossy().into_owned();
    if src.is_dir() && path_within(dir, src) {
        return Err(tr!("common.cant_copy_the_folder_name", name));
    }
    let to = unique_in(dir, &name);
    copy_tree_capped(src, &to, prog, max_threads)
        .map(|_| to.clone())
        .map_err(|e| failed(e, &to, src.is_dir(), &tr!("ops.couldnt_copy_name", name)))
}

/// The message for a copy that stopped. A cancelled one takes away the folder it made
/// (`remove_dir`), so what's left in the destination is only whole items while a cancelled file
/// copy never deletes an unrelated folder that appeared at `to`; a file takes its own half away
/// (see [`copy_file_to`]).
pub(super) fn failed(e: std::io::Error, to: &Path, remove_dir: bool, what: &str) -> String {
    if e.kind() != std::io::ErrorKind::Interrupted {
        return format!("{what}: {e}");
    }
    if remove_dir && to.is_dir() {
        let _ = std::fs::remove_dir_all(to);
    }
    CANCELLED.into()
}

/// Copies `src`, a file or a whole folder, to `to`. A folder's files go several at once where
/// both disks take it (see [`copy_threads`]), capped by `max_threads`, else one after the other.
pub(super) fn copy_tree_capped(src: &Path, to: &Path, prog: &Progress, max_threads: Option<usize>) -> std::io::Result<()> {
    if prog.cancelled() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    if src.is_dir() {
        let n = copy_threads_for_folders(false, &[src], to.parent().unwrap_or(to), max_threads);
        if n > 1 {
            return copy_tree_at_once(src, to, prog, n);
        }
    }
    copy_tree_in_turn(src, to, prog)
}

/// [`copy_tree_capped`] one file after the other.
fn copy_tree_in_turn(src: &Path, to: &Path, prog: &Progress) -> std::io::Result<()> {
    if !prog.wait_if_paused() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    if src.is_dir() {
        std::fs::create_dir(to)?;
        for item in std::fs::read_dir(src)? {
            let item = item?;
            copy_tree_in_turn(&item.path(), &to.join(item.file_name()), prog)?;
        }
        Ok(())
    } else {
        copy_file(src, to, prog)
    }
}

/// One file queued for parallel copying, with its cached regular-file size (when known from
/// `DirEntry` / `symlink_metadata`; `None` for symlinks so `copy_file_to_inner` checks the target
/// size before deciding whether to skip `.openexplorer-part`). `overwrite` is `true` for approved
/// replacements in a parallel merge (always copied through a `.openexplorer-part` file).
pub(super) struct FileTask {
    pub(super) src: PathBuf,
    pub(super) to: PathBuf,
    pub(super) known_size: Option<u64>,
    pub(super) overwrite: bool,
}

/// Makes the folders of `src`, copied to `to`, and lists its files, with where each goes, in
/// `files` (`src` itself when it's a file), summing their bytes into `total_bytes`. Uses
/// `DirEntry::file_type()` and `DirEntry::metadata()` directly (zero extra syscalls per child on
/// Windows) while preserving symlink semantics (`is_dir` follows symlinks; symlink files carry
/// `known_size: None`). Sets `made_dir` once the top-level directory `to` is created, so a caller
/// knows whether it owns `to` on cancellation. When `threads > 1`, subdirectories are walked and
/// created in parallel.
pub(super) fn gather(
    src: &Path,
    to: &Path,
    prog: &Progress,
    files: &mut Vec<FileTask>,
    total_bytes: &mut u64,
    made_dir: &mut bool,
    threads: usize,
) -> std::io::Result<()> {
    if prog.cancelled() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    let meta = std::fs::symlink_metadata(src)?;
    let is_symlink = meta.file_type().is_symlink();
    let is_dir = if is_symlink { src.is_dir() } else { meta.is_dir() };
    if !is_dir {
        let (known_size, bytes) = if is_symlink {
            (None, std::fs::metadata(src).map_or(0, |m| m.len()))
        } else {
            let len = meta.len();
            (Some(len), len)
        };
        *total_bytes = total_bytes.saturating_add(bytes);
        files.push(FileTask { src: src.to_path_buf(), to: to.to_path_buf(), known_size, overwrite: false });
        return Ok(());
    }
    std::fs::create_dir(to)?;
    *made_dir = true;
    // Collect direct children of the root first; fan out across threads only when there are
    // multiple subdirectories to walk.
    let mut subdirs: Vec<(PathBuf, PathBuf)> = Vec::new();
    for item in std::fs::read_dir(src)? {
        if prog.cancelled() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let item = item?;
        let ft = item.file_type()?;
        let child_src = item.path();
        let child_to = to.join(item.file_name());
        let child_symlink = ft.is_symlink();
        let child_is_dir = if child_symlink { child_src.is_dir() } else { ft.is_dir() };
        if child_is_dir {
            std::fs::create_dir(&child_to)?;
            subdirs.push((child_src, child_to));
        } else {
            let (known_size, bytes) = if child_symlink {
                (None, std::fs::metadata(&child_src).map_or(0, |m| m.len()))
            } else {
                let len = item.metadata().map(|m| m.len()).ok();
                (len, len.unwrap_or(0))
            };
            *total_bytes = total_bytes.saturating_add(bytes);
            files.push(FileTask { src: child_src, to: child_to, known_size, overwrite: false });
        }
    }
    if subdirs.is_empty() {
        return Ok(());
    }
    let workers = threads.min(subdirs.len());
    if workers <= 1 {
        while let Some((dir_src, dir_to)) = subdirs.pop() {
            if prog.cancelled() {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            for item in std::fs::read_dir(&dir_src)? {
                if prog.cancelled() {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                let item = item?;
                let ft = item.file_type()?;
                let child_src = item.path();
                let child_to = dir_to.join(item.file_name());
                let child_symlink = ft.is_symlink();
                let child_is_dir = if child_symlink { child_src.is_dir() } else { ft.is_dir() };
                if child_is_dir {
                    std::fs::create_dir(&child_to)?;
                    subdirs.push((child_src, child_to));
                } else {
                    let (known_size, bytes) = if child_symlink {
                        (None, std::fs::metadata(&child_src).map_or(0, |m| m.len()))
                    } else {
                        let len = item.metadata().map(|m| m.len()).ok();
                        (len, len.unwrap_or(0))
                    };
                    *total_bytes = total_bytes.saturating_add(bytes);
                    files.push(FileTask { src: child_src, to: child_to, known_size, overwrite: false });
                }
            }
        }
        return Ok(());
    }
    // Parallel directory walk + creation for wide or deep trees.
    use std::sync::Condvar;
    let queue = Mutex::new((subdirs, 0usize));
    let wake = Condvar::new();
    let stop = AtomicBool::new(false);
    let first_err: Mutex<Option<std::io::Error>> = Mutex::new(None);
    let parts: Mutex<Vec<(Vec<FileTask>, u64)>> = Mutex::new(Vec::with_capacity(workers));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut local_files = Vec::new();
                let mut local_bytes = 0u64;
                loop {
                    let job = {
                        let mut g = queue.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if stop.load(Ordering::Acquire) || prog.cancelled() {
                                g.0.clear();
                                wake.notify_all();
                                break None;
                            }
                            if let Some(dir) = g.0.pop() {
                                g.1 += 1;
                                break Some(dir);
                            }
                            if g.1 == 0 {
                                wake.notify_all();
                                break None;
                            }
                            g = wake.wait(g).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let Some((dir_src, dir_to)) = job else { break };
                    let mut new_dirs = Vec::new();
                    let step = (|| -> std::io::Result<()> {
                        for item in std::fs::read_dir(&dir_src)? {
                            if stop.load(Ordering::Acquire) || prog.cancelled() {
                                return Err(std::io::ErrorKind::Interrupted.into());
                            }
                            let item = item?;
                            let ft = item.file_type()?;
                            let child_src = item.path();
                            let child_to = dir_to.join(item.file_name());
                            let child_symlink = ft.is_symlink();
                            let child_is_dir = if child_symlink { child_src.is_dir() } else { ft.is_dir() };
                            if child_is_dir {
                                std::fs::create_dir(&child_to)?;
                                new_dirs.push((child_src, child_to));
                            } else {
                                let (known_size, bytes) = if child_symlink {
                                    (None, std::fs::metadata(&child_src).map_or(0, |m| m.len()))
                                } else {
                                    let len = item.metadata().map(|m| m.len()).ok();
                                    (len, len.unwrap_or(0))
                                };
                                local_bytes = local_bytes.saturating_add(bytes);
                                local_files.push(FileTask { src: child_src, to: child_to, known_size, overwrite: false });
                            }
                        }
                        Ok(())
                    })();
                    let mut g = queue.lock().unwrap_or_else(|e| e.into_inner());
                    g.1 -= 1;
                    match step {
                        Ok(()) => {
                            if !new_dirs.is_empty() {
                                g.0.extend(new_dirs);
                                wake.notify_all();
                            } else if g.0.is_empty() && g.1 == 0 {
                                wake.notify_all();
                            }
                        }
                        Err(e) => {
                            if e.kind() != std::io::ErrorKind::Interrupted || !stop.load(Ordering::Acquire) {
                                let mut err = first_err.lock().unwrap_or_else(|e| e.into_inner());
                                if err.is_none() {
                                    *err = Some(e);
                                }
                            }
                            stop.store(true, Ordering::Release);
                            g.0.clear();
                            wake.notify_all();
                        }
                    }
                }
                if !local_files.is_empty() || local_bytes > 0 {
                    parts.lock().unwrap_or_else(|e| e.into_inner()).push((local_files, local_bytes));
                }
            });
        }
    });
    if prog.cancelled() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    if let Some(e) = first_err.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(e);
    }
    for (part_files, part_bytes) in parts.into_inner().unwrap_or_else(|e| e.into_inner()) {
        files.extend(part_files);
        *total_bytes = total_bytes.saturating_add(part_bytes);
    }
    Ok(())
}

/// [`copy_tree_capped`] with `n` files going at once. The folders are made first, here (see
/// [`gather`]), and any error reading or making one stops it before a file goes. Then the files
/// go as [`copy_files`] copies them; the first error aborts the row's other in-flight files. A
/// Cancelar wins over any error, so the caller takes the half-made folder away.
pub(crate) fn copy_tree_at_once(src: &Path, to: &Path, prog: &Progress, n: usize) -> std::io::Result<()> {
    let mut files = Vec::new();
    let mut total_bytes = 0u64;
    let mut made_dir = false;
    gather(src, to, prog, &mut files, &mut total_bytes, &mut made_dir, n)?;
    if files.is_empty() {
        return Ok(());
    }
    let result = Mutex::new(Err(std::io::ErrorKind::Interrupted.into()));
    copy_files(&[(prog, files)], n, &|_| {}, &|_, res| *result.lock().unwrap_or_else(|e| e.into_inner()) = res);
    result.into_inner().unwrap_or_else(|e| e.into_inner())
}

/// Builds the copy schedule for `rows`: within each destination folder, files are ordered largest
/// first (LPT) so big files start immediately and small files backfill the tail; across folders,
/// smooth proportional interleaving keeps every folder draining at its share of total files so
/// skewed trees (e.g. one 5,000-file folder beside fifty 100-file folders) finish together instead
/// of stranding all threads on one directory lock at the end.
pub(super) fn schedule_files<'a>(rows: &'a [(&'a Progress, Vec<FileTask>)]) -> Vec<(usize, &'a FileTask)> {
    use std::cmp::Reverse;
    use std::collections::{BinaryHeap, HashMap};
    let mut folders: Vec<Vec<(usize, &'a FileTask)>> = Vec::new();
    let mut at: HashMap<&'a Path, usize> = HashMap::new();
    let mut total_files = 0usize;
    for (r, (_, files)) in rows.iter().enumerate() {
        total_files += files.len();
        for task in files {
            let i = *at.entry(task.to.parent().unwrap_or(Path::new(""))).or_insert_with(|| {
                folders.push(Vec::new());
                folders.len() - 1
            });
            folders[i].push((r, task));
        }
    }
    for bucket in &mut folders {
        // Largest first (LPT): big files start at t=0, small files backfill the tail.
        bucket.sort_by_key(|a| Reverse(a.1.known_size.unwrap_or(0)));
    }
    if folders.len() <= 1 {
        return folders.pop().unwrap_or_default();
    }
    let dir_count = folders.len() as u128;
    let total = total_files as u128;
    let mut strides: Vec<u128> = Vec::with_capacity(folders.len());
    let mut next_idx: Vec<usize> = vec![0; folders.len()];
    // Min-heap of `(virtual_pos, folder_index)`: O(N log D) with active-queue compaction.
    let mut heap: BinaryHeap<Reverse<(u128, usize)>> = BinaryHeap::with_capacity(folders.len());
    for (i, bucket) in folders.iter().enumerate() {
        let len = bucket.len() as u128;
        let stride = (total << 32) / len;
        strides.push(stride);
        // Stagger initial phases evenly across `[0, stride)` while keeping every folder's first
        // item within the first `2 * i` slots (fast fail-fast on single-file folders).
        let phase = ((i as u128).saturating_mul(stride) / dir_count).min((i as u128 * 2) << 32);
        heap.push(Reverse((phase, i)));
    }
    let mut order = Vec::with_capacity(total_files);
    while let Some(Reverse((pos, i))) = heap.pop() {
        let k = next_idx[i];
        order.push(folders[i][k]);
        next_idx[i] = k + 1;
        if next_idx[i] < folders[i].len() {
            heap.push(Reverse((pos.saturating_add(strides[i]), i)));
        }
    }
    order
}

/// Copies each row's files (where each comes from and goes to, through [`copy_file_to_inner`]) on
/// `n` threads using [`schedule_files`]: largest-first within each destination folder and smoothly
/// interleaved across destination folders proportionally to their file counts. `start(r)` comes
/// when row `r`'s first file is taken, and `end(r, result)` once its last is over, on that thread.
/// A row's first error aborts its other in-flight files and passes over the rest without overwriting
/// that error or marking the row cancelled; a Cancelar of its progress wins over any error, so the
/// caller takes the half-made folder away. Every row has at least one file.
pub(super) fn copy_files(
    rows: &[(&Progress, Vec<FileTask>)],
    n: usize,
    start: &(dyn Fn(usize) + Sync),
    end: &(dyn Fn(usize, std::io::Result<()>) + Sync),
) {
    use std::sync::atomic::AtomicUsize;
    struct Row {
        started: AtomicBool,
        left: AtomicUsize,
        copied: AtomicUsize,
        stop: AtomicBool,
        first: Mutex<Option<std::io::Error>>,
    }
    let order = schedule_files(rows);
    let state: Vec<Row> = rows
        .iter()
        .map(|(_, files)| Row {
            started: AtomicBool::new(false),
            left: AtomicUsize::new(files.len()),
            copied: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            first: Mutex::new(None),
        })
        .collect();
    let next = AtomicUsize::new(0);
    // Every file is taken, a stopped row's passed over, so each row's count reaches its end.
    let work = || {
        while let Some(&(r, task)) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
            let (prog, row) = (rows[r].0, &state[r]);
            if !row.started.swap(true, Ordering::AcqRel) {
                start(r);
            }
            if !row.stop.load(Ordering::Acquire) && prog.wait_if_paused_unless(|| row.stop.load(Ordering::Acquire)) {
                match copy_file_to_inner(&task.src, &task.to, task.overwrite, task.known_size, prog, Some(&row.stop)) {
                    Ok(()) => {
                        row.copied.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) => {
                        // A sibling aborted because `row.stop` was already set (or the user
                        // cancelled) must not overwrite the original failure in `row.first`.
                        let sibling_abort = e.kind() == std::io::ErrorKind::Interrupted && (row.stop.load(Ordering::Acquire) || prog.cancelled());
                        if !sibling_abort {
                            let mut first = row.first.lock().unwrap_or_else(|e| e.into_inner());
                            if first.is_none() {
                                *first = Some(e);
                            }
                        }
                        row.stop.store(true, Ordering::Release);
                    }
                }
            }
            if row.left.fetch_sub(1, Ordering::AcqRel) == 1 {
                // Error-free rows skip the mutex lock completely.
                let first = if row.stop.load(Ordering::Acquire) {
                    row.first.lock().unwrap_or_else(|e| e.into_inner()).take()
                } else {
                    None
                };
                let result = match first {
                    // Every file arrived: whole, even if Cancelar came as the last one ended.
                    None if row.copied.load(Ordering::Relaxed) == rows[r].1.len() => Ok(()),
                    _ if prog.cancelled() => Err(std::io::ErrorKind::Interrupted.into()),
                    Some(e) => Err(e),
                    // Never whole with a file missing.
                    None => Err(std::io::ErrorKind::Interrupted.into()),
                };
                end(r, result);
            }
        }
    };
    let threads = n.min(order.len());
    if threads <= 1 {
        work();
    } else {
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(work);
            }
        });
    }
}

/// Copies or moves each of `rows` (a source and its row's progress) into `dst`, where its name is
/// free, `n` files at once across all of them: what [`transfer_local`] does when nothing has the
/// name, for the rows [`split_rows`] puts together. Each row's folders are made and sized in one
/// parallel pass (avoiding a separate pre-sizing walk), then [`copy_files`] copies every row's
/// files, and a row begins when its first file is taken. A move copies, then deletes the source;
/// no rename is tried, as [`copy_threads`] gives a move several at once only when no source is on
/// `dst`'s volume. `done(i, outcome)` once per row, from whichever thread finished it.
pub fn transfer_fresh(rows: &[(&Path, &Progress)], dst: &Path, move_item: bool, n: usize, done: &(dyn Fn(usize, Result<TransferOutcome, String>) + Sync)) {
    let what = |name: &str| if move_item { tr!("ops.couldnt_move_name", name) } else { tr!("ops.couldnt_copy_name", name) };
    // How row `i` ends, its files copied or not. `made_dir` is true only when `gather` created
    // `dst.join(name)` itself, so a cancelled file copy never deletes an unrelated folder there.
    let finish = |i: usize, made_dir: bool, res: std::io::Result<()>| {
        let src = rows[i].0;
        let name = src.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let to = dst.join(&name);
        let outcome = match res {
            Err(e) => Err(failed(e, &to, made_dir, &what(&name))),
            Ok(()) if !move_item => Ok(TransferOutcome::Copied { made: to, replaced: false }),
            Ok(()) => {
                let removed = if made_dir { std::fs::remove_dir_all(src) } else { std::fs::remove_file(src) };
                removed
                    .map(|_| TransferOutcome::Moved { from: src.to_path_buf(), to, replaced: false })
                    .map_err(|e| tr!("ops.name_was_copied_but_the", name, error = e))
            }
        };
        done(i, outcome);
    };
    let pooled = rows.len() > 1;
    let gather_one = |i: usize, inner_threads: usize| -> Option<(usize, &Progress, Vec<FileTask>, bool)> {
        let (src, prog) = rows[i];
        let Some(name) = src.file_name() else {
            done(i, Err(t!("ops.item_has_no_name").into()));
            return None;
        };
        if prog.cancelled() {
            done(i, Err(CANCELLED.into()));
            return None;
        }
        let to = dst.join(name);
        let mut files = Vec::new();
        let mut total_bytes = 0u64;
        let mut made_dir = false;
        if let Err(e) = gather(src, &to, prog, &mut files, &mut total_bytes, &mut made_dir, inner_threads) {
            done(i, Err(failed(e, &to, made_dir, &what(&name.to_string_lossy()))));
            return None;
        }
        prog.size(total_bytes);
        if files.is_empty() {
            let began = (if pooled { prog.begin_pooled() } else { prog.begin() }) && !prog.cancelled();
            finish(i, made_dir, if began { Ok(()) } else { Err(std::io::ErrorKind::Interrupted.into()) });
            return None;
        }
        Some((i, prog, files, made_dir))
    };
    type GatheredRow<'a> = (usize, &'a Progress, Vec<FileTask>, bool);
    let mut gathered: Vec<GatheredRow<'_>> = if rows.len() <= 1 || n <= 1 {
        (0..rows.len()).filter_map(|i| gather_one(i, n)).collect()
    } else {
        use std::sync::atomic::AtomicUsize;
        let next = AtomicUsize::new(0);
        let workers = n.min(rows.len());
        let collected: Mutex<Vec<GatheredRow<'_>>> = Mutex::new(Vec::with_capacity(rows.len()));
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    let mut local = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= rows.len() {
                            break;
                        }
                        if let Some(item) = gather_one(i, 1) {
                            local.push(item);
                        }
                    }
                    if !local.is_empty() {
                        collected.lock().unwrap_or_else(|e| e.into_inner()).extend(local);
                    }
                });
            }
        });
        let mut v = collected.into_inner().unwrap_or_else(|e| e.into_inner());
        v.sort_by_key(|(i, _, _, _)| *i);
        v
    };
    let (mut pool, mut of_pool) = (Vec::with_capacity(gathered.len()), Vec::with_capacity(gathered.len()));
    for (i, prog, files, made_dir) in gathered.drain(..) {
        pool.push((prog, files));
        of_pool.push((i, made_dir));
    }
    copy_files(
        &pool,
        n,
        &|r| {
            if pooled {
                pool[r].0.begin_pooled();
            } else {
                pool[r].0.begin();
            }
        },
        &|r, res| {
            let (i, made_dir) = of_pool[r];
            finish(i, made_dir, res);
        },
    );
    if pooled && let Some((_, prog)) = rows.iter().find(|(_, p)| p.has_wake()) {
        prog.wake_now();
    }
}

/// How many files a local copy or move of `sources` into `dst` copies at once: as many as the
/// slowest disk involved takes. 1, one after the other, wherever that isn't known to be more: a
/// network folder, a removable or unknown disk, a disk that spins, or an unsupported bus. A move
/// whose item stays on `dst`'s volume is a rename, and renames into one folder from several
/// threads only wait on each other.
#[cfg(test)]
pub fn copy_threads(move_item: bool, sources: &[PathBuf], dst: &Path) -> usize {
    copy_threads_capped(move_item, sources, dst, None)
}

/// [`copy_threads`], optionally capped by `cap` (from CLI `--transfers`).
pub(crate) fn copy_threads_capped(move_item: bool, sources: &[PathBuf], dst: &Path, cap: Option<usize>) -> usize {
    // Each folder the items are in is asked once, not each item: a selection of 2,000 files
    // took 0.23 ms each to ask, twice the time of the copy of its 2,000 files. An item that
    // is itself where another disk is mounted, or a link to one, counts as its folder's disk.
    let mut seen = std::collections::HashSet::new();
    let folders: Vec<&Path> = sources.iter().map(|s| s.parent().unwrap_or(s)).filter(|f| seen.insert(*f)).collect();
    copy_threads_for_folders(move_item, &folders, dst, cap)
}

/// Like [`copy_threads_capped`], probing `folders` directly (e.g. a single folder in
/// [`copy_tree_capped`], or an empty CLI source directory) rather than their parents.
pub(crate) fn copy_threads_for_folders(move_item: bool, folders: &[&Path], dst: &Path, cap: Option<usize>) -> usize {
    let auto = {
        #[cfg(windows)]
        {
            use crate::model::{DriveKind, drive_kind};
            // Asked first, from Windows' own records, so a network share is never asked anything.
            let local = |p: &Path| !crate::network::is_remote(p) && drive_kind(p) == DriveKind::Fixed;
            if !local(dst) || !folders.iter().all(|f| local(f)) {
                return 1;
            }
            let Some(into) = volume_path(dst) else { return 1 };
            let mut roots = vec![into.clone()];
            for &src in folders {
                let Some(root) = volume_path(src) else { return 1 };
                if move_item && root == into {
                    return 1;
                }
                if !roots.contains(&root) {
                    roots.push(root);
                }
            }
            roots.iter().map(|root| volume_threads(root)).min().unwrap_or(1)
        }
        #[cfg(target_os = "linux")]
        {
            linux_copy_threads(move_item, folders, dst)
        }
        #[cfg(target_os = "macos")]
        {
            macos_copy_threads(move_item, folders, dst)
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = (move_item, folders, dst);
            1
        }
    };
    cap.map_or(auto, |c| auto.min(c.max(1)))
}

/// Nearest existing ancestor of `path` (falling back to `.` for relative single-component paths),
/// together with its metadata, so volume detection works even before a destination folder exists.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn existing_ancestor(path: &Path) -> Option<(&Path, std::fs::Metadata)> {
    let mut at = if path.as_os_str().is_empty() { Path::new(".") } else { path };
    loop {
        if let Ok(meta) = std::fs::metadata(at) {
            return Some((at, meta));
        }
        let parent = at.parent()?;
        if parent.as_os_str().is_empty() {
            let dot = Path::new(".");
            return std::fs::metadata(dot).ok().map(|meta| (dot, meta));
        }
        at = parent;
    }
}

#[cfg(target_os = "linux")]
fn linux_copy_threads(move_item: bool, folders: &[&Path], dst: &Path) -> usize {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::sync::LazyLock;

    static KNOWN: LazyLock<Mutex<HashMap<u64, usize>>> = LazyLock::new(Default::default);

    fn probe(path: &Path) -> Option<(u64, usize)> {
        let (at, meta) = existing_ancestor(path)?;
        let dev = meta.dev();
        if let Some(&n) = KNOWN.lock().unwrap_or_else(|e| e.into_inner()).get(&dev) {
            return Some((dev, n));
        }
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let cpath = CString::new(at.as_os_str().as_bytes()).ok()?;
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: NUL-terminated path and valid `statfs` output buffer.
        if unsafe { libc::statfs(cpath.as_ptr(), &mut st) } != 0 {
            return Some((dev, 1));
        }
        let fs_type = st.f_type as u64;
        // Network and FUSE/9p filesystems stay single-threaded.
        const TMPFS_MAGIC: u64 = 0x0102_1994;
        const RAMFS_MAGIC: u64 = 0x8584_58f6;
        const NFS_MAGIC: u64 = 0x6969;
        const SMB_MAGIC: u64 = 0x517b;
        const CIFS_MAGIC: u64 = 0xff53_4d42;
        const SMB2_MAGIC: u64 = 0xfe53_4d42;
        const FUSE_MAGIC: u64 = 0x6573_5546;
        const V9FS_MAGIC: u64 = 0x0102_1997;
        let n = if matches!(fs_type, TMPFS_MAGIC | RAMFS_MAGIC) {
            cores.clamp(4, 16)
        } else if matches!(fs_type, NFS_MAGIC | SMB_MAGIC | CIFS_MAGIC | SMB2_MAGIC | FUSE_MAGIC | V9FS_MAGIC) {
            1
        } else {
            let major = libc::major(dev);
            let minor = libc::minor(dev);
            linux_block_threads(major, minor, cores)
        };
        KNOWN.lock().unwrap_or_else(|e| e.into_inner()).insert(dev, n);
        Some((dev, n))
    }

    fn linux_block_threads(major: u32, minor: u32, cores: usize) -> usize {
        let sys = PathBuf::from(format!("/sys/dev/block/{major}:{minor}"));
        let Ok(real) = std::fs::canonicalize(&sys) else { return 1 };
        // Partitions (e.g. `nvme0n1p1`, `sda1`) inherit `queue/rotational` from their parent block device.
        let dev_dir = if real.join("queue/rotational").exists() {
            real
        } else if let Some(parent) = real.parent()
            && parent.join("queue/rotational").exists()
        {
            parent.to_path_buf()
        } else {
            return 1;
        };
        if std::fs::read_to_string(dev_dir.join("removable")).ok().is_some_and(|s| s.trim() == "1") {
            return 1;
        }
        let Ok(rot) = std::fs::read_to_string(dev_dir.join("queue/rotational")) else { return 1 };
        if rot.trim() != "0" {
            return 1;
        }
        let name = dev_dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("nvme") {
            cores.clamp(4, 16)
        } else {
            cores.clamp(4, 8)
        }
    }

    let Some((dst_dev, mut best)) = probe(dst) else { return 1 };
    for &src in folders {
        let Some((src_dev, n)) = probe(src) else { return 1 };
        if move_item && src_dev == dst_dev {
            return 1;
        }
        best = best.min(n);
    }
    best
}

#[cfg(target_os = "macos")]
fn macos_copy_threads(move_item: bool, folders: &[&Path], dst: &Path) -> usize {
    use std::collections::HashMap;
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::sync::LazyLock;

    static KNOWN: LazyLock<Mutex<HashMap<u64, usize>>> = LazyLock::new(Default::default);

    fn probe(path: &Path) -> Option<(u64, usize)> {
        let (at, meta) = existing_ancestor(path)?;
        let dev = meta.dev();
        if let Some(&n) = KNOWN.lock().unwrap_or_else(|e| e.into_inner()).get(&dev) {
            return Some((dev, n));
        }
        let cpath = CString::new(at.as_os_str().as_bytes()).ok()?;
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: NUL-terminated path and valid `statfs` output buffer.
        if unsafe { libc::statfs(cpath.as_ptr(), &mut st) } != 0 {
            return Some((dev, 1));
        }
        let local = (st.f_flags & libc::MNT_LOCAL as u32) != 0;
        // SAFETY: `f_fstypename` is a NUL-terminated C string from `statfs`.
        let fs = unsafe { CStr::from_ptr(st.f_fstypename.as_ptr()) }.to_str().unwrap_or("");
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let n = if local && fs == "apfs" { cores.clamp(4, 8) } else { 1 };
        KNOWN.lock().unwrap_or_else(|e| e.into_inner()).insert(dev, n);
        Some((dev, n))
    }

    let Some((dst_dev, mut best)) = probe(dst) else { return 1 };
    for &src in folders {
        let Some((src_dev, n)) = probe(src) else { return 1 };
        if move_item && src_dev == dst_dev {
            return 1;
        }
        best = best.min(n);
    }
    best
}

/// The root of the volume `p` is on, lowercased: `c:\`, or the folder another disk is mounted
/// on (`c:\discos\fotos\`). Uses [`wide_path`] so paths past 260 characters still resolve.
#[cfg(windows)]
pub fn volume_path(p: &Path) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
    let wide = wide_path(p);
    let mut out = [0u16; 1024];
    // SAFETY: `wide` ends in a NUL and `out` holds the length passed.
    let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), out.as_mut_ptr(), out.len() as u32) };
    let len = out.iter().position(|&c| c == 0)?;
    if ok == 0 {
        return None;
    }
    let raw = String::from_utf16_lossy(&out[..len]).to_lowercase();
    // Normalize `\\?\c:\` back to `c:\` (and `\\?\unc\server\share\` to `\\server\share\`) so
    // long and short paths on the same volume compare equal and work with
    // `GetVolumeNameForVolumeMountPointW`. Keep `\\?\volume{...}` as-is.
    let norm = if let Some(rest) = raw.strip_prefix(r"\\?\unc\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\")
        && !rest.starts_with("volume{")
    {
        rest.to_string()
    } else {
        raw
    };
    Some(norm)
}

/// How many files at once the volume whose root is `root` takes, asked of its disk once per run
/// of the app: whether it spins (a seek penalty) and the bus it's on. Whatever Windows won't say
/// counts as the safe answer, 1.
#[cfg(windows)]
fn volume_threads(root: &str) -> usize {
    use std::collections::HashMap;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::sync::LazyLock;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE, GetVolumeNameForVolumeMountPointW};
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_ID, STORAGE_PROPERTY_QUERY,
        StorageDeviceProperty, StorageDeviceSeekPenaltyProperty,
    };
    /// Each volume's answer, by its `\\?\Volume{GUID}\` name.
    static KNOWN: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);

    let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
    let mut name = [0u16; 64];
    // SAFETY: `wide` ends in a NUL and `name` holds the length passed (a volume's name is 49
    // characters and its NUL).
    if unsafe { GetVolumeNameForVolumeMountPointW(wide.as_ptr(), name.as_mut_ptr(), name.len() as u32) } == 0 {
        return 1;
    }
    let volume = String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0).unwrap_or(0)]);
    if let Some(&n) = KNOWN.lock().unwrap_or_else(|e| e.into_inner()).get(&volume) {
        return n;
    }
    // Opened to ask, not to read: no access asked for, so it needs no rights. Without the
    // trailing `\` the name is the volume itself, not its root folder.
    let device = std::fs::OpenOptions::new().access_mode(0).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(volume.trim_end_matches('\\'));
    let (seek_penalty, bus) = match &device {
        Ok(device) => {
            // The property `id`'s answer, as the bytes Windows wrote.
            let ask = |id: STORAGE_PROPERTY_ID| -> Option<Vec<u8>> {
                let query = STORAGE_PROPERTY_QUERY { PropertyId: id, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
                let mut out = vec![0u8; 1024];
                let mut got = 0u32;
                // SAFETY: an open handle, a query and an output buffer of the sizes passed, no
                // overlapped I/O: the call ends before it returns.
                let ok = unsafe {
                    DeviceIoControl(
                        device.as_raw_handle(),
                        IOCTL_STORAGE_QUERY_PROPERTY,
                        (&raw const query).cast(),
                        size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                        out.as_mut_ptr().cast(),
                        out.len() as u32,
                        &mut got,
                        std::ptr::null_mut(),
                    )
                };
                out.truncate(got as usize);
                (ok != 0).then_some(out)
            };
            let seek = ask(StorageDeviceSeekPenaltyProperty).and_then(|b| b.get(std::mem::offset_of!(DEVICE_SEEK_PENALTY_DESCRIPTOR, IncursSeekPenalty)).map(|&v| v != 0));
            let at = std::mem::offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType);
            let bus = ask(StorageDeviceProperty).and_then(|b| Some(u32::from_ne_bytes(b.get(at..at + 4)?.try_into().ok()?)));
            (seek, bus)
        }
        Err(_) => (None, None),
    };
    drop(device);
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let n = threads_for(seek_penalty, bus, cores);
    KNOWN.lock().unwrap_or_else(|e| e.into_inner()).insert(volume, n);
    n
}

/// How many files at once a disk takes: 1 where it spins or that isn't known, a few per core on
/// an SSD, more on NVMe than on SATA/virtual SSDs, and 1 on any other bus (USB, RAID, Storage
/// Spaces, SCSI), where many at once was measured as slower or RAID drivers may misreport seek
/// penalty on spinning disks. The numbers follow RustyFiles' `threads_for_kind` (MIT,
/// gelenmedya/rustyfiles), measured there; no code of it is copied. The buses are Windows'
/// `STORAGE_BUS_TYPE`: 17 NVMe, 11 SATA, 3 ATA, 14 Virtual, 15 FileBackedVirtual.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn threads_for(seek_penalty: Option<bool>, bus: Option<u32>, cores: usize) -> usize {
    if seek_penalty != Some(false) {
        return 1;
    }
    match bus {
        Some(17) => cores.clamp(4, 16),
        Some(11 | 3 | 14 | 15) => cores.clamp(4, 8),
        _ => 1,
    }
}

/// Reads existing entry names (normalized via [`path_key`]) in `dir` in one pass when
/// `probe_count >= 16` and `dir` has at most `probe_count * 4` entries. Returns `None` otherwise
/// so callers fall back to per-item `path_occupied`, avoiding scanning a huge destination folder
/// for a small copy. Includes dangling symlinks because `read_dir` lists directory entries directly.
pub(crate) fn dest_names_bounded(dir: &Path, probe_count: usize) -> Option<HashSet<String>> {
    if probe_count < 16 {
        return None;
    }
    let limit = probe_count.saturating_mul(4);
    let mut names = HashSet::new();
    for entry in std::fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        if names.len() >= limit {
            return None;
        }
        names.insert(path_key(Path::new(&entry.file_name())));
    }
    Some(names)
}

/// The rows of a local copy or move of `sources` into `dst` that can share one pool of copies
/// ([`transfer_fresh`]), and those that go after, one at a time, both in selection order. A row,
/// file or folder, joins the pool only when it isn't already in `dst`, its name is free there, no
/// other row has its name, no other row is an ancestor or descendant of it (e.g. search results),
/// and, a folder, it doesn't hold `dst`: a clash asks one question at a time, and
/// [`transfer_local`] refuses a folder into itself.
pub fn split_rows(sources: &[PathBuf], dst: &Path) -> (Vec<usize>, Vec<usize>) {
    let names: Vec<Option<String>> = sources.iter().map(|p| p.file_name().map(|n| path_key(Path::new(n)))).collect();
    let mut count: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for name in names.iter().flatten() {
        *count.entry(name).or_default() += 1;
    }
    // Two items in the same parent can never be strict ancestor/descendant of one another
    // (identical paths already fail `count[n] == 1`), so the 99% single-folder selection pays O(N)
    // pointer/slice comparisons with zero extra allocations.
    let mut nested = vec![false; sources.len()];
    let same_parent_all = sources.first().is_none_or(|first| sources.iter().all(|s| s.parent() == first.parent()));
    if !same_parent_all {
        let comps: Vec<Vec<String>> = sources
            .iter()
            .map(|p| p.components().map(|c| path_key(c.as_os_str().as_ref())).collect())
            .collect();
        let mut by_path: std::collections::HashMap<&[String], Vec<usize>> = std::collections::HashMap::with_capacity(sources.len());
        for (i, c) in comps.iter().enumerate() {
            // A folder that holds `dst` will be refused in `transfer_local` without touching its
            // children, so it cannot race with descendants selected alongside it.
            if !(path_within(dst, &sources[i]) && sources[i].is_dir()) {
                by_path.entry(c.as_slice()).or_default().push(i);
            }
        }
        for (i, c) in comps.iter().enumerate() {
            for k in 1..c.len() {
                if let Some(ancestors) = by_path.get(&c[..k]) {
                    nested[i] = true;
                    for &a in ancestors {
                        nested[a] = true;
                    }
                }
            }
        }
    }
    let occupied = dest_names_bounded(dst, sources.len());
    (0..sources.len()).partition(|&i| {
        let src = &sources[i];
        let Some(key) = names[i].as_deref() else { return false };
        !nested[i]
            && count[key] == 1
            && !(path_within(dst, src) && src.is_dir())
            && !src.parent().is_some_and(|p| same_path(p, dst))
            && match &occupied {
                Some(set) => !set.contains(key),
                None => src.file_name().is_some_and(|n| !crate::conflict::path_occupied(&dst.join(n))),
            }
    })
}

/// One file to a name that isn't taken (see [`copy_file_to`]).
pub(super) fn copy_file(src: &Path, to: &Path, prog: &Progress) -> std::io::Result<()> {
    copy_file_to(src, to, false, prog)
}

/// Size from which a new file is copied through a part file. Below it the copy is over in a
/// moment, and the rename would cost as much as the copy itself: half a millisecond a file
/// with Windows' real-time scan on, which made 3,000 small files take 4.3 s instead of 2.7 s.
/// Linux has a cheaper way for the files below it (see [`copy_unnamed`]).
pub const PART_FROM: u64 = 16 << 20;

/// Copies a single file `src` to `to`. A big file's bytes go to a part file beside `to`, which
/// takes `to`'s name only once whole: a copy cut short, even by the app or the command line
/// closing mid-way, leaves a `.openexplorer-part` file, never a short file under the real name
/// that a later copy would skip as already there. With `overwrite` any file goes through one, so
/// a cancelled copy never destroys the previous file; without it a file that took the name
/// meanwhile is kept and the copy fails. A Cancelar takes a file's half away in either case.
pub fn copy_file_to(src: &Path, to: &Path, overwrite: bool, prog: &Progress) -> std::io::Result<()> {
    copy_file_to_inner(src, to, overwrite, None, prog, None)
}

/// Like [`copy_file_to`], passing an already-known source size (skipping an extra `metadata`
/// syscall) and an external `stop` cancellation flag directly to [`copy_file_to_inner`] so
/// callers such as Sync don't have to spawn a polling thread.
pub(crate) fn copy_file_to_stoppable(
    src: &Path,
    to: &Path,
    overwrite: bool,
    known_size: Option<u64>,
    prog: &Progress,
    stop: Option<&AtomicBool>,
) -> std::io::Result<()> {
    copy_file_to_inner(src, to, overwrite, known_size, prog, stop)
}

pub(super) fn copy_with_offline_retry(
    prog: &Progress,
    stop: Option<&AtomicBool>,
    part: &Path,
    mut attempt: impl FnMut(&mut u64) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let is_stopped = || stop.is_some_and(|s| s.load(Ordering::Relaxed));
    let mut retrying = false;
    loop {
        if !prog.wait_if_paused_unless(is_stopped) {
            let _ = std::fs::remove_file(part);
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        if retrying {
            // Remove any stale partial file after reconnect so CopyFile2/copyfile/create_new
            // does not fail with AlreadyExists on a share that was unreachable during failure.
            let _ = std::fs::remove_file(part);
        }
        let mut added = 0u64;
        let epoch = prog.pause_epoch();
        let res = attempt(&mut added);
        if res.is_ok() {
            return res;
        }
        let retry = matches!(&res, Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists)
            && !prog.cancelled()
            && !is_stopped()
            && (prog.is_paused() || prog.pause_epoch() != epoch);
        if retry {
            prog.sub_bytes(added);
            retrying = true;
            continue;
        }
        let _ = std::fs::remove_file(part);
        return res;
    }
}

fn copy_file_to_inner(src: &Path, to: &Path, overwrite: bool, known_size: Option<u64>, prog: &Progress, stop: Option<&AtomicBool>) -> std::io::Result<()> {
    let remote = crate::network::is_network_path(src) || crate::network::is_network_path(to);
    let small = match known_size {
        Some(len) => len < PART_FROM,
        None => std::fs::metadata(src).is_ok_and(|m| m.len() < PART_FROM),
    };
    if !overwrite && !remote && small {
        #[cfg(target_os = "linux")]
        if let Some(res) = copy_unnamed(src, to, prog, stop) {
            return res;
        }
        #[cfg(not(target_os = "linux"))]
        return copy_bytes(src, to, known_size, prog, stop, &mut 0);
    }
    let part = part_path(to);
    copy_with_offline_retry(prog, stop, &part, |added| {
        copy_bytes(src, &part, known_size, prog, stop, added).and_then(|()| if overwrite { std::fs::rename(&part, to) } else { take_free_name(&part, to) })
    })
}

/// Gives `part` the name `to` only while no file has it, in one step: on Windows `MoveFileExW`
/// without `MOVEFILE_REPLACE_EXISTING` fails atomically if `to` already exists (one rename, works
/// on FAT/exFAT/SMB too); elsewhere a hard link fails on a taken name, with a check+rename fallback
/// on filesystems without hard links.
#[cfg(windows)]
pub(super) fn take_free_name(part: &Path, to: &Path) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let (from, into) = (wide_path(part), wide_path(to));
    // SAFETY: NUL-terminated UTF-16 paths; flags=0 fails atomically when `to` already exists.
    if unsafe { MoveFileExW(from.as_ptr(), into.as_ptr(), 0) } != 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if matches!(err.raw_os_error(), Some(c) if c == ERROR_ALREADY_EXISTS as i32 || c == ERROR_FILE_EXISTS as i32) {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, err));
    }
    Err(err)
}

#[cfg(not(windows))]
pub(super) fn take_free_name(part: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::hard_link(part, to) {
        Ok(()) => {
            let _ = std::fs::remove_file(part);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(e),
        Err(_) if std::fs::symlink_metadata(to).is_ok() => Err(std::io::ErrorKind::AlreadyExists.into()),
        Err(_) => std::fs::rename(part, to),
    }
}

/// One file, through Windows' `CopyFile2` (as Explorer does: attributes, dates, ReFS/Dev Drive
/// block cloning, and SMB server-side copy come along), skipping the FFI progress callback for
/// known small files (< 1 MiB) and batching progress updates to >=1 MiB on larger files while
/// checking Cancelar / `stop` on every callback.
#[cfg(windows)]
fn copy_bytes(src: &Path, to: &Path, known_size: Option<u64>, prog: &Progress, stop: Option<&AtomicBool>, added: &mut u64) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        COPY_FILE_FAIL_IF_EXISTS, COPYFILE2_CALLBACK_CHUNK_FINISHED, COPYFILE2_CALLBACK_STREAM_FINISHED, COPYFILE2_EXTENDED_PARAMETERS, COPYFILE2_MESSAGE,
        COPYFILE2_MESSAGE_ACTION, COPYFILE2_PROGRESS_CANCEL, COPYFILE2_PROGRESS_CONTINUE, CopyFile2,
    };
    const REPORT_STEP: u64 = 1 << 20;
    struct Sent<'a> {
        prog: &'a Progress,
        stop: Option<&'a AtomicBool>,
        reported: u64,
        seen: u64,
    }
    /// Called by `CopyFile2` on chunk/stream events, on this thread.
    unsafe extern "system" fn chunk(msg: *const COPYFILE2_MESSAGE, data: *const core::ffi::c_void) -> COPYFILE2_MESSAGE_ACTION {
        // SAFETY: `msg` is valid for the callback duration and `data` is the `Sent` below.
        let (msg, sent) = unsafe { (&*msg, &mut *(data as *mut Sent)) };
        match msg.Type {
            COPYFILE2_CALLBACK_CHUNK_FINISHED => {
                // SAFETY: `Type == COPYFILE2_CALLBACK_CHUNK_FINISHED` selects `ChunkFinished`.
                let done = unsafe { msg.Info.ChunkFinished.uliTotalBytesTransferred };
                sent.seen = sent.seen.max(done);
                if done >= sent.reported.saturating_add(REPORT_STEP) {
                    sent.prog.add_bytes(done - sent.reported);
                    sent.reported = done;
                }
            }
            COPYFILE2_CALLBACK_STREAM_FINISHED => {
                // SAFETY: `Type == COPYFILE2_CALLBACK_STREAM_FINISHED` selects `StreamFinished`.
                let done = unsafe { msg.Info.StreamFinished.uliTotalBytesTransferred };
                sent.seen = sent.seen.max(done);
                if done > sent.reported {
                    sent.prog.add_bytes(done - sent.reported);
                    sent.reported = done;
                }
            }
            _ => {}
        }
        if !sent.prog.wait_if_paused_unless(|| sent.stop.is_some_and(|s| s.load(Ordering::Relaxed))) {
            COPYFILE2_PROGRESS_CANCEL
        } else {
            COPYFILE2_PROGRESS_CONTINUE
        }
    }
    let aborted = || prog.cancelled() || stop.is_some_and(|s| s.load(Ordering::Relaxed));
    if !prog.wait_if_paused_unless(|| stop.is_some_and(|s| s.load(Ordering::Relaxed))) {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    let (from, into) = (wide_path(src), wide_path(to));
    // Known small regular files (< 1 MiB) finish in microseconds; skipping `pProgressRoutine`
    // avoids 3-4 Win32 FFI callbacks per file while still checking `aborted()` before each file.
    if let Some(len) = known_size.filter(|&s| s < REPORT_STEP) {
        let params = COPYFILE2_EXTENDED_PARAMETERS {
            dwSize: size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
            dwCopyFlags: COPY_FILE_FAIL_IF_EXISTS,
            pfCancel: std::ptr::null_mut(),
            pProgressRoutine: None,
            pvCallbackContext: std::ptr::null_mut(),
        };
        // SAFETY: NUL-terminated UTF-16 paths and a valid parameters struct.
        let hr = unsafe { CopyFile2(from.as_ptr(), into.as_ptr(), &params) };
        if hr >= 0 {
            prog.add_bytes(len);
            *added += len;
            return Ok(());
        } else if aborted() {
            return Err(std::io::ErrorKind::Interrupted.into());
        } else {
            let code = if (hr as u32 & 0xFFFF_0000) == 0x8007_0000 { (hr & 0xFFFF) as i32 } else { hr };
            return Err(std::io::Error::from_raw_os_error(code));
        }
    }
    let mut sent = Sent { prog, stop, reported: 0, seen: 0 };
    let params = COPYFILE2_EXTENDED_PARAMETERS {
        dwSize: size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
        dwCopyFlags: COPY_FILE_FAIL_IF_EXISTS,
        pfCancel: std::ptr::null_mut(),
        pProgressRoutine: Some(chunk),
        pvCallbackContext: (&raw mut sent).cast(),
    };
    // SAFETY: NUL-terminated UTF-16 paths and a valid parameters struct whose context outlives the call.
    let hr = unsafe { CopyFile2(from.as_ptr(), into.as_ptr(), &params) };
    *added += sent.reported;
    if hr >= 0 {
        if sent.seen > sent.reported {
            let rem = sent.seen - sent.reported;
            prog.add_bytes(rem);
            *added += rem;
        }
        Ok(())
    } else if aborted() {
        Err(std::io::ErrorKind::Interrupted.into())
    } else {
        // Convert Win32 HRESULT (`0x8007xxxx`) back to a Win32 error code so `ErrorKind` matches.
        let code = if (hr as u32 & 0xFFFF_0000) == 0x8007_0000 { (hr & 0xFFFF) as i32 } else { hr };
        Err(std::io::Error::from_raw_os_error(code))
    }
}

/// `p`, NUL-ended, as Windows' own calls take it. A path near 260 characters goes whole behind
/// `\\?\`, as Rust's file calls pass it: a part file's longer name can be what crosses the limit.
#[cfg(windows)]
fn wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let wide = |p: &Path| p.as_os_str().encode_wide().collect::<Vec<u16>>();
    let mut w = wide(p);
    if (w.len() >= 248 || p.is_relative())
        && let Ok(full) = std::path::absolute(p)
        && full.as_os_str().len() >= 248
    {
        let full = wide(&full);
        let slash = u16::from(b'\\');
        w = match full.as_slice() {
            // Already `\\?\…` or `\\.\…`.
            [a, b, c, ..] if *a == slash && *b == slash && (*c == u16::from(b'?') || *c == u16::from(b'.')) => full,
            // `\\server\share\…` becomes `\\?\UNC\server\share\…`.
            [a, b, rest @ ..] if *a == slash && *b == slash => r"\\?\UNC\".encode_utf16().chain(rest.iter().copied()).collect(),
            _ => r"\\?\".encode_utf16().chain(full).collect(),
        };
    }
    w.push(0);
    w
}

/// One file, through macOS' own copy (as Finder does: a clone on the same APFS volume, extended
/// attributes and dates come along), reporting each chunk and stopping, with the partial file
/// removed, on Cancelar or `stop`. A name taken meanwhile fails, as on Windows.
#[cfg(target_os = "macos")]
fn copy_bytes(src: &Path, to: &Path, _known_size: Option<u64>, prog: &Progress, stop: Option<&AtomicBool>, added: &mut u64) -> std::io::Result<()> {
    use libc::{c_char, c_int, c_void, copyfile_state_t};
    use std::os::unix::ffi::OsStrExt;
    struct Sent<'a> {
        prog: &'a Progress,
        stop: Option<&'a AtomicBool>,
        bytes: u64,
    }
    /// Called by copyfile between chunks, on this thread.
    extern "C" fn chunk(what: c_int, stage: c_int, state: copyfile_state_t, _: *const c_char, _: *const c_char, data: *mut c_void) -> c_int {
        // SAFETY: `data` is the `Sent` below, alive for the whole call.
        let sent = unsafe { &mut *(data as *mut Sent) };
        let mut done: libc::off_t = 0;
        // SAFETY: the state copyfile is running, read into an off_t as COPIED is.
        if what == libc::COPYFILE_COPY_DATA
            && stage == libc::COPYFILE_PROGRESS
            && unsafe { libc::copyfile_state_get(state, libc::COPYFILE_STATE_COPIED as u32, (&raw mut done).cast()) } == 0
            && done.max(0) as u64 > sent.bytes
        {
            sent.prog.add_bytes(done as u64 - sent.bytes);
            sent.bytes = done as u64;
        }
        if !sent.prog.wait_if_paused_unless(|| sent.stop.is_some_and(|s| s.load(Ordering::Relaxed))) {
            libc::COPYFILE_QUIT
        } else {
            libc::COPYFILE_CONTINUE
        }
    }
    let aborted = || prog.cancelled() || stop.is_some_and(|s| s.load(Ordering::Relaxed));
    // A clone is done in one step and calls `chunk` never: a Cancelar already given stops it here.
    if !prog.wait_if_paused_unless(|| stop.is_some_and(|s| s.load(Ordering::Relaxed))) {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    // A link is copied as what it points to, as before; the clone would copy the link itself.
    // Skip `canonicalize` on regular files to avoid an extra path walk per file, and reuse the
    // single metadata read for both `len` and `modified`.
    let sym = std::fs::symlink_metadata(src)?;
    let (real, meta) = if sym.file_type().is_symlink() {
        let resolved = std::fs::canonicalize(src)?;
        let m = std::fs::metadata(&resolved)?;
        (std::borrow::Cow::Owned(resolved), m)
    } else {
        (std::borrow::Cow::Borrowed(src), sym)
    };
    let len = meta.len();
    let mtime = meta.modified().ok();
    let from = std::ffi::CString::new(real.as_os_str().as_bytes())?;
    let into = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    let mut sent = Sent { prog, stop, bytes: 0 };
    // SAFETY: a fresh state, given the callback and its data, freed below.
    let state = unsafe { libc::copyfile_state_alloc() };
    let cb: extern "C" fn(c_int, c_int, copyfile_state_t, *const c_char, *const c_char, *mut c_void) -> c_int = chunk;
    // SAFETY: NUL-terminated paths, and a callback whose data outlives the call.
    let (ok, err) = unsafe {
        libc::copyfile_state_set(state, libc::COPYFILE_STATE_STATUS_CB as u32, cb as *const c_void);
        libc::copyfile_state_set(state, libc::COPYFILE_STATE_STATUS_CTX as u32, (&raw mut sent).cast());
        let ok = libc::copyfile(from.as_ptr(), into.as_ptr(), state, libc::COPYFILE_CLONE);
        let err = std::io::Error::last_os_error();
        libc::copyfile_state_free(state);
        (ok, err)
    };
    *added += sent.bytes;
    if ok == 0 {
        // A clone reports no chunks.
        let rem = len.saturating_sub(sent.bytes);
        prog.add_bytes(rem);
        *added += rem;
        keep_date(to, mtime);
        return Ok(());
    }
    // The name taken by another file: that one stays.
    if err.kind() == std::io::ErrorKind::AlreadyExists {
        return Err(err);
    }
    let _ = std::fs::remove_file(to);
    Err(if aborted() { std::io::ErrorKind::Interrupted.into() } else { err })
}

/// One file, in chunks the kernel copies itself where it can (a clone on Btrfs or XFS), reporting
/// each and stopping, with the partial file removed, on Cancelar or `stop`. A name taken
/// meanwhile fails, as on Windows. Its permissions and date come along: the copy would otherwise
/// be dated now and read as newer than what it was copied from.
#[cfg(all(unix, not(target_os = "macos")))]
fn copy_bytes(src: &Path, to: &Path, _known_size: Option<u64>, prog: &Progress, stop: Option<&AtomicBool>, added: &mut u64) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::fs::PermissionsExt;
    let from = std::fs::File::open(src)?;
    let meta = from.metadata()?;
    let into = std::fs::File::options().write(true).create_new(true).mode(meta.permissions().mode()).open(to)?;
    let res = copy_whole(&from, &into, &meta, prog, stop, added);
    if res.is_err() {
        drop(into);
        let _ = std::fs::remove_file(to);
    }
    res
}

/// A new file whose bytes go to one with no name, which takes `to`'s only once whole: the
/// system discards it if the app closes mid-way. It costs some 5 microseconds a file, a third
/// of a part file. `None` where the disk has no such files (FAT, some network folders).
#[cfg(target_os = "linux")]
fn copy_unnamed(src: &Path, to: &Path, prog: &Progress, stop: Option<&AtomicBool>) -> Option<std::io::Result<()>> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let from = std::fs::File::open(src).ok()?;
    let meta = from.metadata().ok()?;
    let into = std::fs::File::options().write(true).custom_flags(libc::O_TMPFILE).mode(meta.permissions().mode()).open(to.parent()?).ok()?;
    let name = std::ffi::CString::new(to.as_os_str().as_bytes()).ok()?;
    let unnamed = std::ffi::CString::new(format!("/proc/self/fd/{}", into.as_raw_fd())).ok()?;
    let mut added = 0u64;
    if let Err(e) = copy_whole(&from, &into, &meta, prog, stop, &mut added) {
        return Some(Err(e));
    }
    // SAFETY: two NUL-terminated paths, alive for the call.
    if unsafe { libc::linkat(libc::AT_FDCWD, unnamed.as_ptr(), libc::AT_FDCWD, name.as_ptr(), libc::AT_SYMLINK_FOLLOW) } == 0 {
        return Some(Ok(()));
    }
    let e = std::io::Error::last_os_error();
    if e.kind() == std::io::ErrorKind::AlreadyExists {
        return Some(Err(e));
    }
    prog.sub_bytes(added);
    None
}

/// The bytes of `from` into the new file `into`, then its permissions and date.
#[cfg(all(unix, not(target_os = "macos")))]
fn copy_whole(from: &std::fs::File, into: &std::fs::File, meta: &std::fs::Metadata, prog: &Progress, stop: Option<&AtomicBool>, added: &mut u64) -> std::io::Result<()> {
    copy_chunks(from, into, meta.len(), prog, stop, added)?;
    let _ = into.set_permissions(meta.permissions());
    if let Ok(at) = meta.modified() {
        let _ = into.set_modified(at);
    }
    Ok(())
}

/// The bytes of `from` onto the end of `into`, a chunk at a time, Cancelar and `stop` checked
/// between them.
#[cfg(all(unix, not(target_os = "macos")))]
fn copy_chunks(from: &std::fs::File, into: &std::fs::File, len: u64, prog: &Progress, stop_flag: Option<&AtomicBool>, added: &mut u64) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let stop = || {
        if !prog.wait_if_paused_unless(|| stop_flag.is_some_and(|s| s.load(Ordering::Relaxed))) {
            Err(std::io::Error::from(std::io::ErrorKind::Interrupted))
        } else {
            Ok(())
        }
    };
    // The kernel copies by itself where it can: within one file system (a clone on Btrfs or
    // XFS), else from its cache to another one, as the system's own copy does.
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let (src, dst) = (from.as_raw_fd(), into.as_raw_fd());
        // On Btrfs/XFS/OCFS2, `FICLONE` clones the entire file in one syscall instead of 8 MiB
        // `copy_file_range` loops. Unsupported filesystems return EXDEV/EOPNOTSUPP/EINVAL and fall
        // straight through to `copy_file_range`.
        if len > 0 {
            stop()?;
            // `_IOW(0x94, 9, int)` from `linux/fs.h`.
            const FICLONE: libc::c_ulong = 0x4004_9409;
            // SAFETY: two open regular file descriptors; `FICLONE` takes `src` fd as value.
            if unsafe { libc::ioctl(dst, FICLONE as _, src) } == 0 {
                prog.add_bytes(len);
                *added += len;
                return Ok(());
            }
        }
        let mut sent = 0u64;
        for within in [true, false] {
            loop {
                stop()?;
                // SAFETY: two open files; no offsets given, so each one's own position moves.
                let n = unsafe {
                    if within {
                        libc::copy_file_range(src, std::ptr::null_mut(), dst, std::ptr::null_mut(), 8 << 20, 0)
                    } else {
                        libc::sendfile(dst, src, std::ptr::null_mut(), 8 << 20)
                    }
                };
                if n > 0 {
                    prog.add_bytes(n as u64);
                    *added += n as u64;
                    sent += n as u64;
                    continue;
                }
                if n == 0 && sent > 0 {
                    return Ok(());
                }
                // Nothing copied yet: an empty file, or a place this way can't serve (another
                // kind of disk, a network folder), which the next way, or reading and writing,
                // serves.
                if n == 0 {
                    break;
                }
                let e = std::io::Error::last_os_error();
                match e.raw_os_error() {
                    Some(libc::EINTR) => {}
                    Some(libc::ENOSYS | libc::EXDEV | libc::EOPNOTSUPP | libc::EINVAL | libc::EPERM | libc::EBADF) if sent == 0 => break,
                    _ => return Err(e),
                }
            }
        }
    }
    let mut buf = vec![0u8; len.clamp(1, 1 << 20) as usize];
    let (mut from, mut into) = (from, into);
    loop {
        stop()?;
        let n = match from.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        into.write_all(&buf[..n])?;
        prog.add_bytes(n as u64);
        *added += n as u64;
    }
}

/// Gives the file at `path` the modification time `at`, when there is one. A place that keeps
/// no dates (some network folders) leaves the file as it is. Elsewhere than on Windows a date
/// is set through a file opened only to read, which a read-only copy allows its owner.
#[cfg_attr(windows, allow(dead_code))]
pub fn keep_date(path: &Path, at: Option<std::time::SystemTime>) {
    if let Some(at) = at
        && let Ok(file) = std::fs::File::options().read(!cfg!(windows)).write(cfg!(windows)).open(path)
    {
        let _ = file.set_modified(at);
    }
}
