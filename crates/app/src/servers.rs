//! FTP, SFTP and WebDAV servers in the panes. Each server the user added shows in the tree under
//! Servidores and opens like a folder: listing, opening a file, copying to and from the
//! computer, moving within the server, renaming, new folders, deleting and searching. Every call
//! runs on a background thread with a connection from the pool.
//!
//! A server has no recycle bin: Excluir deletes for good, after asking.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use openexplorer_remote::{self as remote, Conn, Item, Pool, Protocol, Server, Store};
use openexplorer_i18n::t;

use crate::model::{Entry, Location};
use crate::ops::CANCELLED;
use crate::transfers::End;
use crate::{Msg, Part, State, background, catch_panic};

mod address;
mod form;
mod transfers;

#[cfg(test)]
pub(crate) mod tests;

/// The panes' work on a real server: `rclone serve webdav` on a temporary folder. Needs rclone
/// on the PATH: `cargo test -p openexplorer -- --ignored on_a_real_server`.
#[cfg(test)]
pub(crate) mod real;

pub use address::{Address, address_text, parse_address, reach, without_password};
pub use form::{
    Category, Form, Provider, ProviderVariant, Step, ask_add, ask_edit, back_to_pick, checked, clear_filter, close_group, pick_variant, remove, set_category, submit,
    submit_filter, submit_google, toggle_group, toggle_tls, trust,
};
pub(crate) use form::rebase;
pub use transfers::{delete, download, duplicate, move_within, name, new_file, open_file, open_recent_file, upload};
pub(crate) use transfers::{create_empty_file_on_conn, free_name, measure};
#[cfg(test)]
use transfers::{child_place, delete_each, duplicate_on_conn, fetch, send, worker};

/// Whether `sv` is an encrypted folder (see `crate::encrypted`), listed with the accounts.
pub(crate) fn is_encrypted(sv: &Server) -> bool {
    sv.protocol == Protocol::Crypt
}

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
    /// The Box accounts' own list, quotas, events watch and pending login (see `box_cloud.rs`).
    pub box_store: openexplorer_box::Store,
    pub box_accounts: Vec<openexplorer_box::StoredAccount>,
    pub box_quotas: std::collections::HashMap<String, Option<openexplorer_box::Quota>>,
    pub box_watch: std::collections::HashMap<String, crate::box_cloud::Watch>,
    pub box_login: Option<u64>,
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
    /// The S3-compatible accounts' own list, cached metadata, and polling watch (see `s3.rs`).
    pub s3: openexplorer_s3::Store,
    pub s3_accounts: Vec<openexplorer_s3::StoredAccount>,
    pub s3_watch: crate::s3::Watch,
    /// The Seafile accounts' own list, quotas and polling watch (see `seafile.rs`).
    pub seafile: openexplorer_seafile::Store,
    pub seafile_quotas: std::collections::HashMap<String, Option<openexplorer_seafile::Quota>>,
    pub seafile_watch: crate::seafile::Watch,
    /// Counts the add dialog's connection checks, to drop a stale answer.
    pub attempts: u64,
}

impl Servers {
    /// None at all, kept nowhere: the stand-in state's, and in tests, so the servers and cloud
    /// accounts of whoever runs them stay out of the tree and their files untouched.
    pub fn empty() -> Servers {
        let dropbox = openexplorer_dropbox::store::Store::at(PathBuf::new());
        let box_store = openexplorer_box::Store::at(PathBuf::new());
        let onedrive = crate::onedrive::Side { store: openexplorer_onedrive::Store::at(PathBuf::new()), accounts: Vec::new(), quotas: HashMap::new(), watch: HashMap::new(), login: None };
        Servers { list: Vec::new(), pool: Arc::default(), store: Store::at(PathBuf::new()), mega: openexplorer_mega::Store::at(PathBuf::new()), mega_quotas: Default::default(), mega_watch: Default::default(), dropbox, dropbox_accounts: Vec::new(), dropbox_quotas: Default::default(), dropbox_watch: Default::default(), dropbox_login: None, box_store, box_accounts: Vec::new(), box_quotas: Default::default(), box_watch: Default::default(), box_login: None, b2: openexplorer_b2::Store::at(PathBuf::new()), b2_watch: Default::default(), onedrive, telegram: openexplorer_telegram::Store::at(PathBuf::new()), telegram_watch: Default::default(), s3: openexplorer_s3::Store::at(PathBuf::new()), s3_accounts: Vec::new(), s3_watch: Default::default(), seafile: openexplorer_seafile::Store::at(PathBuf::new()), seafile_quotas: Default::default(), seafile_watch: Default::default(), attempts: 0 }
    }

    pub fn load() -> Servers {
        if cfg!(test) {
            return Servers::empty();
        }
        let store = Store::at(openexplorer_gdrive::config_dir().join("servers.json"));
        let mega = crate::mega::store();
        let mut list = store.servers();
        list.extend(smb_store(&store).servers());
        list.extend(crate::mega::servers(&mega));
        let dropbox = crate::dropbox::store();
        let dropbox_accounts = dropbox.accounts();
        list.extend(dropbox_accounts.iter().map(|a| Server::dropbox(&a.email)));
        let box_store = crate::box_cloud::store();
        let box_accounts = box_store.accounts();
        list.extend(box_accounts.iter().map(|a| Server::box_cloud(&a.email)));
        let b2 = crate::b2::store();
        list.extend(crate::b2::servers(&b2));
        let onedrive = crate::onedrive::Side::load();
        list.extend(onedrive.servers());
        let telegram = crate::telegram::store();
        list.extend(crate::telegram::servers(&telegram));
        let s3 = crate::s3::store();
        let s3_accounts = s3.accounts();
        list.extend(s3_accounts.iter().map(|a| Server::s3(&a.id, &a.endpoint, &a.name).with_s3_preset(a.preset)));
        let seafile = crate::seafile::store();
        list.extend(crate::seafile::servers(&seafile));
        let crypts = encrypted_folders(&store, &list);
        list.extend(crypts);
        Servers { list, pool: Arc::default(), store, mega, mega_quotas: Default::default(), mega_watch: Default::default(), dropbox, dropbox_accounts, dropbox_quotas: Default::default(), dropbox_watch: Default::default(), dropbox_login: None, box_store, box_accounts, box_quotas: Default::default(), box_watch: Default::default(), box_login: None, b2, b2_watch: Default::default(), onedrive, telegram, telegram_watch: Default::default(), s3, s3_accounts, s3_watch: Default::default(), seafile, seafile_quotas: Default::default(), seafile_watch: Default::default(), attempts: 0 }
    }

    /// The store `server` is kept in: an encrypted folder's is `crypt.json` and a shared
    /// folder's `smb.json`, beside the servers' list (see `remote::store::CRYPT_FILE`).
    pub fn store_of(&self, server: &Server) -> Store {
        match server.protocol {
            Protocol::Crypt => crypt_store(&self.store),
            Protocol::Smb => smb_store(&self.store),
            _ => self.store.clone(),
        }
    }
}

fn crypt_store(store: &Store) -> Store {
    Store::at(store.file.with_file_name(remote::store::CRYPT_FILE))
}

fn smb_store(store: &Store) -> Store {
    Store::at(store.file.with_file_name(remote::store::SMB_FILE))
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
pub(crate) fn cancelled(e: String) -> String {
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
        let listed = if rel.is_empty() { c.list(dir).map(Some) } else { c.list_unless_link(&child(dir, &rel)) };
        let items = match listed {
            Ok(Some(v)) => v,
            Ok(None) => continue,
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
