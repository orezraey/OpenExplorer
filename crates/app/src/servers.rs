//! FTP, SFTP and WebDAV servers in the panes. Each server the user added shows in the tree under
//! Servidores and opens like a folder: listing, opening a file, copying to and from the
//! computer, moving within the server, renaming, new folders, deleting and searching. Every call
//! runs on a background thread with a connection from the pool.
//!
//! A server has no recycle bin: Excluir deletes for good, after asking.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use openexplorer_remote::{self as remote, Brand, Conn, Item, Pool, Protocol, Refusal, Rejected, Server, Store};
use openexplorer_i18n::{t, tn, tr};
use rune::{Icon, TextEdit, Tx};

use crate::accounts::Account;
use crate::actions::Then;
use crate::conflict::{self, Decision, FileInfo, Resolver};
use crate::model::{Entry, Location, shown};
use crate::ops::{self, CANCELLED, Progress, Stage};
use crate::transfers::{self, End, Op};
use crate::undo;
use crate::{Msg, Part, State, background, catch_panic};

/// The servers added (and the MEGA accounts, which open like one), and their idle connections.
pub struct Servers {
    pub list: Vec<Server>,
    pub pool: Arc<Pool>,
    pub store: Store,
    /// The MEGA accounts' own list (see `mega.rs`).
    pub mega: openexplorer_mega::Store,
    /// Each MEGA account's storage, by server id: `None` while the answer is on its way.
    pub mega_quotas: std::collections::HashMap<String, Option<openexplorer_mega::Quota>>,
    /// When each MEGA account a pane shows is next asked what changed.
    pub mega_watch: std::collections::HashMap<String, crate::mega::Watch>,
    /// The Dropbox accounts' own list, their storage and their longpolls (see `dropbox.rs`).
    pub dropbox: openexplorer_dropbox::store::Store,
    pub dropbox_accounts: Vec<openexplorer_dropbox::store::StoredAccount>,
    pub dropbox_quotas: std::collections::HashMap<String, Option<openexplorer_dropbox::Quota>>,
    pub dropbox_watch: std::collections::HashMap<String, crate::dropbox::Watch>,
    /// The Dropbox login waiting for the browser, by its attempt.
    pub dropbox_login: Option<u64>,
    /// The B2 keys' own list (see `b2.rs`).
    pub b2: openexplorer_b2::Store,
    /// The panes' B2 folders read again on the app's own (see `b2.rs`).
    pub b2_watch: crate::b2::Watch,
    /// The OneDrive accounts (see `onedrive.rs`).
    pub onedrive: crate::onedrive::Side,
    /// The Telegram accounts' own list (see `telegram.rs`).
    pub telegram: openexplorer_telegram::Store,
    /// When each Telegram account a pane shows next asks what changed elsewhere.
    pub telegram_watch: crate::telegram::Watch,
    /// Counts the add dialog's connection checks, to drop a stale answer.
    pub attempts: u64,
}

impl Servers {
    /// None at all, kept nowhere: the stand-in state's, and in tests, so the servers and cloud
    /// accounts of whoever runs them stay out of the tree and their files untouched.
    pub fn empty() -> Servers {
        let dropbox = openexplorer_dropbox::store::Store::at(PathBuf::new());
        let onedrive = crate::onedrive::Side { store: openexplorer_onedrive::Store::at(PathBuf::new()), accounts: Vec::new(), quotas: HashMap::new(), watch: HashMap::new(), login: None };
        Servers { list: Vec::new(), pool: Arc::default(), store: Store::at(PathBuf::new()), mega: openexplorer_mega::Store::at(PathBuf::new()), mega_quotas: Default::default(), mega_watch: Default::default(), dropbox, dropbox_accounts: Vec::new(), dropbox_quotas: Default::default(), dropbox_watch: Default::default(), dropbox_login: None, b2: openexplorer_b2::Store::at(PathBuf::new()), b2_watch: Default::default(), onedrive, telegram: openexplorer_telegram::Store::at(PathBuf::new()), telegram_watch: Default::default(), attempts: 0 }
    }

    pub fn load() -> Servers {
        if cfg!(test) {
            return Servers::empty();
        }
        let store = Store::at(openexplorer_gdrive::config_dir().join("servers.json"));
        let mega = crate::mega::store();
        let mut list = store.servers();
        list.extend(crate::mega::servers(&mega));
        let dropbox = crate::dropbox::store();
        let dropbox_accounts = dropbox.accounts();
        list.extend(dropbox_accounts.iter().map(|a| Server::dropbox(&a.email)));
        let b2 = crate::b2::store();
        list.extend(crate::b2::servers(&b2));
        let onedrive = crate::onedrive::Side::load();
        list.extend(onedrive.servers());
        let telegram = crate::telegram::store();
        list.extend(crate::telegram::servers(&telegram));
        let crypts = encrypted_folders(&store, &list);
        list.extend(crypts);
        Servers { list, pool: Arc::default(), store, mega, mega_quotas: Default::default(), mega_watch: Default::default(), dropbox, dropbox_accounts, dropbox_quotas: Default::default(), dropbox_watch: Default::default(), dropbox_login: None, b2, b2_watch: Default::default(), onedrive, telegram, telegram_watch: Default::default(), attempts: 0 }
    }

    /// The store `server` is kept in: an encrypted folder's is `crypt.json`, beside the servers'
    /// list (see `remote::store::CRYPT_FILE`).
    pub fn store_of(&self, server: &Server) -> Store {
        match server.protocol {
            Protocol::Crypt => crypt_store(&self.store),
            _ => self.store.clone(),
        }
    }
}

fn crypt_store(store: &Store) -> Store {
    Store::at(store.file.with_file_name(remote::store::CRYPT_FILE))
}

/// The encrypted folders kept beside `store`, each with the server or account of `list` it's
/// kept on: one whose place is gone stays listed, and fails to open saying so.
fn encrypted_folders(store: &Store, list: &[Server]) -> Vec<Server> {
    let mut found = crypt_store(store).servers();
    for f in &mut found {
        f.base = list.iter().find(|sv| sv.id == f.base_id).cloned().map(Box::new);
    }
    found
}

pub fn entry(item: Item) -> Entry {
    Entry { id: item.name.clone(), name: item.name, is_dir: item.is_dir, size: item.size, modified: item.modified, target: None, mime: None, md5: None, starred: false, drive_origin: None }
}

/// A server's folder: the location at `path` under its root.
pub fn folder(server: &Server, path: Vec<String>) -> Location {
    Location::Server { server: Box::new(server.clone()), path, find: None }
}

/// The folders from the server's root down to where `e`, listed in `loc`, is: in the folder
/// shown, or for a search's result where it was found.
pub fn segs_of(loc: &Location, e: &Entry) -> Vec<String> {
    let Location::Server { path, find, .. } = loc else { return Vec::new() };
    let mut segs = path.clone();
    match find {
        Some(_) => segs.extend(e.id.split('/').map(str::to_string)),
        None => segs.push(e.name.clone()),
    }
    segs
}

/// Where `e`, listed in `loc`, is on its server.
pub fn path_of(loc: &Location, e: &Entry) -> Option<String> {
    let Location::Server { server, .. } = loc else { return None };
    Some(server.path(&segs_of(loc, e)))
}

/// The [`Msg::Placed`] for `item`, listed in `loc`, which the server just renamed to `name`:
/// its row shows the new name at once, rather than when the whole job is over and the folder
/// is read again (see `crate::placed`). A row's id is its name, or in a search's results its
/// path from where the search began, so the old row leaves and the new one arrives.
pub(crate) fn renamed_on_server(loc: &Location, item: &Entry, name: &str) -> Msg {
    let id = match item.id.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/{name}"),
        None => name.to_string(),
    };
    let entry = Entry { id, name: name.to_string(), ..item.clone() };
    Msg::Placed(Box::new(crate::actions::Placed { left: Some((loc.clone(), item.id.clone())), arrived: Some((loc.clone(), entry)) }))
}

/// What a rename job in server location `loc` sends once every item is renamed: a folder,
/// whose panes took each new name as the server answered, isn't read again at the end
/// ([`Msg::Settled`]). A search's results are searched again, as a new name may not match.
pub(crate) fn rename_settled(loc: &Location) -> Option<Msg> {
    target(loc).is_some().then(|| Msg::Settled(vec![loc.clone()]))
}

/// The server and the folder a server location shows, to put things in: not a search's results.
pub fn target(loc: &Location) -> Option<(&Server, String)> {
    match loc {
        Location::Server { server, path, find: None } => Some((server, server.path(path))),
        _ => None,
    }
}

/// The location a row of the queue names: "Servidor\Pasta\item [sftp://…]".
pub fn end(loc: &Location, name: Option<&str>) -> End {
    let Location::Server { server, path, .. } = loc else { return End { text: String::new(), disk: None } };
    let parts: Vec<&str> = std::iter::once(server.name.as_str()).chain(path.iter().map(String::as_str)).chain(name).collect();
    End { text: format!("{} [{}]", parts.join(crate::model::SHOWN_SEP), server.address()), disk: None }
}

/// Runs `work` with a connection to `server`, given back to the pool afterwards.
pub fn with<T>(pool: &Pool, server: &Server, work: impl FnOnce(&mut dyn Conn) -> Result<T, String>) -> Result<T, String> {
    // The password is read from the credential store only for a new login.
    let mut conn = pool.take(server, || remote::store::secret(&server.id))?;
    let out = work(&mut *conn);
    conn.done();
    out
}

/// The paths of a batch's items as [`Conn::pin`] keeps them, looked up before any of them
/// changes. One that can't be (gone already) stays as it is, so only its own row fails.
pub(crate) fn pin_all(c: &mut dyn Conn, paths: &[String]) -> Vec<String> {
    paths.iter().map(|p| c.pin(p).unwrap_or_else(|_| p.clone())).collect()
}

/// A cancelled transfer says so in the app's words.
fn cancelled(e: String) -> String {
    if e == remote::CANCELLED { CANCELLED.into() } else { e }
}

pub(crate) fn child(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

// ---------------------------------------------------------------------------------------------
// Listing and searching

/// Lists pane `p`'s server folder, or searches it, on a thread. Both come in pages: a big
/// folder shows as the service sends it (OneDrive's 1,000 items at a time).
pub fn load(s: &mut State, p: usize, request: u64) {
    let Location::Server { server, path, find } = s.panes[p].loc.clone() else { return };
    let show_hidden = s.settings.show_hidden;
    let pool = s.servers.pool.clone();
    let live = s.live[p].clone();
    let pane = &mut s.panes[p];
    pane.loading = true;
    pane.error = None;
    pane.free = None;
    background(s, move |emit| {
        let listed = |part, result| Msg::Listed { pane: p, request, part, result, at: None };
        let dir = server.path(&path);
        let alive = || live.load(Ordering::Relaxed) == request;
        let mut first = true;
        let Some(text) = find else {
            let result = catch_panic(t!("common.list"), || {
                with(&pool, &server, |c| {
                    c.list_pages(&dir, &mut |items, more| {
                        let entries = items.into_iter().filter(|i| show_hidden || !i.name.starts_with('.')).map(entry).collect();
                        emit(listed(Part::Page { first, more }, Ok(entries)));
                        first = false;
                        alive()
                    })
                })
            });
            if let Err(e) = result {
                emit(listed(Part::Page { first, more: false }, Err(e)));
            }
            return;
        };
        let result = catch_panic(t!("common.search_task"), || {
            with(&pool, &server, |c| {
                search(c, &dir, &text, show_hidden, &alive, &mut |entries, more| {
                    emit(listed(Part::Page { first, more }, Ok(entries)));
                    first = false;
                })
            })
        });
        if let Err(e) = result {
            emit(listed(Part::Page { first, more: false }, Err(e)));
        }
    });
}

/// Searches `dir` and every folder below it for names holding all of `text`'s words, folder by
/// folder, the nearest first. Each result's id is its path from `dir`.
fn search(c: &mut dyn Conn, dir: &str, text: &str, show_hidden: bool, alive: &dyn Fn() -> bool, page: &mut dyn FnMut(Vec<Entry>, bool)) -> Result<(), String> {
    let words = crate::finder::words(text);
    let mut pager = crate::finder::Pager::new(page);
    let mut todo = VecDeque::from([String::new()]);
    let mut buf = Vec::new();
    while let Some(rel) = todo.pop_front() {
        if !alive() || pager.full() {
            break;
        }
        let items = match c.list(&if rel.is_empty() { dir.to_string() } else { child(dir, &rel) }) {
            Ok(v) => v,
            Err(e) if rel.is_empty() => return Err(e),
            // A folder that can't be read is passed over.
            Err(_) => continue,
        };
        for it in items {
            if !show_hidden && it.name.starts_with('.') {
                continue;
            }
            let id = if rel.is_empty() { it.name.clone() } else { format!("{rel}/{}", it.name) };
            // Links aren't followed: one back up would go round forever. Nor is what a walk
            // passes over (Telegram's chats).
            if it.is_dir && !it.link && !c.passed_over(&child(dir, &id)) {
                todo.push_back(id.clone());
            }
            if crate::finder::matches_in(&words, &it.name, &mut buf) {
                pager.push(Entry { id, ..entry(it) });
            }
        }
    }
    pager.flush(false);
    Ok(())
}

/// The folders in `path` of `server`, for the tree.
pub fn folders(pool: &Pool, server: &Server, path: &[String], show_hidden: bool) -> Result<Vec<String>, String> {
    let dir = server.path(path);
    with(pool, server, |c| c.list(&dir)).map(|v| v.into_iter().filter(|i| i.is_dir && (show_hidden || !i.name.starts_with('.'))).map(|i| i.name).collect())
}

// ---------------------------------------------------------------------------------------------
// Opening, copying, moving

/// Opens a file of a server: downloaded to a temp folder first, as a row of the queue, and
/// opened when it arrives. A copy there from an earlier Abrir, as big and as new, opens at once.
pub fn open_file(s: &mut State, p: usize, item: &Entry) {
    let loc = s.panes[p].loc.clone();
    let (Location::Server { server, .. }, Some(path)) = (&loc, path_of(&loc, item)) else { return };
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (&server.id, &path).hash(&mut h);
    let dir = std::env::temp_dir().join("OpenExplorer-abrir").join(format!("{:016x}", h.finish()));
    let ready = dir.join(ops::windows_name(&item.name));
    let fresh = std::fs::metadata(&ready).ok().is_some_and(|m| Some(m.len()) == item.size && item.modified.is_some() && m.modified().ok() == item.modified);
    if fresh {
        if let Err(e) = ops::open(&ready) {
            crate::fail(s, e);
        }
        return;
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        crate::fail(s, tr!("common.couldnt_create_the_temporary_folder", error = e));
        return;
    }
    let _ = std::fs::remove_file(&ready);
    download(s, &loc, vec![item.clone()], dir, Then::Open, Vec::new());
}

/// Runs a server job on a thread, then reloads `reload` and says how it went.
fn job(s: &State, server: &Server, reload: Vec<Location>, work: impl FnOnce(&mut dyn Conn) -> Result<String, String> + Send + 'static) {
    let (pool, server) = (s.servers.pool.clone(), server.clone());
    background(s, move |emit| emit(Msg::Done { reload, result: catch_panic(t!("common.work_on_the_server"), || with(&pool, &server, work)) }));
}

/// How deep a download goes into folders (links followed, as the copy follows them): a link back
/// up would otherwise go round forever.
const DEEPEST: usize = 64;

/// The bytes the file or folder at `path` holds, as far down as a download goes.
pub(crate) fn measure(c: &mut dyn Conn, path: &str, stop: &dyn Fn() -> bool) -> u64 {
    let mut total = 0;
    let mut todo = vec![(path.to_string(), 0)];
    while let Some((dir, depth)) = todo.pop() {
        if stop() {
            break;
        }
        let items = c.list(&dir).unwrap_or_default();
        if items.iter().any(|it| it.is_dir) {
            c.read_ahead(&dir);
        }
        for it in items {
            match it.is_dir {
                true if depth < DEEPEST && !c.passed_over(&child(&dir, &it.name)) => todo.push((child(&dir, &it.name), depth + 1)),
                true => {}
                false => total += it.size.unwrap_or(0),
            }
        }
    }
    total
}

/// Runs `batch`'s rows on `server`, up to `at_once` at a time, each worker with a connection of
/// its own, one connection left over for the panes' listings; then reloads `reload` and says how
/// it went. `prepare` runs first, on one connection, and gives what the rows share. A worker
/// takes a run of rows that `joins` (up to the connection's [`Conn::batches`]) for one `step`,
/// which gives each its result; the others one at a time.
///
/// The system sleeping can end a worker's connection without a word: once it woke (the pool's
/// [`Pool::wakes`] moved on), the worker takes a new connection before its next rows, as it
/// does after a failed row whose connection no longer answers; and a row that failed across
/// the sleep goes again, once, on the new one, if `again` says doing it twice is safe (`step`
/// must then do it to the same place).
#[allow(clippy::too_many_arguments)]
fn transfer<P: Send + Sync + 'static>(
    s: &State,
    server: &Server,
    reload: Vec<Location>,
    at_once: usize,
    slots: Arc<crate::work::Slots>,
    batch: transfers::Batch,
    prepare: impl FnOnce(&mut dyn Conn, &transfers::Batch) -> Result<P, String> + Send + 'static,
    joins: impl Fn(&P, usize) -> bool + Send + Sync + 'static,
    again: impl Fn(&P, usize) -> bool + Send + Sync + 'static,
    step: impl Fn(&mut dyn Conn, &P, &[(usize, &Progress)]) -> Vec<Result<(), String>> + Send + Sync + 'static,
) {
    let workers = at_once.min(server.limit().saturating_sub(1)).min(batch.rows().len()).max(1);
    let (pool, server) = (s.servers.pool.clone(), server.clone());
    background(s, move |emit| {
        let result = catch_panic(t!("servers.transfer"), || {
            let shared = with(&pool, &server, |c| prepare(c, &batch))?;
            let next = std::sync::atomic::AtomicUsize::new(0);
            let failed = std::sync::Mutex::new(None);
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    let slots = &slots;
                    scope.spawn(|| {
                        let lease = |work: &mut dyn FnMut(&mut dyn Conn) -> Result<bool, String>| with(&pool, &server, |c| work(c));
                        // A worker that couldn't log in leaves its rows to the others.
                        if let Err(e) = worker(&lease, &|| pool.wakes(), &patience, slots, &batch, &next, &shared, &joins, &again, &step) {
                            failed.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(e);
                        }
                    });
                }
            });
            if let Some(e) = failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
                batch.abandon(&e);
            }
            batch.summary()
        });
        emit(Msg::Done { reload, result });
    });
}

/// How many times, and how far apart, a worker logs in again when it can't just after a wake:
/// the network takes a few seconds to come back, Wi-Fi more.
const LOGINS_AFTER_A_WAKE: u32 = 15;
const BETWEEN_LOGINS: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether a worker tries to log in again after its `n`th failure following a wake, having
/// waited a moment.
fn patience(n: u32) -> bool {
    n <= LOGINS_AFTER_A_WAKE && {
        std::thread::sleep(BETWEEN_LOGINS);
        true
    }
}

/// How a worker of [`transfer`] gets a connection: it runs `work` on one, which says whether to
/// go on over a new one.
type Lease<'a> = dyn Fn(&mut dyn FnMut(&mut dyn Conn) -> Result<bool, String>) -> Result<bool, String> + 'a;

/// What a worker of [`transfer`] does with a run of rows on a connection: each one's result.
type RunRows<'a, P> = dyn Fn(&mut dyn Conn, &P, &[(usize, &Progress)]) -> Vec<Result<(), String>> + 'a;

/// One worker of [`transfer`]: takes rows in turn over a connection from `lease`, and over a new
/// one once `wakes` moved on (the system slept) or after a failed row whose connection no
/// longer answers. A row that failed across a sleep goes again, once, if `again` allows. A
/// login failing right after a wake is tried again while `patience` allows (the network may not
/// be back yet); else an error is a connection that couldn't be made.
#[allow(clippy::too_many_arguments)]
fn worker<P>(
    lease: &Lease,
    wakes: &dyn Fn() -> u64,
    patience: &dyn Fn(u32) -> bool,
    slots: &crate::work::Slots,
    batch: &transfers::Batch,
    next: &std::sync::atomic::AtomicUsize,
    shared: &P,
    joins: &dyn Fn(&P, usize) -> bool,
    again: &dyn Fn(&P, usize) -> bool,
    step: &RunRows<P>,
) -> Result<(), String> {
    let done = || next.load(Ordering::Relaxed) >= batch.rows().len() || batch.rows().iter().all(|p| p.over());
    if done() {
        return Ok(());
    }
    // Nothing left that anyone wants: every row over or cancelled.
    let wanted = || !batch.rows().iter().all(|p| p.over() || p.cancelled());
    // A row taken that doesn't join the run before it starts the next; and rows that failed
    // across a sleep, to go again on a new connection.
    let mut held = None;
    let mut redo: Vec<(usize, &Progress)> = Vec::new();
    // The last connection ended for a wake, and how many logins failed since.
    let (mut woke, mut tries) = (false, 0);
    loop {
        // The wake count when the last connection was had: a wake while waiting for one isn't
        // what ended it.
        let mut since = wakes();
        // Whether to go on over a new connection.
        let ran = lease(&mut |c| {
            since = wakes();
            // The slot comes once the connection is held: a worker waiting for the server's pool
            // (two batches on one server) holds none, so it doesn't keep another transfer from
            // starting.
            let Some(_slot) = slots.acquire_unless(|| redo.is_empty() && held.is_none() && done()) else { return Ok(false) };
            if !redo.is_empty() {
                let rows = std::mem::take(&mut redo);
                for ((_, p), r) in rows.iter().zip(step(c, shared, &rows)) {
                    if p.stage() != Stage::Skipped {
                        p.end(r);
                    }
                }
            }
            let most = c.batches().0.max(1);
            loop {
                let Some(first) = held.take().or_else(|| batch.next(next)) else { return Ok(false) };
                // The system slept since this connection was made: this row and the next go over
                // a new one.
                if wakes() != since {
                    held = Some(first);
                    return Ok(true);
                }
                let mut rows = vec![first];
                while joins(shared, first.0) && rows.len() < most {
                    match batch.next(next) {
                        Some(r) if joins(shared, r.0) => rows.push(r),
                        other => {
                            held = other;
                            break;
                        }
                    }
                }
                let results = step(c, shared, &rows);
                let slept = wakes() != since;
                let mut broken = false;
                for ((i, p), r) in rows.iter().zip(results) {
                    if p.stage() == Stage::Skipped {
                        continue;
                    }
                    let lost = r.as_ref().is_err_and(|e| *e != CANCELLED) && !p.cancelled();
                    if lost && slept && again(shared, *i) {
                        // From the start: what got through before counts again.
                        p.sub_bytes(p.bytes.load(Ordering::Relaxed));
                        redo.push((*i, *p));
                        continue;
                    }
                    broken |= lost && !slept;
                    p.end(r);
                }
                if slept || broken && !c.alive() {
                    return Ok(true);
                }
            }
        });
        match ran {
            Ok(true) => (woke, tries) = (wakes() != since, 0),
            Ok(false) => return Ok(()),
            // Just woke: the network may not be back yet. Unless nothing is left to do.
            Err(_) if woke && wanted() && patience(tries + 1) => tries += 1,
            // Couldn't log in: the rows it was holding end so; the others are left to the other
            // workers.
            Err(e) => {
                for (_, p) in redo.drain(..) {
                    p.end(Err(e.clone()));
                }
                if let Some((_, p)) = held.take() {
                    p.end(Err(e.clone()));
                }
                return Err(e);
            }
        }
    }
}

fn child_place(place: &str, name: &str) -> String {
    let s = shown(name);
    if place.is_empty() { s } else { format!("{place}{}{s}", crate::model::SHOWN_SEP) }
}

/// Downloads `items` of the server folder `from` into the folder `dst` on the computer, a row
/// each in the queue, several at once; then `then` (Recortar: deleting them from the server).
pub fn download(s: &mut State, from: &Location, items: Vec<Entry>, dst: PathBuf, then: Then, reload: Vec<Location>) {
    let Location::Server { server, .. } = from else { return };
    let paths: Vec<String> = items.iter().filter_map(|e| path_of(from, e)).collect();
    let to = End::local(&dst);
    let batch = transfers::queue(&mut s.transfers, s.waker.clone(), Op::Download, items.iter().map(|e| (end(from, Some(&e.name)), to.clone())));
    let at_once = usize::from(s.settings.downloads);
    s.download_slots.set_limit(at_once);
    let slots = s.download_slots.clone();
    let may_have_more = items.len() > 1 || items.iter().any(|e| e.is_dir);
    let resolver = (then != Then::Open).then(|| crate::actions::make_resolver(s, Op::Download, may_have_more, &batch));
    let src_root = end(from, None).text;
    let sizes: Vec<(bool, Option<u64>, String)> = items.iter().zip(&paths).map(|(e, p)| (e.is_dir, e.size, p.clone())).collect();
    // A file cut short by a sleep is fetched again into the same place; a folder isn't, its
    // conflicts having been settled item by item.
    let files: Vec<bool> = items.iter().map(|e| !e.is_dir).collect();
    let prepare = move |c: &mut dyn Conn, batch: &transfers::Batch| {
        for (p, (is_dir, size, path)) in batch.rows().iter().zip(&sizes) {
            p.size(if *is_dir { measure(c, path, &|| p.cancelled()) } else { size.unwrap_or(0) });
        }
        // Each item as it is now, whatever Recortar does to the others meanwhile.
        let paths = pin_all(c, &paths);
        // The names the rows took in `dst`, before their files are made, and where each row
        // went: one going again lands where it was going, not beside it.
        Ok((std::sync::Mutex::new(HashSet::<PathBuf>::new()), paths, std::sync::Mutex::new(HashMap::<usize, (PathBuf, bool)>::new())))
    };
    type Shared = (std::sync::Mutex<HashSet<PathBuf>>, Vec<String>, std::sync::Mutex<HashMap<usize, (PathBuf, bool)>>);
    let one = move |c: &mut dyn Conn, (claimed, paths, placed): &Shared, i: usize, p: &Progress| {
        let e = &items[i];
        let raw_name = ops::windows_name(&e.name);
        let desired = dst.join(&raw_name);
        let before = placed.lock().unwrap_or_else(|e| e.into_inner()).get(&i).cloned();
        let (local, created) = if let Some(before) = before {
            before
        } else {
            let chosen = match &resolver {
                None => {
                    let mut claimed = claimed.lock().unwrap_or_else(|e| e.into_inner());
                    let local = ops::unique_where(&dst, &raw_name, &|p| claimed.contains(p));
                    claimed.insert(local.clone());
                    (local, true)
                }
                Some(res) => {
                    if e.is_dir {
                        if desired.is_dir() {
                            claimed.lock().unwrap_or_else(|e| e.into_inner()).insert(desired.clone());
                            (desired, false)
                        } else if desired.exists() {
                            let free = conflict::numbered_local(&dst, &raw_name, true, &|p| claimed.lock().unwrap_or_else(|e| e.into_inner()).contains(p));
                            let renamed = free.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| raw_name.clone());
                            let dst_info = FileInfo::local(&desired).unwrap_or_else(|| FileInfo {
                                name: raw_name.clone(),
                                place: dst.display().to_string(),
                                is_dir: false,
                                size: None,
                                modified: None,
                                kind: conflict::kind_of(&raw_name, false, None),
                            });
                            match res.resolve(FileInfo::entry(e, src_root.clone()), dst_info, renamed, || p.cancelled()) {
                                Decision::Cancel => return Err(CANCELLED.into()),
                                Decision::Skip => {
                                    p.skip();
                                    return Ok(());
                                }
                                Decision::KeepBoth | Decision::Replace => {
                                    let mut g = claimed.lock().unwrap_or_else(|e| e.into_inner());
                                    let free = conflict::numbered_local(&dst, &raw_name, true, &|p| g.contains(p));
                                    g.insert(free.clone());
                                    (free, true)
                                }
                            }
                        } else {
                            let mut g = claimed.lock().unwrap_or_else(|e| e.into_inner());
                            if !g.contains(&desired) {
                                g.insert(desired.clone());
                                (desired, true)
                            } else {
                                let free = conflict::numbered_local(&dst, &raw_name, true, &|p| g.contains(p));
                                g.insert(free.clone());
                                (free, true)
                            }
                        }
                    } else {
                        let (exists_on_disk, renamed_name) = {
                            let mut g = claimed.lock().unwrap_or_else(|e| e.into_inner());
                            if !desired.exists() && !g.contains(&desired) {
                                g.insert(desired.clone());
                                (false, String::new())
                            } else {
                                let free = conflict::numbered_local(&dst, &raw_name, false, &|p| g.contains(p));
                                let rn = free.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| raw_name.clone());
                                (desired.exists(), rn)
                            }
                        };
                        if !exists_on_disk && renamed_name.is_empty() {
                            (desired, true)
                        } else if !exists_on_disk {
                            let mut g = claimed.lock().unwrap_or_else(|e| e.into_inner());
                            let free = conflict::numbered_local(&dst, &raw_name, false, &|p| g.contains(p));
                            g.insert(free.clone());
                            (free, true)
                        } else {
                            let dst_info = FileInfo::local(&desired).unwrap_or_else(|| FileInfo {
                                name: raw_name.clone(),
                                place: dst.display().to_string(),
                                is_dir: false,
                                size: None,
                                modified: None,
                                kind: conflict::kind_of(&raw_name, false, None),
                            });
                            match res.resolve(FileInfo::entry(e, src_root.clone()), dst_info, renamed_name, || p.cancelled()) {
                                Decision::Cancel => return Err(CANCELLED.into()),
                                Decision::Skip => {
                                    p.skip();
                                    return Ok(());
                                }
                                Decision::Replace if !desired.is_dir() => {
                                    let mut g = claimed.lock().unwrap_or_else(|e| e.into_inner());
                                    if g.contains(&desired) {
                                        let free = conflict::numbered_local(&dst, &raw_name, false, &|p| g.contains(p));
                                        g.insert(free.clone());
                                        (free, true)
                                    } else {
                                        g.insert(desired.clone());
                                        (desired, false)
                                    }
                                }
                                Decision::KeepBoth | Decision::Replace => {
                                    let mut g = claimed.lock().unwrap_or_else(|e| e.into_inner());
                                    let free = conflict::numbered_local(&dst, &raw_name, false, &|p| g.contains(p));
                                    g.insert(free.clone());
                                    (free, true)
                                }
                            }
                        }
                    }
                }
            };
            placed.lock().unwrap_or_else(|e| e.into_inner()).insert(i, chosen.clone());
            chosen
        };
        let mut kept = false;
        let place = if e.is_dir { child_place(&src_root, &e.name) } else { src_root.clone() };
        if let Err(err) = fetch(c, &paths[i], e.is_dir, e.modified, &local, created, &place, resolver.as_ref(), &mut kept, p, 0) {
            // What arrived of an item cancelled midway is no use (never remove pre-existing files/folders).
            if err == CANCELLED && created {
                let _ = if e.is_dir { std::fs::remove_dir_all(&local) } else { std::fs::remove_file(&local) };
            }
            return Err(err);
        }
        match then {
            Then::Nothing => Ok(()),
            Then::Trash => if !kept { c.remove(&paths[i], e.is_dir) } else { Ok(()) },
            Then::Open => ops::open(&local),
        }
    };
    let step = move |c: &mut dyn Conn, shared: &Shared, rows: &[(usize, &Progress)]| rows.iter().map(|(i, p)| one(c, shared, *i, p)).collect();
    transfer(s, server, reload, at_once, slots, batch, prepare, |_, _| false, move |_, i| files[i], step);
}

/// A file or a folder and all it holds, from `path` on the server to `local`, `depth` folders
/// down from where the download started. Writes files via a `.openexplorer-part` temp file so
/// overwriting an existing file is atomic and cancellation never destroys the previous file.
#[allow(clippy::too_many_arguments)]
fn fetch(
    c: &mut dyn Conn,
    path: &str,
    is_dir: bool,
    modified: Option<SystemTime>,
    local: &Path,
    created: bool,
    src_place: &str,
    resolver: Option<&Resolver>,
    kept: &mut bool,
    p: &Progress,
    depth: usize,
) -> Result<(), String> {
    if p.cancelled() {
        return Err(CANCELLED.into());
    }
    if is_dir {
        if depth > DEEPEST {
            return Err(tr!("common.path_too_many_folders_inside", path));
        }
        if created || !local.exists() {
            std::fs::create_dir_all(local).map_err(|e| tr!("servers.couldnt_create_local_error", local = local.display(), error = e))?;
        }
        let mut child_taken = HashSet::<PathBuf>::new();
        for it in c.list(path)? {
            if it.is_dir && c.passed_over(&child(path, &it.name)) {
                continue;
            }
            let raw_name = ops::windows_name(&it.name);
            let desired = local.join(&raw_name);
            let (to, child_created) = match resolver {
                None => {
                    let to = ops::unique_where(local, &raw_name, &|x| child_taken.contains(x));
                    child_taken.insert(to.clone());
                    (to, true)
                }
                Some(res) => {
                    if it.is_dir && desired.is_dir() {
                        child_taken.insert(desired.clone());
                        (desired, false)
                    } else if desired.exists() {
                        let free = conflict::numbered_local(local, &raw_name, it.is_dir, &|x| child_taken.contains(x));
                        let renamed = free.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| raw_name.clone());
                        let dst_info = FileInfo::local(&desired).unwrap_or_else(|| FileInfo {
                            name: raw_name.clone(),
                            place: local.display().to_string(),
                            is_dir: desired.is_dir(),
                            size: None,
                            modified: None,
                            kind: conflict::kind_of(&raw_name, desired.is_dir(), None),
                        });
                        match res.resolve(FileInfo::remote(&it, src_place.to_string()), dst_info, renamed, || p.cancelled()) {
                            Decision::Cancel => return Err(CANCELLED.into()),
                            Decision::Skip => {
                                *kept = true;
                                p.unsize(it.size.unwrap_or(0));
                                continue;
                            }
                            Decision::Replace if !it.is_dir && !desired.is_dir() && !child_taken.contains(&desired) => {
                                child_taken.insert(desired.clone());
                                (desired, false)
                            }
                            Decision::KeepBoth | Decision::Replace => {
                                let free = conflict::numbered_local(local, &raw_name, it.is_dir, &|x| child_taken.contains(x));
                                child_taken.insert(free.clone());
                                (free, true)
                            }
                        }
                    } else if !child_taken.contains(&desired) {
                        child_taken.insert(desired.clone());
                        (desired, true)
                    } else {
                        let free = conflict::numbered_local(local, &raw_name, it.is_dir, &|x| child_taken.contains(x));
                        child_taken.insert(free.clone());
                        (free, true)
                    }
                }
            };
            let next_place = if it.is_dir { child_place(src_place, &it.name) } else { src_place.to_string() };
            fetch(c, &child(path, &it.name), it.is_dir, it.modified, &to, child_created, &next_place, resolver, kept, p, depth + 1)?;
        }
        return Ok(());
    }
    let part = ops::part_path(local);
    let mut file = std::fs::File::create_new(&part).map_err(|e| tr!("servers.couldnt_create_local_error", local = local.display(), error = e))?;
    let mut last = 0;
    let got = c.download(path, &mut file, &mut |n| {
        p.reached(&mut last, n);
        !p.cancelled()
    });
    if let Err(e) = got {
        drop(file);
        let _ = std::fs::remove_file(&part);
        return Err(cancelled(e));
    }
    // Dated as on the server, as a copy on the disk is.
    if let Some(m) = modified {
        let _ = file.set_modified(m);
    }
    drop(file);
    if let Err(e) = std::fs::rename(&part, local) {
        let _ = std::fs::remove_file(&part);
        return Err(tr!("servers.couldnt_create_local_error", local = local.display(), error = e));
    }
    Ok(())
}

/// Uploads `sources` (files and folders on the computer) into the server folder `to` shows, a
/// row each in the queue, several at once, prompting on destination collisions (or merging
/// existing folders). With `remove` (Recortar), each original goes to the Recycle Bin once all
/// of it arrived without skipped items.
pub fn upload(s: &mut State, sources: Vec<PathBuf>, to: &Location, remove: bool, reload: Vec<Location>) {
    let Some((server, dir)) = target(to) else {
        s.status = t!("servers.open_a_folder_on_the").into();
        return;
    };
    let server = server.clone();
    let dest = end(to, None);
    let (sources, under_way) = transfers::not_under_way(&s.transfers, sources, &dest);
    if under_way > 0 {
        s.status = tn!("transfers.already_under_way", under_way);
    }
    if sources.is_empty() {
        return;
    }
    let op = if remove { Op::Move } else { Op::Upload };
    let batch = transfers::queue(&mut s.transfers, s.waker.clone(), op, sources.iter().map(|p| (End::local(p), dest.clone())));
    let at_once = usize::from(s.settings.uploads);
    s.upload_slots.set_limit(at_once);
    let slots = s.upload_slots.clone();
    let may_have_more = sources.len() > 1 || sources.iter().any(|p| p.is_dir());
    let resolver = crate::actions::make_resolver(s, op, may_have_more, &batch);
    let dst_place = dest.text;
    let measured = sources.clone();
    let listed = dir.clone();
    let (by_path, files): (bool, Vec<bool>) = (server.protocol.by_path(), sources.iter().map(|p| !p.is_dir()).collect());
    let prepare = move |c: &mut dyn Conn, batch: &transfers::Batch| {
        // Each row's size, and which are files small enough to go in one batch with others.
        let largest = c.batches().1;
        let mut small = Vec::new();
        for (p, src) in batch.rows().iter().zip(&measured) {
            let size = ops::measure(src, &|| p.cancelled());
            p.size(size);
            small.push(!src.is_dir() && size <= largest);
        }
        // Lowercased: a server on Windows (or many NAS) takes "Nota.txt" and "nota.txt" for one
        // file, and an upload under the other spelling would replace it.
        let existing: HashMap<String, Item> = c.list(&listed)?.into_iter().map(|i| (i.name.to_lowercase(), i)).collect();
        let taken: HashSet<String> = existing.keys().cloned().collect();
        Ok((std::sync::Mutex::new((existing, taken)), small, Went::default()))
    };
    // What the folder holds already, and the names taken there since.
    type Taken = std::sync::Mutex<(HashMap<String, Item>, HashSet<String>)>;
    // Where each row went: its target, whether a folder, merged into, replacing a file.
    type Went = std::sync::Mutex<HashMap<usize, (String, bool, bool, bool)>>;
    let step = move |c: &mut dyn Conn, (state, _, went): &(Taken, Vec<bool>, Went), rows: &[(usize, &Progress)]| {
        enum Action {
            /// `replace`: the target is a file already on the server that this one overwrites, so
            /// a cancelled or failed send never removes it (it isn't the upload's to remove).
            Send { idx: usize, target: String, is_dir: bool, merge: bool, replace: bool },
            Skip,
            Cancel,
        }
        let mut actions = Vec::with_capacity(rows.len());
        let mut to_batch: Vec<(usize, String, PathBuf, bool)> = Vec::new();
        for (i, p) in rows {
            // A row going again (cut short by a sleep) goes where it was going: its conflict
            // isn't asked about again, nor another name taken.
            let before = went.lock().unwrap_or_else(|e| e.into_inner()).get(i).cloned();
            let act = match before {
                Some((target, is_dir, merge, replace)) => Action::Send { idx: *i, target, is_dir, merge, replace },
                None => {
                    let src = &sources[*i];
                    let is_dir = src.is_dir();
                    let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let key = name.to_lowercase();
                    let ex = {
                        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
                        let ex = g.0.get(&key).cloned();
                        if ex.is_none() && !g.1.contains(&key) {
                            g.1.insert(key.clone());
                        }
                        ex
                    };
                    match ex {
                        None => Action::Send { idx: *i, target: child(&dir, &name), is_dir, merge: false, replace: false },
                        Some(ex) if is_dir && ex.is_dir => {
                            Action::Send { idx: *i, target: child(&dir, &ex.name), is_dir: true, merge: true, replace: false }
                        }
                        Some(ex) => {
                            let renamed = {
                                let g = state.lock().unwrap_or_else(|e| e.into_inner());
                                free_name(&name, is_dir, &g.1)
                            };
                            let src_info = FileInfo::local(src).unwrap_or_else(|| FileInfo {
                                name: name.clone(),
                                place: src.parent().map(|p| p.display().to_string()).unwrap_or_default(),
                                is_dir,
                                size: None,
                                modified: None,
                                kind: conflict::kind_of(&name, is_dir, None),
                            });
                            match resolver.resolve(src_info, FileInfo::remote(&ex, dst_place.clone()), renamed, || p.cancelled()) {
                                Decision::Cancel => Action::Cancel,
                                Decision::Skip => Action::Skip,
                                Decision::Replace if !is_dir && !ex.is_dir => {
                                    Action::Send { idx: *i, target: child(&dir, &ex.name), is_dir: false, merge: false, replace: true }
                                }
                                Decision::KeepBoth | Decision::Replace => {
                                    let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
                                    let free = free_name(&name, is_dir, &g.1);
                                    g.1.insert(free.to_lowercase());
                                    Action::Send { idx: *i, target: child(&dir, &free), is_dir, merge: false, replace: false }
                                }
                            }
                        }
                    }
                }
            };
            if let Action::Send { idx, target, is_dir, merge, replace } = &act {
                went.lock().unwrap_or_else(|e| e.into_inner()).insert(*idx, (target.clone(), *is_dir, *merge, *replace));
            }
            if let Action::Send { idx, target, is_dir: false, replace, .. } = &act
                && rows.len() > 1
            {
                to_batch.push((idx.to_owned(), target.clone(), sources[*idx].clone(), *replace));
            }
            actions.push(act);
        }

        // Fast batch path when all rows in this group are small files to upload.
        if to_batch.len() == rows.len() && rows.len() > 1 {
            let files: Vec<(String, PathBuf)> = to_batch.iter().map(|(_, t, p, _)| (t.clone(), p.clone())).collect();
            let mut last = vec![0u64; rows.len()];
            let sent = c.upload_files(&files, &mut |k, n| {
                let p = rows[k].1;
                p.reached(&mut last[k], n);
                !p.cancelled()
            });
            return rows
                .iter()
                .zip(to_batch)
                .zip(sent)
                .map(|(((i, _), (_, target, _, replace)), r)| {
                    if let Err(e) = r.map_err(cancelled) {
                        // What a cancelled send left is removed, unless the file was there before.
                        if e == CANCELLED && !replace {
                            let _ = c.remove(&target, false);
                        }
                        return Err(e);
                    }
                    if remove {
                        trash::delete(&sources[*i]).map_err(|e| tr!("servers.uploaded_but_couldnt_move_the", error = e))?;
                    }
                    Ok(())
                })
                .collect();
        }

        rows.iter()
            .zip(actions)
            .map(|((i, p), act)| match act {
                Action::Cancel => Err(CANCELLED.into()),
                Action::Skip => {
                    p.skip();
                    Ok(())
                }
                Action::Send { target, is_dir, merge, replace, .. } => {
                    let mut kept = false;
                    let place = if is_dir { child_place(&dst_place, &sources[*i].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()) } else { dst_place.clone() };
                    let r = send(c, &sources[*i], &target, merge, &place, &resolver, &mut kept, p);
                    if let Err(e) = r {
                        // What a cancelled send left is removed, unless it was there before: a
                        // folder merged into, or a file this one replaces.
                        if e == CANCELLED && !merge && !replace {
                            let _ = c.remove(&target, is_dir);
                        }
                        return Err(e);
                    }
                    if remove && !kept {
                        trash::delete(&sources[*i]).map_err(|e| tr!("servers.uploaded_but_couldnt_move_the", error = e))?;
                    }
                    Ok(())
                }
            })
            .collect()
    };
    // A file cut short by a sleep is sent again where a second sending replaces the first (a
    // file server's path), not where it would be a second file. A folder isn't: what of it
    // arrived would be taken for conflicts.
    let again = move |_: &(Taken, Vec<bool>, Went), i: usize| by_path && files[i];
    transfer(s, &server, reload, at_once, slots, batch, prepare, |(_, small, _): &(_, Vec<bool>, _), i| small[i], again, step);
}

/// `name`, or the first "nome (2).ext" whose lowercase isn't in `taken` (lowercased names).
pub(crate) fn free_name(name: &str, is_dir: bool, taken: &HashSet<String>) -> String {
    if !taken.contains(&name.to_lowercase()) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && !is_dir => name.split_at(i),
        _ => (name, ""),
    };
    (2..).map(|k| format!("{stem} ({k}){ext}")).find(|n| !taken.contains(&n.to_lowercase())).expect("some number is free")
}

/// A file or a folder and all it holds, from the computer to `target` on the server.
#[allow(clippy::too_many_arguments)]
fn send(c: &mut dyn Conn, src: &Path, target: &str, merge: bool, dst_place: &str, resolver: &Resolver, kept: &mut bool, p: &Progress) -> Result<(), String> {
    if p.cancelled() {
        return Err(CANCELLED.into());
    }
    if src.is_dir() {
        let existing: HashMap<String, Item> = if merge {
            c.list(target)?.into_iter().map(|i| (i.name.to_lowercase(), i)).collect()
        } else {
            c.mkdir(target)?;
            HashMap::new()
        };
        let mut taken: HashSet<String> = existing.keys().cloned().collect();
        let items = std::fs::read_dir(src).map_err(|e| tr!("servers.couldnt_read_src_error", src = src.display(), error = e))?;
        // Where the server takes files in batches, the folder's small files go together.
        let (most, largest) = c.batches();
        let mut small = Vec::new();
        for item in items {
            let item = item.map_err(|e| tr!("servers.couldnt_read_src_error", src = src.display(), error = e))?;
            let from = item.path();
            let raw_name = item.file_name().to_string_lossy().into_owned();
            let is_dir = from.is_dir();
            let key = raw_name.to_lowercase();
            let (child_name, child_merge) = match existing.get(&key) {
                None => {
                    let chosen = if taken.contains(&key) { free_name(&raw_name, is_dir, &taken) } else { raw_name.clone() };
                    taken.insert(chosen.to_lowercase());
                    (chosen, false)
                }
                Some(ex) if is_dir && ex.is_dir => (ex.name.clone(), true),
                Some(ex) => {
                    let renamed = free_name(&raw_name, is_dir, &taken);
                    let src_info = FileInfo::local(&from).unwrap_or_else(|| FileInfo {
                        name: raw_name.clone(),
                        place: src.display().to_string(),
                        is_dir,
                        size: None,
                        modified: None,
                        kind: conflict::kind_of(&raw_name, is_dir, None),
                    });
                    match resolver.resolve(src_info, FileInfo::remote(ex, dst_place.to_string()), renamed, || p.cancelled()) {
                        Decision::Cancel => return Err(CANCELLED.into()),
                        Decision::Skip => {
                            *kept = true;
                            p.unsize(ops::measure(&from, &|| p.cancelled()));
                            continue;
                        }
                        Decision::Replace if !is_dir && !ex.is_dir => (ex.name.clone(), false),
                        Decision::KeepBoth | Decision::Replace => {
                            let free = free_name(&raw_name, is_dir, &taken);
                            taken.insert(free.to_lowercase());
                            (free, false)
                        }
                    }
                }
            };
            let to = child(target, &child_name);
            match item.metadata() {
                Ok(m) if !is_dir && most > 1 && m.is_file() && m.len() <= largest => small.push((to, from)),
                _ => {
                    let next_place = if is_dir { child_place(dst_place, &child_name) } else { dst_place.to_string() };
                    send(c, &from, &to, child_merge, &next_place, resolver, kept, p)?;
                }
            }
        }
        for files in small.chunks(most.max(1)) {
            if p.cancelled() {
                return Err(CANCELLED.into());
            }
            let mut last = vec![0u64; files.len()];
            let sent = c.upload_files(files, &mut |k, n| {
                p.reached(&mut last[k], n);
                !p.cancelled()
            });
            if let Some(e) = sent.into_iter().find_map(Result::err) {
                return Err(cancelled(e));
            }
        }
        return Ok(());
    }
    let mut last = 0;
    c.upload_file(target, src, &mut |n| {
        p.reached(&mut last, n);
        !p.cancelled()
    })
    .map_err(cancelled)
}

/// Recortar and Colar within one server: each item moves into the folder `to` shows.
pub fn move_within(s: &mut State, from: &Location, items: Vec<Entry>, to: &Location, reload: Vec<Location>) {
    let Some((server, dst)) = target(to).map(|(sv, d)| (sv.clone(), d)) else { return };
    let paths: Vec<String> = items.iter().filter_map(|e| path_of(from, e)).collect();
    let batch = transfers::queue(&mut s.transfers, s.waker.clone(), Op::Move, items.iter().map(|e| (end(from, Some(&e.name)), end(to, None))));
    let at = server.clone();
    undo::server_job(s, &server, reload, |n| tr!("servers.move_items", items = undo::items(n)), move |c, rec| {
        let pinned = pin_all(c, &paths);
        // As many at once as the server takes in a batch (Dropbox's), else one at a time.
        let most = c.batches().0.max(1);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let mut more = true;
        while more {
            let mut rows = Vec::new();
            while rows.len() < most {
                let Some((i, p)) = batch.next(&next) else {
                    more = false;
                    break;
                };
                let (e, path) = (&items[i], &paths[i]);
                let into = child(&dst, &e.name);
                if *path == into {
                    p.end(Ok(()));
                } else if e.is_dir && (dst == *path || dst.starts_with(&format!("{path}/"))) {
                    p.end(Err(tr!("common.cant_move_the_folder_name", name = e.name)));
                } else {
                    rows.push((i, p, into));
                }
            }
            if rows.is_empty() {
                continue;
            }
            let moves: Vec<(String, String)> = rows.iter().map(|(i, _, into)| (pinned[*i].clone(), into.clone())).collect();
            for ((i, p, into), moved) in rows.into_iter().zip(c.rename_many(&moves)) {
                if moved.is_ok() {
                    rec.add([undo::Step::ServerMove { server: at.clone(), from: into, to: paths[i].clone() }]);
                }
                p.end(moved);
            }
        }
        batch.summary()
    });
}

/// Deletes `items` of `loc` from the server, for good.
pub fn delete(s: &mut State, loc: &Location, items: Vec<Entry>, reload: Vec<Location>, gone: crate::encrypted::Gone) {
    let Location::Server { server, .. } = loc else { return };
    let paths: Vec<(String, bool)> = items.iter().filter_map(|e| path_of(loc, e).map(|p| (p, e.is_dir))).collect();
    job(s, server, reload, move |c| delete_each(c, &paths, &gone));
}

/// Deletes each of `paths` (and whether it's a folder) in turn, up to the first that fails,
/// telling `gone` of each deleted.
fn delete_each(c: &mut dyn Conn, paths: &[(String, bool)], gone: &crate::encrypted::Gone) -> Result<String, String> {
    let pinned = pin_all(c, &paths.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>());
    for (i, ((path, is_dir), at)) in paths.iter().zip(&pinned).enumerate() {
        c.remove(at, *is_dir).map_err(|e| {
            let done = if i == 0 { String::new() } else { tr!("common.already_deleted_for_good_done", done = i) };
            tr!("common.couldnt_delete_path_error_done", path, error = e, done)
        })?;
        gone.done(path);
    }
    Ok(tn!("servers.deleted_for_good", paths.len()))
}

/// Renames `item` of `loc` to `name`, or with no item makes folder `name` in the folder shown.
pub fn name(s: &mut State, loc: &Location, item: Option<Entry>, name: String) {
    let Location::Server { server, path, .. } = loc else { return };
    let reload = vec![loc.clone()];
    match item {
        Some(item) => {
            let Some(from) = path_of(loc, &item) else { return };
            let to = child(from.rsplit_once('/').map_or("", |(d, _)| d), &name);
            // The encrypted folders kept in it follow it by what's recorded (`undo::arrived`).
            let (what, at) = (tr!("common.rename_name_to_new_name", name = item.name, new_name = name), Server::clone(server));
            let (tell, here) = (crate::actions::teller(s), loc.clone());
            undo::server_job(s, server, reload, move |_| what, move |c, rec| {
                c.rename(&from, &to)?;
                rec.add([undo::Step::ServerMove { server: at, from: to, to: from }]);
                tell(renamed_on_server(&here, &item, &name));
                if let Some(msg) = rename_settled(&here) {
                    tell(msg);
                }
                Ok(tr!("common.renamed_to_name", name))
            });
        }
        None => {
            let to = child(&server.path(path), &name);
            let (what, at) = (tr!("common.create_the_folder_name", name), Server::clone(server));
            undo::server_job(s, server, reload, move |_| what, move |c, rec| {
                c.mkdir(&to)?;
                rec.add([undo::Step::ServerRemoveDir { server: at, path: to }]);
                Ok(tr!("common.folder_name_created", name))
            });
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Adding, changing and removing accounts and servers

/// Category filter tabs in the "Registrar conta" window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Category {
    #[default]
    All,
    Personal,
    Business,
    Nas,
}

impl Category {
    pub const ALL: [Category; 4] = [Category::All, Category::Personal, Category::Business, Category::Nas];

    pub fn label(self) -> &'static str {
        match self {
            Category::All => t!("common.filter_all"),
            Category::Personal => t!("servers.personal"),
            Category::Business => t!("servers.business"),
            Category::Nas => "NAS",
        }
    }

    pub fn icon(self) -> &'static Icon {
        match self {
            Category::All => &crate::icons::CAT_ALL,
            Category::Personal => &crate::icons::CAT_PERSONAL,
            Category::Business => &crate::icons::CAT_BUSINESS,
            Category::Nas => &crate::icons::CAT_NAS,
        }
    }
}

/// Every cloud or server provider offered in the "Registrar conta" window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    GoogleDrive,
    Mega,
    Dropbox,
    B2,
    OneDrive,
    Telegram,
    Nextcloud,
    OwnCloud,
    Sftp,
    Ftp,
    WebDav,
    /// A cloud reached through WebDAV, ready-made (see `services.rs`).
    Service(Brand),
}

/// A selectable account or protocol entry (including multi-version variants like Custom Client ID
/// or OneDrive For Business), shown in popular dropdowns and in the A–Z list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderVariant {
    B2,
    Dropbox,
    DropboxCustom,
    Ftp,
    Ftps,
    GoogleDrive,
    GoogleDriveCustom,
    Mega,
    Nextcloud,
    OneDrive,
    OneDriveCustom,
    OneDriveBusiness,
    OwnCloud,
    Sftp,
    Telegram,
    WebDav,
    WebDavHttp,
    Service(Brand),
}

impl ProviderVariant {
    /// All supported variants sorted alphabetically (A–Z) for "Todas as nuvens": these and
    /// the services.
    const BUILT_IN: [ProviderVariant; 17] = [
        ProviderVariant::B2,
        ProviderVariant::Dropbox,
        ProviderVariant::DropboxCustom,
        ProviderVariant::Ftp,
        ProviderVariant::Ftps,
        ProviderVariant::GoogleDrive,
        ProviderVariant::GoogleDriveCustom,
        ProviderVariant::Mega,
        ProviderVariant::Nextcloud,
        ProviderVariant::OneDrive,
        ProviderVariant::OneDriveCustom,
        ProviderVariant::OneDriveBusiness,
        ProviderVariant::OwnCloud,
        ProviderVariant::Sftp,
        ProviderVariant::Telegram,
        ProviderVariant::WebDav,
        ProviderVariant::WebDavHttp,
    ];

    /// Every variant, A–Z by label.
    pub fn all_az() -> Vec<ProviderVariant> {
        let mut all: Vec<ProviderVariant> = ProviderVariant::BUILT_IN.into_iter().chain(crate::services::all().iter().map(|s| ProviderVariant::Service(s.brand))).collect();
        all.sort_by_key(|v| v.label().to_lowercase());
        all
    }

    pub fn provider(self) -> Provider {
        match self {
            ProviderVariant::Service(b) => Provider::Service(b),
            ProviderVariant::B2 => Provider::B2,
            ProviderVariant::Dropbox | ProviderVariant::DropboxCustom => Provider::Dropbox,
            ProviderVariant::Ftp | ProviderVariant::Ftps => Provider::Ftp,
            ProviderVariant::GoogleDrive | ProviderVariant::GoogleDriveCustom => Provider::GoogleDrive,
            ProviderVariant::Mega => Provider::Mega,
            ProviderVariant::Nextcloud => Provider::Nextcloud,
            ProviderVariant::OneDrive | ProviderVariant::OneDriveBusiness | ProviderVariant::OneDriveCustom => Provider::OneDrive,
            ProviderVariant::OwnCloud => Provider::OwnCloud,
            ProviderVariant::Sftp => Provider::Sftp,
            ProviderVariant::Telegram => Provider::Telegram,
            ProviderVariant::WebDav | ProviderVariant::WebDavHttp => Provider::WebDav,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ProviderVariant::B2 => "Backblaze B2",
            ProviderVariant::Dropbox => "Dropbox",
            ProviderVariant::DropboxCustom => "Dropbox Custom App Key",
            ProviderVariant::Ftp => "FTP",
            ProviderVariant::Ftps => "FTPS",
            ProviderVariant::GoogleDrive => "GoogleDrive",
            ProviderVariant::GoogleDriveCustom => "GoogleDrive Custom Client Id",
            ProviderVariant::Mega => "Mega",
            ProviderVariant::Nextcloud => "Nextcloud",
            ProviderVariant::OneDrive => "OneDrive",
            ProviderVariant::OneDriveCustom => "OneDrive Custom Client Id",
            ProviderVariant::OneDriveBusiness => "OneDrive For Business",
            ProviderVariant::OwnCloud => "OwnCloud",
            ProviderVariant::Sftp => "SFTP",
            ProviderVariant::Telegram => "Telegram",
            ProviderVariant::WebDav => "WebDav",
            ProviderVariant::WebDavHttp => "WebDav (HTTP)",
            ProviderVariant::Service(b) => Provider::Service(b).label(),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            ProviderVariant::B2 => t!("servers.use_your_key_id_and"),
            ProviderVariant::Dropbox => t!("servers.sign_in_with_your_dropbox"),
            ProviderVariant::DropboxCustom => t!("servers.use_your_own_dropbox_app"),
            ProviderVariant::Ftp => t!("servers.standard_ftp_connection_port_21"),
            ProviderVariant::Ftps => t!("servers.explicit_ftp_with_ssl_tls"),
            ProviderVariant::GoogleDrive => t!("servers.sign_in_with_your_google"),
            ProviderVariant::GoogleDriveCustom => t!("servers.use_your_own_google_cloud"),
            ProviderVariant::Mega => t!("servers.sign_in_with_e_mail"),
            ProviderVariant::Nextcloud => t!("servers.connect_your_nextcloud_server_via"),
            ProviderVariant::OneDrive => t!("servers.sign_in_with_your_personal"),
            ProviderVariant::OneDriveBusiness => t!("servers.sign_in_with_your_work"),
            ProviderVariant::OneDriveCustom => t!("servers.use_your_own_microsoft_entra"),
            ProviderVariant::OwnCloud => t!("servers.connect_your_owncloud_server_via"),
            ProviderVariant::Sftp => t!("servers.secure_transfer_over_ssh_port"),
            ProviderVariant::Telegram => t!("servers.private_storage_channel_in_your"),
            ProviderVariant::WebDav => t!("servers.secure_webdav_server_over_https"),
            ProviderVariant::WebDavHttp => t!("servers.unencrypted_webdav_server_port_80"),
            ProviderVariant::Service(b) => Provider::Service(b).subtitle(),
        }
    }

    pub fn icon(self) -> &'static Icon {
        self.provider().icon()
    }

    pub fn in_category(self, category: Category) -> bool {
        if let ProviderVariant::Service(b) = self {
            let business = crate::services::of(b).is_some_and(|s| s.business);
            return match category {
                Category::All => true,
                Category::Personal => !business,
                Category::Business => business,
                Category::Nas => false,
            };
        }
        match category {
            Category::All => true,
            Category::Personal => matches!(
                self,
                ProviderVariant::OneDrive
                    | ProviderVariant::OneDriveCustom
                    | ProviderVariant::GoogleDrive
                    | ProviderVariant::GoogleDriveCustom
                    | ProviderVariant::Dropbox
                    | ProviderVariant::DropboxCustom
                    | ProviderVariant::Mega
                    | ProviderVariant::Telegram
                    | ProviderVariant::Nextcloud
                    | ProviderVariant::OwnCloud
            ),
            Category::Business => matches!(
                self,
                ProviderVariant::OneDriveBusiness
                    | ProviderVariant::OneDriveCustom
                    | ProviderVariant::GoogleDrive
                    | ProviderVariant::GoogleDriveCustom
                    | ProviderVariant::Dropbox
                    | ProviderVariant::DropboxCustom
                    | ProviderVariant::B2
                    | ProviderVariant::Nextcloud
                    | ProviderVariant::OwnCloud
                    | ProviderVariant::Sftp
                    | ProviderVariant::WebDav
            ),
            Category::Nas => matches!(
                self,
                ProviderVariant::Nextcloud
                    | ProviderVariant::OwnCloud
                    | ProviderVariant::Sftp
                    | ProviderVariant::Ftp
                    | ProviderVariant::Ftps
                    | ProviderVariant::WebDav
                    | ProviderVariant::WebDavHttp
            ),
        }
    }

    pub fn matches_query(self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        let p = self.provider();
        // A word in another version's name picks that version: "ftps" finds FTPS, not plain FTP
        // through the provider's keywords.
        let names_sibling = |w: &str| p.versions().iter().any(|&v| v != self && v.label().to_lowercase().contains(w));
        q.split_whitespace().all(|w| {
            self.label().to_lowercase().contains(w)
                || self.description().to_lowercase().contains(w)
                || (p.matches_word(w) && !names_sibling(w))
        })
    }
}

impl Provider {
    /// Every supported provider in canonical display order.
    pub const ALL: [Provider; 11] = [
        Provider::GoogleDrive,
        Provider::OneDrive,
        Provider::Dropbox,
        Provider::Mega,
        Provider::B2,
        Provider::Telegram,
        Provider::Nextcloud,
        Provider::OwnCloud,
        Provider::Sftp,
        Provider::Ftp,
        Provider::WebDav,
    ];

    /// Featured 8 providers shown as cards in "Nuvens populares" (2 rows × 4 columns).
    pub const POPULAR: [Provider; 8] = [
        Provider::OneDrive,
        Provider::GoogleDrive,
        Provider::Dropbox,
        Provider::B2,
        Provider::Mega,
        Provider::Telegram,
        Provider::Nextcloud,
        Provider::Sftp,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Provider::GoogleDrive => "Google Drive",
            Provider::Mega => "Mega",
            Provider::Dropbox => "Dropbox",
            Provider::B2 => "Backblaze B2",
            Provider::OneDrive => "OneDrive",
            Provider::Telegram => "Telegram",
            Provider::Nextcloud => "Nextcloud",
            Provider::OwnCloud => "ownCloud",
            Provider::Sftp => "SFTP",
            Provider::Ftp => "FTP",
            Provider::WebDav => "WebDAV",
            Provider::Service(b) => crate::services::of(b).map_or("WebDAV", |s| s.name),
        }
    }

    /// Every provider: these and the WebDAV services.
    pub fn all() -> Vec<Provider> {
        Provider::ALL.into_iter().chain(crate::services::all().iter().map(|s| Provider::Service(s.brand))).collect()
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Provider::GoogleDrive => t!("servers.oauth_in_the_browser"),
            Provider::Mega => t!("servers.e_mail_and_password_end"),
            Provider::Dropbox => t!("servers.oauth_in_the_browser_personal"),
            Provider::B2 => t!("servers.object_storage_application_key"),
            Provider::OneDrive => t!("servers.personal_or_work_oauth_in"),
            Provider::Telegram => t!("servers.your_accounts_private_channel_phone"),
            Provider::Nextcloud => t!("servers.cloud_via_webdav"),
            Provider::OwnCloud => t!("servers.cloud_via_webdav"),
            Provider::Sftp => t!("servers.secure_ssh_port_22"),
            Provider::Ftp => t!("servers.ftp_ftps_port_21"),
            Provider::WebDav => "HTTPS / HTTP",
            Provider::Service(b) => crate::services::of(b).map_or("WebDAV", |s| s.about()),
        }
    }

    pub fn icon(self) -> &'static Icon {
        match self {
            Provider::GoogleDrive => &crate::icons::PROVIDER_GDRIVE,
            Provider::Mega => &crate::icons::PROVIDER_MEGA,
            Provider::Dropbox => &crate::icons::PROVIDER_DROPBOX,
            Provider::B2 => &crate::icons::PROVIDER_B2,
            Provider::OneDrive => &crate::icons::PROVIDER_ONEDRIVE,
            Provider::Telegram => &crate::icons::PROVIDER_TELEGRAM,
            Provider::Nextcloud => &crate::icons::PROVIDER_NEXTCLOUD,
            Provider::OwnCloud => &crate::icons::PROVIDER_OWNCLOUD,
            Provider::Sftp => &crate::icons::PROVIDER_SFTP,
            Provider::Ftp => &crate::icons::PROVIDER_FTP,
            Provider::Service(Brand::Koofr) => &crate::icons::PROVIDER_KOOFR,
            Provider::Service(Brand::MailRu) => &crate::icons::PROVIDER_MAILRU,
            Provider::Service(Brand::Yandex) => &crate::icons::PROVIDER_YANDEX,
            Provider::Service(Brand::Onlime) => &crate::icons::PROVIDER_ONLIME,
            // The others' brand files don't allow it without asking (see `icons.rs`).
            Provider::WebDav | Provider::Service(_) => &crate::icons::PROVIDER_WEBDAV,
        }
    }

    pub fn versions(self) -> &'static [ProviderVariant] {
        match self {
            Provider::OneDrive => &[ProviderVariant::OneDrive, ProviderVariant::OneDriveBusiness, ProviderVariant::OneDriveCustom],
            Provider::GoogleDrive => &[ProviderVariant::GoogleDrive, ProviderVariant::GoogleDriveCustom],
            Provider::Dropbox => &[ProviderVariant::Dropbox, ProviderVariant::DropboxCustom],
            Provider::B2 => &[ProviderVariant::B2],
            Provider::Mega => &[ProviderVariant::Mega],
            Provider::Telegram => &[ProviderVariant::Telegram],
            Provider::Nextcloud => &[ProviderVariant::Nextcloud],
            Provider::OwnCloud => &[ProviderVariant::OwnCloud],
            Provider::Sftp => &[ProviderVariant::Sftp],
            Provider::Ftp => &[ProviderVariant::Ftps, ProviderVariant::Ftp],
            Provider::WebDav => &[ProviderVariant::WebDav, ProviderVariant::WebDavHttp],
            // Each service is its own single version: the variants are made, not listed.
            Provider::Service(_) => &[],
        }
    }

    pub fn versions_in(self, category: Category, query: &str) -> Vec<ProviderVariant> {
        if let Provider::Service(b) = self {
            let v = ProviderVariant::Service(b);
            return if v.in_category(category) && v.matches_query(query) { vec![v] } else { Vec::new() };
        }
        self.versions().iter().copied().filter(|v| v.in_category(category) && v.matches_query(query)).collect()
    }

    pub(crate) fn matches_word(self, w: &str) -> bool {
        let keywords = match self {
            Provider::GoogleDrive => "google drive gdrive nuvem workspace oauth gmail cloud custom client id",
            Provider::Mega => "mega mega.nz nuvem cloud criptografia encrypted 2fa",
            Provider::Dropbox => "dropbox nuvem cloud oauth time equipe team business app key",
            Provider::B2 => "backblaze b2 bucket s3 nuvem cloud objetos object storage chave key",
            Provider::OneDrive => "onedrive one drive microsoft office 365 sharepoint nuvem cloud oauth business empresa empresarial trabalho escola work school pessoal personal entra",
            Provider::Telegram => "telegram canal channel mensagens messages nuvem cloud ilimitado unlimited mtproto",
            Provider::Nextcloud => "nextcloud webdav dav https nas nuvem cloud",
            Provider::OwnCloud => "owncloud webdav dav https nas nuvem cloud",
            Provider::Sftp => "sftp ssh servidor linux nas chave 22 server key secure",
            Provider::Ftp => "ftp ftps tls ssl servidor nas 21 990 server",
            Provider::WebDav => "webdav dav davs http https servidor nas server",
            Provider::Service(b) => crate::services::of(b).map_or("webdav", |s| s.keywords),
        };
        self.label().to_lowercase().contains(w) || self.subtitle().to_lowercase().contains(w) || keywords.contains(w)
    }

    pub fn default_protocol(self) -> Protocol {
        match self {
            Provider::GoogleDrive | Provider::Sftp => Protocol::Sftp,
            Provider::Mega => Protocol::Mega,
            Provider::Dropbox => Protocol::Dropbox,
            Provider::B2 => Protocol::B2,
            Provider::OneDrive => Protocol::OneDrive,
            Provider::Telegram => Protocol::Telegram,
            Provider::Ftp => Protocol::Ftp,
            Provider::Nextcloud | Provider::OwnCloud | Provider::WebDav | Provider::Service(_) => Protocol::Davs,
        }
    }

    pub fn brand(self) -> Option<Brand> {
        match self {
            Provider::Nextcloud => Some(Brand::Nextcloud),
            Provider::OwnCloud => Some(Brand::OwnCloud),
            Provider::Service(b) => Some(b),
            _ => None,
        }
    }

    pub fn of_server(server: &Server) -> Provider {
        match (server.brand, server.protocol) {
            (Some(Brand::Nextcloud), _) => Provider::Nextcloud,
            (Some(Brand::OwnCloud), _) => Provider::OwnCloud,
            (Some(b), Protocol::Dav | Protocol::Davs) => Provider::Service(b),
            (_, Protocol::Sftp) => Provider::Sftp,
            (_, Protocol::Ftp | Protocol::Ftps) => Provider::Ftp,
            (_, Protocol::Dav | Protocol::Davs) => Provider::WebDav,
            (_, Protocol::Mega) => Provider::Mega,
            (_, Protocol::Dropbox) => Provider::Dropbox,
            (_, Protocol::B2) => Provider::B2,
            (_, Protocol::OneDrive) => Provider::OneDrive,
            (_, Protocol::Telegram) => Provider::Telegram,
            // The provider of the place it's kept; a plain server's once that's gone.
            (_, Protocol::Crypt) => server.base.as_deref().map_or(Provider::WebDav, Provider::of_server),
        }
    }

    pub fn of_protocol(protocol: Protocol) -> Provider {
        match protocol {
            Protocol::Sftp => Provider::Sftp,
            Protocol::Ftp | Protocol::Ftps => Provider::Ftp,
            Protocol::Dav | Protocol::Davs => Provider::WebDav,
            Protocol::Mega => Provider::Mega,
            Protocol::Dropbox => Provider::Dropbox,
            Protocol::B2 => Provider::B2,
            Protocol::OneDrive => Provider::OneDrive,
            Protocol::Telegram => Provider::Telegram,
            // No address names an encrypted folder (`Protocol::from_scheme`).
            Protocol::Crypt => Provider::WebDav,
        }
    }
}

/// Which view of the unified account dialog is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Step 1: The categorized grid of cloud and server providers.
    Pick,
    /// Step 2: Provider-specific OAuth or credentials form.
    Configure,
}

/// The unified "Registrar conta" window state (or Editar conta/servidor, with `editing`).
pub struct Form {
    pub step: Step,
    pub category: Category,
    pub filter: TextEdit,
    /// Popular provider card whose multi-version dropdown popover is currently open.
    pub open_group: Option<Provider>,
    /// The form's open tip (its instructions behind an (i)), if any.
    pub tip: Option<crate::tips::Tip>,
    pub provider: Provider,
    /// Display title of the chosen variant when applicable (e.g. "OneDrive For Business").
    pub variant_label: Option<&'static str>,
    /// OneDrive sign-in tenant override ("consumers" for personal, "organizations" for work/school).
    pub onedrive_tenant: Option<&'static str>,
    /// The id of the server being changed.
    pub editing: Option<String>,
    pub protocol: Protocol,
    pub name: TextEdit,
    pub host: TextEdit,
    pub port: TextEdit,
    pub user: TextEdit,
    pub password: TextEdit,
    pub reveal_password: bool,
    /// MEGA: the authenticator's code, shown once the account turns out to ask for one.
    pub code: TextEdit,
    pub needs_code: bool,
    pub folder: TextEdit,
    pub key: TextEdit,
    /// Conexões simultâneas; empty for the usual number.
    pub connections: TextEdit,
    /// Google Drive / OneDrive / Dropbox custom OAuth client configuration.
    pub custom_oauth: bool,
    pub client_id: TextEdit,
    pub client_secret: TextEdit,
    pub reveal_secret: bool,
    /// The fingerprint of the certificate the user trusts for this server (FTPS, https), and the
    /// `(host, port)` pair it was trusted for so changing host/port never carries it over.
    pub trusted: Option<String>,
    pub trusted_for: Option<(String, u16)>,
    /// A certificate the last check turned down, waiting for the user to trust it or not.
    pub untrusted: Option<Rejected>,
    pub error: Option<String>,
    /// The connection check under way, by number.
    pub checking: Option<u64>,
    /// Telegram: where its login in steps stands.
    pub telegram: crate::telegram::Stage,
}

impl Form {
    /// Starts on the unified provider catalog (`Step::Pick`), with the search bar ready.
    pub fn new() -> Form {
        let blank = || TextEdit::new("");
        let mut filter = blank();
        filter.focused = true;
        Form {
            step: Step::Pick,
            category: Category::All,
            filter,
            open_group: None,
            tip: None,
            provider: Provider::Sftp,
            variant_label: None,
            onedrive_tenant: None,
            editing: None,
            protocol: Protocol::Sftp,
            name: blank(),
            host: blank(),
            port: blank(),
            user: blank(),
            password: TextEdit::new("").secure(),
            reveal_password: false,
            code: blank(),
            needs_code: false,
            folder: blank(),
            key: blank(),
            connections: blank(),
            custom_oauth: false,
            client_id: blank(),
            client_secret: TextEdit::new("").secure(),
            reveal_secret: false,
            trusted: None,
            trusted_for: None,
            untrusted: None,
            error: None,
            checking: None,
            telegram: Default::default(),
        }
    }

    /// Opens directly on `provider`'s configuration step.
    pub fn for_provider(provider: Provider) -> Form {
        let mut f = Form::new();
        f.filter.focused = false;
        f.apply_provider(provider);
        f
    }

    /// Opens directly on `variant`'s configuration step.
    pub fn for_variant(variant: ProviderVariant) -> Form {
        let mut f = Form::new();
        f.filter.focused = false;
        f.apply_variant(variant);
        f
    }

    pub fn apply_variant(&mut self, variant: ProviderVariant) {
        self.open_group = None;
        self.apply_provider(variant.provider());
        self.variant_label = Some(variant.label());
        match variant {
            ProviderVariant::GoogleDrive => {
                let missing = openexplorer_gdrive::ClientConfig::load().is_err();
                self.custom_oauth = missing;
                self.client_id.focused = missing;
            }
            ProviderVariant::GoogleDriveCustom => {
                self.custom_oauth = true;
                self.client_id.focused = true;
            }
            ProviderVariant::Dropbox => {
                self.custom_oauth = openexplorer_dropbox::AppConfig::load().is_err();
                self.client_id.focused = self.custom_oauth;
            }
            ProviderVariant::DropboxCustom => {
                self.custom_oauth = true;
                self.client_id.focused = true;
            }
            ProviderVariant::OneDrive => {
                self.onedrive_tenant = Some("consumers");
                self.custom_oauth = openexplorer_onedrive::ClientConfig::load().is_err();
                self.client_id.focused = self.custom_oauth;
            }
            ProviderVariant::OneDriveBusiness => {
                self.onedrive_tenant = Some("organizations");
                self.custom_oauth = openexplorer_onedrive::ClientConfig::load().is_err();
                self.client_id.focused = self.custom_oauth;
            }
            ProviderVariant::OneDriveCustom => {
                self.onedrive_tenant = None;
                self.custom_oauth = true;
                self.client_id.focused = true;
            }
            ProviderVariant::Ftps => {
                self.protocol = Protocol::Ftps;
            }
            ProviderVariant::Ftp => {
                self.protocol = Protocol::Ftp;
            }
            ProviderVariant::WebDav => {
                self.protocol = Protocol::Davs;
            }
            ProviderVariant::WebDavHttp => {
                self.protocol = Protocol::Dav;
            }
            ProviderVariant::B2 | ProviderVariant::Mega | ProviderVariant::Telegram | ProviderVariant::Nextcloud | ProviderVariant::OwnCloud | ProviderVariant::Sftp | ProviderVariant::Service(_) => {}
        }
    }

    pub fn apply_provider(&mut self, provider: Provider) {
        let changed_provider = self.provider != provider;
        self.open_group = None;
        self.step = Step::Configure;
        self.provider = provider;
        self.variant_label = None;
        self.onedrive_tenant = None;
        self.protocol = provider.default_protocol();
        self.error = None;
        self.untrusted = None;
        self.trusted = None;
        self.trusted_for = None;
        self.filter.focused = false;
        if changed_provider && self.editing.is_none() {
            self.port = TextEdit::new("");
            self.folder = TextEdit::new("");
        }
        if provider == Provider::B2 {
            self.host = TextEdit::new("backblazeb2.com");
            self.user.focused = true;
            return;
        }
        if provider == Provider::Mega {
            self.host = TextEdit::new("mega.nz");
            self.user.focused = true;
            self.needs_code = false;
            self.code = TextEdit::new("");
            return;
        }
        if provider == Provider::Dropbox {
            self.host = TextEdit::new("dropbox.com");
            self.client_id = TextEdit::new("");
            self.custom_oauth = openexplorer_dropbox::AppConfig::load().is_err();
            self.client_id.focused = self.custom_oauth;
            return;
        }
        if provider == Provider::OneDrive {
            return crate::onedrive::prepare(self);
        }
        if provider == Provider::Telegram {
            return crate::telegram::prepare(self);
        }
        if let Provider::Service(b) = provider
            && let Some(svc) = crate::services::of(b)
        {
            use crate::services::Host;
            if self.editing.is_none() {
                self.host = TextEdit::new(match svc.host {
                    Host::Fixed(h) => h,
                    Host::Part { .. } | Host::FromUser(_) | Host::Pasted { .. } => "",
                });
            }
            match svc.host {
                Host::Part { .. } | Host::Pasted { .. } => self.host.focused = true,
                Host::Fixed(_) | Host::FromUser(_) => self.user.focused = true,
            }
            return;
        }
        if provider == Provider::GoogleDrive {
            let missing = openexplorer_gdrive::ClientConfig::load().is_err();
            self.custom_oauth = missing;
            if missing {
                self.client_id.focused = true;
            }
        } else {
            self.sync_host_scheme();
            self.host.focused = true;
        }
    }

    /// Synchronizes `self.protocol` when `self.host` starts with an explicit URL scheme.
    pub fn sync_host_scheme(&mut self) {
        let h = self.host.text.trim();
        if h.contains("://")
            && let Some(a) = parse_address(h)
        {
            self.protocol = a.protocol;
            if self.editing.is_none() && !matches!(self.provider, Provider::Nextcloud | Provider::OwnCloud | Provider::Service(_)) {
                self.provider = detect_provider(&a);
            }
        }
    }

    /// Popular cards matching both the selected category tab and search text.
    pub fn visible_popular(&self) -> Vec<(Provider, Vec<ProviderVariant>)> {
        Provider::POPULAR
            .into_iter()
            .filter_map(|p| {
                let versions = p.versions_in(self.category, &self.filter.text);
                (!versions.is_empty()).then_some((p, versions))
            })
            .collect()
    }

    /// Providers matching both the selected category tab and search text (tests only: the
    /// picker shows `visible_variants`).
    #[cfg(test)]
    pub fn visible_providers(&self) -> Vec<Provider> {
        Provider::all().into_iter().filter(|p| !p.versions_in(self.category, &self.filter.text).is_empty()).collect()
    }

    /// Individual variants matching both the selected category tab and search text, sorted A–Z.
    pub fn visible_variants(&self) -> Vec<ProviderVariant> {
        ProviderVariant::all_az().into_iter().filter(|v| v.in_category(self.category) && v.matches_query(&self.filter.text)).collect()
    }

    /// The form filled with `server`, to change it; the password stays as stored unless typed.
    pub fn of(server: &Server) -> Form {
        let provider = Provider::of_server(server);
        let mut f = Form::for_provider(provider);
        f.editing = Some(server.id.clone());
        f.protocol = server.protocol;
        f.name = TextEdit::new(server.name.clone());
        f.host = TextEdit::new(server.host.clone());
        // A service whose server isn't shown takes the focus on the user name instead.
        let host_shown = !matches!(provider, Provider::Service(b)
            if crate::services::of(b).is_some_and(|s| matches!(s.host, crate::services::Host::Fixed(_) | crate::services::Host::FromUser(_))));
        f.host.focused = host_shown;
        if server.port != server.protocol.default_port() {
            f.port = TextEdit::new(server.port.to_string());
        }
        f.user = TextEdit::new(server.user.clone());
        f.user.focused = !host_shown;
        f.folder = TextEdit::new(server.root.clone());
        f.key = TextEdit::new(server.key.clone().unwrap_or_default());
        if server.connections != remote::USUAL_CONNECTIONS {
            f.connections = TextEdit::new(server.connections.to_string());
        }
        f.trusted = server.cert.clone();
        f.trusted_for = server.cert.as_ref().map(|_| (server.host.clone(), server.port));
        f
    }

    /// The form filled with what an address typed says (`sftp://ana@nas:2222/home`).
    pub fn of_address(a: &Address) -> Form {
        let provider = detect_provider(a);
        let mut f = Form::for_provider(provider);
        f.protocol = a.protocol;
        f.host = TextEdit::new(a.host.clone());
        f.host.focused = true;
        if let Some(port) = a.port {
            f.port = TextEdit::new(port.to_string());
        }
        f.user = TextEdit::new(a.user.clone());
        if let Some(p) = &a.password {
            f.password = TextEdit::new(p.clone()).secure();
        }
        // The MEGA step shows no host: the e-mail came with the address, the password is next.
        if provider == Provider::Mega {
            f.host.focused = false;
            f.user.focused = false;
            f.password.focused = true;
        }
        // Nextcloud and ownCloud serve WebDAV under `/remote.php/…`: an install's own address
        // (`https://host/nextcloud` or a copied `/index.php/apps/files/` URL) gets it normalized.
        if matches!(provider, Provider::Nextcloud | Provider::OwnCloud) {
            f.folder = TextEdit::new(branded_webdav_root(&a.path));
        } else if a.path != "/" {
            f.folder = TextEdit::new(a.path.clone());
        }
        f
    }

    /// What the Servidor field stands for: as typed, or, for a ready-made service, its server
    /// made from the part typed (see [`crate::services::Service::host_for`]).
    fn host_text(&self) -> String {
        match self.provider {
            Provider::Service(b) if let Some(svc) = crate::services::of(b) => svc.host_for(&self.host.text, &self.user.text),
            _ => self.host.text.trim().to_string(),
        }
    }

    /// Effective protocol, honoring an explicit URL scheme typed in `Servidor` (`ftps://`, `http://`, etc.).
    pub fn effective_protocol(&self) -> Protocol {
        let h = self.host_text();
        let h = h.as_str();
        if h.contains("://")
            && let Some(a) = parse_address(h)
        {
            return a.protocol;
        }
        self.protocol
    }

    /// Current `(host, port)` target parsed from the form, used to scope trusted TLS fingerprints.
    pub fn target_endpoint(&self) -> Option<(String, u16, Protocol)> {
        let mut protocol = self.protocol;
        let raw_host = self.host_text();
        let raw_host = raw_host.as_str();
        let (host, url_port) = if raw_host.contains("://") {
            let a = parse_address(raw_host)?;
            protocol = a.protocol;
            (a.host, a.port)
        } else {
            split_host_port(raw_host).ok()?
        };
        if host.is_empty() {
            return None;
        }
        let port = match (self.port.text.trim(), url_port) {
            ("", Some(p)) => p,
            ("", None) => protocol.default_port(),
            (t, _) => t.parse::<u16>().ok().filter(|p| *p > 0)?,
        };
        Some((host, port, protocol))
    }

    /// Returns the trusted certificate fingerprint only when it applies to the current host, port and TLS protocol.
    pub fn active_trusted(&self) -> Option<&str> {
        let fp = self.trusted.as_deref()?;
        let (host, port, protocol) = self.target_endpoint()?;
        if !matches!(protocol, Protocol::Ftps | Protocol::Davs) {
            return None;
        }
        match &self.trusted_for {
            Some((th, tp)) if !th.eq_ignore_ascii_case(&host) || *tp != port => None,
            _ => Some(fp),
        }
    }

    /// The server the form describes, and the password a pasted address held; or what's
    /// missing.
    fn server(&self, s: &State) -> Result<(Server, Option<String>), String> {
        let mut protocol = self.protocol;
        let raw_host = self.host_text();
        let raw_host = raw_host.as_str();
        let service = match self.provider {
            Provider::Service(b) => crate::services::of(b),
            _ => None,
        };
        let mut user = self.user.text.trim().to_string();
        let explicit_folder = !self.folder.text.trim().is_empty();
        let mut root = self.folder.text.trim().to_string();
        let mut pasted = None;
        let mut pasted_path = None;
        // A whole address pasted in the Servidor field fills the rest; an unschemed `host:port` splits cleanly.
        let (host, parsed_port) = if raw_host.contains("://") {
            let Some(a) = parse_address(raw_host) else {
                return Err(t!("servers.invalid_address_use_the_form").into());
            };
            protocol = a.protocol;
            if user.is_empty() {
                user = a.user;
            }
            if !explicit_folder && a.path != "/" {
                pasted_path = Some(a.path);
            }
            pasted = a.password;
            (a.host, a.port)
        } else {
            split_host_port(raw_host)?
        };
        // After the address, whose user name fills an empty one.
        if service.is_some_and(|s| s.lowercase_user) {
            user = user.to_lowercase();
        }
        if host.is_empty() {
            use crate::services::Host;
            // A service's server comes from the field it shows, under that field's name.
            let field = match service.map(|s| (s, s.host)) {
                Some((s, Host::FromUser(_))) => Some(s.user_label()),
                Some((_, Host::Part { label, .. })) => Some(openexplorer_i18n::text(label)),
                Some((_, Host::Pasted { .. })) => Some(t!("common.webdav_address")),
                Some((_, Host::Fixed(_))) | None => None,
            };
            return Err(match field {
                Some(field) => tr!("servers.fill_in_field", field),
                None => t!("servers.type_the_servers_address").into(),
            });
        }
        if host.contains('/') || host.contains(' ') {
            return Err(t!("servers.the_server_is_just_the").into());
        }
        // Nextcloud and ownCloud speak WebDAV under `/remote.php/webdav` (which maps to the
        // authenticated user's root even when logging in by e-mail), unless a full `/remote.php/…`
        // URL was pasted or a custom initial folder was typed.
        if !explicit_folder {
            if matches!(self.provider, Provider::Nextcloud | Provider::OwnCloud) && matches!(protocol, Protocol::Dav | Protocol::Davs) {
                root = branded_webdav_root(pasted_path.as_deref().unwrap_or("/"));
            } else if let Some(p) = pasted_path {
                root = p;
            } else if let Some(svc) = service {
                root = svc.root.to_string();
            }
        }
        let port = match (self.port.text.trim(), parsed_port) {
            ("", Some(p)) => p,
            ("", None) => protocol.default_port(),
            (t, _) => t.parse::<u16>().ok().filter(|p| *p > 0).ok_or(openexplorer_i18n::t!("servers.the_port_is_a_number"))?,
        };
        if !root.is_empty() && !root.starts_with('/') {
            root.insert(0, '/');
        }
        let brand = self.provider.brand().filter(|_| matches!(protocol, Protocol::Dav | Protocol::Davs));
        let name = match self.name.text.trim() {
            "" => match brand {
                Some(Brand::Nextcloud) => format!("Nextcloud ({host})"),
                Some(Brand::OwnCloud) => format!("ownCloud ({host})"),
                Some(_) if let Some(svc) = service => if user.is_empty() { svc.name.to_string() } else { format!("{} ({user})", svc.name) },
                Some(_) | None => host.clone(),
            },
            n => n.to_string(),
        };
        let key = match self.key.text.trim() {
            "" => None,
            k if protocol == Protocol::Sftp => Some(k.trim_matches('"').to_string()),
            _ => None,
        };
        if let Some(k) = &key
            && !Path::new(k).is_file()
        {
            return Err(tr!("servers.the_key_key_doesnt_exist", key = k));
        }
        let connections = match self.connections.text.trim() {
            "" => remote::USUAL_CONNECTIONS,
            t => t.parse::<u8>().ok().filter(|n| (1..=remote::MOST_CONNECTIONS).contains(n)).ok_or(tr!("servers.simultaneous_connections_is_a_number", most = remote::MOST_CONNECTIONS))?,
        };
        // A certificate trusted applies only to the exact `(host, port)` over TLS.
        let cert = self.trusted.clone().filter(|_| {
            matches!(protocol, Protocol::Ftps | Protocol::Davs)
                && self.trusted_for.as_ref().is_none_or(|(th, tp)| th.eq_ignore_ascii_case(&host) && *tp == port)
        });
        let id = self.editing.clone().unwrap_or_else(remote::store::new_id);
        // The host key seen before stays, unless the server is another one now.
        let host_key = self.editing.as_ref().and_then(|id| s.servers.list.iter().find(|sv| sv.id == *id)).filter(|old| old.host == host && old.port == port && old.protocol == protocol).and_then(|old| old.host_key.clone());
        Ok((Server { id, name, protocol, brand, host, port, user, root, key, host_key, cert, connections, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None }, pasted))
    }
}

/// Detects Nextcloud or ownCloud from a pasted WebDAV URL's hostname or top-level install path
/// (without false-matching deep folder names like `/backups/nextcloud`).
fn detect_provider(a: &Address) -> Provider {
    if matches!(a.protocol, Protocol::Dav | Protocol::Davs) {
        let h = a.host.to_lowercase();
        let p = a.path.to_lowercase();
        let first_seg = p.trim_start_matches('/').split('/').next().unwrap_or("");
        if h.contains("nextcloud") || first_seg == "nextcloud" || p.contains("/nextcloud/remote.php") {
            return Provider::Nextcloud;
        }
        if h.contains("owncloud") || first_seg == "owncloud" || p.contains("/owncloud/remote.php") {
            return Provider::OwnCloud;
        }
    }
    Provider::of_protocol(a.protocol)
}

/// Normalizes a Nextcloud or ownCloud path into its WebDAV endpoint, handling root/subfolder
/// installs, bare `/remote.php`, and copied browser UI URLs (`/index.php/apps/files/…`).
fn branded_webdav_root(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" {
        return "/remote.php/webdav".into();
    }
    if let Some((prefix, after)) = trimmed.split_once("/remote.php") {
        if after.is_empty() {
            return format!("{prefix}/remote.php/webdav");
        }
        if after.starts_with('/') {
            return path.to_string();
        }
    }
    // Strip browser web UI suffixes if the user pasted the URL from their browser tab.
    let base = trimmed
        .split_once("/index.php")
        .map(|(b, _)| b)
        .or_else(|| trimmed.split_once("/apps/").map(|(b, _)| b))
        .unwrap_or(trimmed)
        .trim_end_matches('/');
    format!("{base}/remote.php/webdav")
}

/// Splits an unschemed `host`, `host:port`, `[ipv6]`, or `[ipv6]:port` string.
fn split_host_port(raw: &str) -> Result<(String, Option<u16>), String> {
    if raw.is_empty() {
        return Ok((String::new(), None));
    }
    if let Some(v6) = raw.strip_prefix('[') {
        let Some((h, after)) = v6.split_once(']') else {
            return Err(t!("servers.invalid_ipv6_address_missing_the").into());
        };
        if after.is_empty() {
            return Ok((h.to_string(), None));
        }
        let Some(p_str) = after.strip_prefix(':') else {
            return Err(t!("servers.the_server_is_just_the").into());
        };
        let port = p_str.parse::<u16>().ok().filter(|p| *p > 0).ok_or(openexplorer_i18n::t!("servers.the_port_is_a_number"))?;
        return Ok((h.to_string(), Some(port)));
    }
    // Bare IPv6 address (two or more colons) has no port suffix; single colon is `host:port`.
    let colons = raw.bytes().filter(|&b| b == b':').count();
    if colons == 1
        && let Some((h, p_str)) = raw.split_once(':')
    {
        let port = p_str.parse::<u16>().ok().filter(|p| *p > 0).ok_or(openexplorer_i18n::t!("servers.the_port_is_a_number"))?;
        return Ok((h.to_string(), Some(port)));
    }
    Ok((raw.to_string(), None))
}

/// Adicionar conta: a new catalog, or the account window already open brought to the front with
/// what it holds.
pub fn ask_add(s: &mut State) {
    if s.account_form.is_some() {
        s.show_account_form();
    } else {
        s.open_account_form(Form::new());
    }
}

pub fn ask_edit(s: &mut State, id: &str) {
    if id.starts_with("b2:") {
        s.status = t!("servers.b2_accounts_have_nothing_to").into();
        return;
    }
    if id.starts_with("mega:") || id.starts_with("onedrive:") {
        s.status = t!("servers.mega_and_onedrive_accounts_have").into();
        return;
    }
    if id.starts_with("telegram:") {
        s.status = t!("servers.telegram_accounts_have_nothing_to").into();
        return;
    }
    if id.starts_with("dropbox:") {
        s.status = t!("servers.dropbox_accounts_have_nothing_to").into();
        return;
    }
    if let Some(server) = s.servers.list.iter().find(|sv| sv.id == id).cloned() {
        // The account form would make it a plain server of the place it's kept.
        if server.protocol == Protocol::Crypt {
            s.status = t!("servers.encrypted_folders_have_nothing_to").into();
            return;
        }
        s.open_account_form(Form::of(&server));
    }
}

pub fn toggle_group(s: &mut State, provider: Provider) {
    if let Some(f) = &mut s.account_form {
        let versions = provider.versions_in(f.category, &f.filter.text);
        if versions.len() <= 1 {
            if let Some(&v) = versions.first() {
                f.apply_variant(v);
            } else {
                f.apply_provider(provider);
            }
        } else if f.open_group == Some(provider) {
            f.open_group = None;
        } else {
            f.open_group = Some(provider);
        }
    }
}

pub fn close_group(s: &mut State) {
    if let Some(f) = &mut s.account_form {
        f.open_group = None;
    }
}

pub fn pick_variant(s: &mut State, variant: ProviderVariant) {
    if let Some(f) = &mut s.account_form {
        f.apply_variant(variant);
    }
}

pub fn back_to_pick(s: &mut State) {
    if let Some(f) = &mut s.account_form
        && f.editing.is_none()
        && f.checking.is_none()
    {
        f.step = Step::Pick;
        f.open_group = None;
        f.tip = None;
        f.variant_label = None;
        f.onedrive_tenant = None;
        f.error = None;
        f.untrusted = None;
        f.trusted = None;
        f.trusted_for = None;
        f.filter.focused = true;
    }
}

pub fn set_category(s: &mut State, category: Category) {
    if let Some(f) = &mut s.account_form {
        f.category = category;
        f.open_group = None;
    }
}

pub fn clear_filter(s: &mut State) {
    if let Some(f) = &mut s.account_form {
        f.filter = TextEdit::new("");
        f.filter.focused = true;
        f.open_group = None;
    }
}

/// Pressing Enter in the search box of Step 1: opens a pasted `scheme://…` address at once,
/// or picks the first matching variant.
pub fn submit_filter(s: &mut State) {
    let Some(f) = &mut s.account_form else { return };
    let typed = f.filter.text.trim().trim_matches('"').to_string();
    if !typed.is_empty()
        && let Some(a) = parse_address(&typed)
    {
        **f = Form::of_address(&a);
        return;
    }
    if let Some(&first) = f.visible_variants().first() {
        f.apply_variant(first);
    }
}

/// Toggles SSL/TLS on FTP (`Ftp` ↔ `Ftps`) or WebDAV (`Dav` ↔ `Davs`), keeping any explicit URL
/// scheme in `Servidor` in sync so `submit` never silently reverts to plaintext.
pub fn toggle_tls(s: &mut State) {
    if let Some(f) = &mut s.account_form {
        f.protocol = match f.effective_protocol() {
            Protocol::Ftp => Protocol::Ftps,
            Protocol::Ftps => Protocol::Ftp,
            Protocol::Dav => Protocol::Davs,
            Protocol::Davs => Protocol::Dav,
            p @ (Protocol::Sftp | Protocol::Mega | Protocol::Dropbox | Protocol::B2 | Protocol::OneDrive | Protocol::Telegram | Protocol::Crypt) => p,
        };
        let trimmed = f.host.text.trim_start();
        if let Some((scheme, rest)) = trimmed.split_once("://") {
            let new_scheme = match (scheme.to_ascii_lowercase().as_str(), f.protocol) {
                ("ftp" | "ftps" | "ftpes", Protocol::Ftps) => Some("ftps"),
                ("ftp" | "ftps" | "ftpes", Protocol::Ftp) => Some("ftp"),
                ("http" | "https", Protocol::Davs) => Some("https"),
                ("http" | "https", Protocol::Dav) => Some("http"),
                ("dav" | "davs", Protocol::Davs) => Some("davs"),
                ("dav" | "davs", Protocol::Dav) => Some("dav"),
                ("webdav" | "webdavs", Protocol::Davs) => Some("webdavs"),
                ("webdav" | "webdavs", Protocol::Dav) => Some("webdav"),
                _ => None,
            };
            if let Some(ns) = new_scheme {
                f.host = TextEdit::new(format!("{ns}://{rest}"));
            }
        }
    }
}

/// Connects a Google Drive account from the account window, saving custom OAuth credentials
/// first if typed or pasted.
pub fn submit_google(s: &mut State, tx: &mut Tx) {
    let cfg = {
        let Some(f) = &mut s.account_form else { return };
        f.error = None;
        let id = f.client_id.text.trim().trim_start_matches('\u{feff}');
        let secret = f.client_secret.text.trim().trim_start_matches('\u{feff}');
        if f.custom_oauth || !id.is_empty() || !secret.is_empty() {
            let parsed = if id.starts_with('{') {
                openexplorer_gdrive::ClientConfig::parse(id)
            } else if secret.starts_with('{') {
                openexplorer_gdrive::ClientConfig::parse(secret)
            } else if id.is_empty() || secret.is_empty() {
                Err(t!("servers.enter_the_client_id_and").into())
            } else {
                Ok(openexplorer_gdrive::ClientConfig { client_id: id.to_string(), client_secret: secret.to_string() })
            };
            let cfg = match parsed {
                Ok(c) => c,
                Err(e) => {
                    f.error = Some(e);
                    return;
                }
            };
            if let Err(e) = cfg.save() {
                f.error = Some(e);
                return;
            }
            cfg
        } else {
            match openexplorer_gdrive::ClientConfig::load() {
                Ok(c) => c,
                Err(e) => {
                    f.custom_oauth = true;
                    f.error = Some(e);
                    return;
                }
            }
        }
    };
    match crate::connect_with(s, s.active, cfg, tx) {
        Ok(()) => {
            s.close_account_form();
            s.notify_main();
        }
        Err(e) => {
            if let Some(f) = &mut s.account_form {
                f.error = Some(e);
            }
        }
    }
}

/// Conectar / Salvar in the account window: checks the login on a thread; the server is kept once it worked.
pub fn submit(s: &mut State) {
    let Some(form) = &s.account_form else { return };
    if form.checking.is_some() {
        return;
    }
    let (server, pasted) = match form.server(s) {
        Ok(found) => found,
        Err(e) => {
            if let Some(f) = &mut s.account_form {
                f.error = Some(e);
            }
            return;
        }
    };
    // The Senha field, else a password the pasted address held.
    let typed = if form.password.text.is_empty() { pasted.unwrap_or_default() } else { form.password.text.clone() };
    // Changing a server without typing the password keeps the one stored.
    let secret = match (&form.editing, typed.is_empty()) {
        (Some(id), true) => remote::store::secret(id),
        _ => Some(typed.clone()),
    };
    let keep = if form.editing.is_some() && typed.is_empty() { None } else { Some(typed) };
    s.servers.attempts += 1;
    let attempt = s.servers.attempts;
    if let Some(f) = &mut s.account_form {
        f.checking = Some(attempt);
        f.error = None;
        f.untrusted = None;
    }
    background(s, move |emit| {
        let tried = format!("{}{}", server.address(), server.root);
        let checked = catch_panic(t!("servers.connect_to_the_server"), || {
            let mut server = server;
            Ok(remote::probe(&mut server, secret.as_deref()).map(|_| server))
        });
        // Where it went, never the password: a refusal says little without it.
        if let Ok(Err(Refusal::Failed(e))) = &checked {
            openexplorer_gdrive::log(&format!("falha ao conectar {tried}: {e}"));
        }
        let result = checked.unwrap_or_else(|e| Err(Refusal::Failed(e)));
        emit(Msg::ServerChecked { attempt, result, secret: keep });
    });
}

/// Confiar e salvar: trusts the certificate the check turned down, by its fingerprint, and
/// checks again.
pub fn trust(s: &mut State) {
    let Some(f) = &mut s.account_form else { return };
    if f.checking.is_some() {
        return;
    }
    let Some(r) = f.untrusted.take() else { return };
    f.trusted_for = f.target_endpoint().map(|(h, p, _)| (h, p));
    f.trusted = Some(r.fingerprint);
    submit(s);
}

/// The add window's connection check ended: the server is saved and opens in the active pane,
/// or the window says what went wrong.
pub fn checked(s: &mut State, attempt: u64, result: Result<Server, Refusal>, secret: Option<String>) {
    let Some(form) = &mut s.account_form else { return };
    if form.checking != Some(attempt) {
        return;
    }
    form.checking = None;
    let server = match result {
        Ok(sv) => sv,
        // The dialog shows the certificate and asks whether to trust it.
        Err(Refusal::Untrusted(r)) => {
            form.untrusted = Some(r);
            s.notify_account();
            return;
        }
        Err(Refusal::Failed(e)) => {
            form.error = Some(e);
            s.notify_account();
            return;
        }
    };
    // The main window stays usable beside the account window: a server removed there while
    // being edited here isn't brought back by Salvar.
    if let Some(id) = &form.editing
        && !s.servers.list.iter().any(|sv| &sv.id == id)
    {
        form.error = Some(t!("servers.this_server_was_removed_while").into());
        s.notify_account();
        return;
    }
    if let Err(e) = s.servers.store_of(&server).save(server.clone(), secret.as_deref()) {
        form.error = Some(e);
        s.notify_account();
        return;
    }
    openexplorer_gdrive::log(&format!("servidor salvo: {} ({})", server.name, server.address()));
    let edited = form.editing.is_some();
    s.close_account_form();
    s.servers.pool.forget(&server.id);
    let before = s.servers.list.iter().find(|sv| sv.id == server.id).cloned();
    match s.servers.list.iter_mut().find(|sv| sv.id == server.id) {
        Some(old) => *old = server.clone(),
        None => s.servers.list.push(server.clone()),
    }
    let moved = before.as_ref().is_some_and(|old| old.root != server.root);
    if let Some(old) = before.filter(|_| moved) {
        crate::encrypted::rerooted(s, &old, &server);
    }
    renew(s, &server, moved);
    rebase(s, &server.id);
    let key = match &server.host_key {
        Some(k) if !edited => tr!("servers.server_key_key", key = k),
        _ => String::new(),
    };
    s.status = if edited {
        tr!("servers.server_changed_name_address_key", name = server.name, address = server.address(), key)
    } else {
        tr!("servers.server_added_name_address_key", name = server.name, address = server.address(), key)
    };
    if !edited {
        let p = s.active;
        crate::navigate(s, p, folder(&server, Vec::new()));
    }
    s.notify_main();
}

/// Panes (and what Copiar picked up) on `server` as it was go on with it as it is now; with
/// another folder to start in (`moved`), the folders under the old one mean nothing there.
fn renew(s: &mut State, server: &Server, moved: bool) {
    let renew = |l: &mut Location| {
        if let Location::Server { server: sv, path, find } = l
            && sv.id == server.id
        {
            **sv = server.clone();
            if moved {
                path.clear();
                *find = None;
            }
        }
    };
    for p in 0..crate::layout::MAX_PANES {
        let pane = &mut s.panes[p];
        pane.back.iter_mut().chain(pane.forward.iter_mut()).for_each(renew);
    }
    if let Some(clip) = &mut s.clip {
        renew(&mut clip.from);
    }
    s.tree.server_changed(&server.id);
    // The panes on it show it again, read with its new settings.
    for p in 0..crate::layout::MAX_PANES {
        let mut here = s.panes[p].loc.clone();
        let before = here.clone();
        renew(&mut here);
        if here != before {
            crate::switch(s, p, here);
        }
    }
}

/// The encrypted folders kept on server `id` take it as it now is, or none once it's gone: in
/// the list and wherever they're shown. Their connections, made through the old one, go.
pub(crate) fn rebase(s: &mut State, id: &str) {
    let base = s.servers.list.iter().find(|sv| sv.id == id).cloned().map(Box::new);
    let mut on = Vec::new();
    for f in s.servers.list.iter_mut().filter(|f| f.protocol == Protocol::Crypt && f.base_id == id) {
        f.base = base.clone();
        on.push(f.clone());
    }
    for f in on {
        s.servers.pool.forget(&f.id);
        renew(s, &f, false);
    }
}

/// Forgets a server and its password, or a cloud account and its secrets, and the encrypted
/// folders kept on it with theirs; panes on them go home.
pub fn remove(s: &mut State, id: &str) {
    let server = s.servers.list.iter().find(|sv| sv.id == id).cloned();
    let account = server.as_ref().and_then(|sv| Some((Account::of(sv)?, sv)));
    match account {
        Some((account, sv)) => {
            if !crate::accounts::remove(s, account, sv) {
                return;
            }
        }
        // A server, or an encrypted folder: its entry and its password, never what it holds.
        None => {
            let store = server.as_ref().map_or_else(|| s.servers.store.clone(), |sv| s.servers.store_of(sv));
            if let Err(e) = store.remove(id) {
                crate::fail(s, e);
                return;
            }
        }
    }
    // The encrypted folders kept on it go with it, the same way.
    let folders: Vec<String> = s.servers.list.iter().filter(|f| f.protocol == Protocol::Crypt && f.base_id == id).map(|f| f.id.clone()).collect();
    for f in folders {
        remove(s, &f);
    }
    s.servers.pool.forget(id);
    let name = server.as_ref().map(|sv| sv.name.as_str()).unwrap_or_default();
    s.servers.list.retain(|sv| sv.id != id);
    s.tree.server_changed(id);
    let on = |l: &Location| matches!(l, Location::Server { server, .. } if server.id == id);
    if s.clip.as_ref().is_some_and(|c| on(&c.from)) {
        s.clip = None;
    }
    for p in 0..crate::layout::MAX_PANES {
        s.panes[p].back.retain(|l| !on(l));
        s.panes[p].forward.retain(|l| !on(l));
        if !s.tabs[p].is_picker() && on(&s.panes[p].loc) {
            crate::switch(s, p, Location::home());
        }
    }
    crate::tabs::purge_locations(s, on, &Location::home());
    rebase(s, id);
    s.status = match account {
        Some((account, _)) => crate::accounts::removed(account, name),
        None => tr!("servers.server_removed_name", name),
    };
}

// ---------------------------------------------------------------------------------------------
// Addresses

/// What an address like `sftp://ana@nas:2222/home/ana` says.
#[derive(Clone, Debug, PartialEq)]
pub struct Address {
    pub protocol: Protocol,
    pub user: String,
    pub password: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    /// Decoded, from `/`.
    pub path: String,
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(b) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Reads `scheme://[user[:password]@]host[:port][/path]`; `None` for any other text.
pub fn parse_address(text: &str) -> Option<Address> {
    let (scheme, rest) = text.trim().split_once("://")?;
    // A B2 bucket's address (`b2://bucket/pasta`): bucket names are unique across B2.
    if scheme.eq_ignore_ascii_case("b2") {
        return Some(crate::b2::address(rest, decode));
    }
    // A MEGA or Dropbox account's own address (`mega://ana@exemplo.com/Drive na nuvem`,
    // `dropbox://ana@exemplo.com/Fotos`), which only reaches an account already connected: the
    // e-mail is the whole authority.
    let account = if scheme.eq_ignore_ascii_case("mega") {
        Some((Protocol::Mega, "mega.nz"))
    } else if scheme.eq_ignore_ascii_case("dropbox") {
        Some((Protocol::Dropbox, "dropbox.com"))
    } else {
        None
    };
    if let Some((protocol, host)) = account {
        let (email, path) = rest.split_once('/').map_or((rest, "/"), |(e, p)| (e, p));
        let email = decode(email).trim().to_lowercase();
        if !email.contains('@') {
            return None;
        }
        let path = format!("/{}", decode(path).trim_start_matches('/'));
        return Some(Address { protocol, user: email, password: None, host: host.into(), port: None, path });
    }
    // A Telegram account's address names its user id (`telegram://123456789/Fotos`).
    if scheme.eq_ignore_ascii_case("telegram") {
        let (id, path) = rest.split_once('/').unwrap_or((rest, ""));
        id.parse::<i64>().ok()?;
        let path = format!("/{}", decode(path).trim_start_matches('/'));
        return Some(Address { protocol: Protocol::Telegram, user: id.into(), password: None, host: "telegram.org".into(), port: None, path });
    }
    if scheme.eq_ignore_ascii_case("onedrive") {
        let (email, path) = crate::onedrive::address(&decode(rest))?;
        return Some(Address { protocol: Protocol::OneDrive, user: email, password: None, host: "graph.microsoft.com".into(), port: None, path });
    }
    let protocol = Protocol::from_scheme(scheme)?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (login, hostport) = match authority.rfind('@') {
        Some(i) => (Some(&authority[..i]), &authority[i + 1..]),
        None => (None, authority),
    };
    let (user, password) = match login {
        Some(l) => match l.split_once(':') {
            Some((u, p)) => (decode(u), Some(decode(p))),
            None => (decode(l), None),
        },
        None => (String::new(), None),
    };
    let (host, port) = if let Some(v6) = hostport.strip_prefix('[') {
        let (h, after) = v6.split_once(']')?;
        let port = match after {
            "" => None,
            _ => Some(after.strip_prefix(':')?.parse::<u16>().ok().filter(|p| *p > 0)?),
        };
        (h.to_string(), port)
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p.parse::<u16>().ok().filter(|p| *p > 0)?)),
            None => (hostport.to_string(), None),
        }
    };
    if host.is_empty() {
        return None;
    }
    let path = decode(path.split(['?', '#']).next().unwrap_or("/"));
    Some(Address { protocol, user, password, host, port, path })
}

/// The address bar's text for a server location: the server's address and the full path.
pub fn address_text(loc: &Location) -> String {
    let Location::Server { server, path, .. } = loc else { return String::new() };
    if server.is_b2() {
        return crate::b2::address_text(path);
    }
    // An encrypted folder's, as the place it's kept: typed back, it leads in again.
    if let Some(base) = server.base.as_deref().filter(|_| server.protocol == Protocol::Crypt) {
        return address_text(&folder(base, server.base_path.iter().chain(path).cloned().collect()));
    }
    format!("{}{}", server.address(), server.path(path))
}

/// The server location an address leads to, among the servers added: the same protocol, host
/// and port (and user, when the address names one), and a path under the server's folder.
pub fn reach(servers: &[Server], a: &Address) -> Result<Location, String> {
    if a.protocol == Protocol::B2 {
        return crate::b2::reach_address(servers, a);
    }
    let port = a.port.unwrap_or(a.protocol.default_port());
    // A OneDrive account's address names its e-mail (the server's name), not its drive id.
    let user = |sv: &Server| if sv.is_onedrive() { sv.name.to_lowercase() == a.user } else { sv.user == a.user };
    let same = |sv: &&Server| sv.protocol == a.protocol && sv.host.eq_ignore_ascii_case(&a.host) && sv.port == port && (a.user.is_empty() || user(sv));
    let candidates: Vec<&Server> = servers.iter().filter(same).collect();
    if candidates.is_empty() {
        return Err(String::new());
    }
    let wanted = a.path.trim_end_matches('/');
    // The server whose folder holds the path most closely.
    let best = candidates
        .iter()
        .filter(|sv| {
            let root = sv.root.trim_end_matches('/');
            wanted == root || wanted.starts_with(&format!("{root}/")) || root.is_empty()
        })
        .max_by_key(|sv| sv.root.trim_end_matches('/').len());
    let Some(sv) = best else {
        return Err(tr!("servers.path_is_outside_the_servers", path = a.path, root = candidates[0].root));
    };
    let rest = wanted[sv.root.trim_end_matches('/').len()..].trim_start_matches('/');
    let path = rest.split('/').filter(|s| !s.is_empty()).map(str::to_string).collect();
    Ok(folder(sv, path))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A transfer's row names a server's file with the system's separator: `\` only on Windows.
    #[test]
    fn a_transfer_row_names_a_server_file_with_the_system_separator() {
        let server = Server { id: "nas".into(), name: "NAS".into(), protocol: Protocol::Dav, brand: None, host: "127.0.0.1".into(), port: 8080, user: String::new(), root: "/".into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
        let loc = Location::Server { server: Box::new(server), path: vec!["Fotos".into()], find: None };
        let text = end(&loc, Some("praia.jpg")).text;
        let sep = if cfg!(windows) { "\\" } else { "/" };
        assert!(text.starts_with(&format!("NAS{sep}Fotos{sep}praia.jpg [")), "{text}");
        assert_eq!(child_place("NAS", "Fotos"), format!("NAS{sep}Fotos"));
    }

    /// A connection whose transfers report the counts given, in turn: a count that goes back
    /// is what a service sending a part again reports (OneDrive's upload session past 4 MiB).
    pub(crate) struct Resends(pub Vec<u64>);

    impl Resends {
        fn report(&self, progress: remote::Progress) -> remote::Result<()> {
            for &n in &self.0 {
                if !progress(n) {
                    return Err(CANCELLED.into());
                }
            }
            Ok(())
        }
    }

    impl Conn for Resends {
        fn list(&mut self, _: &str) -> remote::Result<Vec<Item>> {
            Ok(Vec::new())
        }
        fn stat(&mut self, _: &str) -> remote::Result<Option<Item>> {
            Ok(None)
        }
        fn mkdir(&mut self, _: &str) -> remote::Result<()> {
            Ok(())
        }
        fn rename(&mut self, _: &str, _: &str) -> remote::Result<()> {
            Ok(())
        }
        fn remove_file(&mut self, _: &str) -> remote::Result<()> {
            Ok(())
        }
        fn remove_dir(&mut self, _: &str) -> remote::Result<()> {
            Ok(())
        }
        fn download(&mut self, _: &str, _: &mut dyn std::io::Write, progress: remote::Progress) -> remote::Result<()> {
            self.report(progress)
        }
        fn upload(&mut self, _: &str, _: &mut dyn std::io::Read, _: u64, progress: remote::Progress) -> remote::Result<()> {
            self.report(progress)
        }
        fn home(&mut self) -> remote::Result<String> {
            Ok("/".into())
        }
        fn is_link(&mut self, _: &str) -> remote::Result<bool> {
            Ok(false)
        }
        fn alive(&mut self) -> bool {
            true
        }
    }

    /// A transfer whose count goes back (a part sent again) neither wraps the queue's bytes
    /// around nor counts the part twice: the row ends at the file's size.
    #[test]
    fn a_count_that_goes_back_neither_wraps_nor_counts_twice() {
        let dir = std::env::temp_dir().join(format!("oe-servers-resend-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("x.bin");
        std::fs::write(&local, [0u8; 30]).unwrap();
        let p = Progress::new(None);
        send(&mut Resends(vec![10, 20, 5, 30]), &local, "/x.bin", false, "", &Resolver::fixed(conflict::Choice::Replace), &mut false, &p).unwrap();
        assert_eq!(p.bytes.load(Ordering::Relaxed), 30);
        let p = Progress::new(None);
        fetch(&mut Resends(vec![10, 20, 5, 30]), "/x.bin", false, None, &dir.join("y.bin"), true, "", None, &mut false, &p, 0).unwrap();
        assert_eq!(p.bytes.load(Ordering::Relaxed), 30);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A sleep between rows or during one: the worker goes on over a new connection, and a row
    /// cut by it goes again, once, where that's safe; elsewhere it fails as it would. A row that
    /// failed on a connection that still answers keeps that connection.
    #[test]
    fn after_a_sleep_a_worker_takes_a_new_connection_and_sends_a_cut_file_again() {
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
        let mut list = Vec::new();
        let end = || transfers::End::local(Path::new(r"C:\x"));
        let batch = transfers::queue(&mut list, None, Op::Upload, (0..5).map(|_| (end(), end())));
        let (wakes, logins) = (AtomicU64::new(0), AtomicUsize::new(0));
        let ran = std::sync::Mutex::new(Vec::new());
        let lease = |work: &mut dyn FnMut(&mut dyn Conn) -> Result<bool, String>| {
            logins.fetch_add(1, SeqCst);
            work(&mut Resends(Vec::new()))
        };
        let step = |_: &mut dyn Conn, _: &(), rows: &[(usize, &Progress)]| -> Vec<Result<(), String>> {
            rows.iter()
                .map(|(i, p)| {
                    let login = logins.load(SeqCst);
                    ran.lock().unwrap().push((*i, login));
                    // Going again, it starts from nothing: what the first try sent isn't counted twice.
                    assert_eq!(p.bytes.load(SeqCst), 0, "row {i}");
                    p.add_bytes(10);
                    match (*i, login) {
                        // Came through a sleep: the next row goes over a new connection.
                        (0, _) => {
                            wakes.fetch_add(1, SeqCst);
                            Ok(())
                        }
                        // Cut by one: sent again over the next connection, where it arrives.
                        (1, 2) | (2, 3) => {
                            wakes.fetch_add(1, SeqCst);
                            Err("the connection was reset".into())
                        }
                        (3, _) => Err("permission denied".into()),
                        _ => Ok(()),
                    }
                })
                .collect()
        };
        let slots = crate::work::Slots::new(1);
        let next = std::sync::atomic::AtomicUsize::new(0);
        // Row 2 isn't safe to do twice.
        worker(&lease, &|| wakes.load(SeqCst), &|_| false, &slots, &batch, &next, &(), &|_, _| false, &|_, i| i != 2, &step).unwrap();
        assert_eq!(*ran.lock().unwrap(), [(0, 1), (1, 2), (1, 3), (2, 3), (3, 4), (4, 4)]);
        let stages: Vec<Stage> = batch.rows().iter().map(|p| p.stage()).collect();
        assert_eq!(stages, [Stage::Done, Stage::Done, Stage::Failed, Stage::Failed, Stage::Done]);
        assert_eq!(batch.rows()[2].error(), "the connection was reset");
    }

    /// Just after a wake the network may not be back: logging in again is tried while patience
    /// lasts, and the cut row goes once it works. Past it, the rows held end with why; and no
    /// longer once every row was cancelled meanwhile.
    #[test]
    fn after_a_wake_logging_in_is_tried_again_while_the_network_comes_back() {
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
        for (patient, cancel) in [(true, false), (false, false), (true, true)] {
            let mut list = Vec::new();
            let end = || transfers::End::local(Path::new(r"C:\x"));
            let batch = transfers::queue(&mut list, None, Op::Download, (0..2).map(|_| (end(), end())));
            let (wakes, attempts) = (AtomicU64::new(0), AtomicUsize::new(0));
            let lease = |work: &mut dyn FnMut(&mut dyn Conn) -> Result<bool, String>| {
                let n = attempts.fetch_add(1, SeqCst) + 1;
                // The first works; the next two, right after the wake, don't.
                if n == 2 || n == 3 {
                    return Err("no network".to_string());
                }
                work(&mut Resends(Vec::new()))
            };
            let step = |_: &mut dyn Conn, _: &(), rows: &[(usize, &Progress)]| -> Vec<Result<(), String>> {
                rows.iter()
                    .map(|(i, _)| {
                        if *i == 0 && attempts.load(SeqCst) == 1 {
                            wakes.fetch_add(1, SeqCst);
                            return Err("the connection was reset".into());
                        }
                        Ok(())
                    })
                    .collect()
            };
            let tried = AtomicUsize::new(0);
            let patience = |n: u32| {
                tried.store(n as usize, SeqCst);
                if cancel {
                    batch.rows().iter().for_each(|p| p.cancel());
                }
                patient && n <= 5
            };
            let (slots, next) = (crate::work::Slots::new(1), std::sync::atomic::AtomicUsize::new(0));
            let done = worker(&lease, &|| wakes.load(SeqCst), &patience, &slots, &batch, &next, &(), &|_, _| false, &|_, _| true, &step);
            let stages: Vec<Stage> = batch.rows().iter().map(|p| p.stage()).collect();
            if cancel {
                assert_eq!(done, Err("no network".to_string()));
                assert_eq!(tried.load(SeqCst), 1, "not tried again once all was cancelled");
                assert_eq!(stages[0], Stage::Cancelled);
            } else if patient {
                assert_eq!(done, Ok(()));
                assert_eq!((attempts.load(SeqCst), tried.load(SeqCst)), (4, 2));
                assert_eq!(stages, [Stage::Done, Stage::Done]);
            } else {
                assert_eq!(done, Err("no network".to_string()));
                assert_eq!(stages[0], Stage::Failed);
                assert_eq!(batch.rows()[0].error(), "no network");
                // Never taken: left to the other workers, or to the batch's end.
                assert_eq!(stages[1], Stage::Waiting);
            }
        }
    }

    fn server(protocol: Protocol, host: &str, root: &str) -> Server {
        Server { id: format!("{host}{root}"), name: host.into(), protocol, brand: None, host: host.into(), port: protocol.default_port(), user: "ana".into(), root: root.into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None }
    }

    /// An encrypted folder is saved to and removed from `crypt.json` alone, `servers.json` left
    /// as it was. It's listed with the server it's kept on, takes that server's edits, and goes
    /// with it, password and all.
    #[test]
    fn encrypted_folders_live_in_a_list_of_their_own() {
        let dir = std::env::temp_dir().join(format!("oe-servers-crypt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let nas = Server { id: format!("teste-base-{}", std::process::id()), name: "NAS".into(), ..server(Protocol::Sftp, "nas", "/") };
        let cofre = Server { id: format!("teste-cofre-{}", std::process::id()), name: "Cofre".into(), protocol: Protocol::Crypt, base_id: nas.id.clone(), base_path: vec!["Cofre".into()], ..server(Protocol::Sftp, "", "/") };
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        s.servers.store = Store::at(dir.join("servers.json"));
        s.servers.store.save(nas.clone(), None).unwrap();
        let servers_json = || std::fs::read(dir.join("servers.json")).unwrap();
        let before = servers_json();
        s.servers.store_of(&cofre).save(cofre.clone(), None).unwrap();
        assert_eq!(servers_json(), before);
        assert_eq!(crypt_store(&s.servers.store).servers(), std::slice::from_ref(&cofre));

        let found = encrypted_folders(&s.servers.store, std::slice::from_ref(&nas));
        assert_eq!(found[0].base.as_deref(), Some(&nas));
        assert_eq!(Provider::of_server(&found[0]), Provider::Sftp);
        assert_eq!(encrypted_folders(&s.servers.store, &[])[0].base, None);

        // The server it's kept on, edited: the folder takes it as it now is.
        s.servers.list = vec![nas.clone(), found[0].clone()];
        s.servers.list[0].host = "nas2".into();
        rebase(&mut s, &nas.id);
        assert_eq!(s.servers.list[1].base.as_ref().map(|b| b.host.as_str()), Some("nas2"));

        // The account form doesn't open on it.
        ask_edit(&mut s, &cofre.id);
        assert!(s.account_form.is_none());

        // Removed: its entry goes from `crypt.json` only.
        remove(&mut s, &cofre.id);
        assert!(crypt_store(&s.servers.store).servers().is_empty());
        assert_eq!(servers_json(), before);
        assert_eq!(s.servers.list.len(), 1);

        // The server it's kept on removed: the folder's entry and password go too, and a pane in
        // it goes home.
        s.servers.store_of(&cofre).save(cofre.clone(), None).unwrap();
        remote::store::hold(&cofre.id, "s3nha");
        s.servers.list.push(found[0].clone());
        s.panes[0].loc = folder(&found[0], Vec::new());
        remove(&mut s, &nas.id);
        assert!(s.servers.list.is_empty());
        assert!(crypt_store(&s.servers.store).servers().is_empty());
        assert_eq!(remote::store::secret(&cofre.id), None);
        assert!(!matches!(s.panes[0].loc, Location::Server { .. }));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A server's folder changed in its settings: each encrypted folder kept on it below the new
    /// folder is found there again, saved so; one outside it, or that is the new folder itself,
    /// is left as it was, unless one found again lands where it's kept: forgotten then.
    #[test]
    fn a_servers_new_folder_keeps_its_encrypted_folders() {
        let dir = std::env::temp_dir().join(format!("oe-servers-reroot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        s.servers.store = Store::at(dir.join("servers.json"));
        let nas = Server { id: format!("teste-reroot-{}", std::process::id()), ..server(Protocol::Sftp, "nas", "/srv") };
        s.servers.store.save(nas.clone(), None).unwrap();
        let on = |tag: &str, path: &[&str]| Server { id: format!("teste-reroot-{tag}-{}", std::process::id()), ..crate::encrypted::folder_on(&nas, path.iter().map(|p| p.to_string()).collect(), path.last().unwrap().to_string()) };
        let (cofre, fora, topo) = (on("cofre", &["Docs", "Cofre"]), on("fora", &["Outra", "Y"]), on("topo", &["Docs"]));
        // Outside the new folder, where `cofre` lands once found there: it's forgotten.
        let velho = on("velho", &["Cofre"]);
        s.servers.list = vec![nas.clone(), cofre.clone(), fora.clone(), topo.clone(), velho.clone()];
        for f in [&cofre, &fora, &topo, &velho] {
            s.servers.store_of(f).save(f.clone(), None).unwrap();
        }
        remote::store::hold(&velho.id, "s3nha");
        let mut form = Form::new();
        form.editing = Some(nas.id.clone());
        form.checking = Some(1);
        s.account_form = Some(Box::new(form));
        checked(&mut s, 1, Ok(Server { root: "/srv/Docs".into(), ..nas.clone() }), None);
        let paths = |list: Vec<Server>| {
            let mut out: Vec<(String, Vec<String>)> = list.into_iter().filter(|f| f.protocol == Protocol::Crypt).map(|f| (f.id, f.base_path)).collect();
            out.sort();
            out
        };
        let mut want = vec![(cofre.id.clone(), vec!["Cofre".to_string()]), (fora.id.clone(), fora.base_path.clone()), (topo.id.clone(), topo.base_path.clone())];
        want.sort();
        assert_eq!(paths(s.servers.list.clone()), want);
        assert_eq!(paths(crypt_store(&s.servers.store).servers()), want);
        assert_eq!(s.servers.list.iter().find(|f| f.id == cofre.id).and_then(|f| f.base.as_ref()).map(|b| b.root.as_str()), Some("/srv/Docs"));
        assert_eq!(remote::store::secret(&velho.id), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A server where every folder deletes but the one at `.0`.
    struct Refuses(&'static str);

    impl Conn for Refuses {
        fn list(&mut self, _: &str) -> remote::Result<Vec<Item>> {
            Ok(Vec::new())
        }
        fn stat(&mut self, _: &str) -> remote::Result<Option<Item>> {
            Ok(None)
        }
        fn mkdir(&mut self, _: &str) -> remote::Result<()> {
            Ok(())
        }
        fn rename(&mut self, _: &str, _: &str) -> remote::Result<()> {
            Ok(())
        }
        fn remove_file(&mut self, _: &str) -> remote::Result<()> {
            Ok(())
        }
        fn remove_dir(&mut self, path: &str) -> remote::Result<()> {
            if path == self.0 { Err("refused".into()) } else { Ok(()) }
        }
        fn download(&mut self, _: &str, _: &mut dyn std::io::Write, _: remote::Progress) -> remote::Result<()> {
            Ok(())
        }
        fn upload(&mut self, _: &str, _: &mut dyn std::io::Read, _: u64, _: remote::Progress) -> remote::Result<()> {
            Ok(())
        }
        fn home(&mut self) -> remote::Result<String> {
            Ok("/".into())
        }
        fn is_link(&mut self, _: &str) -> remote::Result<bool> {
            Ok(false)
        }
        fn alive(&mut self) -> bool {
            true
        }
    }

    /// Deleting folders stops at the first that fails: the encrypted folders kept in each one
    /// deleted before it are told gone, and the rest aren't.
    #[test]
    fn a_delete_tells_each_folder_it_deleted() {
        let mut s = crate::init();
        let nas = server(Protocol::Sftp, "nas", "/srv");
        let in_folder = |dir: &str| crate::encrypted::folder_on(&nas, vec![dir.into(), "Cofre".into()], "Cofre".into());
        let (a, b, c) = (in_folder("A"), in_folder("B"), in_folder("C"));
        s.servers.list = vec![nas.clone(), a.clone(), b.clone(), c.clone()];
        let dirs: Vec<Entry> = ["A", "B", "C"].iter().map(|name| entry(Item { name: name.to_string(), is_dir: true, size: None, modified: None, link: false })).collect();
        let gone = crate::encrypted::deleting(&s, &folder(&nas, Vec::new()), &dirs);
        let paths: Vec<(String, bool)> = ["/srv/A", "/srv/B", "/srv/C"].iter().map(|p| (p.to_string(), true)).collect();
        assert!(delete_each(&mut Refuses("/srv/B"), &paths, &gone).is_err());
        let mut told = Vec::new();
        while let Ok(msg) = s.inbox.try_recv() {
            if let Msg::Encrypted(crate::encrypted::Answer::Deleted(ids)) = msg {
                told.extend(ids);
            }
        }
        assert_eq!(told, [a.id]);
    }

    /// Removing a server: it leaves its store and the list, and the panes, their history and
    /// the clipboard on it go; a cloud account's own forgetting is its module's (`accounts`).
    #[test]
    fn a_removed_server_leaves_the_list_and_the_panes() {
        let base = std::env::temp_dir().join(format!("oe-servers-remove-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sv = Server { id: format!("teste-remover-{}", std::process::id()), name: "Teste".into(), ..server(Protocol::Sftp, "nas", "/") };
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        s.servers.store = Store::at(base.join("servers.json"));
        s.servers.store.save(sv.clone(), None).unwrap();
        s.servers.list = vec![sv.clone()];
        s.panes[0].loc = folder(&sv, vec!["x".into()]);
        s.panes[1].back.push(folder(&sv, vec![]));
        s.clip = Some(crate::actions::Clip { mode: crate::actions::ClipMode::Copy, from: folder(&sv, vec![]), items: Vec::new(), picked_at: 0.0 });
        remove(&mut s, &sv.id);
        assert!(s.servers.store.servers().is_empty() && s.servers.list.is_empty());
        assert!(!matches!(s.panes[0].loc, Location::Server { .. }) && s.panes[1].back.is_empty() && s.clip.is_none());
        assert_eq!(s.status, "Servidor removido: Teste");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn addresses_are_read_whole() {
        let a = parse_address("sftp://ana%40casa:s3nh%40@nas.local:2222/home/ana/F%C3%A9rias").unwrap();
        assert_eq!(a, Address { protocol: Protocol::Sftp, user: "ana@casa".into(), password: Some("s3nh@".into()), host: "nas.local".into(), port: Some(2222), path: "/home/ana/Férias".into() });
        let a = parse_address("https://cloud.example.com").unwrap();
        assert_eq!((a.protocol, a.port, a.path.as_str(), a.user.as_str()), (Protocol::Davs, None, "/", ""));
        assert_eq!(parse_address("ftp://[::1]:21/x").map(|a| (a.host, a.port)), Some(("::1".into(), Some(21))));
        assert!(parse_address(r"C:\Users").is_none());
        assert!(parse_address("gopher://x").is_none());
        assert!(parse_address("ftp://host:porta").is_none());
        assert!(parse_address("ftp://host:0").is_none());
        assert!(parse_address("ftp://[::1]:porta").is_none());
    }

    #[test]
    fn an_address_finds_its_server_and_folder() {
        let list = vec![server(Protocol::Sftp, "nas", "/home/ana"), server(Protocol::Sftp, "nas", "/"), server(Protocol::Davs, "cloud", "/dav/files/ana")];
        let at = |text: &str| reach(&list, &parse_address(text).unwrap());
        let Ok(Location::Server { server: sv, path, .. }) = at("sftp://nas/home/ana/Fotos/2024") else { panic!() };
        assert_eq!((sv.root.as_str(), path), ("/home/ana", vec!["Fotos".to_string(), "2024".to_string()]));
        let Ok(Location::Server { server: sv, path, .. }) = at("sftp://ana@NAS/etc") else { panic!() };
        assert_eq!((sv.root.as_str(), path), ("/", vec!["etc".to_string()]));
        let Ok(Location::Server { path, .. }) = at("https://cloud/dav/files/ana/") else { panic!() };
        assert!(path.is_empty());
        assert!(at("https://cloud/outro").unwrap_err().contains("fora da pasta"));
        // A server not added yet: the caller offers to add it.
        assert_eq!(at("ftp://nas/"), Err(String::new()));
        assert_eq!(at("sftp://bia@nas/"), Err(String::new()));
        // And the address bar shows it back.
        let loc = folder(&list[0], vec!["Fotos".into()]);
        assert_eq!(address_text(&loc), "sftp://ana@nas/home/ana/Fotos");
        assert_eq!(reach(&list, &parse_address(&address_text(&loc)).unwrap()), Ok(loc));
        // A MEGA account's folder goes there and back too.
        let mega = Server::mega("ana@exemplo.com");
        let at = folder(&mega, vec!["Drive na nuvem".into(), "Fotos 2024".into()]);
        assert_eq!(address_text(&at), "mega://ana@exemplo.com/Drive na nuvem/Fotos 2024");
        let list = [list.to_vec(), vec![mega]].concat();
        assert_eq!(reach(&list, &parse_address(&address_text(&at)).unwrap()), Ok(at));
        assert_eq!(reach(&list, &parse_address("mega://bia@exemplo.com/").unwrap()), Err(String::new()), "an account not connected");
        // A Telegram account's, by its user id.
        let tg = Server::telegram(123456789, "Ana Souza");
        let at = folder(&tg, vec!["Fotos".into(), "Férias 2026".into()]);
        assert_eq!(address_text(&at), "telegram://123456789/Fotos/Férias 2026");
        let list = [list.to_vec(), vec![tg]].concat();
        assert_eq!(reach(&list, &parse_address(&address_text(&at)).unwrap()), Ok(at));
        assert_eq!(reach(&list, &parse_address("telegram://5").unwrap()), Err(String::new()), "an account not connected");
        assert!(parse_address("telegram://ana/").is_none());
        assert!(parse_address("mega://semarroba/x").is_none());
    }

    #[test]
    fn results_open_where_they_were_found() {
        let sv = server(Protocol::Ftp, "nas", "/srv");
        let found = Location::Server { server: Box::new(sv.clone()), path: vec!["a".into()], find: Some("x".into()) };
        let e = |id: &str| Entry { id: id.into(), name: id.rsplit('/').next().unwrap().into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        assert_eq!(path_of(&found, &e("b/c/x.txt")).as_deref(), Some("/srv/a/b/c/x.txt"));
        assert_eq!(path_of(&folder(&sv, vec!["a".into()]), &e("x.txt")).as_deref(), Some("/srv/a/x.txt"));
        assert!(target(&found).is_none());
        assert_eq!(target(&folder(&sv, vec![])).map(|(_, d)| d), Some("/srv".into()));
    }

    /// A ready-made WebDAV service fills its server and folder: the user types only their login
    /// (and, where the address holds the account, that part of it), and the server keeps which
    /// service it is, so editing it opens the same form.
    #[test]
    fn ready_made_webdav_services_fill_the_server() {
        let s = crate::init();
        let mut f = Form::new();
        f.filter = TextEdit::new("pcloud");
        assert_eq!(f.visible_variants(), [ProviderVariant::Service(Brand::PCloudEu), ProviderVariant::Service(Brand::PCloud)]);
        f.filter = TextEdit::new("");
        f.category = Category::Nas;
        assert!(f.visible_providers().iter().all(|p| !matches!(p, Provider::Service(_))));
        f.category = Category::Business;
        assert!(f.visible_providers().contains(&Provider::Service(Brand::KDrive)) && !f.visible_providers().contains(&Provider::Service(Brand::Koofr)));

        let mut koofr = Form::for_provider(Provider::Service(Brand::Koofr));
        assert_eq!((koofr.step, koofr.protocol, koofr.host.text.as_str()), (Step::Configure, Protocol::Davs, "app.koofr.net"));
        koofr.user = TextEdit::new("ana@exemplo.com");
        let (sv, _) = koofr.server(&s).unwrap();
        assert_eq!((sv.host.as_str(), sv.port, sv.root.as_str(), sv.brand, sv.name.as_str()), ("app.koofr.net", 443, "/dav/Koofr", Some(Brand::Koofr), "Koofr (ana@exemplo.com)"));
        // Editing it opens the service's form again, with what was saved.
        let again = Form::of(&sv);
        assert_eq!((again.provider, again.folder.text.as_str()), (Provider::Service(Brand::Koofr), "/dav/Koofr"));

        let mut kdrive = Form::for_provider(Provider::Service(Brand::KDrive));
        assert!(kdrive.host.text.is_empty() && kdrive.host.focused);
        kdrive.host = TextEdit::new("123456");
        kdrive.user = TextEdit::new("ana@exemplo.ch");
        let (sv, _) = kdrive.server(&s).unwrap();
        assert_eq!((sv.host.as_str(), sv.root.as_str()), ("123456.connect.kdrive.infomaniak.com", ""));

        let mut onlime = Form::for_provider(Provider::Service(Brand::Onlime));
        onlime.user = TextEdit::new("web123");
        assert_eq!(onlime.server(&s).unwrap().0.host, "web123-dav.onlime.ch");

        let mut hidrive = Form::for_provider(Provider::Service(Brand::HiDrive));
        hidrive.user = TextEdit::new("Ana");
        assert_eq!(hidrive.server(&s).unwrap().0.user, "ana", "HiDrive takes user names in lower case");
        let mut stack = Form::for_provider(Provider::Service(Brand::Stack));
        stack.host = TextEdit::new("minhaconta");
        stack.user = TextEdit::new("Ana");
        assert_eq!(stack.server(&s).unwrap().0.user, "ana", "Stack takes user names in lower case");
        stack.host = TextEdit::new("https://Ana@minhaconta.stack.storage/remote.php/webdav/");
        stack.user = TextEdit::new("");
        assert_eq!(stack.server(&s).unwrap().0.user, "ana", "a pasted address's user name too");
        // Onlime shows no server field: an empty one is asked for by the field it comes from.
        let mut onlime = Form::for_provider(Provider::Service(Brand::Onlime));
        assert_eq!(onlime.server(&s).unwrap_err(), "Preencha \"Hospedagem (webNNN)\".");
        onlime.user = TextEdit::new("web123");
        let (sv, _) = onlime.server(&s).unwrap();
        let again = Form::of(&sv);
        assert!(again.user.focused && !again.host.focused, "editing it focuses a field that is shown");

        // InfiniCLOUD's address is copied whole, path included, and stays InfiniCLOUD.
        let mut infini = Form::for_provider(Provider::Service(Brand::InfiniCloud));
        infini.host = TextEdit::new("https://ana.teracloud.jp/dav/");
        infini.sync_host_scheme();
        infini.user = TextEdit::new("ana");
        let (sv, _) = infini.server(&s).unwrap();
        assert_eq!((infini.provider, sv.host.as_str(), sv.root.as_str(), sv.brand), (Provider::Service(Brand::InfiniCloud), "ana.teracloud.jp", "/dav/", Some(Brand::InfiniCloud)));
    }

    #[test]
    fn unified_catalog_filters_and_configures_presets() {
        // The A–Z list is sorted alphabetically (case-insensitive).
        let az_labels: Vec<String> = ProviderVariant::all_az().iter().map(|v| v.label().to_lowercase()).collect();
        let mut sorted = az_labels.clone();
        sorted.sort();
        assert_eq!(az_labels, sorted);

        let mut f = Form::new();
        assert_eq!(f.step, Step::Pick);
        let services = crate::services::all().len();
        assert_eq!(f.visible_providers().len(), 11 + services);
        assert_eq!(f.visible_variants().len(), 17 + services);
        assert_eq!(f.visible_popular().len(), 8);
        // The built-in providers per category; the WebDAV services are checked on their own.
        let built_in = |f: &Form| f.visible_providers().into_iter().filter(|p| !matches!(p, Provider::Service(_))).collect::<Vec<_>>();
        f.category = Category::Personal;
        assert_eq!(built_in(&f), [Provider::GoogleDrive, Provider::OneDrive, Provider::Dropbox, Provider::Mega, Provider::Telegram, Provider::Nextcloud, Provider::OwnCloud]);
        f.category = Category::Business;
        assert_eq!(built_in(&f), [Provider::GoogleDrive, Provider::OneDrive, Provider::Dropbox, Provider::B2, Provider::Nextcloud, Provider::OwnCloud, Provider::Sftp, Provider::WebDav]);
        f.category = Category::Nas;
        assert_eq!(f.visible_providers(), [Provider::Nextcloud, Provider::OwnCloud, Provider::Sftp, Provider::Ftp, Provider::WebDav]);
        f.category = Category::All;
        f.filter = TextEdit::new("ftps");
        assert_eq!(f.visible_providers(), [Provider::Ftp]);
        assert_eq!(f.visible_variants(), [ProviderVariant::Ftps]);

        let s = crate::init();
        let mut nc = Form::for_provider(Provider::Nextcloud);
        assert_eq!((nc.step, nc.protocol), (Step::Configure, Protocol::Davs));
        nc.host = TextEdit::new("cloud.exemplo.com");
        nc.user = TextEdit::new("ana");
        let (sv, _) = nc.server(&s).unwrap();
        assert_eq!((sv.brand, sv.protocol, sv.root.as_str(), sv.name.as_str()), (Some(Brand::Nextcloud), Protocol::Davs, "/remote.php/webdav", "Nextcloud (cloud.exemplo.com)"));

        // Subfolder install pasted without /remote.php gets /remote.php/webdav appended.
        nc.host = TextEdit::new("https://exemplo.com/nc");
        let (sv, _) = nc.server(&s).unwrap();
        assert_eq!((sv.host.as_str(), sv.root.as_str()), ("exemplo.com", "/nc/remote.php/webdav"));

        // Full Nextcloud WebDAV URL pasted keeps its exact path.
        nc.host = TextEdit::new("https://cloud.exemplo.com/remote.php/dav/files/ana");
        let (sv, _) = nc.server(&s).unwrap();
        assert_eq!(sv.root, "/remote.php/dav/files/ana");

        // An install's address typed in the picker or the address bar reaches its WebDAV too.
        let typed = Form::of_address(&parse_address("https://exemplo.com/nextcloud/").unwrap());
        let (sv, _) = typed.server(&s).unwrap();
        assert_eq!((typed.provider, sv.brand, sv.root.as_str()), (Provider::Nextcloud, Some(Brand::Nextcloud), "/nextcloud/remote.php/webdav"));
        let typed = Form::of_address(&parse_address("https://exemplo.com/nextcloud/remote.php/dav/files/ana").unwrap());
        assert_eq!(typed.folder.text, "/nextcloud/remote.php/dav/files/ana");

        // Domain-root Nextcloud, copied browser UI URLs, bare /remote.php, and non-Nextcloud deep paths.
        let dom = Form::of_address(&parse_address("https://nextcloud.empresa.com/index.php/apps/files/").unwrap());
        assert_eq!((dom.provider, dom.folder.text.as_str()), (Provider::Nextcloud, "/remote.php/webdav"));
        let bare = Form::of_address(&parse_address("https://nextcloud.empresa.com/remote.php").unwrap());
        assert_eq!(bare.folder.text, "/remote.php/webdav");
        let plain_dav = Form::of_address(&parse_address("https://dav.empresa.com/backups/nextcloud").unwrap());
        assert_eq!((plain_dav.provider, plain_dav.folder.text.as_str()), (Provider::WebDav, "/backups/nextcloud"));

        // Unschemed `host:port` splits cleanly instead of formatting as IPv6, and trusted certs don't leak across hosts.
        nc.host = TextEdit::new("cloud.exemplo.com:8443");
        let (sv, _) = nc.server(&s).unwrap();
        assert_eq!((sv.host.as_str(), sv.port), ("cloud.exemplo.com", 8443));
        let mut edited = Form::of(&Server { cert: Some("AA:BB".into()), ..sv });
        assert_eq!(edited.active_trusted(), Some("AA:BB"));
        edited.host = TextEdit::new("outro.exemplo.com");
        assert_eq!(edited.active_trusted(), None);
        assert_eq!(edited.server(&s).unwrap().0.cert, None);

        // Multi-version dropdown toggle and variant selection.
        let mut s2 = s;
        ask_add(&mut s2);
        toggle_group(&mut s2, Provider::GoogleDrive);
        assert_eq!(s2.account_form.as_ref().and_then(|f| f.open_group), Some(Provider::GoogleDrive));
        pick_variant(&mut s2, ProviderVariant::GoogleDriveCustom);
        let f_gd = s2.account_form.as_ref().unwrap();
        assert_eq!((f_gd.step, f_gd.provider, f_gd.custom_oauth, f_gd.open_group), (Step::Configure, Provider::GoogleDrive, true, None));
        back_to_pick(&mut s2);
        pick_variant(&mut s2, ProviderVariant::OneDriveBusiness);
        let f_od = s2.account_form.as_ref().unwrap();
        assert_eq!((f_od.provider, f_od.onedrive_tenant), (Provider::OneDrive, Some("organizations")));

        // Toggling SSL/TLS rewrites an explicit `ftp://` scheme in `Servidor` so submit keeps FTPS.
        let mut ftp_form = Form::for_provider(Provider::Ftp);
        ftp_form.host = TextEdit::new("ftp://192.168.0.10");
        s2.open_account_form(ftp_form);
        toggle_tls(&mut s2);
        let Some(f2) = &s2.account_form else { panic!() };
        assert_eq!((f2.protocol, f2.host.text.as_str()), (Protocol::Ftps, "ftps://192.168.0.10"));
        assert_eq!(f2.server(&s2).unwrap().0.protocol, Protocol::Ftps);
    }
}

/// The panes' work on a real server: `rclone serve webdav` on a temporary folder. Needs rclone
/// on the PATH: `cargo test -p openexplorer -- --ignored on_a_real_server`.
#[cfg(test)]
mod real {
    use super::*;
    use crate::actions::{self, Clip, ClipMode, Dialog};
    use std::time::{Duration, Instant};

    struct Served(std::process::Child, PathBuf);
    impl Drop for Served {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    /// Lets background jobs finish: polls until the status says how the last one went.
    fn settle(s: &mut State) {
        let start = Instant::now();
        loop {
            crate::poll(s, 0.0, &mut rune::Tx::default());
            let busy = s.panes.iter().any(|p| p.loading) || s.status.is_empty() || s.status.ends_with('…');
            if !busy {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "stuck: {}", s.status);
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn names(s: &State, p: usize) -> Vec<String> {
        let mut v: Vec<String> = s.panes[p].entries.iter().map(|e| e.name.clone()).collect();
        v.sort();
        v
    }

    #[test]
    #[ignore]
    fn on_a_real_server() {
        let base = std::env::temp_dir().join(format!("oe-app-server-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (served, local) = (base.join("servidor"), base.join("local"));
        std::fs::create_dir_all(served.join("Fotos")).unwrap();
        std::fs::write(served.join("Fotos/praia.jpg"), b"areia").unwrap();
        std::fs::create_dir_all(local.join("Projeto/src")).unwrap();
        std::fs::write(local.join("Projeto/src/main.rs"), b"fn main() {}").unwrap();
        std::fs::write(local.join("notas.txt"), b"oi").unwrap();
        let child = std::process::Command::new("rclone")
            .args(["serve", "webdav", &served.display().to_string(), "--addr", "127.0.0.1:28097"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("rclone on the PATH");
        let _guard = Served(child, base.clone());
        while std::net::TcpStream::connect(("127.0.0.1", 28097)).is_err() {
            std::thread::sleep(Duration::from_millis(100));
        }
        let server = Server { id: "teste-app".into(), name: "Teste".into(), protocol: Protocol::Dav, brand: None, host: "127.0.0.1".into(), port: 28097, user: String::new(), root: "/".into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        s.servers.list = vec![server.clone()];
        crate::switch(&mut s, 0, folder(&server, vec![]));
        crate::switch(&mut s, 1, Location::Local(local.clone()));
        // A listing says nothing: only its loading counts.
        s.status = "listado".into();
        settle(&mut s);
        assert_eq!(names(&s, 0), ["Fotos"]);

        // Up from the computer: a folder and a file, into the server's root.
        s.status.clear();
        let items = s.panes[1].entries.clone();
        s.clip = Some(Clip { mode: ClipMode::Copy, from: s.panes[1].loc.clone(), items, picked_at: 0.0 });
        actions::paste(&mut s, 0);
        settle(&mut s);
        assert!(s.status.starts_with("Enviado"), "{}", s.status);
        assert_eq!(std::fs::read(served.join("Projeto/src/main.rs")).unwrap(), b"fn main() {}");
        assert_eq!(names(&s, 0), ["Fotos", "Projeto", "notas.txt"]);
        // Again: the copies get free names.
        s.status.clear();
        actions::paste(&mut s, 0);
        settle(&mut s);
        assert!(served.join("notas (2).txt").is_file() && served.join("Projeto (2)").is_dir(), "{}", s.status);

        // Down to the computer, into a folder of its own.
        std::fs::create_dir(local.join("baixados")).unwrap();
        crate::switch(&mut s, 1, Location::Local(local.join("baixados")));
        let fotos = s.panes[0].entries.iter().find(|e| e.name == "Fotos").cloned().unwrap();
        s.status.clear();
        s.clip = Some(Clip { mode: ClipMode::Copy, from: s.panes[0].loc.clone(), items: vec![fotos], picked_at: 0.0 });
        actions::paste(&mut s, 1);
        settle(&mut s);
        assert_eq!(std::fs::read(local.join("baixados/Fotos/praia.jpg")).unwrap(), b"areia", "{}", s.status);

        // A new folder, a rename, a move into it, and the search finding it there.
        s.status.clear();
        actions::apply_name(&mut s, 0, None, "Arquivo".into());
        settle(&mut s);
        let notas = s.panes[0].entries.iter().find(|e| e.name == "notas (2).txt").cloned().unwrap();
        s.status.clear();
        actions::apply_name(&mut s, 0, Some(notas), "velhas.txt".into());
        settle(&mut s);
        let velhas = s.panes[0].entries.iter().find(|e| e.name == "velhas.txt").cloned().unwrap();
        crate::switch(&mut s, 1, folder(&server, vec!["Arquivo".into()]));
        s.status.clear();
        s.clip = Some(Clip { mode: ClipMode::Cut, from: s.panes[0].loc.clone(), items: vec![velhas], picked_at: 0.0 });
        actions::paste(&mut s, 1);
        settle(&mut s);
        assert!(served.join("Arquivo/velhas.txt").is_file(), "{}", s.status);
        s.search[0] = TextEdit::new("velhas");
        actions::search_server(&mut s, 0);
        // A listing says nothing: only its loading counts.
        s.status = "listado".into();
        settle(&mut s);
        assert_eq!(s.panes[0].entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["Arquivo/velhas.txt"]);
        s.search[0] = TextEdit::new("");
        actions::search_server(&mut s, 0);
        // A listing says nothing: only its loading counts.
        s.status = "listado".into();
        settle(&mut s);
        assert!(matches!(&s.panes[0].loc, Location::Server { find: None, path, .. } if path.is_empty()));

        // Desfazer three times: the move, the rename, then the new folder, empty again.
        for _ in 0..3 {
            crate::undo::undo(&mut s, false);
            settle(&mut s);
            assert!(s.status.starts_with("Desfeito"), "{}", s.status);
        }
        assert!(served.join("notas (2).txt").is_file() && !served.join("velhas.txt").exists());
        assert!(!served.join("Arquivo").exists());
        // Refazer makes the folder again; something in it keeps Desfazer from removing it.
        crate::undo::undo(&mut s, true);
        settle(&mut s);
        assert!(served.join("Arquivo").is_dir(), "{}", s.status);
        std::fs::write(served.join("Arquivo/novo.txt"), b"x").unwrap();
        crate::undo::undo(&mut s, false);
        settle(&mut s);
        assert!(s.status.contains("não está mais vazia"), "{}", s.status);
        assert!(served.join("Arquivo/novo.txt").is_file());

        // Deleting asks, then deletes for good.
        s.panes[0].selected = ["Projeto (2)".to_string()].into();
        actions::ask_delete(&mut s, 0);
        assert!(matches!(s.dialog, Some(Dialog::Purge { .. })));
        s.status.clear();
        actions::purge(&mut s);
        settle(&mut s);
        assert!(!served.join("Projeto (2)").exists(), "{}", s.status);
    }

    /// Adicionar servidor end to end: the login checked, the server and its password kept, its
    /// folder open; changed without retyping the password; then removed with its password.
    #[test]
    #[ignore]
    fn adding_changing_and_removing_a_server() {
        let base = std::env::temp_dir().join(format!("oe-app-add-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("raiz/Documentos")).unwrap();
        let child = std::process::Command::new("rclone")
            .args(["serve", "sftp", &base.join("raiz").display().to_string(), "--addr", "127.0.0.1:28098", "--user", "ana", "--pass", "s3nh@ forte"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("rclone on the PATH");
        let _guard = Served(child, base.clone());
        while std::net::TcpStream::connect(("127.0.0.1", 28098)).is_err() {
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        s.servers.store = Store::at(base.join("servers.json"));
        s.servers.list.clear();
        let wait = |s: &mut State| {
            let start = Instant::now();
            loop {
                let checking = s.account_form.as_ref().is_some_and(|f| f.checking.is_some());
                if !checking && !s.panes[0].loading {
                    return;
                }
                crate::poll(s, 0.0, &mut rune::Tx::default());
                assert!(start.elapsed() < Duration::from_secs(30));
                std::thread::sleep(Duration::from_millis(30));
            }
        };

        // A wrong password keeps the dialog open, saying so; nothing is kept.
        ask_add(&mut s);
        let Some(f) = &mut s.account_form else { panic!() };
        f.host = TextEdit::new("sftp://ana:errada@127.0.0.1:28098");
        submit(&mut s);
        wait(&mut s);
        let Some(f) = &mut s.account_form else { panic!("the dialog closed") };
        assert!(f.error.as_deref().is_some_and(|e| e.contains("recusou")), "{:?}", f.error);
        assert!(s.servers.store.servers().is_empty());

        f.password = TextEdit::new("s3nh@ forte").secure();
        submit(&mut s);
        wait(&mut s);
        let left = s.account_form.as_ref().and_then(|f| f.error.clone());
        assert!(s.account_form.is_none(), "{left:?}");
        let saved = s.servers.store.servers();
        assert_eq!(saved.len(), 1);
        let sv = saved[0].clone();
        assert_eq!((sv.host.as_str(), sv.port, sv.user.as_str(), sv.root.as_str()), ("127.0.0.1", 28098, "ana", "/"));
        assert!(sv.host_key.as_deref().is_some_and(|k| k.starts_with("SHA256:")));
        assert_eq!(remote::store::secret(&sv.id).as_deref(), Some("s3nh@ forte"));
        // Listed with the password from the credential store.
        assert_eq!(names(&s, 0), ["Documentos"], "{:?}", s.panes[0].error);

        // Changed (a new name) without typing the password: the stored one and the key stay.
        ask_edit(&mut s, &sv.id);
        let Some(f) = &mut s.account_form else { panic!() };
        f.name = TextEdit::new("Meu NAS");
        submit(&mut s);
        wait(&mut s);
        assert!(s.account_form.is_none());
        let after = s.servers.store.servers()[0].clone();
        assert_eq!((after.name.as_str(), &after.host_key), ("Meu NAS", &sv.host_key));
        assert_eq!(remote::store::secret(&sv.id).as_deref(), Some("s3nh@ forte"));
        assert!(matches!(&s.panes[0].loc, Location::Server { server, .. } if server.name == "Meu NAS"));

        // A different key under the same address is refused when changing it too.
        let mut forged = after.clone();
        forged.host_key = Some("SHA256:outra".into());
        assert!(remote::probe(&mut forged, Some("s3nh@ forte")).unwrap_err().to_string().contains("mudou"));

        remove(&mut s, &sv.id);
        assert!(s.servers.store.servers().is_empty() && s.servers.list.is_empty());
        assert_eq!(remote::store::secret(&sv.id), None);
        assert!(!matches!(s.panes[0].loc, Location::Server { .. }));
    }

    /// A WebDAV server over https with a certificate of its own (as a NAS has): the check turns
    /// it down and the dialog asks; Confiar e salvar keeps the server with that certificate's
    /// fingerprint, and its folders list.
    #[test]
    #[ignore]
    fn trusting_a_servers_own_certificate() {
        let base = std::env::temp_dir().join(format!("oe-app-cert-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("raiz/Fotos")).unwrap();
        let (cert, key) = (base.join("cert.pem"), base.join("key.pem"));
        let made = std::process::Command::new("openssl")
            .args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "30", "-subj", "/CN=nas.local", "-addext", "basicConstraints=critical,CA:TRUE"])
            .arg("-keyout")
            .arg(&key)
            .arg("-out")
            .arg(&cert)
            .output()
            .expect("openssl on the PATH");
        assert!(made.status.success());
        let child = std::process::Command::new("rclone")
            .args(["serve", "webdav", &base.join("raiz").display().to_string(), "--addr", "127.0.0.1:28443", "--cert", &cert.display().to_string(), "--key", &key.display().to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("rclone on the PATH");
        let _guard = Served(child, base.clone());
        while std::net::TcpStream::connect(("127.0.0.1", 28443)).is_err() {
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        s.servers.store = Store::at(base.join("servers.json"));
        s.servers.list.clear();
        let wait = |s: &mut State| {
            let start = Instant::now();
            loop {
                let checking = s.account_form.as_ref().is_some_and(|f| f.checking.is_some());
                if !checking && !s.panes[0].loading {
                    return;
                }
                crate::poll(s, 0.0, &mut rune::Tx::default());
                assert!(start.elapsed() < Duration::from_secs(30));
                std::thread::sleep(Duration::from_millis(30));
            }
        };
        ask_add(&mut s);
        let Some(f) = &mut s.account_form else { panic!() };
        f.host = TextEdit::new("https://127.0.0.1:28443");
        submit(&mut s);
        wait(&mut s);
        let Some(f) = &s.account_form else { panic!("saved with an untrusted certificate") };
        let fp = f.untrusted.as_ref().map(|r| r.fingerprint.clone()).expect("the dialog asks about the certificate");
        assert!(f.error.is_none() && s.servers.store.servers().is_empty());
        trust(&mut s);
        wait(&mut s);
        assert!(s.account_form.is_none());
        let saved = s.servers.store.servers();
        assert_eq!(saved[0].cert.as_deref(), Some(fp.as_str()));
        assert_eq!(names(&s, 0), ["Fotos"], "{:?}", s.panes[0].error);
        remove(&mut s, &saved[0].id);
    }

    /// rclone serving `dir` over `kind` on `port`, logged in as ana.
    fn rclone(kind: &str, dir: &Path, port: u16) -> std::process::Child {
        let mut args = vec!["serve".to_string(), kind.into(), dir.display().to_string(), "--addr".into(), format!("127.0.0.1:{port}"), "--user".into(), "ana".into(), "--pass".into(), "s3nh@".into()];
        if kind == "ftp" {
            args.extend(["--passive-port".into(), format!("{}-{}", port + 1, port + 30)]);
        }
        let child = std::process::Command::new("rclone").args(&args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().expect("rclone on the PATH");
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            std::thread::sleep(Duration::from_millis(100));
        }
        child
    }

    /// Copying between servers and within one, by Colar, as the panes do it.
    #[test]
    #[ignore]
    fn copying_between_servers_and_within_one() {
        let base = std::env::temp_dir().join(format!("oe-app-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (sd, dd, fd) = (base.join("sftp"), base.join("dav"), base.join("ftp"));
        for d in [&sd, &dd, &fd] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::create_dir_all(sd.join("Projeto/src")).unwrap();
        std::fs::write(sd.join("Projeto/src/main.rs"), vec![b'x'; 700_000]).unwrap();
        std::fs::write(sd.join("notas.txt"), b"oi").unwrap();
        std::fs::write(fd.join("de-ftp.txt"), b"ftp").unwrap();
        std::fs::write(dd.join("doc.txt"), b"dav").unwrap();
        let children = [rclone("sftp", &sd, 28501), rclone("webdav", &dd, 28502), rclone("ftp", &fd, 28503)];
        struct Kill<const N: usize>([std::process::Child; N], PathBuf);
        impl<const N: usize> Drop for Kill<N> {
            fn drop(&mut self) {
                for c in &mut self.0 {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                let _ = std::fs::remove_dir_all(&self.1);
            }
        }
        let _guard = Kill(children, base.clone());
        let mk = |id: &str, protocol: Protocol, port: u16, connections: u8| Server {
            id: id.into(),
            name: id.into(),
            protocol,
            brand: None,
            host: "127.0.0.1".into(),
            port,
            user: "ana".into(),
            root: "/".into(),
            key: None,
            host_key: None,
            cert: None,
            connections,
            implicit: false,
            base_id: String::new(), base_path: Vec::new(), base: None,
        };
        let (sftp, dav, ftp) = (mk("c-sftp", Protocol::Sftp, 28501, 4), mk("c-dav", Protocol::Dav, 28502, 4), mk("c-ftp", Protocol::Ftp, 28503, 4));
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        // The password from the credential store, as the app reads it.
        s.servers.store = Store::at(base.join("servers.json"));
        for sv in [&sftp, &dav, &ftp] {
            s.servers.store.save(sv.clone(), Some("s3nh@")).unwrap();
        }
        let paste = |s: &mut State, from: &Location, names: &[&str], to: Location, mode: ClipMode| {
            crate::switch(s, 0, from.clone());
            s.status = "listado".into();
            settle(s);
            let items: Vec<Entry> = s.panes[0].entries.iter().filter(|e| names.contains(&e.name.as_str())).cloned().collect();
            assert_eq!(items.len(), names.len(), "{:?}", s.panes[0].entries);
            crate::switch(s, 1, to);
            s.status = "listado".into();
            settle(s);
            s.status.clear();
            s.clip = Some(Clip { mode, from: from.clone(), items, picked_at: 0.0 });
            actions::paste(s, 1);
            settle(s);
        };

        // SFTP to WebDAV: a folder and a file, straight through.
        paste(&mut s, &folder(&sftp, vec![]), &["Projeto", "notas.txt"], folder(&dav, vec![]), ClipMode::Copy);
        assert!(s.status.starts_with("Copiado: 2"), "{}", s.status);
        assert_eq!(std::fs::read(dd.join("Projeto/src/main.rs")).unwrap().len(), 700_000);
        assert_eq!(std::fs::read(dd.join("notas.txt")).unwrap(), b"oi");

        // FTP to SFTP with Recortar: the original goes once it arrived.
        paste(&mut s, &folder(&ftp, vec![]), &["de-ftp.txt"], folder(&sftp, vec![]), ClipMode::Cut);
        assert!(s.status.starts_with("Movido: 1"), "{}", s.status);
        assert_eq!(std::fs::read(sd.join("de-ftp.txt")).unwrap(), b"ftp");
        assert!(!fd.join("de-ftp.txt").exists());

        // Within SFTP, into the same folder: a copy under a free name, two connections.
        paste(&mut s, &folder(&sftp, vec![]), &["Projeto"], folder(&sftp, vec![]), ClipMode::Copy);
        assert_eq!(std::fs::read(sd.join("Projeto (2)/src/main.rs")).unwrap().len(), 700_000, "{}", s.status);

        // Within SFTP allowed one connection: through a temporary file.
        let one = Server { connections: 1, ..sftp.clone() };
        s.servers.store.save(one.clone(), None).unwrap();
        paste(&mut s, &folder(&one, vec![]), &["notas.txt"], folder(&one, vec!["Projeto".into()]), ClipMode::Copy);
        assert_eq!(std::fs::read(sd.join("Projeto/notas.txt")).unwrap(), b"oi", "{}", s.status);

        // Within WebDAV: the server copies by itself.
        paste(&mut s, &folder(&dav, vec![]), &["doc.txt"], folder(&dav, vec!["Projeto".into()]), ClipMode::Copy);
        assert_eq!(std::fs::read(dd.join("Projeto/doc.txt")).unwrap(), b"dav", "{}", s.status);
        // And a whole folder, into the folder it's in: a copy under a free name.
        paste(&mut s, &folder(&dav, vec![]), &["Projeto"], folder(&dav, vec![]), ClipMode::Copy);
        assert_eq!(std::fs::read(dd.join("Projeto (2)/src/main.rs")).unwrap().len(), 700_000, "{}", s.status);
        assert_eq!(std::fs::read(dd.join("Projeto (2)/doc.txt")).unwrap(), b"dav");

        // A folder into itself is refused.
        paste(&mut s, &folder(&sftp, vec![]), &["Projeto"], folder(&sftp, vec!["Projeto".into(), "src".into()]), ClipMode::Copy);
        assert!(s.status.contains("dentro dela mesma"), "{}", s.status);
        for sv in [&sftp, &dav, &ftp] {
            s.servers.store.remove(&sv.id).unwrap();
        }
    }

    /// A drag out of a server pane, as Explorer reads it after the drop: the description of a
    /// folder, then a file's bytes from the start and from the middle.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn dragging_out_of_a_server() {
        use crate::dragout::{Fetch, Files};
        use std::io::Read;
        let base = std::env::temp_dir().join(format!("oe-app-drag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("Fotos/2024")).unwrap();
        std::fs::write(base.join("Fotos/2024/praia.jpg"), b"0123456789").unwrap();
        std::fs::write(base.join("Fotos/capa.txt"), b"capa").unwrap();
        let _guard = Served(rclone("sftp", &base, 28520), base.clone());
        let server = Server { id: "drag".into(), name: "drag".into(), protocol: Protocol::Sftp, brand: None, host: "127.0.0.1".into(), port: 28520, user: "ana".into(), root: "/".into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
        let store = Store::at(base.join("servers.json"));
        store.save(server.clone(), Some("s3nh@")).unwrap();
        let pool = std::sync::Arc::new(Pool::default());
        let fotos = Entry { id: "Fotos".into(), name: "Fotos".into(), is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        let files = crate::relay::ServerFiles { pool, server: server.clone(), top: vec![("/Fotos".into(), fotos)] };
        let list = files.list(&std::sync::atomic::AtomicBool::new(false)).unwrap();
        let mut paths: Vec<&str> = list.iter().map(|v| v.path.as_str()).collect();
        paths.sort();
        assert_eq!(paths, ["Fotos", "Fotos\\2024", "Fotos\\2024\\praia.jpg", "Fotos\\capa.txt"]);
        let praia = list.iter().find(|v| v.path.ends_with("praia.jpg")).and_then(|v| v.file.clone()).unwrap();
        assert!(matches!(&praia.fetch, Fetch::Server(p) if p == "/Fotos/2024/praia.jpg"));
        assert_eq!(praia.size, Some(10));
        let read = |from: u64| {
            let mut out = String::new();
            files.open(&praia, from).unwrap().read_to_string(&mut out).unwrap();
            out
        };
        assert_eq!(read(0), "0123456789");
        assert_eq!(read(6), "6789");
        // A stream let go of midway frees its connection: the pool still serves.
        drop(files.open(&praia, 0).unwrap());
        assert_eq!(read(0), "0123456789");
        store.remove(&server.id).unwrap();
    }

    /// Colar from the first connected Drive account into a server: a small file from My Drive
    /// arrives whole. Only reads the account. Needs a connected account and rclone.
    #[test]
    #[ignore]
    fn copying_from_drive_to_a_server() {
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        // init() leaves the real accounts out of tests; this one is about a real account.
        s.accounts = openexplorer_gdrive::store::accounts();
        let email = s.accounts.first().expect("uma conta conectada").email.clone();
        let drive = openexplorer_gdrive::Drive::new(openexplorer_gdrive::ClientConfig::load().unwrap(), openexplorer_gdrive::store::refresh_token(&email).unwrap());
        let mut small = None;
        drive
            .list("root", None, |page, _| {
                small = small.take().or_else(|| page.into_iter().find(|f| !f.is_dir && !f.mime.starts_with("application/vnd.google-apps.") && f.size.is_some_and(|n| n > 0 && n < 2 << 20)));
                small.is_none()
            })
            .unwrap();
        let file = small.expect("um arquivo pequeno no Meu Drive");
        let base = std::env::temp_dir().join(format!("oe-app-fromdrive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let _guard = Served(rclone("webdav", &base, 28530), base.clone());
        let server = Server { id: "do-drive".into(), name: "do-drive".into(), protocol: Protocol::Dav, brand: None, host: "127.0.0.1".into(), port: 28530, user: "ana".into(), root: "/".into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
        s.servers.store = Store::at(base.join("servers.json"));
        s.servers.store.save(server.clone(), Some("s3nh@")).unwrap();
        let from = Location::Drive { email: email.clone(), space: crate::model::Space::MyDrive, path: Vec::new() };
        let item = crate::entry_of(file.clone());
        crate::switch(&mut s, 1, folder(&server, vec![]));
        s.status.clear();
        crate::relay::drive_to_server(&mut s, &from, vec![item], &folder(&server, vec![]), false, vec![folder(&server, vec![])]);
        settle(&mut s);
        assert!(s.status.starts_with("Copiado: 1"), "{}", s.status);
        let name = crate::model::shown(&file.name);
        assert_eq!(std::fs::metadata(base.join(crate::ops::windows_name(&name))).map(|m| m.len()).ok(), file.size, "{name}");
        s.servers.store.remove(&server.id).unwrap();
    }
}
