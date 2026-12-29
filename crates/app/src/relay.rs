//! Copying where neither end is the computer: within one server, between two servers, between
//! a server and Google Drive, and between two Google Drive accounts.
//!
//! Between servers the bytes go straight through: one connection downloads into a small pipe
//! while another uploads from it, nothing written to the disk. A WebDAV server copies within
//! itself on its own (COPY). A server allowed only one connection relays through a temporary
//! file instead. Google Drive takes and gives files on disk, so a copy to or from it passes
//! through a temporary file, a file at a time, deleted as soon as it's sent.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

use openexplorer_gdrive::{Drive, DriveFile};
use openexplorer_i18n::{t, tr};
use openexplorer_remote::{Conn, Item, Protocol, Server, store};

use crate::actions::{Turn, drive_folder};
use crate::conflict::{Decision, FileInfo, Resolver};
use crate::model::{Entry, Location, Space, shown};
use crate::ops::{CANCELLED, Progress};
use crate::servers::{child, end, free_name, measure, path_of, pin_all, target, with};
use crate::transfers::{self, End, Op};
use crate::{Msg, State, background, catch_panic, drive_task};

/// How deep a copy goes into folders (links followed): a link back up would go round forever.
const DEEPEST: usize = 64;

// ---------------------------------------------------------------------------------------------
// A pipe between a download and an upload

const MAX_RECYCLED_CHUNK: usize = 4 << 20;

struct PipeIn {
    tx: SyncSender<Result<Vec<u8>, String>>,
    free: Receiver<Vec<u8>>,
}

impl PipeIn {
    fn send_err(&self, err: String) {
        let _ = self.tx.send(Err(err));
    }
}

impl Write for PipeIn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut chunk = self.free.try_recv().unwrap_or_else(|_| Vec::with_capacity(buf.len()));
        chunk.clear();
        chunk.extend_from_slice(buf);
        self.tx.send(Ok(chunk)).map_err(|_| io::Error::other(t!("relay.the_transfer_stopped")))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct PipeOut {
    rx: Receiver<Result<Vec<u8>, String>>,
    free: SyncSender<Vec<u8>>,
    chunk: Vec<u8>,
    at: usize,
}

impl Read for PipeOut {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.at == self.chunk.len() {
            if self.chunk.capacity() > 0 && self.chunk.capacity() <= MAX_RECYCLED_CHUNK {
                let recycled = std::mem::take(&mut self.chunk);
                let _ = self.free.try_send(recycled);
            }
            match self.rx.recv() {
                Ok(Ok(chunk)) => (self.chunk, self.at) = (chunk, 0),
                // The download failed: an error, never the end of the file, so the upload
                // doesn't keep half of it as if it were whole.
                Ok(Err(e)) => return Err(io::Error::other(e)),
                Err(_) => return Ok(0),
            }
        }
        let n = buf.len().min(self.chunk.len() - self.at);
        buf[..n].copy_from_slice(&self.chunk[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

fn pipe(cap: usize) -> (PipeIn, PipeOut) {
    let (tx, rx) = sync_channel(cap);
    let (free_tx, free_rx) = sync_channel(cap + 2);
    (PipeIn { tx, free: free_rx }, PipeOut { rx, free: free_tx, chunk: Vec::new(), at: 0 })
}

// ---------------------------------------------------------------------------------------------
// Between servers, or within one

/// The connections a copy between servers works with: one at each end, or a single one to a
/// server that allows no more, through which each file is relayed by a temporary file.
enum Ends<'a> {
    Two(&'a mut dyn Conn, &'a mut dyn Conn),
    One(&'a mut dyn Conn),
}

impl Ends<'_> {
    fn src(&mut self) -> &mut dyn Conn {
        match self {
            Ends::Two(a, _) => *a,
            Ends::One(c) => *c,
        }
    }

    fn dst(&mut self) -> &mut dyn Conn {
        match self {
            Ends::Two(_, b) => *b,
            Ends::One(c) => *c,
        }
    }

    /// One file, `len` bytes, from `from` at the source to `to` at the destination. Progress
    /// counts the bytes arriving. What a failure leaves at `to` is the caller's to take away:
    /// it may be the file being replaced.
    fn file(&mut self, from: &str, to: &str, len: u64, p: &Progress) -> Result<(), String> {
        match self {
            Ends::Two(a, b) => stream(&mut **a, from, &mut **b, to, len, p),
            Ends::One(c) => relay(&mut **c, from, to, len, p),
        }
    }
}

/// Downloads on `a` while uploading on `b`, through a pipe of a few chunks.
/// Only the upload side waits on pause: the bounded pipe backpressures `a.download` naturally,
/// and if the upload cancels or errors, `drop(out)` ends `reading` cleanly without hanging.
fn stream(a: &mut dyn Conn, from: &str, b: &mut dyn Conn, to: &str, len: u64, p: &Progress) -> Result<(), String> {
    let (mut pipe, mut out) = pipe(8);
    std::thread::scope(|scope| {
        let reading = scope.spawn(move || {
            let got = a.download(from, &mut pipe, &mut |_| !p.cancelled());
            if let Err(e) = &got {
                pipe.send_err(e.clone());
            }
            got
        });
        let mut last = 0;
        let sent = b.upload(to, &mut out, len, &mut |n| {
            p.reached(&mut last, n);
            p.wait_if_paused()
        });
        // The upload stopping closes the pipe, which stops the download.
        drop(out);
        let got = reading.join().unwrap_or_else(|_| Err(t!("relay.reading_from_the_source_server").into()));
        match (got, sent) {
            _ if p.cancelled() => Err(CANCELLED.into()),
            (Err(e), _) => Err(e),
            (_, Err(e)) => Err(e),
            (Ok(()), Ok(())) => Ok(()),
        }
    })
}

/// A file within a server that allows one connection: down to a temporary file, then up.
fn relay(c: &mut dyn Conn, from: &str, to: &str, len: u64, p: &Progress) -> Result<(), String> {
    let tmp = Temp::new()?;
    let mut file = std::fs::File::create(&tmp.0).map_err(|e| tr!("relay.couldnt_create_the_temporary_file", error = e))?;
    // The bar counts both ways (its size is twice the file's): down, then up.
    let mut last = 0;
    c.download(from, &mut file, &mut |n| {
        p.reached(&mut last, n);
        p.wait_if_paused()
    })
    .map_err(|e| if p.cancelled() { CANCELLED.into() } else { e })?;
    drop(file);
    let mut file = std::fs::File::open(&tmp.0).map_err(|e| tr!("relay.couldnt_read_the_temporary_file", error = e))?;
    let mut last = 0;
    c.upload(to, &mut file, len, &mut |n| {
        p.reached(&mut last, n);
        p.wait_if_paused()
    })
    .map_err(|e| if p.cancelled() { CANCELLED.into() } else { e })
}

fn child_place(place: &str, name: &str) -> String {
    let s = shown(name);
    if place.is_empty() { s } else { format!("{place}{}{s}", crate::model::SHOWN_SEP) }
}

fn wait_all_paused(batch: &transfers::Batch, ticket: &crate::work::SlotTicket) {
    if !batch.all_stopped() && batch.rows().iter().all(|p| p.over() || p.cancelled() || p.is_paused()) {
        let _yield = ticket.pause_yield();
        while !batch.all_stopped() && batch.rows().iter().all(|p| p.over() || p.cancelled() || p.is_paused()) {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

/// Retries a single-file relay step across pauses when `idempotent`, releasing `ticket`'s slot
/// while paused and rewinding any bytes added during the aborted attempt using the same
/// `pause_epoch` snapshot so progress never double-counts.
fn retry_file(p: &Progress, ticket: &crate::work::SlotTicket, idempotent: bool, mut f: impl FnMut() -> Result<(), String>) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    let before = p.bytes.load(Ordering::Relaxed);
    loop {
        let Some(_slot) = ticket.acquire_or_wait(p, || p.cancelled()) else {
            return Err(CANCELLED.into());
        };
        let epoch = p.pause_epoch();
        let res = f();
        drop(_slot);
        match res {
            Ok(()) => return Ok(()),
            Err(_) if p.cancelled() => return Err(CANCELLED.into()),
            Err(_) if idempotent && (p.is_paused() || p.pause_epoch() != epoch) => {
                let now = p.bytes.load(Ordering::Relaxed);
                p.sub_bytes(now.saturating_sub(before));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Downloads a single Drive item to `tmp`, aborting cleanly on pause so the relay slot is
/// released and retrying once resumed.
fn drive_download_phase(d: &Drive, f: &DriveFile, tmp: &std::path::Path, p: &Progress, ticket: &crate::work::SlotTicket) -> Result<u64, String> {
    let mut len = 0u64;
    retry_file(p, ticket, true, || {
        let mut last = 0;
        len = d
            .download(f, tmp, false, &mut |n| {
                p.reached(&mut last, n);
                !p.cancelled() && !p.is_paused()
            })
            .map_err(|e| if p.cancelled() { CANCELLED.into() } else { e })?;
        Ok(())
    })?;
    Ok(len)
}

/// Uploads `tmp` to Drive with no server connection leased; non-idempotent new files block in
/// `wait_if_paused()` instead of aborting so a lost response can never create a duplicate.
fn drive_upload_phase(d: &Drive, tmp: &std::path::Path, parent: &str, name: &str, replace: Option<&str>, p: &Progress, ticket: &crate::work::SlotTicket) -> Result<(), String> {
    let idempotent = replace.is_some();
    retry_file(p, ticket, idempotent, || {
        let mut last = 0;
        let mut sent = |n: u64| {
            p.reached(&mut last, n);
            if idempotent { !p.cancelled() && !p.is_paused() } else { p.wait_if_paused() }
        };
        let uploaded = match replace {
            Some(id) => d.upload_version(id, tmp, &mut sent),
            None => d.upload(tmp, parent, name, &mut sent),
        };
        uploaded.map(|_| ()).map_err(|e| if p.cancelled() { CANCELLED.into() } else { e })
    })
}

/// A file or a folder and all it holds, from `from` to `to`, `depth` folders down.
/// When `merge` is true, `to` already exists on the destination server and its contents are
/// merged with conflict prompts via `resolver`. On a failure a new file inside the folder is
/// taken away and a newly created folder is removed only if nothing finished inside it.
#[allow(clippy::too_many_arguments)]
fn copy_tree(
    ends: &mut Ends,
    src_server: &Server,
    dst_server: &Server,
    from: &str,
    to: &str,
    is_dir: bool,
    len: u64,
    merge: bool,
    src_place: &str,
    dst_place: &str,
    resolver: Option<&Resolver>,
    kept: &mut bool,
    wrote: &mut bool,
    p: &Progress,
    depth: usize,
) -> Result<(), String> {
    if !p.wait_if_paused() {
        return Err(CANCELLED.into());
    }
    if !is_dir {
        ends.file(from, to, len, p)?;
        *wrote = true;
        return Ok(());
    }
    if depth > DEEPEST {
        return Err(tr!("relay.from_too_many_folders_inside", from));
    }
    let existing: HashMap<String, Item> = if merge {
        ends.dst().list(to)?.into_iter().map(|i| (i.name.to_lowercase(), i)).collect()
    } else {
        ends.dst().mkdir(to)?;
        HashMap::new()
    };
    let mut taken: HashSet<String> = existing.keys().cloned().collect();
    let mut child_wrote = false;
    let listed = ends.src().list(from);
    let filled = listed.and_then(|items| {
        for it in items {
            if !p.wait_if_paused() {
                return Err(CANCELLED.into());
            }
            let key = it.name.to_lowercase();
            let (dst_name, child_merge) = match existing.get(&key) {
                None => {
                    let chosen = if taken.contains(&key) { free_name(&it.name, it.is_dir, &taken) } else { it.name.clone() };
                    taken.insert(chosen.to_lowercase());
                    (chosen, false)
                }
                Some(ex) if it.is_dir && ex.is_dir => (ex.name.clone(), true),
                Some(ex) => match resolver {
                    Some(res) => {
                        let renamed = free_name(&it.name, it.is_dir, &taken);
                        let src_ref = (!it.is_dir).then(|| crate::compare::CompareRef::Server {
                            server: Box::new(src_server.clone()),
                            path: child(from, &it.name),
                        });
                        let dst_ref = (!ex.is_dir).then(|| crate::compare::CompareRef::Server {
                            server: Box::new(dst_server.clone()),
                            path: child(to, &ex.name),
                        });
                        match res.resolve_with_refs(FileInfo::remote(&it, src_place.to_string()), FileInfo::remote(ex, dst_place.to_string()), src_ref, dst_ref, renamed, || p.cancelled()) {
                            Decision::Cancel => return Err(CANCELLED.into()),
                            Decision::Skip => {
                                *kept = true;
                                p.unsize(it.size.unwrap_or(0));
                                continue;
                            }
                            Decision::Replace if !it.is_dir && !ex.is_dir => (ex.name.clone(), false),
                            Decision::KeepBoth | Decision::Replace => {
                                let free = free_name(&it.name, it.is_dir, &taken);
                                taken.insert(free.to_lowercase());
                                (free, false)
                            }
                        }
                    }
                    None => {
                        let free = free_name(&it.name, it.is_dir, &taken);
                        taken.insert(free.to_lowercase());
                        (free, false)
                    }
                },
            };
            let next_src = if it.is_dir { child_place(src_place, &it.name) } else { src_place.to_string() };
            let next_dst = if it.is_dir { child_place(dst_place, &dst_name) } else { dst_place.to_string() };
            let target = child(to, &dst_name);
            let done = copy_tree(
                ends,
                src_server,
                dst_server,
                &child(from, &it.name),
                &target,
                it.is_dir,
                it.size.unwrap_or(0),
                child_merge,
                &next_src,
                &next_dst,
                resolver,
                kept,
                &mut child_wrote,
                p,
                depth + 1,
            );
            if done.is_err() && !it.is_dir && !existing.contains_key(&dst_name.to_lowercase()) {
                let _ = ends.dst().remove_file(&target);
            }
            done?;
        }
        Ok(())
    });
    if child_wrote {
        *wrote = true;
    }
    if filled.is_err() && !merge && !child_wrote && ends.dst().list(to).is_ok_and(|items| items.is_empty()) {
        let _ = ends.dst().remove_dir(to);
    }
    filled
}

/// Whether folder `path` of server `a`, copied into folder `dir` of server `b`, would go into
/// itself: `dir` in it, on the same server, or `b` an encrypted folder kept in it.
fn into_itself(a: &Server, b: &Server, path: &str, dir: &str) -> bool {
    let inside = |at: &str| at == path || at.starts_with(&format!("{path}/"));
    (a.id == b.id && inside(dir)) || (b.protocol == Protocol::Crypt && b.base_id == a.id && inside(&a.path(&b.base_path)))
}

/// Copies (or with `cut` moves) `items` of the server location `from` into the server folder
/// `to` shows: on another server, or a copy within the same one. A row each in the queue.
pub fn between_servers(s: &mut State, from: &Location, items: Vec<Entry>, to: &Location, cut: bool, reload: Vec<Location>) {
    let (Location::Server { server: a, .. }, Some((b, dir))) = (from, target(to)) else { return };
    let from_dir = target(from).map(|(_, d)| d).unwrap_or_default();
    let (a, b) = ((**a).clone(), b.clone());
    let paths: Vec<String> = items.iter().filter_map(|e| path_of(from, e)).collect();
    let op = if cut { Op::Move } else { Op::Copy };
    let batch = transfers::queue(&mut s.transfers, s.waker.clone(), op, items.iter().map(|e| (end(from, Some(&e.name)), end(to, None))));
    let same_folder_copy = a.id == b.id && !cut && from_dir == dir;
    let may_have_more = items.len() > 1 || items.iter().any(|e| e.is_dir);
    let resolver = (!same_folder_copy).then(|| crate::actions::make_resolver(s, op, may_have_more, &batch));
    let src_place = end(from, None).text;
    let dst_place = end(to, None).text;
    let pool = s.servers.pool.clone();
    let finish_guard = cut.then(|| {
        let (batch_done, guard) = transfers::FinishGuard::pair();
        transfers::track_moving(&mut s.moving, &mut s.moving_version, from, items.iter().map(|e| e.id.clone()), batch.rows(), Some(batch_done));
        guard
    });
    let ticket = s.transfer_lanes.relay.register();
    background(s, move |emit| {
        let result = catch_panic(t!("relay.copy_between_servers"), || {
            let _finish_guard = finish_guard;
            wait_all_paused(&batch, &ticket);
            let Some(setup_slot) = ticket.acquire_unless(|| batch.all_stopped()) else {
                return batch.summary();
            };
            let same = a.id == b.id;
            // A server allowing a single connection relays each file through the disk, which
            // the bar counts twice: down, then up.
            let one = same && a.limit() < 2;
            // Each item as it is now, whatever Recortar does to the others meanwhile; and how
            // many copies within the server go in one batch (Dropbox's), else one at a time.
            let (pinned, most) = with(&pool, &a, |c| {
                for ((p, e), path) in batch.rows().iter().zip(&items).zip(&paths) {
                    let size = if e.is_dir { measure(c, path, &|| p.cancelled()) } else { e.size.unwrap_or(0) };
                    p.size(if one { size * 2 } else { size });
                }
                Ok((pin_all(c, &paths), c.batches().0))
            })?;
            let most = if same && !cut && !one { most.max(1) } else { 1 };
            let existing: HashMap<String, Item> = with(&pool, &b, |c| c.list(&dir))?.into_iter().map(|i| (i.name.to_lowercase(), i)).collect();
            drop(setup_slot);
            let mut taken: HashSet<String> = existing.keys().cloned().collect();
            let (secret_a, secret_b) = (|| store::secret(&a.id), || store::secret(&b.id));
            enum Place {
                Go { to: String, merge: bool, replace: bool },
                Skip,
                Cancel,
            }
            // Where the copy lands, its name resolved against `dir`; or why it can't be.
            let mut place = |i: usize, p: &Progress| -> Result<Place, String> {
                let (e, path) = (&items[i], &paths[i]);
                if e.is_dir && into_itself(&a, &b, path, &dir) {
                    return Err(tr!("common.cant_copy_the_folder_name", name = e.name));
                }
                let Some(res) = &resolver else {
                    let name = free_name(&e.name, e.is_dir, &taken);
                    taken.insert(name.to_lowercase());
                    return Ok(Place::Go { to: child(&dir, &name), merge: false, replace: false });
                };
                let key = e.name.to_lowercase();
                let Some(ex) = existing.get(&key) else {
                    let chosen = if taken.contains(&key) { free_name(&e.name, e.is_dir, &taken) } else { e.name.clone() };
                    taken.insert(chosen.to_lowercase());
                    return Ok(Place::Go { to: child(&dir, &chosen), merge: false, replace: false });
                };
                if e.is_dir && ex.is_dir {
                    return Ok(Place::Go { to: child(&dir, &ex.name), merge: true, replace: false });
                }
                let renamed = free_name(&e.name, e.is_dir, &taken);
                let src_ref = (!e.is_dir).then(|| crate::compare::CompareRef::Server {
                    server: Box::new(a.clone()),
                    path: path.clone(),
                });
                let dst_ref = (!ex.is_dir).then(|| crate::compare::CompareRef::Server {
                    server: Box::new(b.clone()),
                    path: child(&dir, &ex.name),
                });
                match res.resolve_with_refs(FileInfo::entry(e, src_place.clone()), FileInfo::remote(ex, dst_place.clone()), src_ref, dst_ref, renamed, || p.cancelled()) {
                    Decision::Cancel => Ok(Place::Cancel),
                    Decision::Skip => Ok(Place::Skip),
                    Decision::Replace if !e.is_dir && !ex.is_dir => Ok(Place::Go { to: child(&dir, &ex.name), merge: false, replace: true }),
                    Decision::KeepBoth | Decision::Replace => {
                        let free = free_name(&e.name, e.is_dir, &taken);
                        taken.insert(free.to_lowercase());
                        Ok(Place::Go { to: child(&dir, &free), merge: false, replace: false })
                    }
                }
            };
            // One item: on the server's side, or down and up again.
            let each = |i: usize, p: &Progress, to: String, merge: bool, replace: bool| -> Result<(), String> {
                let (e, at) = (&items[i], &pinned[i]);
                let size = if e.is_dir { 0 } else { e.size.unwrap_or(0) };
                let child_src = if e.is_dir { child_place(&src_place, &e.name) } else { src_place.clone() };
                let child_dst = if e.is_dir { child_place(&dst_place, to.rsplit('/').next().unwrap_or(&e.name)) } else { dst_place.clone() };
                let mut kept = false;
                let mut wrote = false;
                if one {
                    if e.is_dir {
                        let Some(_slot) = ticket.acquire_or_wait(p, || p.cancelled()) else {
                            return Err(CANCELLED.into());
                        };
                        let mut lease = pool.take(&a, secret_a)?;
                        let done = copy_tree(&mut Ends::One(&mut *lease), &a, &b, at, &to, true, size, merge, &child_src, &child_dst, resolver.as_ref(), &mut kept, &mut wrote, p, 0);
                        lease.done();
                        done
                    } else {
                        let tmp = Temp::new()?;
                        retry_file(p, &ticket, true, || {
                            let mut lease = pool.take(&a, secret_a)?;
                            let mut file = std::fs::File::create(&tmp.0).map_err(|err| tr!("relay.couldnt_create_the_temporary_file", error = err))?;
                            let mut last = 0;
                            let got = lease.download(at, &mut file, &mut |n| {
                                p.reached(&mut last, n);
                                !p.cancelled() && !p.is_paused()
                            });
                            lease.done();
                            got.map_err(|err| if p.cancelled() { CANCELLED.into() } else { err })
                        })?;
                        retry_file(p, &ticket, b.protocol.by_path(), || {
                            let mut lease = pool.take(&a, secret_a)?;
                            let mut file = std::fs::File::open(&tmp.0).map_err(|err| tr!("relay.couldnt_read_the_temporary_file", error = err))?;
                            let mut last = 0;
                            let sent = lease.upload(&to, &mut file, size, &mut |n| {
                                p.reached(&mut last, n);
                                p.wait_if_paused()
                            });
                            if sent.is_err() && !merge && !replace {
                                let _ = lease.remove(&to, false);
                            }
                            lease.done();
                            sent.map_err(|err| if p.cancelled() { CANCELLED.into() } else { err })
                        })
                    }
                } else {
                    let mut run_two = || {
                        kept = false;
                        wrote = false;
                        let (mut la, mut lb) = pool.take_two((&a, &secret_a), (&b, &secret_b))?;
                        // Within one WebDAV server, the server copies by itself (when not merging/replacing).
                        let done = match same && !cut && !merge && !replace {
                            true => match la.copy(at, &to) {
                                Ok(true) => {
                                    p.add_bytes(p.total.load(std::sync::atomic::Ordering::Relaxed));
                                    Ok(())
                                }
                                Ok(false) => copy_tree(&mut Ends::Two(&mut *la, &mut *lb), &a, &b, at, &to, e.is_dir, size, merge, &child_src, &child_dst, resolver.as_ref(), &mut kept, &mut wrote, p, 0),
                                Err(e) => Err(e),
                            },
                            false => copy_tree(&mut Ends::Two(&mut *la, &mut *lb), &a, &b, at, &to, e.is_dir, size, merge, &child_src, &child_dst, resolver.as_ref(), &mut kept, &mut wrote, p, 0),
                        };
                        if done.is_err() && !e.is_dir && !merge && !replace {
                            let _ = lb.remove(&to, false);
                        }
                        la.done();
                        lb.done();
                        done
                    };
                    let done = if e.is_dir {
                        let Some(_slot) = ticket.acquire_or_wait(p, || p.cancelled()) else {
                            return Err(CANCELLED.into());
                        };
                        run_two()
                    } else {
                        retry_file(p, &ticket, b.protocol.by_path(), run_two)
                    };
                    // Recortar: the original goes once all of it arrived without skipped items.
                    done.and_then(|_| {
                        if cut && !kept {
                            let mut la = pool.take(&a, secret_a)?;
                            let removed = la.remove(at, e.is_dir);
                            la.done();
                            removed
                        } else {
                            Ok(())
                        }
                    })
                }
            };
            let next = std::sync::atomic::AtomicUsize::new(0);
            let mut deferred: std::collections::VecDeque<(usize, &Progress)> = std::collections::VecDeque::new();
            let mut more = true;
            while more || !deferred.is_empty() {
                let mut rows = Vec::new();
                while rows.len() < most {
                    let next_item = if let Some(pos) = deferred.iter().position(|(_, p)| !p.is_paused()) {
                        let (i, p) = deferred.remove(pos).unwrap();
                        if p.cancelled() || !p.begin() {
                            p.end(Err(CANCELLED.into()));
                            continue;
                        }
                        Some((i, p))
                    } else if more {
                        match batch.try_next_unpaused(&next) {
                            Some(transfers::NextRow::Ready(i, p)) => Some((i, p)),
                            Some(transfers::NextRow::Paused(i, p)) => {
                                deferred.push_back((i, p));
                                continue;
                            }
                            None => {
                                more = false;
                                None
                            }
                        }
                    } else {
                        None
                    };
                    let Some((i, p)) = next_item else { break };
                    match place(i, p) {
                        Ok(Place::Go { to, merge, replace }) => rows.push((i, p, to, merge, replace)),
                        Ok(Place::Skip) => p.skip(),
                        Ok(Place::Cancel) => p.end(Err(CANCELLED.into())),
                        Err(e) => p.end(Err(e)),
                    }
                }
                if rows.is_empty() {
                    deferred.retain(|(_, p)| {
                        if p.cancelled() {
                            p.end(Err(CANCELLED.into()));
                            false
                        } else {
                            true
                        }
                    });
                    if !more && !deferred.is_empty() {
                        let _yield = ticket.pause_yield();
                        while deferred.iter().all(|(_, p)| p.is_paused() && !p.cancelled()) {
                            std::thread::sleep(std::time::Duration::from_millis(50));
                        }
                    }
                    continue;
                }
                let batchable = rows.len() > 1 && rows.iter().all(|(_, _, _, merge, replace)| !merge && !replace);
                match rows.len() {
                    0 => {}
                    _ if !batchable => {
                        for (i, p, to, merge, replace) in rows {
                            p.end(each(i, p, to, merge, replace));
                        }
                    }
                    // Copies within one server that has a batch for them, together.
                    _ => {
                        let Some(_slot) = ticket.acquire_unless(|| batch.all_stopped()) else {
                            for (_, p, ..) in rows {
                                p.end(Err(CANCELLED.into()));
                            }
                            continue;
                        };
                        let copies: Vec<(String, String)> = rows.iter().map(|(i, _, to, ..)| (pinned[*i].clone(), to.clone())).collect();
                        let copied = match pool.take(&a, secret_a) {
                            Ok(mut lease) => {
                                let r = lease.copy_many(&copies);
                                lease.done();
                                r
                            }
                            Err(e) => vec![Err(e); copies.len()],
                        };
                        drop(_slot);
                        for ((i, p, to, merge, replace), r) in rows.into_iter().zip(copied) {
                            p.end(match r {
                                Ok(true) => {
                                    p.add_bytes(p.total.load(std::sync::atomic::Ordering::Relaxed));
                                    Ok(())
                                }
                                Ok(false) => each(i, p, to, merge, replace),
                                Err(e) => Err(e),
                            });
                        }
                    }
                }
            }
            batch.summary()
        });
        emit(Msg::Done { reload, result });
    });
}

// ---------------------------------------------------------------------------------------------
// Between a server and Google Drive

/// A temporary file, deleted when dropped.
struct Temp(PathBuf);

impl Temp {
    fn new() -> Result<Temp, String> {
        let dir = std::env::temp_dir().join("OpenExplorer-copiar");
        std::fs::create_dir_all(&dir).map_err(|e| tr!("common.couldnt_create_the_temporary_folder", error = e))?;
        // A number of its own for each, so jobs running at once never share one.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Temp(dir.join(format!("{:x}-{n:x}", std::process::id()))))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The shared drive a Drive location is in, which listing its folders needs.
fn shared_drive(loc: &Location) -> Option<String> {
    match loc {
        Location::Drive { space: Space::Shared { id, .. }, .. } => Some(id.clone()),
        _ => None,
    }
}

/// What a Drive folder holds, all its pages.
fn drive_list(d: &Drive, folder: &str, shared: Option<&str>) -> Result<Vec<DriveFile>, String> {
    let mut out = Vec::new();
    d.list(folder, shared, |page, _| {
        out.extend(page);
        true
    })?;
    Ok(out)
}

/// Copies (or with `cut` moves) `items` of the server location `from` into the Drive folder
/// `to` shows, each file through a temporary one.
pub fn server_to_drive(s: &mut State, from: &Location, items: Vec<Entry>, to: &Location, cut: bool, reload: Vec<Location>) {
    let (Location::Server { server, .. }, Some((email, parent))) = (from, drive_folder(to)) else { return };
    let server = (**server).clone();
    let shared = shared_drive(to);
    let paths: Vec<String> = items.iter().filter_map(|e| path_of(from, e)).collect();
    let op = if cut { Op::Move } else { Op::Copy };
    let batch = transfers::queue(&mut s.transfers, s.waker.clone(), op, items.iter().map(|e| (end(from, Some(&e.name)), End::drive(to, None))));
    let may_have_more = items.len() > 1 || items.iter().any(|e| e.is_dir);
    let resolver = crate::actions::make_resolver(s, op, may_have_more, &batch);
    let src_place = end(from, None).text;
    let dst_place = End::drive(to, None).text;
    let pool = s.servers.pool.clone();
    let dst_email = email.clone();
    let finish_guard = cut.then(|| {
        let (batch_done, guard) = transfers::FinishGuard::pair();
        transfers::track_moving(&mut s.moving, &mut s.moving_version, from, items.iter().map(|e| e.id.clone()), batch.rows(), Some(batch_done));
        guard
    });
    let ticket = s.transfer_lanes.relay.register();
    let work = move |d: &Drive| {
        let _finish_guard = finish_guard;
        wait_all_paused(&batch, &ticket);
        let Some(setup_slot) = ticket.acquire_unless(|| batch.all_stopped()) else {
            return batch.summary();
        };
        let (existing, mut taken, paths) = with(&pool, &server, |c| {
            // Down and then up: the bar counts the bytes twice.
            for ((p, e), path) in batch.rows().iter().zip(&items).zip(&paths) {
                p.size(2 * if e.is_dir { measure(c, path, &|| p.cancelled()) } else { e.size.unwrap_or(0) });
            }
            let mut existing: HashMap<String, DriveFile> = HashMap::new();
            let mut taken = HashSet::new();
            for f in drive_list(d, &parent, shared.as_deref())? {
                taken.insert(f.name.to_lowercase());
                existing.entry(f.name.clone()).or_insert(f);
            }
            // Each item as it is now, whatever Recortar does to the others meanwhile.
            Ok((existing, taken, pin_all(c, &paths)))
        })?;
        drop(setup_slot);
        // Single files split download/upload so neither the relay slot nor the server connection
        // is pinned while paused or uploading to Drive.
        batch.run_yielded(&ticket, |i, p| {
            let e = &items[i];
            let (name, into, replace) = match existing.get(&e.name) {
                None => {
                    let chosen = if taken.contains(&e.name.to_lowercase()) { free_name(&e.name, e.is_dir, &taken) } else { e.name.clone() };
                    taken.insert(chosen.to_lowercase());
                    (chosen, None, None)
                }
                Some(ex) if e.is_dir && ex.is_dir => (ex.name.clone(), Some(ex.id.clone()), None),
                Some(ex) => {
                    let renamed = free_name(&e.name, e.is_dir, &taken);
                    let src_ref = (!e.is_dir).then(|| crate::compare::CompareRef::Server {
                        server: Box::new(server.clone()),
                        path: paths[i].clone(),
                    });
                    let dst_ref = (!ex.is_dir).then(|| crate::compare::CompareRef::Drive {
                        email: dst_email.clone(),
                        file: ex.clone(),
                    });
                    match resolver.resolve_with_refs(FileInfo::entry(e, src_place.clone()), FileInfo::drive(ex, dst_place.clone()), src_ref, dst_ref, renamed, || p.cancelled()) {
                        Decision::Cancel => return Err(CANCELLED.into()),
                        Decision::Skip => {
                            p.skip();
                            return Ok(());
                        }
                        Decision::Replace if !e.is_dir && !ex.is_dir && !ex.mime.starts_with("application/vnd.google-apps.") => {
                            (ex.name.clone(), None, Some(ex.id.clone()))
                        }
                        Decision::KeepBoth | Decision::Replace => {
                            let free = free_name(&e.name, e.is_dir, &taken);
                            taken.insert(free.to_lowercase());
                            (free, None, None)
                        }
                    }
                }
            };
            let mut kept = false;
            let mut wrote = false;
            let next_src = if e.is_dir { child_place(&src_place, &e.name) } else { src_place.clone() };
            let next_dst = if e.is_dir { child_place(&dst_place, &name) } else { dst_place.clone() };
            if e.is_dir {
                let Some(_slot) = ticket.acquire_or_wait(p, || p.cancelled()) else {
                    return Err(CANCELLED.into());
                };
                with(&pool, &server, |c| {
                    up(c, d, &server, &dst_email, &paths[i], true, &parent, &name, into.as_deref(), replace.as_deref(), shared.as_deref(), &next_src, &next_dst, &resolver, &mut kept, &mut wrote, p, 0)
                })?;
            } else {
                let tmp = Temp::new()?;
                retry_file(p, &ticket, true, || {
                    with(&pool, &server, |c| {
                        let mut file = std::fs::File::create(&tmp.0).map_err(|err| tr!("relay.couldnt_create_the_temporary_file", error = err))?;
                        let mut last = 0;
                        c.download(&paths[i], &mut file, &mut |n| {
                            p.reached(&mut last, n);
                            !p.cancelled() && !p.is_paused()
                        })
                        .map_err(|err| if p.cancelled() { CANCELLED.into() } else { err })
                    })
                })?;
                drive_upload_phase(d, &tmp.0, &parent, &name, replace.as_deref(), p, &ticket)?;
            }
            if cut && !kept { with(&pool, &server, |c| c.remove(&paths[i], e.is_dir)) } else { Ok(()) }
        })
    };
    drive_task(s, &email, t!("relay.copy_to_drive"), work, move |result| Msg::Done { reload, result });
}

/// A file or a folder and all it holds, from `path` on the server into Drive folder `parent`
/// as `name` (or merging into `into`, or replacing `replace`).
#[allow(clippy::too_many_arguments)]
fn up(
    c: &mut dyn Conn,
    d: &Drive,
    server: &Server,
    email: &str,
    path: &str,
    is_dir: bool,
    parent: &str,
    name: &str,
    into: Option<&str>,
    replace: Option<&str>,
    shared: Option<&str>,
    src_place: &str,
    dst_place: &str,
    resolver: &Resolver,
    kept: &mut bool,
    wrote: &mut bool,
    p: &Progress,
    depth: usize,
) -> Result<(), String> {
    if !p.wait_if_paused() {
        return Err(CANCELLED.into());
    }
    if is_dir {
        if depth > DEEPEST {
            return Err(tr!("common.path_too_many_folders_inside", path));
        }
        let (folder_id, created) = match into {
            Some(id) => (id.to_string(), false),
            None => (d.create_folder(name, parent)?.id, true),
        };
        let mut existing: HashMap<String, DriveFile> = HashMap::new();
        let mut taken = HashSet::new();
        if !created {
            for f in drive_list(d, &folder_id, shared)? {
                taken.insert(f.name.to_lowercase());
                existing.entry(f.name.clone()).or_insert(f);
            }
        }
        let mut child_wrote = false;
        let filled = c.list(path).and_then(|items| {
            items.iter().try_for_each(|it| {
                if !p.wait_if_paused() {
                    return Err(CANCELLED.into());
                }
                let at = child(path, &it.name);
                if it.is_dir && c.passed_over(&at) {
                    return Ok(());
                }
                let (child_name, child_into, child_replace) = match existing.get(&it.name) {
                    None => {
                        let chosen = if taken.contains(&it.name.to_lowercase()) { free_name(&it.name, it.is_dir, &taken) } else { it.name.clone() };
                        taken.insert(chosen.to_lowercase());
                        (chosen, None, None)
                    }
                    Some(ex) if it.is_dir && ex.is_dir => (ex.name.clone(), Some(ex.id.clone()), None),
                    Some(ex) => {
                        let renamed = free_name(&it.name, it.is_dir, &taken);
                        let src_ref = (!it.is_dir).then(|| crate::compare::CompareRef::Server {
                            server: Box::new(server.clone()),
                            path: at.clone(),
                        });
                        let dst_ref = (!ex.is_dir).then(|| crate::compare::CompareRef::Drive {
                            email: email.to_string(),
                            file: ex.clone(),
                        });
                        match resolver.resolve_with_refs(FileInfo::remote(it, src_place.to_string()), FileInfo::drive(ex, dst_place.to_string()), src_ref, dst_ref, renamed, || p.cancelled()) {
                            Decision::Cancel => return Err(CANCELLED.into()),
                            Decision::Skip => {
                                *kept = true;
                                p.unsize(2 * it.size.unwrap_or(0));
                                return Ok(());
                            }
                            Decision::Replace if !it.is_dir && !ex.is_dir && !ex.mime.starts_with("application/vnd.google-apps.") => {
                                (ex.name.clone(), None, Some(ex.id.clone()))
                            }
                            Decision::KeepBoth | Decision::Replace => {
                                let free = free_name(&it.name, it.is_dir, &taken);
                                taken.insert(free.to_lowercase());
                                (free, None, None)
                            }
                        }
                    }
                };
                let next_src = if it.is_dir { child_place(src_place, &it.name) } else { src_place.to_string() };
                let next_dst = if it.is_dir { child_place(dst_place, &child_name) } else { dst_place.to_string() };
                up(c, d, server, email, &at, it.is_dir, &folder_id, &child_name, child_into.as_deref(), child_replace.as_deref(), shared, &next_src, &next_dst, resolver, kept, &mut child_wrote, p, depth + 1)
            })
        });
        if child_wrote {
            *wrote = true;
        }
        // Keep a newly created folder once any file arrived inside it (including from another
        // client); only remove it after confirming it is empty.
        if filled.is_err() && created && !child_wrote && drive_list(d, &folder_id, shared).is_ok_and(|kids| kids.is_empty()) {
            let _ = d.trash(&folder_id);
        }
        return filled;
    }
    let tmp = Temp::new()?;
    let mut file = std::fs::File::create(&tmp.0).map_err(|e| tr!("relay.couldnt_create_the_temporary_file", error = e))?;
    let mut last = 0;
    c.download(path, &mut file, &mut |n| {
        p.reached(&mut last, n);
        p.wait_if_paused()
    })
    .map_err(|e| if p.cancelled() { CANCELLED.into() } else { e })?;
    drop(file);
    let mut last = 0;
    let mut sent = |n: u64| {
        p.reached(&mut last, n);
        p.wait_if_paused()
    };
    let uploaded = match replace {
        Some(id) => d.upload_version(id, &tmp.0, &mut sent),
        None => d.upload(&tmp.0, parent, name, &mut sent),
    };
    uploaded
        .map(|_| {
            *wrote = true;
        })
        .map_err(|e| if p.cancelled() { CANCELLED.into() } else { e })
}

/// Copies (or with `cut` moves) `items` of the Drive location `from` into the server folder `to`
/// shows, each file through a temporary one. Google's own formats (Docs, Sheets...) go as the
/// files they export to, as a download does.
pub fn drive_to_server(s: &mut State, from: &Location, items: Vec<Entry>, to: &Location, cut: bool, reload: Vec<Location>) {
    // One account after another: each sees the names the ones before took, rather than
    // writing over them.
    let groups = crate::actions::group_by_account(from, items);
    let turns = Turn::queue(groups.len());
    for ((email, group), turn) in groups.into_iter().zip(turns) {
        drive_to_server_account(s, &email, from, group, to, cut, reload.clone(), turn);
    }
}

#[allow(clippy::too_many_arguments)]
fn drive_to_server_account(s: &mut State, email: &str, from: &Location, items: Vec<Entry>, to: &Location, cut: bool, reload: Vec<Location>, turn: Turn) {
    let Some((server, dir)) = target(to) else { return };
    let (email, server) = (email.to_string(), server.clone());
    let shared = shared_drive(from);
    let files: Vec<DriveFile> = items.iter().map(crate::actions::drive_file).collect();
    let op = if cut { Op::Move } else { Op::Copy };
    let batch = transfers::queue(&mut s.transfers, s.waker.clone(), op, items.iter().map(|e| (End::drive_item(from, e), end(to, None))));
    let may_have_more = items.len() > 1 || items.iter().any(|e| e.is_dir);
    let resolver = crate::actions::make_resolver(s, op, may_have_more, &batch);
    let src_place = End::drive(from, None).text;
    let dst_place = end(to, None).text;
    let pool = s.servers.pool.clone();
    let src_email = email.clone();
    let finish_guard = cut.then(|| {
        let (batch_done, guard) = transfers::FinishGuard::pair();
        transfers::track_moving(&mut s.moving, &mut s.moving_version, from, items.iter().map(|e| e.id.clone()), batch.rows(), Some(batch_done));
        guard
    });
    let early_ticket = turn.is_first().then(|| s.transfer_lanes.relay.register());
    let lane = s.transfer_lanes.relay.clone();
    let work = move |d: &Drive| {
        let _finish_guard = finish_guard;
        // Held until the job is over, which lets the next one go.
        let turn = turn;
        if !turn.wait_unless(|| batch.all_stopped()) {
            return batch.summary();
        }
        let ticket = early_ticket.unwrap_or_else(|| lane.register());
        wait_all_paused(&batch, &ticket);
        let Some(setup_slot) = ticket.acquire_unless(|| batch.all_stopped()) else {
            return batch.summary();
        };
        let existing: HashMap<String, Item> = with(&pool, &server, |c| {
            // Down and then up: the bar counts the bytes twice. A folder's size isn't known.
            for (p, f) in batch.rows().iter().zip(&files) {
                if let (false, Some(size)) = (f.is_dir, f.size) {
                    p.size(2 * size);
                }
            }
            Ok(c.list(&dir)?.into_iter().map(|i| (i.name.to_lowercase(), i)).collect())
        })?;
        drop(setup_slot);
        let mut taken: HashSet<String> = existing.keys().cloned().collect();
        // Single files split download/upload so neither the relay slot nor the server connection
        // is pinned while paused or downloading from Drive.
        batch.run_yielded(&ticket, |i, p| {
            let f = &files[i];
            let is_dir = f.is_dir;
            if !fetchable(f) {
                return Err(tr!("relay.name_is_a_google_item", name = f.name));
            }
            let local_name = shown(&openexplorer_gdrive::download::local_name(f));
            let (name, merge, replace) = match existing.get(&local_name.to_lowercase()) {
                None => {
                    let chosen = if taken.contains(&local_name.to_lowercase()) { free_name(&local_name, is_dir, &taken) } else { local_name };
                    taken.insert(chosen.to_lowercase());
                    (chosen, false, false)
                }
                Some(ex) if is_dir && ex.is_dir => (ex.name.clone(), true, false),
                Some(ex) => {
                    let renamed = free_name(&local_name, is_dir, &taken);
                    let src_ref = (!is_dir).then(|| crate::compare::CompareRef::Drive {
                        email: src_email.clone(),
                        file: f.clone(),
                    });
                    let dst_ref = (!ex.is_dir).then(|| crate::compare::CompareRef::Server {
                        server: Box::new(server.clone()),
                        path: child(&dir, &ex.name),
                    });
                    match resolver.resolve_with_refs(FileInfo::drive(f, src_place.clone()), FileInfo::remote(ex, dst_place.clone()), src_ref, dst_ref, renamed, || p.cancelled()) {
                        Decision::Cancel => return Err(CANCELLED.into()),
                        Decision::Skip => {
                            p.skip();
                            return Ok(());
                        }
                        Decision::Replace if !is_dir && !ex.is_dir => (ex.name.clone(), false, true),
                        Decision::KeepBoth | Decision::Replace => {
                            let free = free_name(&local_name, is_dir, &taken);
                            taken.insert(free.to_lowercase());
                            (free, false, false)
                        }
                    }
                }
            };
            let target = child(&dir, &name);
            let next_src = if is_dir { child_place(&src_place, &f.name) } else { src_place.clone() };
            let next_dst = if is_dir { child_place(&dst_place, &name) } else { dst_place.clone() };
            // A shortcut's target, or an item found in a search, may sit in another shared drive.
            let item_shared = f.drive_id.as_deref().or(shared.as_deref());
            let mut wrote = false;
            let mut left_out = 0usize;
            if is_dir {
                let Some(_slot) = ticket.acquire_or_wait(p, || p.cancelled()) else {
                    return Err(CANCELLED.into());
                };
                with(&pool, &server, |c| {
                    match down(c, d, &src_email, &server, f, &target, merge, item_shared, &next_src, &next_dst, &resolver, &mut wrote, p, 0) {
                        Ok(n) => {
                            left_out = n;
                            Ok(())
                        }
                        Err(e) => Err(e),
                    }
                })?;
            } else {
                let tmp = Temp::new()?;
                let len = drive_download_phase(d, f, &tmp.0, p, &ticket)?;
                retry_file(p, &ticket, server.protocol.by_path(), || {
                    with(&pool, &server, |c| {
                        let mut file = std::fs::File::open(&tmp.0).map_err(|err| tr!("relay.couldnt_read_the_temporary_file", error = err))?;
                        let mut last = 0;
                        let sent = c.upload(&target, &mut file, len, &mut |n| {
                            p.reached(&mut last, n);
                            p.wait_if_paused()
                        });
                        if sent.is_err() && !merge && !replace {
                            let _ = c.remove(&target, false);
                        }
                        sent.map_err(|err| if p.cancelled() { CANCELLED.into() } else { err })
                    })
                })?;
            }
            match (cut, left_out) {
                (true, 0) => d.trash(&f.id).map(|_| ()),
                // Recortar keeps the original when something in it couldn't come or was skipped.
                (true, _) => Ok(()),
                (false, _) => Ok(()),
            }
        })
    };
    drive_task(s, &email, t!("relay.copy_from_drive"), work, move |result| Msg::Done { reload, result });
}

/// Whether a Drive item has bytes to copy: a folder, a file, or one of Google's formats that
/// exports to a file (not a form, a site, a shortcut to a file).
fn fetchable(f: &DriveFile) -> bool {
    f.is_dir || !f.mime.starts_with("application/vnd.google-apps.") || openexplorer_gdrive::download::export_format(&f.mime).is_some()
}

/// A Drive file or folder (a shortcut to a folder as the folder) and all it holds, to `target`
/// on the server. Says how many items inside had no bytes to copy or were skipped.
#[allow(clippy::too_many_arguments)]
fn down(
    c: &mut dyn Conn,
    d: &Drive,
    email: &str,
    server: &Server,
    f: &DriveFile,
    target: &str,
    merge: bool,
    shared: Option<&str>,
    src_place: &str,
    dst_place: &str,
    resolver: &Resolver,
    wrote: &mut bool,
    p: &Progress,
    depth: usize,
) -> Result<usize, String> {
    if !p.wait_if_paused() {
        return Err(CANCELLED.into());
    }
    if f.is_dir {
        if depth > DEEPEST {
            return Err(tr!("relay.name_too_many_folders_inside", name = f.name));
        }
        let existing: HashMap<String, Item> = if merge {
            c.list(target)?.into_iter().map(|i| (i.name.to_lowercase(), i)).collect()
        } else {
            c.mkdir(target)?;
            HashMap::new()
        };
        let folder = f.target.clone().unwrap_or_else(|| f.id.clone());
        let mut taken: HashSet<String> = existing.keys().cloned().collect();
        let mut left_out = 0;
        let mut child_wrote = false;
        let filled = drive_list(d, &folder, shared).and_then(|kids| {
            for kid in kids {
                if !p.wait_if_paused() {
                    return Err(CANCELLED.into());
                }
                if !fetchable(&kid) {
                    left_out += 1;
                    continue;
                }
                let local_name = shown(&openexplorer_gdrive::download::local_name(&kid));
                let (name, child_merge) = match existing.get(&local_name.to_lowercase()) {
                    None => {
                        let chosen = if taken.contains(&local_name.to_lowercase()) { free_name(&local_name, kid.is_dir, &taken) } else { local_name };
                        taken.insert(chosen.to_lowercase());
                        (chosen, false)
                    }
                    Some(ex) if kid.is_dir && ex.is_dir => (ex.name.clone(), true),
                    Some(ex) => {
                        let renamed = free_name(&local_name, kid.is_dir, &taken);
                        let src_ref = (!kid.is_dir).then(|| crate::compare::CompareRef::Drive {
                            email: email.to_string(),
                            file: kid.clone(),
                        });
                        let dst_ref = (!ex.is_dir).then(|| crate::compare::CompareRef::Server {
                            server: Box::new(server.clone()),
                            path: child(target, &ex.name),
                        });
                        match resolver.resolve_with_refs(FileInfo::drive(&kid, src_place.to_string()), FileInfo::remote(ex, dst_place.to_string()), src_ref, dst_ref, renamed, || p.cancelled()) {
                            Decision::Cancel => return Err(CANCELLED.into()),
                            Decision::Skip => {
                                left_out += 1;
                                if !kid.is_dir {
                                    p.unsize(2 * kid.size.unwrap_or(0));
                                }
                                continue;
                            }
                            Decision::Replace if !kid.is_dir && !ex.is_dir => (ex.name.clone(), false),
                            Decision::KeepBoth | Decision::Replace => {
                                let free = free_name(&local_name, kid.is_dir, &taken);
                                taken.insert(free.to_lowercase());
                                (free, false)
                            }
                        }
                    }
                };
                let next_src = if kid.is_dir { child_place(src_place, &kid.name) } else { src_place.to_string() };
                let next_dst = if kid.is_dir { child_place(dst_place, &name) } else { dst_place.to_string() };
                let child_target = child(target, &name);
                let done = down(c, d, email, server, &kid, &child_target, child_merge, shared, &next_src, &next_dst, resolver, &mut child_wrote, p, depth + 1);
                if done.is_err() && !kid.is_dir && !existing.contains_key(&name.to_lowercase()) {
                    let _ = c.remove_file(&child_target);
                }
                left_out += done?;
            }
            Ok(left_out)
        });
        if child_wrote {
            *wrote = true;
        }
        if filled.is_err() && !merge && !child_wrote && c.list(target).is_ok_and(|items| items.is_empty()) {
            let _ = c.remove_dir(target);
        }
        return filled;
    }
    let tmp = Temp::new()?;
    let mut last = 0;
    let len = d
        .download(f, &tmp.0, false, &mut |n| {
            p.reached(&mut last, n);
            p.wait_if_paused()
        })
        .map_err(|e| if p.cancelled() { CANCELLED.into() } else { e })?;
    let mut file = std::fs::File::open(&tmp.0).map_err(|e| tr!("relay.couldnt_read_the_temporary_file", error = e))?;
    let mut last = 0;
    c.upload(target, &mut file, len, &mut |n| {
        p.reached(&mut last, n);
        p.wait_if_paused()
    })
    .map(|_| {
        *wrote = true;
        0
    })
    .map_err(|e| if p.cancelled() { CANCELLED.into() } else { e })
}

// ---------------------------------------------------------------------------------------------
// Between two Google Drive accounts

/// Copies (or with `cut` moves) `items` of account `src` that `from` lists into the Drive
/// folder `to` shows, in an account that can't see them (else Google copies on its side, see
/// [`crate::actions::drive_acting`]): each file down from one and up to the other through a
/// temporary file. Google's own formats (Docs, Sheets...) arrive as the files they export to,
/// so Recortar leaves those originals, and the folders holding them, where they are. Starts
/// once the jobs before it in `turn` are over.
#[allow(clippy::too_many_arguments)]
pub fn drive_to_drive(s: &mut State, src: &str, from: &Location, items: Vec<Entry>, to: &Location, cut: bool, reload: Vec<Location>, turn: Turn) {
    let Some((dst, parent)) = drive_folder(to) else { return };
    let (shared_from, shared_to) = (shared_drive(from), shared_drive(to));
    let files: Vec<DriveFile> = items.iter().map(crate::actions::drive_file).collect();
    let op = if cut { Op::Move } else { Op::Copy };
    let batch = transfers::queue(&mut s.transfers, s.waker.clone(), op, items.iter().map(|e| (End::drive_item(from, e), End::drive(to, None))));
    let may_have_more = items.len() > 1 || items.iter().any(|e| e.is_dir);
    let resolver = crate::actions::make_resolver(s, op, may_have_more, &batch);
    let src_place = End::drive(from, None).text;
    let dst_place = End::drive(to, None).text;
    let src_email = src.to_string();
    let dst_email = dst.clone();
    let finish_guard = cut.then(|| {
        let (batch_done, guard) = transfers::FinishGuard::pair();
        transfers::track_moving(&mut s.moving, &mut s.moving_version, from, items.iter().map(|e| e.id.clone()), batch.rows(), Some(batch_done));
        guard
    });
    let early_ticket = turn.is_first().then(|| s.transfer_lanes.relay.register());
    let lane = s.transfer_lanes.relay.clone();
    let work = move |a: &Drive, b: &Drive| {
        let _finish_guard = finish_guard;
        // Held until the job is over, which lets the next one go.
        let turn = turn;
        if !turn.wait_unless(|| batch.all_stopped()) {
            return batch.summary();
        }
        let ticket = early_ticket.unwrap_or_else(|| lane.register());
        wait_all_paused(&batch, &ticket);
        let Some(setup_slot) = ticket.acquire_unless(|| batch.all_stopped()) else {
            return batch.summary();
        };
        // Down and then up: the bar counts the bytes twice. A folder's size isn't known.
        for (p, f) in batch.rows().iter().zip(&files) {
            if let (false, Some(size)) = (f.is_dir, f.size) {
                p.size(2 * size);
            }
        }
        let mut existing: HashMap<String, DriveFile> = HashMap::new();
        let mut taken = HashSet::new();
        for f in drive_list(b, &parent, shared_to.as_deref())? {
            taken.insert(f.name.to_lowercase());
            existing.entry(f.name.clone()).or_insert(f);
        }
        drop(setup_slot);
        batch.run_yielded(&ticket, |i, p| {
            let f = &files[i];
            if !fetchable(f) {
                return Err(tr!("relay.name_is_a_google_item", name = f.name));
            }
            let wanted = openexplorer_gdrive::download::local_name(f);
            let (name, into, replace) = match existing.get(&wanted) {
                None => {
                    let chosen = if taken.contains(&wanted.to_lowercase()) { free_name(&wanted, f.is_dir, &taken) } else { wanted };
                    taken.insert(chosen.to_lowercase());
                    (chosen, None, None)
                }
                Some(ex) if f.is_dir && ex.is_dir => (ex.name.clone(), Some(ex.id.clone()), None),
                Some(ex) => {
                    let renamed = free_name(&wanted, f.is_dir, &taken);
                    let src_ref = (!f.is_dir).then(|| crate::compare::CompareRef::Drive {
                        email: src_email.clone(),
                        file: f.clone(),
                    });
                    let dst_ref = (!ex.is_dir).then(|| crate::compare::CompareRef::Drive {
                        email: dst_email.clone(),
                        file: ex.clone(),
                    });
                    match resolver.resolve_with_refs(FileInfo::drive(f, src_place.clone()), FileInfo::drive(ex, dst_place.clone()), src_ref, dst_ref, renamed, || p.cancelled()) {
                        Decision::Cancel => return Err(CANCELLED.into()),
                        Decision::Skip => {
                            p.skip();
                            return Ok(());
                        }
                        Decision::Replace if !f.is_dir && !ex.is_dir && !ex.mime.starts_with("application/vnd.google-apps.") => {
                            (ex.name.clone(), None, Some(ex.id.clone()))
                        }
                        Decision::KeepBoth | Decision::Replace => {
                            let free = free_name(&wanted, f.is_dir, &taken);
                            taken.insert(free.to_lowercase());
                            (free, None, None)
                        }
                    }
                }
            };
            let next_src = if f.is_dir { child_place(&src_place, &f.name) } else { src_place.clone() };
            let next_dst = if f.is_dir { child_place(&dst_place, &name) } else { dst_place.clone() };
            // A shortcut's target, or an item found in a search, may sit in another shared drive.
            let item_shared = f.drive_id.as_deref().or(shared_from.as_deref());
            let ends = Accounts {
                a,
                b,
                email_a: &src_email,
                email_b: &dst_email,
                shared_a: item_shared,
                shared_b: shared_to.as_deref(),
            };
            let mut left_out = 0;
            let mut wrote = false;
            if f.is_dir {
                let Some(_slot) = ticket.acquire_or_wait(p, || p.cancelled()) else {
                    return Err(CANCELLED.into());
                };
                across(&ends, f, &parent, &name, into.as_deref(), replace.as_deref(), &next_src, &next_dst, &resolver, &mut left_out, &mut wrote, p, 0)?;
            } else {
                if f.mime.starts_with("application/vnd.google-apps.") {
                    left_out += 1;
                }
                let tmp = Temp::new()?;
                drive_download_phase(a, f, &tmp.0, p, &ticket)?;
                drive_upload_phase(b, &tmp.0, &parent, &name, replace.as_deref(), p, &ticket)?;
            }
            if cut && left_out == 0 { a.trash(&f.id).map(|_| ()) } else { Ok(()) }
        })
    };
    crate::drive_task_two(s, src, &dst, t!("relay.copy_between_accounts"), work, move |result| Msg::Done { reload, result });
}

/// The two accounts of a copy between them, and the shared drives their folders are in (`None`:
/// listed across every drive the account reaches).
#[derive(Clone, Copy)]
struct Accounts<'a> {
    a: &'a Drive,
    b: &'a Drive,
    email_a: &'a str,
    email_b: &'a str,
    shared_a: Option<&'a str>,
    shared_b: Option<&'a str>,
}

/// A Drive file or folder of account `a` (a shortcut to a folder as the folder) and all it
/// holds into folder `parent` of account `b` as `name`, or merging into folder `into`, or as a
/// new version of file `replace`. Counts in `left_out` what didn't arrive as it is: Google's own
/// formats (exported, or with nothing to export to) and what was skipped. Sets `wrote` once any
/// file arrives, so a newly created folder is removed only if it stayed empty.
#[allow(clippy::too_many_arguments)]
fn across(
    ends: &Accounts,
    f: &DriveFile,
    parent: &str,
    name: &str,
    into: Option<&str>,
    replace: Option<&str>,
    src_place: &str,
    dst_place: &str,
    resolver: &Resolver,
    left_out: &mut usize,
    wrote: &mut bool,
    p: &Progress,
    depth: usize,
) -> Result<(), String> {
    if !p.wait_if_paused() {
        return Err(CANCELLED.into());
    }
    let (a, b) = (ends.a, ends.b);
    if f.is_dir {
        if depth > DEEPEST {
            return Err(tr!("relay.name_too_many_folders_inside", name = f.name));
        }
        let (folder_id, created) = match into {
            Some(id) => (id.to_string(), false),
            None => (b.create_folder(name, parent)?.id, true),
        };
        let mut existing: HashMap<String, DriveFile> = HashMap::new();
        let mut taken = HashSet::new();
        if !created {
            for g in drive_list(b, &folder_id, ends.shared_b)? {
                taken.insert(g.name.to_lowercase());
                existing.entry(g.name.clone()).or_insert(g);
            }
        }
        // A shortcut's folder may sit in another shared drive than the shortcut: it, and all
        // it holds, are listed across every drive the account reaches.
        let ends = &Accounts { shared_a: if f.target.is_some() { None } else { ends.shared_a }, ..*ends };
        let source = f.target.clone().unwrap_or_else(|| f.id.clone());
        let mut child_wrote = false;
        let filled = drive_list(a, &source, ends.shared_a).and_then(|kids| {
            kids.iter().try_for_each(|kid| {
                if !p.wait_if_paused() {
                    return Err(CANCELLED.into());
                }
                if !fetchable(kid) {
                    *left_out += 1;
                    return Ok(());
                }
                let wanted = openexplorer_gdrive::download::local_name(kid);
                let (child_name, child_into, child_replace) = match existing.get(&wanted) {
                    None => {
                        let chosen = if taken.contains(&wanted.to_lowercase()) { free_name(&wanted, kid.is_dir, &taken) } else { wanted };
                        taken.insert(chosen.to_lowercase());
                        (chosen, None, None)
                    }
                    Some(ex) if kid.is_dir && ex.is_dir => (ex.name.clone(), Some(ex.id.clone()), None),
                    Some(ex) => {
                        let renamed = free_name(&wanted, kid.is_dir, &taken);
                        let src_ref = (!kid.is_dir).then(|| crate::compare::CompareRef::Drive {
                            email: ends.email_a.to_string(),
                            file: kid.clone(),
                        });
                        let dst_ref = (!ex.is_dir).then(|| crate::compare::CompareRef::Drive {
                            email: ends.email_b.to_string(),
                            file: ex.clone(),
                        });
                        match resolver.resolve_with_refs(FileInfo::drive(kid, src_place.to_string()), FileInfo::drive(ex, dst_place.to_string()), src_ref, dst_ref, renamed, || p.cancelled()) {
                            Decision::Cancel => return Err(CANCELLED.into()),
                            Decision::Skip => {
                                *left_out += 1;
                                if !kid.is_dir {
                                    p.unsize(2 * kid.size.unwrap_or(0));
                                }
                                return Ok(());
                            }
                            Decision::Replace if !kid.is_dir && !ex.is_dir && !ex.mime.starts_with("application/vnd.google-apps.") => {
                                (ex.name.clone(), None, Some(ex.id.clone()))
                            }
                            Decision::KeepBoth | Decision::Replace => {
                                let free = free_name(&wanted, kid.is_dir, &taken);
                                taken.insert(free.to_lowercase());
                                (free, None, None)
                            }
                        }
                    }
                };
                let next_src = if kid.is_dir { child_place(src_place, &kid.name) } else { src_place.to_string() };
                let next_dst = if kid.is_dir { child_place(dst_place, &child_name) } else { dst_place.to_string() };
                across(ends, kid, &folder_id, &child_name, child_into.as_deref(), child_replace.as_deref(), &next_src, &next_dst, resolver, left_out, &mut child_wrote, p, depth + 1)
            })
        });
        if child_wrote {
            *wrote = true;
        }
        // Keep a newly created folder once any file arrived inside it (including from another
        // client); only remove it after confirming it is empty.
        if filled.is_err() && created && !child_wrote && drive_list(b, &folder_id, ends.shared_b).is_ok_and(|kids| kids.is_empty()) {
            let _ = b.trash(&folder_id);
        }
        return filled;
    }
    // Exported to a file: what arrives isn't the original, which stays.
    if f.mime.starts_with("application/vnd.google-apps.") {
        *left_out += 1;
    }
    let tmp = Temp::new()?;
    let mut last = 0;
    a.download(f, &tmp.0, false, &mut |n| {
        p.reached(&mut last, n);
        p.wait_if_paused()
    })
    .map_err(|e| if p.cancelled() { CANCELLED.into() } else { e })?;
    let mut last = 0;
    let mut sent = |n: u64| {
        p.reached(&mut last, n);
        p.wait_if_paused()
    };
    let uploaded = match replace {
        Some(id) => b.upload_version(id, &tmp.0, &mut sent),
        None => b.upload(&tmp.0, parent, name, &mut sent),
    };
    uploaded
        .map(|_| {
            *wrote = true;
        })
        .map_err(|e| if p.cancelled() { CANCELLED.into() } else { e })
}

// ---------------------------------------------------------------------------------------------
// Dragged out of a server pane

/// A server's items dragged out of the app as virtual files (see [`crate::dragout`]): listed
/// when the drag starts, each file's bytes pulled through a connection of its own while the
/// target reads them.
#[cfg(windows)]
pub struct ServerFiles {
    pub pool: std::sync::Arc<openexplorer_remote::Pool>,
    pub server: openexplorer_remote::Server,
    /// Each dragged item's path on the server, and the item.
    pub top: Vec<(String, Entry)>,
}

#[cfg(windows)]
impl crate::dragout::Files for ServerFiles {
    fn list(&self, stop: &std::sync::atomic::AtomicBool) -> Result<Vec<crate::dragout::Virtual>, String> {
        with(&self.pool, &self.server, |c| {
            let mut out = Vec::new();
            let mut names = HashSet::new();
            for (path, e) in &self.top {
                described(c, path, &e.name, e.is_dir, e.size, e.modified, "", &mut names, &mut out, stop, 0)?;
            }
            Ok(out)
        })
    }

    fn open(&self, file: &crate::dragout::File, from: u64) -> Result<Box<dyn Read + Send>, String> {
        let crate::dragout::Fetch::Server(path) = &file.fetch else { return Err(t!("common.file_from_another_place").into()) };
        let (mut pipe, mut r) = pipe(8);
        let (pool, server, path) = (self.pool.clone(), self.server.clone(), path.clone());
        std::thread::spawn(move || {
            // The target letting go of the stream closes the pipe, which stops this.
            if let Err(e) = with(&pool, &server, |c| c.download(&path, &mut pipe, &mut |_| true)) {
                pipe.send_err(e);
            }
        });
        // From a place past the start: the bytes before it are read and let go.
        io::copy(&mut (&mut r).take(from), &mut io::sink()).map_err(|e| e.to_string())?;
        Ok(Box::new(r))
    }
}

/// Adds item `name` at `path` (and for a folder all it holds) to the description, under
/// `prefix`. Names are made fit for Windows and kept apart there ("Nota" and "nota", "a:b" and
/// "a_b" would land on one file); links to folders aren't followed.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn described(
    c: &mut dyn Conn,
    path: &str,
    name: &str,
    is_dir: bool,
    size: Option<u64>,
    modified: Option<std::time::SystemTime>,
    prefix: &str,
    names: &mut HashSet<String>,
    out: &mut Vec<crate::dragout::Virtual>,
    stop: &std::sync::atomic::AtomicBool,
    depth: usize,
) -> Result<(), String> {
    use crate::dragout::{Fetch, File, Virtual};
    if stop.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    let name = free_name(&crate::ops::windows_name(name), is_dir, names);
    names.insert(name.to_lowercase());
    let at = if prefix.is_empty() { name.clone() } else { format!("{prefix}\\{name}") };
    // The description holds paths of up to 259 characters; a longer one stays out.
    if at.encode_utf16().count() > 259 {
        return Ok(());
    }
    if !is_dir {
        out.push(Virtual { path: at, file: Some(File { name, size, modified, fetch: Fetch::Server(path.to_string()) }) });
        return Ok(());
    }
    let items = match depth {
        0 => c.list(path)?,
        DEEPEST.. => Vec::new(),
        _ => match c.list_unless_link(path)? {
            Some(items) => items,
            None => return Ok(()),
        },
    };
    out.push(Virtual { path: at.clone(), file: None });
    let mut inner = HashSet::new();
    for it in items {
        if it.is_dir && (it.link || c.passed_over(&child(path, &it.name))) {
            continue;
        }
        described(c, &child(path, &it.name), &it.name, it.is_dir, it.size, it.modified, &at, &mut inner, out, stop, depth + 1)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::servers::tests::Resends;

    /// Between two servers, or down and up again within one, a count that goes back (a part
    /// sent again) neither wraps the row's bytes around nor counts the part twice.
    #[test]
    fn a_count_that_goes_back_neither_wraps_nor_counts_twice() {
        let p = Progress::new(None);
        stream(&mut Resends(vec![10, 20, 5, 30]), "/a", &mut Resends(vec![10, 20, 5, 30]), "/b", 30, &p).unwrap();
        assert_eq!(p.bytes.load(Ordering::Relaxed), 30);
        // Down, then up: the bar counts both ways.
        let p = Progress::new(None);
        relay(&mut Resends(vec![10, 20, 5, 30]), "/a", "/b", 30, &p).unwrap();
        assert_eq!(p.bytes.load(Ordering::Relaxed), 60);
    }

    /// A folder copied into itself is refused: into a folder in it on its server, or into an
    /// encrypted folder kept in it (or that is it); into one kept elsewhere, it goes.
    #[test]
    fn a_folder_isnt_copied_into_an_encrypted_folder_it_holds() {
        let nas = Server { id: "nas".into(), protocol: Protocol::Sftp, root: "/srv".into(), ..Server::mega("ana") };
        let cofre = crate::encrypted::folder_on(&nas, vec!["Docs".into(), "Cofre".into()], "Cofre".into());
        let other = Server { id: "other".into(), ..nas.clone() };
        assert!(into_itself(&nas, &nas, "/srv/Docs", "/srv/Docs/Sub"));
        assert!(!into_itself(&nas, &nas, "/srv/Docs", "/srv/Docsx"));
        for held in ["/srv/Docs", "/srv/Docs/Cofre"] {
            assert!(into_itself(&nas, &cofre, held, "/"), "{held}");
            assert!(into_itself(&nas, &cofre, held, "/Sub"), "{held}");
        }
        assert!(!into_itself(&nas, &cofre, "/srv/Doc", "/"));
        assert!(!into_itself(&nas, &cofre, "/srv/Docs/Cofre/Sub", "/"));
        assert!(!into_itself(&other, &cofre, "/srv/Docs", "/"));
    }

    /// A connection whose folders hold `files`, whose downloads break on `fail_on` (or on every
    /// file when `None`), and which notes what it's told to remove.
    struct Broken {
        files: Vec<&'static str>,
        fail_on: Option<&'static str>,
        removed_files: Vec<String>,
        removed_dirs: Vec<String>,
    }

    impl Broken {
        fn new(files: Vec<&'static str>, fail_on: Option<&'static str>) -> Self {
            Self { files, fail_on, removed_files: Vec::new(), removed_dirs: Vec::new() }
        }
    }

    impl Conn for Broken {
        fn list(&mut self, _: &str) -> Result<Vec<Item>, String> {
            Ok(self.files.iter().map(|n| Item { name: n.to_string(), is_dir: false, size: Some(4), modified: None, link: false }).collect())
        }
        fn stat(&mut self, _: &str) -> Result<Option<Item>, String> {
            Ok(None)
        }
        fn mkdir(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn rename(&mut self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn remove_file(&mut self, path: &str) -> Result<(), String> {
            self.removed_files.push(path.into());
            Ok(())
        }
        fn remove_dir(&mut self, path: &str) -> Result<(), String> {
            self.removed_dirs.push(path.into());
            Ok(())
        }
        fn download(&mut self, path: &str, out: &mut dyn io::Write, _: openexplorer_remote::Progress) -> Result<(), String> {
            if self.fail_on.is_none_or(|s| path.ends_with(s)) {
                Err("connection lost".into())
            } else {
                out.write_all(b"data").map_err(|e| e.to_string())
            }
        }
        fn upload(&mut self, _: &str, src: &mut dyn Read, _: u64, _: openexplorer_remote::Progress) -> Result<(), String> {
            io::copy(src, &mut io::sink()).map(|_| ()).map_err(|e| e.to_string())
        }
        fn home(&mut self) -> Result<String, String> {
            Ok("/".into())
        }
        fn is_link(&mut self, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn alive(&mut self) -> bool {
            true
        }
    }

    /// What a copy that fails from `/from`, holding `a.txt`, to `to`, holding `there`, removes
    /// at the destination.
    fn removed_by_a_failed_copy(to: &str, is_dir: bool, there: &[&'static str]) -> Vec<String> {
        let sv = Server::mega("ana");
        let (mut src, mut dst) = (Broken::new(vec!["a.txt"], None), Broken::new(there.to_vec(), None));
        let replace = Resolver::fixed(crate::conflict::Choice::Replace);
        let done = copy_tree(&mut Ends::Two(&mut src, &mut dst), &sv, &sv, "/from", to, is_dir, 4, is_dir, "", "", Some(&replace), &mut false, &mut false, &Progress::new(None), 0);
        assert_eq!(done, Err("connection lost".into()));
        assert!(src.removed_files.is_empty());
        assert!(src.removed_dirs.is_empty());
        dst.removed_files
    }

    /// A copy that fails takes away the new file it left, never the one it was replacing, which
    /// a service that takes files whole (Dropbox, OneDrive) still has.
    #[test]
    fn a_failed_copy_keeps_the_file_it_was_replacing() {
        let none: [String; 0] = [];
        assert_eq!(removed_by_a_failed_copy("/to/a.txt", false, &["a.txt"]), none);
        assert_eq!(removed_by_a_failed_copy("/to", true, &["A.txt"]), none);
        assert_eq!(removed_by_a_failed_copy("/to", true, &["b.txt"]), ["/to/a.txt"]);
    }

    #[test]
    fn a_failed_folder_copy_keeps_completed_files_and_only_removes_the_failed_one() {
        let sv = Server::mega("ana");
        let (mut src, mut dst) = (Broken::new(vec!["a.txt", "b.txt"], Some("b.txt")), Broken::new(vec![], Some("b.txt")));
        let mut wrote = false;
        let done = copy_tree(&mut Ends::Two(&mut src, &mut dst), &sv, &sv, "/from", "/to", true, 0, false, "", "", None, &mut false, &mut wrote, &Progress::new(None), 0);
        assert_eq!(done, Err("connection lost".into()));
        assert!(wrote, "first file finished before the failure");
        assert_eq!(dst.removed_files, ["/to/b.txt"]);
        assert!(dst.removed_dirs.is_empty(), "folder with completed files must stay");
    }

    #[test]
    fn a_failed_folder_copy_removes_the_folder_when_nothing_finished() {
        let sv = Server::mega("ana");
        let (mut src, mut dst) = (Broken::new(vec!["a.txt", "b.txt"], Some("a.txt")), Broken::new(vec![], Some("a.txt")));
        let mut wrote = false;
        let done = copy_tree(&mut Ends::Two(&mut src, &mut dst), &sv, &sv, "/from", "/to", true, 0, false, "", "", None, &mut false, &mut wrote, &Progress::new(None), 0);
        assert_eq!(done, Err("connection lost".into()));
        assert!(!wrote);
        assert_eq!(dst.removed_files, ["/to/a.txt"]);
        assert_eq!(dst.removed_dirs, ["/to"]);
    }

    #[test]
    fn a_failed_folder_copy_keeps_folder_if_another_client_added_a_file() {
        let sv = Server::mega("ana");
        let (mut src, mut dst) = (Broken::new(vec!["a.txt"], Some("a.txt")), Broken::new(vec!["other.txt"], Some("a.txt")));
        let mut wrote = false;
        let done = copy_tree(&mut Ends::Two(&mut src, &mut dst), &sv, &sv, "/from", "/to", true, 0, false, "", "", None, &mut false, &mut wrote, &Progress::new(None), 0);
        assert_eq!(done, Err("connection lost".into()));
        assert!(!wrote);
        assert_eq!(dst.removed_files, ["/to/a.txt"]);
        assert!(dst.removed_dirs.is_empty(), "non-empty destination folder must not be removed");
    }

    /// Runs `up` against a fake Drive HTTP server and reports whether the created folder was trashed.
    fn fake_drive_up_trashed(fail_on: &'static str, list_files_json: &'static str) -> (Vec<String>, Vec<String>) {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let trashed = Arc::new(Mutex::new(Vec::<String>::new()));
        let trashed_srv = Arc::clone(&trashed);
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_srv = Arc::clone(&seen);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !stop_srv.load(Ordering::Relaxed) {
                let mut sock = match listener.accept() {
                    Ok((sock, _)) => sock,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        continue;
                    }
                    Err(_) => break,
                };
                let _ = sock.set_nonblocking(false);
                let _ = sock.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut r = BufReader::new(sock.try_clone().unwrap());
                let mut req_line = String::new();
                if r.read_line(&mut req_line).unwrap_or(0) == 0 {
                    continue;
                }
                let mut content_len = 0usize;
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; content_len];
                let _ = r.read_exact(&mut body);
                let body_str = String::from_utf8_lossy(&body);
                seen_srv.lock().unwrap().push(format!("{} {}", req_line.trim(), body_str.trim()));
                let is_trash = req_line.starts_with("PATCH /files/")
                    && serde_json::from_str::<serde_json::Value>(&body_str)
                        .ok()
                        .and_then(|v| v.get("trashed")?.as_bool())
                        == Some(true);
                if is_trash {
                    let id = req_line
                        .strip_prefix("PATCH /files/")
                        .and_then(|s| s.split(['?', ' ']).next())
                        .unwrap_or("")
                        .to_string();
                    trashed_srv.lock().unwrap().push(id);
                    let resp_body = r#"{"id":"folder-1","name":"Series","mimeType":"application/vnd.google-apps.folder","trashed":true}"#;
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}", resp_body.len());
                    let _ = sock.write_all(resp.as_bytes());
                    continue;
                }
                let resp_body = if req_line.starts_with("GET /files") {
                    list_files_json
                } else if req_line.starts_with("POST /files?") && body_str.contains("application/vnd.google-apps.folder") {
                    r#"{"id":"folder-1","name":"Series","mimeType":"application/vnd.google-apps.folder"}"#
                } else {
                    r#"{"id":"file-1","name":"a.txt","mimeType":"text/plain","size":"4"}"#
                };
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}", resp_body.len());
                let _ = sock.write_all(resp.as_bytes());
            }
        });
        let drive = Drive::for_test_server(base);
        let sv = Server::mega("ana");
        let mut src = Broken::new(vec!["a.txt", "b.txt"], Some(fail_on));
        let replace = Resolver::fixed(crate::conflict::Choice::Replace);
        let mut wrote = false;
        let done = up(&mut src, &drive, &sv, "ana", "/from", true, "root", "Series", None, None, None, "", "", &replace, &mut false, &mut wrote, &Progress::new(None), 0);
        assert_eq!(done, Err("connection lost".into()));
        drop(drive);
        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
        (trashed.lock().unwrap().clone(), seen.lock().unwrap().clone())
    }

    #[test]
    fn server_to_drive_keeps_folder_with_completed_file_and_trashes_empty_one() {
        let (trashed_with_file, seen_with_file) = fake_drive_up_trashed("b.txt", r#"{"files":[]}"#);
        assert!(seen_with_file.iter().any(|s| s.contains("a.txt")), "expected a.txt upload; seen={seen_with_file:?}");
        assert!(trashed_with_file.is_empty(), "folder with uploaded a.txt must not be trashed; trashed={trashed_with_file:?}");
        let (trashed_empty, seen_empty) = fake_drive_up_trashed("a.txt", r#"{"files":[]}"#);
        assert_eq!(trashed_empty, ["folder-1"], "empty newly created folder must be trashed; seen={seen_empty:?}");
        let (trashed_concurrent, seen_concurrent) = fake_drive_up_trashed("a.txt", r#"{"files":[{"id":"other","name":"other.txt","mimeType":"text/plain"}]}"#);
        assert!(trashed_concurrent.is_empty(), "folder with concurrent file must not be trashed; seen={seen_concurrent:?}");
    }

    #[test]
    fn pipe_recycles_buffers_and_propagates_errors() {
        // 1. Exact byte integrity across 64 x 4 KiB chunks with partial 1000-byte reads.
        let (mut writer_end, mut reader_end) = pipe(4);
        let chunks: Vec<Vec<u8>> = (0..64u8)
            .map(|i| (0..4096usize).map(|j| i.wrapping_mul(31).wrapping_add(j as u8)).collect())
            .collect();
        let want: Vec<u8> = chunks.iter().flatten().copied().collect();
        let writer = std::thread::spawn(move || {
            for c in chunks {
                writer_end.write_all(&c).unwrap();
            }
        });
        let mut got = Vec::with_capacity(want.len());
        let mut buf = [0u8; 1000];
        loop {
            let n = reader_end.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
        writer.join().unwrap();
        assert_eq!(got, want);

        // 2. Writer error via send_err surfaces as io::Error, never silent EOF.
        let (writer_end, mut reader_end) = pipe(2);
        writer_end.send_err("boom".into());
        drop(writer_end);
        let err = reader_end.read(&mut buf).unwrap_err();
        assert!(err.to_string().contains("boom"), "unexpected error: {err}");

        // 3. Dropping PipeOut early fails PipeIn::write without blocking.
        let (mut writer_end, reader_end) = pipe(2);
        drop(reader_end);
        assert!(writer_end.write_all(&[1, 2, 3]).is_err());
    }

    #[test]
    fn box_server_to_server_stream_relay() {
        use openexplorer_box::fake::Fake as BoxFake;
        let fake_a = BoxFake::start();
        let fake_b = BoxFake::start();
        let email_a = format!("relay-box-a-{}@box.test", std::process::id());
        let email_b = format!("relay-box-b-{}@box.test", std::process::id());
        fake_a.put_file("Docs/report.txt", b"streamed between box accounts");
        fake_b.make_dir("Incoming");
        openexplorer_box::account::adopt(&email_a, std::sync::Arc::new(fake_a.account()));
        openexplorer_box::account::adopt(&email_b, std::sync::Arc::new(fake_b.account()));

        let sv_a = Server::box_cloud(&email_a);
        let sv_b = Server::box_cloud(&email_b);
        let mut ca = openexplorer_remote::connect(&sv_a, None).unwrap();
        let mut cb = openexplorer_remote::connect(&sv_b, None).unwrap();
        let p = Progress::new(None);
        stream(&mut *ca, "/All Files/Docs/report.txt", &mut *cb, "/All Files/Incoming/report.txt", 29, &p).unwrap();
        assert!(fake_b.has("Incoming/report.txt"));
        let mut got = Vec::new();
        cb.download("/All Files/Incoming/report.txt", &mut got, &mut |_| true).unwrap();
        assert_eq!(got, b"streamed between box accounts");
    }

    #[test]
    #[ignore = "benchmark"]
    fn relay_pipe_cost() {
        const TOTAL: usize = 64 << 20;
        const CHUNK: usize = 64 << 10;
        let payload = vec![0x5Au8; CHUNK];
        let run_once = || {
            let (mut p, mut reader) = pipe(16);
            let t0 = std::time::Instant::now();
            let writer = std::thread::spawn({
                let payload = payload.clone();
                move || {
                    for _ in 0..(TOTAL / CHUNK) {
                        p.write_all(&payload).unwrap();
                    }
                }
            });
            let mut buf = vec![0u8; CHUNK];
            let mut got = 0usize;
            loop {
                let n = reader.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                got += n;
            }
            writer.join().unwrap();
            assert_eq!(got, TOTAL);
            t0.elapsed().as_secs_f64() * 1000.0
        };
        let _ = run_once();
        let mut samples: Vec<f64> = (0..9).map(|_| run_once()).collect();
        samples.sort_by(f64::total_cmp);
        let med = samples[4];
        println!("relay_pipe_cost: 64 MiB in 64 KiB chunks, {:.2} ms median ({:.0} MB/s), {:.2} ms best", med, 64.0 / (med / 1000.0), samples[0]);
    }
}
