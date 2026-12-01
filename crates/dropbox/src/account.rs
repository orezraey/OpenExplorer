//! A connected account: its connection, where its paths start (a team space's root), the
//! listings it keeps (see [`crate::cache`]) and the calls the panes make, each applied to the
//! kept listings as soon as Dropbox confirms it.
//!
//! One `Account` per e-mail is open at a time, shared by every pane and transfer (see
//! [`reach`]): the pool's "connections" to it cost no login of their own.
//!
//! # Team accounts
//!
//! A member of a team with a team space has a root namespace (the team space: their own folder
//! and the team folders) apart from their home namespace. Paths are relative to the home unless
//! a call carries `Dropbox-API-Path-Root`, so an account whose root isn't its home sends its root
//! with every call: the panes see what the Dropbox website shows, team folders included.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use openexplorer_i18n::{t, tr};
use serde_json::{Value, json};

use crate::api::{Api, Fail, Hosts};
use crate::cache::{self, Lists, Secret};
use crate::meta::{Change, Entry, api_path, change, entry, key, last, parent};
use crate::store::{self, normal_email};
use crate::{AppConfig, Result};

/// How long after reading the log to its end a reopened folder is taken as current without
/// reading it again.
const FRESH: Duration = Duration::from_secs(2);
/// Pages of changes read at once before giving up on the log (each up to 2,000 changes): past
/// it, re-reading the folders as they open costs less.
const MAX_LOG_PAGES: usize = 5;
/// How often, at most, the listings are kept on disk while they change.
const SAVE_EVERY: Duration = Duration::from_secs(60);
/// Folders noted as changed for the watcher, past which it's told "everything".
const MAX_PENDING: usize = 10_000;
/// Tries of a write whose answer is lost, each after asking whether it was done.
const WRITE_TRIES: u32 = 3;
/// How long after a lost answer before asking how things stand: work Dropbox took in may still
/// be under way.
#[cfg(not(test))]
pub(crate) const SETTLE: Duration = Duration::from_secs(2);
#[cfg(test)]
pub(crate) const SETTLE: Duration = Duration::from_millis(20);

/// An item's metadata as the API writes it (what [`entry`] reads back).
pub(crate) fn meta_value(e: &Entry) -> Value {
    let mut v = json!({".tag": if e.dir { "folder" } else { "file" }, "name": e.name, "path_lower": e.lower});
    if !e.dir {
        v["rev"] = json!(e.rev);
        v["size"] = json!(e.size);
        v["content_hash"] = json!(e.hash);
        if let Some(t) = e.modified {
            v["client_modified"] = json!(crate::meta::timestamp(t));
        }
    }
    v
}

/// The account's storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quota {
    pub used: u64,
    /// What the account may use: its own allocation, or what the team allows it.
    pub total: u64,
    /// The space is the team's, shared with its members.
    pub team: bool,
}

/// What changed since the watcher last asked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Changes {
    /// The folders whose items changed (lowercased API paths, `""` for the top).
    pub folders: HashSet<String>,
    /// Too much to name: every folder may have changed.
    pub all: bool,
    /// Seconds Dropbox asked to wait before the next longpoll.
    pub backoff: Option<u64>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.folders.is_empty() && !self.all
    }

    /// Whether the folder at app path `path` may have changed.
    pub fn touches(&self, path: &str) -> bool {
        self.all || self.folders.contains(&key(path))
    }
}

pub struct Account {
    pub email: String,
    pub name: String,
    pub account_id: String,
    /// The account's root is a team space (see the module docs).
    pub team: bool,
    pub api: Api,
    pub(crate) lists: Mutex<Lists>,
    /// One reader of the log at a time.
    log_gate: Mutex<()>,
    /// One batch job (moves, copies, an upload batch's commit) at a time: Dropbox asks that an
    /// account's batch commits go one after another, and jobs at once only make it busier.
    pub(crate) batch_gate: Mutex<()>,
    /// When the log was last read to its end.
    caught_up: Mutex<Option<Instant>>,
    /// The cursor a longpoll is waiting on now, since when and for how long: while it's the
    /// log's and the wait hasn't overrun, nothing changed since. Tagged with the longpoll's
    /// number, so only that one clears it.
    watching: Mutex<Option<(u64, String, Instant, u64)>>,
    /// One longpoll out at a time (see [`Account::watch`]).
    poll_gate: Mutex<()>,
    /// Longpolls ended so far.
    polls: AtomicU64,
    /// Folders the log changed since the watcher last asked.
    pending: Mutex<(HashSet<String>, bool)>,
    /// Where the listings are kept between runs and what seals them; `None` keeps nothing.
    kept: Option<(PathBuf, Secret)>,
    saved_at: Mutex<Option<Instant>>,
    /// The account was removed: a save on its way writes nothing.
    forgotten: AtomicBool,
    /// [`cache::mark`] as it opened.
    mark: u64,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account").field("email", &self.email).field("team", &self.team).finish_non_exhaustive()
    }
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// The words of a failure about the item at `path`.
pub(crate) fn about(path: &str, f: Fail) -> String {
    match f {
        Fail::Route { .. } => format!("“{}”: {}", last(&api_path(path)), f.text()),
        f => f.text(),
    }
}

impl Account {
    /// Opens the account `api` reaches: who it is and where its paths start (one call), and the
    /// listings kept in `file`, if they're of this login and this root.
    pub fn open(api: Api, file: Option<PathBuf>) -> Result<Account> {
        let mark = cache::mark();
        let me = api.rpc("users/get_current_account", &Value::Null).map_err(String::from)?;
        let s = |p: &str| me.pointer(p).and_then(Value::as_str).unwrap_or("").to_string();
        let (root, home) = (s("/root_info/root_namespace_id"), s("/root_info/home_namespace_id"));
        let team = !root.is_empty() && root != home;
        if team {
            api.set_root(Some(&root));
        }
        let account_id = s("/account_id");
        let kept = match (file, api.refresh_token()) {
            (Some(f), Some(token)) => Some((f, Secret::of(&account_id, token))),
            _ => None,
        };
        let lists = match &kept {
            Some((f, secret)) => match cache::read(f, secret) {
                Ok(l) if l.namespace == root => l,
                Ok(_) => {
                    crate::api::log("Dropbox cache: de outra raiz (a conta entrou ou saiu de um time), descartado");
                    cache::forget_file(f);
                    Lists::new(&root)
                }
                Err(cache::Refusal::Missing) => Lists::new(&root),
                Err(why) => {
                    crate::api::log(&format!("Dropbox cache: {why:?}, descartado"));
                    cache::forget_file(f);
                    Lists::new(&root)
                }
            },
            None => Lists::new(&root),
        };
        if !lists.is_empty() {
            crate::api::log(&format!("Dropbox cache: {} pastas guardadas", lists.len()));
        }
        Ok(Account {
            email: normal_email(&s("/email")),
            name: s("/name/display_name"),
            account_id,
            team,
            api,
            lists: Mutex::new(lists),
            log_gate: Mutex::new(()),
            batch_gate: Mutex::new(()),
            caught_up: Mutex::new(None),
            watching: Mutex::new(None),
            poll_gate: Mutex::new(()),
            polls: AtomicU64::new(0),
            pending: Mutex::default(),
            kept,
            saved_at: Mutex::new(None),
            forgotten: AtomicBool::new(false),
            mark,
        })
    }

    /// As if the log had been read long ago (tests, benchmarks).
    #[cfg(test)]
    pub(crate) fn forget_fresh(&self) {
        *self.caught_up.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn lists(&self) -> MutexGuard<'_, Lists> {
        self.lists.lock().unwrap_or_else(|e| e.into_inner())
    }

    // -----------------------------------------------------------------------------------------
    // The log and the kept listings

    /// Takes the log's cursor, if there's none: before any listing it covers.
    fn ensure_log(&self) -> Result<()> {
        if self.lists().log.is_some() {
            return Ok(());
        }
        let _gate = self.log_gate.lock().unwrap_or_else(|e| e.into_inner());
        if self.lists().log.is_some() {
            return Ok(());
        }
        let v = self.api.rpc("files/list_folder/get_latest_cursor", &json!({"path": "", "recursive": true, "include_deleted": false})).map_err(String::from)?;
        let cursor = v.get("cursor").and_then(Value::as_str).ok_or(t!("dropbox.dropbox_didnt_send_the_changes"))?;
        self.lists().log = Some(cursor.to_string());
        *self.caught_up.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        Ok(())
    }

    /// Whether the kept listings are known current without asking: the log was just read to
    /// its end, or a longpoll is waiting on its cursor (it would have answered on a change).
    /// A wait past its timeout and the up to 90 s Dropbox may add is no proof: its connection
    /// may be dead.
    fn fresh(&self) -> bool {
        if self.caught_up.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|at| at.elapsed() < FRESH) {
            return true;
        }
        let watching = self.watching.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match watching {
            Some((_, cursor, since, timeout)) => since.elapsed() < Duration::from_secs(timeout + 90) && Some(cursor) == self.lists().log,
            None => false,
        }
    }

    /// Folder `path`'s kept listing, with no request and however current: what the tree shows
    /// at once while the folder is listed behind it. `None` when it isn't kept.
    pub fn kept(&self, path: &str) -> Option<Vec<Entry>> {
        self.lists().get(&key(path), now()).map(|f| f.entries.clone())
    }

    /// Forgets folder `path`'s kept listing: the next opening reads it whole (Atualizar).
    pub fn forget(&self, path: &str) {
        let mut lists = self.lists();
        lists.drop_folder(&key(path));
    }

    /// Applies `changes` to the listings, noting the folders they touch for the watcher.
    pub(crate) fn note(&self, changes: &[Change]) {
        if changes.is_empty() {
            return;
        }
        let mut touched = HashSet::new();
        {
            let mut lists = self.lists();
            for c in changes {
                lists.apply(c, &mut touched);
            }
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.0.extend(touched);
        if pending.0.len() > MAX_PENDING {
            pending.0.clear();
            pending.1 = true;
        }
    }

    /// Drops every listing and the log: each folder is read whole again when it opens.
    fn start_over(&self, why: &str) {
        crate::api::log(&format!("Dropbox {}: {why}; as pastas serão lidas de novo", self.email));
        self.lists().clear();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
    }

    /// Reads the log to its end and applies it.
    pub fn catch_up(&self) -> Result<()> {
        let _gate = self.log_gate.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut cursor) = self.lists().log.clone() else { return Ok(()) };
        for _ in 0..MAX_LOG_PAGES {
            let v = match self.api.rpc("files/list_folder/continue", &json!({"cursor": cursor})) {
                Ok(v) => v,
                Err(f) if f.is("reset") => {
                    self.start_over("o cursor das mudanças não vale mais (reset)");
                    return Ok(());
                }
                Err(f) => return Err(f.text()),
            };
            let changes: Vec<Change> = v.get("entries").and_then(Value::as_array).map(|a| a.iter().filter_map(change).collect()).unwrap_or_default();
            self.note(&changes);
            cursor = v.get("cursor").and_then(Value::as_str).unwrap_or(&cursor).to_string();
            self.lists().log = Some(cursor.clone());
            if !v.get("has_more").and_then(Value::as_bool).unwrap_or(false) {
                *self.caught_up.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                return Ok(());
            }
        }
        self.start_over("mudanças demais desde a última vez");
        Ok(())
    }

    /// Every item of folder `path`, read whole (`list_folder` and its pages).
    fn read_folder(&self, path: &str) -> Result<Vec<Entry>> {
        self.read_whole(path).map_err(|f| {
            if f.is("not_found") { tr!("dropbox.the_folder_name_is_no", name = last(&api_path(path))) } else { about(path, f) }
        })
    }

    /// [`Account::read_folder`], its failure as Dropbox gave it.
    fn read_whole(&self, path: &str) -> std::result::Result<Vec<Entry>, Fail> {
        let mut page = self.api.rpc("files/list_folder", &json!({"path": api_path(path), "recursive": false, "include_deleted": false, "limit": 2000}))?;
        let mut entries = Vec::new();
        loop {
            entries.extend(page.get("entries").and_then(Value::as_array).into_iter().flatten().filter_map(entry));
            if !page.get("has_more").and_then(Value::as_bool).unwrap_or(false) {
                return Ok(entries);
            }
            let cursor = page.get("cursor").and_then(Value::as_str).unwrap_or("").to_string();
            page = self.api.rpc("files/list_folder/continue", &json!({"cursor": cursor}))?;
        }
    }

    /// A folder's items: its kept listing brought up to date (no request when it's known
    /// current, one small one otherwise), else read whole.
    pub fn list(&self, path: &str) -> Result<Vec<Entry>> {
        let k = key(path);
        self.ensure_log()?;
        if self.lists().get(&k, now()).is_some() {
            if !self.fresh() {
                self.catch_up()?;
            }
            if let Some(f) = self.lists().get(&k, now()) {
                return Ok(f.entries.clone());
            }
            // The log said start over: the log again, then the folder.
            self.ensure_log()?;
        }
        let entries = self.read_folder(path)?;
        if let Some(k) = kept_key(&k, &entries) {
            self.lists().put(&k, entries.clone(), now());
            self.maybe_save();
        }
        Ok(entries)
    }

    /// Reads folder `path` whole and keeps it, whatever is kept (Atualizar).
    pub fn reload(&self, path: &str) -> Result<Vec<Entry>> {
        self.ensure_log()?;
        let entries = self.read_folder(path)?;
        if let Some(k) = kept_key(&key(path), &entries) {
            self.lists().put(&k, entries.clone(), now());
        }
        Ok(entries)
    }

    /// The item at `path`, `None` when there's nothing there. From the kept listing of its
    /// folder when that's known current, else asked.
    pub fn stat(&self, path: &str) -> Result<Option<Entry>> {
        let k = key(path);
        if k.is_empty() {
            return Ok(Some(Entry { name: String::new(), lower: String::new(), dir: true, size: 0, modified: None, rev: String::new(), hash: String::new() }));
        }
        if let Some(found) = self.known(path) {
            return Ok(found);
        }
        match self.api.rpc("files/get_metadata", &json!({"path": api_path(path)})) {
            Ok(v) => Ok(entry(&v)),
            Err(f) if f.is("not_found") => Ok(None),
            Err(f) => Err(about(path, f)),
        }
    }

    /// The item at `path` as the kept listing of its folder has it, when that listing is kept
    /// and known current: `Some(None)` for nothing there. `None` when only asking would tell.
    pub fn known(&self, path: &str) -> Option<Option<Entry>> {
        let k = key(path);
        if k.is_empty() || !self.fresh() {
            return None;
        }
        self.lists().get(parent(&k), now()).map(|f| f.entries.iter().find(|e| e.lower == k).cloned())
    }

    // -----------------------------------------------------------------------------------------
    // Changes the panes make

    pub(crate) fn metadata_of(v: &Value) -> Result<Entry> {
        entry(v.get("metadata").unwrap_or(v)).ok_or_else(|| t!("dropbox.dropbox_answered_without_the_items").into())
    }

    // -----------------------------------------------------------------------------------------
    // Writes whose answer was lost

    /// Sends a write that mustn't go twice blindly (see [`crate::api::repeatable`]): `send`
    /// once, and when its answer is lost, `settled` asks Dropbox how things stand: `Some`, the
    /// answer the write would have given (it was done); `None`, it wasn't, and it goes again,
    /// a few times at most. A try sent again that Dropbox refuses (`not_found`, `conflict`...)
    /// may be meeting the first one, done after all once the check had looked: asked once more
    /// before the refusal stands.
    pub(crate) fn write(&self, what: &str, send: impl Fn() -> std::result::Result<Value, Fail>, settled: impl Fn() -> std::result::Result<Option<Value>, Fail>) -> std::result::Result<Value, Fail> {
        let mut tries = 0;
        loop {
            let lost = match send() {
                Err(Fail::Lost(e)) => e,
                Err(refused @ Fail::Route { .. }) if tries > 0 => {
                    if let Some(v) = settled()? {
                        crate::api::log(&format!("Dropbox {what}: o primeiro pedido terminou depois de conferido"));
                        return Ok(v);
                    }
                    return Err(refused);
                }
                r => return r,
            };
            tries += 1;
            crate::api::log(&format!("Dropbox {what}: a resposta não veio ({lost}); conferindo"));
            std::thread::sleep(SETTLE);
            if let Some(v) = settled()? {
                crate::api::log(&format!("Dropbox {what}: já estava feito"));
                return Ok(v);
            }
            if tries >= WRITE_TRIES {
                return Err(Fail::Lost(lost));
            }
        }
    }

    /// The metadata of the item at `path` as Dropbox has it now (never a kept listing), `None`
    /// when there's nothing there.
    pub(crate) fn metadata(&self, path: &str) -> std::result::Result<Option<Value>, Fail> {
        match self.api.rpc("files/get_metadata", &json!({"path": api_path(path)})) {
            Ok(v) => Ok(Some(v)),
            Err(f) if f.is("not_found") => Ok(None),
            Err(f) => Err(f),
        }
    }

    /// The items at `paths` as Dropbox has them now, by lowercased path: their folders read
    /// whole, each once (never a kept listing). A folder that isn't there holds nothing.
    pub(crate) fn look(&self, paths: &[&str]) -> std::result::Result<HashMap<String, Entry>, Fail> {
        let mut folders: Vec<String> = paths.iter().map(|p| parent(&key(p)).to_string()).collect();
        folders.sort();
        folders.dedup();
        let mut out = HashMap::new();
        for f in folders {
            match self.read_whole(&f) {
                Ok(entries) => out.extend(entries.into_iter().map(|e| (e.lower.clone(), e))),
                Err(f) if f.is("not_found") => {}
                Err(f) => return Err(f),
            }
        }
        Ok(out)
    }

    /// How a move or copy from `from` to `to` whose answer was lost stands, from `look`'s
    /// items: the new item when it was done. A move is done when the item left `from` and is at
    /// `to` (or, a change of case alone, shows the new name); a copy, when `to` holds a folder
    /// for a folder, a file with the same bytes for a file.
    pub(crate) fn relocated(seen: &HashMap<String, Entry>, from: &str, to: &str, moving: bool) -> Option<Entry> {
        let there = seen.get(&key(to))?;
        let done = if moving {
            if key(from) == key(to) { there.name == last(&api_path(to)) } else { !seen.contains_key(&key(from)) }
        } else {
            seen.get(&key(from)).is_some_and(|src| src.dir == there.dir && (src.dir || src.hash == there.hash && src.size == there.size))
        };
        done.then(|| there.clone())
    }

    /// The metadata a deletion of `path` would have answered, once it's gone: its last
    /// revision, which Desfazer restores (`list_revisions`); a folder's has none.
    fn deleted_metadata(&self, path: &str) -> std::result::Result<Value, Fail> {
        let (lower, name) = (key(path), last(&api_path(path)).to_string());
        Ok(match self.found(path).map_err(Fail::Other)? {
            crate::deleted::Found::Folder => json!({".tag": "folder", "name": name, "path_lower": lower}),
            crate::deleted::Found::File { rev, size, .. } => json!({".tag": "file", "name": name, "path_lower": lower, "rev": rev, "size": size}),
            _ => json!({".tag": "file", "name": name, "path_lower": lower, "rev": ""}),
        })
    }

    /// After a batch of deletions whose answer was lost: the item at `path` deleted, if it's
    /// still there (gone meanwhile counts as deleted), else as the batch left it.
    fn delete_rest(&self, path: &str) -> std::result::Result<Value, Fail> {
        if self.metadata(path)?.is_some() {
            match self.delete_v2(path) {
                Ok(v) => return Ok(v.get("metadata").cloned().unwrap_or(v)),
                Err(f) if f.is("not_found") => {}
                Err(f) => return Err(f),
            }
        }
        self.deleted_metadata(path)
    }

    /// [`Account::delete`]'s request, and whether the item is gone when its answer was lost.
    fn delete_v2(&self, path: &str) -> std::result::Result<Value, Fail> {
        self.write(
            "delete_v2",
            || self.api.rpc("files/delete_v2", &json!({"path": api_path(path)})),
            || match self.metadata(path)? {
                Some(_) => Ok(None),
                None => Ok(Some(json!({"metadata": self.deleted_metadata(path)?}))),
            },
        )
    }

    // -----------------------------------------------------------------------------------------
    // Changes the panes make

    pub fn mkdir(&self, path: &str) -> Result<Entry> {
        let v = self
            .write(
                "create_folder_v2",
                || self.api.rpc("files/create_folder_v2", &json!({"path": api_path(path), "autorename": false})),
                || Ok(self.metadata(path)?.filter(|m| m.get(".tag").and_then(Value::as_str) == Some("folder")).map(|m| json!({"metadata": m}))),
            )
            .map_err(|f| about(path, f))?;
        let e = Account::metadata_of(&v)?;
        self.note(&[Change::Is(e.clone())]);
        Ok(e)
    }

    /// One `move_v2` or `copy_v2`, checked when its answer is lost.
    fn relocate(&self, from: &str, to: &str, moving: bool) -> std::result::Result<Value, Fail> {
        let (route, mut arg) = if moving { ("files/move_v2", json!({"allow_ownership_transfer": false})) } else { ("files/copy_v2", json!({})) };
        arg["from_path"] = json!(api_path(from));
        arg["to_path"] = json!(api_path(to));
        arg["autorename"] = json!(false);
        self.write(
            route,
            || self.api.rpc(route, &arg),
            || {
                let seen = self.look(&[from, to])?;
                Ok(Account::relocated(&seen, from, to, moving).map(|e| json!({"metadata": meta_value(&e)})))
            },
        )
    }

    /// Renames or moves `from` to `to`. Fails if something is at `to` (but a change of case
    /// alone goes through).
    pub fn rename(&self, from: &str, to: &str) -> Result<Entry> {
        let v = match self.relocate(from, to, true) {
            Ok(v) => v,
            // Only the case changes: by a name of its own on the way.
            Err(f) if f.is("conflict") && key(from) == key(to) => {
                let aside = format!("{}.oe-{}", api_path(from), now());
                self.relocate(from, &aside, true).map_err(|f| about(from, f))?;
                self.relocate(&aside, to, true).map_err(|f| about(to, f))?
            }
            Err(f) => return Err(about(from, f)),
        };
        let e = Account::metadata_of(&v)?;
        self.note(&[Change::Gone(key(from)), Change::Is(e.clone())]);
        Ok(e)
    }

    /// Copies a file or a folder and all it holds, on Dropbox's side.
    pub fn copy(&self, from: &str, to: &str) -> Result<Entry> {
        let v = self.relocate(from, to, false).map_err(|f| about(from, f))?;
        let e = Account::metadata_of(&v)?;
        self.note(&[Change::Is(e.clone())]);
        Ok(e)
    }

    /// Deletes a file or a folder and all it holds. Dropbox keeps what's deleted for a while
    /// (see [`Account::restore`]). The item as it was, with its revision.
    pub fn delete(&self, path: &str) -> Result<Entry> {
        let v = self.delete_v2(path).map_err(|f| about(path, f))?;
        let e = Account::metadata_of(&v)?;
        self.note(&[Change::Gone(e.lower.clone())]);
        Ok(e)
    }

    /// Deletes folder `path` only if it holds nothing, as Dropbox says now (a folder's
    /// deletion takes all it holds, and the kept listing may not have heard of files another
    /// device put there): one `list_folder` asked first, never the kept listing.
    pub fn remove_empty_dir(&self, path: &str) -> Result<Entry> {
        let v = self.api.rpc("files/list_folder", &json!({"path": api_path(path), "recursive": false, "include_deleted": false, "limit": 1})).map_err(|f| about(path, f))?;
        let some = v.get("entries").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
        if some || v.get("has_more").and_then(Value::as_bool).unwrap_or(false) {
            // What's kept said otherwise: read whole next time.
            self.forget(path);
            return Err(tr!("dropbox.the_folder_name_isnt_empty", name = last(&api_path(path))));
        }
        self.delete(path)
    }

    /// Deletes several items in one batch job (`delete_batch`), waiting for it to end: each
    /// item's result, in order.
    pub fn delete_many(&self, paths: &[String]) -> Result<Vec<Result<Entry>>> {
        let mut results = Vec::with_capacity(paths.len());
        // Up to 1,000 entries a job.
        for chunk in paths.chunks(1000) {
            let entries: Vec<Value> = chunk.iter().map(|p| json!({"path": api_path(p)})).collect();
            let answer = {
                let _gate = self.batch_gate.lock().unwrap_or_else(|e| e.into_inner());
                self.api.rpc("files/delete_batch", &json!({"entries": entries})).and_then(|v| self.wait_job("files/delete_batch/check", v))
            };
            let done: Vec<Result<Entry>> = match answer {
                Ok(v) => {
                    let answered: Vec<Value> = v.get("entries").and_then(Value::as_array).cloned().unwrap_or_default();
                    chunk
                        .iter()
                        .enumerate()
                        .map(|(i, p)| match answered.get(i).map(|r| (r.get(".tag").and_then(Value::as_str), r)) {
                            Some((Some("success"), r)) => Account::metadata_of(r),
                            Some((_, r)) => {
                                let summary = r.get("failure").map(failure_summary).unwrap_or_default();
                                Err(format!("“{}”: {}", last(&api_path(p)), crate::api::route_text(&summary)))
                            }
                            None => Err(tr!("dropbox.name_dropbox_didnt_say_whether", name = last(&api_path(p)))),
                        })
                        .collect()
                }
                // Whether the job ran is unknown: what's gone is taken as deleted by it, what's
                // still there is deleted one by one.
                Err(Fail::Lost(e)) => {
                    crate::api::log(&format!("Dropbox delete_batch: a resposta não veio ({e}); conferindo item a item"));
                    std::thread::sleep(SETTLE);
                    // Dropbox out of reach: the items left get the same answer, not each its
                    // own round of tries.
                    let mut unreachable: Option<String> = None;
                    chunk
                        .iter()
                        .map(|p| {
                            if let Some(e) = &unreachable {
                                return Err(e.clone());
                            }
                            match self.delete_rest(p) {
                                Ok(v) => Account::metadata_of(&v),
                                Err(f) => {
                                    let lost = matches!(f, Fail::Lost(_));
                                    let e = about(p, f);
                                    if lost {
                                        unreachable = Some(e.clone());
                                    }
                                    Err(e)
                                }
                            }
                        })
                        .collect()
                }
                Err(f) => return Err(f.text()),
            };
            let gone: Vec<Change> = done.iter().filter_map(|r| r.as_ref().ok()).map(|e| Change::Gone(e.lower.clone())).collect();
            self.note(&gone);
            results.extend(done);
        }
        Ok(results)
    }

    /// Waits for a batch job that answered `first`: `complete` at once, or an `async_job_id`
    /// asked about at `check` until it ends.
    /// A check whose answer was lost even after its own tries is [`Fail::Lost`]: the job may
    /// have ended, the caller looks.
    pub(crate) fn wait_job(&self, check: &str, first: Value) -> std::result::Result<Value, Fail> {
        let mut v = first;
        let mut pause = Duration::from_millis(100);
        let started = Instant::now();
        let mut id = String::new();
        loop {
            match v.get(".tag").and_then(Value::as_str) {
                Some("complete") => return Ok(v),
                Some("async_job_id") | Some("in_progress") => {}
                Some("failed") => return Err(Fail::Other(crate::api::route_text(&v.get("failed").map(failure_summary).unwrap_or_default()))),
                _ => return Err(Fail::Other(t!("dropbox.dropbox_answered_the_batch_in").into())),
            }
            if let Some(job) = v.get("async_job_id").and_then(Value::as_str) {
                id = job.to_string();
            }
            if started.elapsed() > Duration::from_secs(600) {
                return Err(Fail::Other(t!("dropbox.the_batch_on_dropbox_didnt").into()));
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_secs(2));
            v = self.api.rpc(check, &json!({"async_job_id": id}))?;
        }
    }

    // -----------------------------------------------------------------------------------------
    // What was deleted

    /// Brings back revision `rev` of the file at `path`. Its answer lost, it's done when the file
    /// there has that revision's bytes (`RestoreError` has `path_write` and `in_progress`: a
    /// second try isn't sure to end as the first).
    pub fn restore(&self, path: &str, rev: &str) -> Result<Entry> {
        let v = self
            .write(
                "restore",
                || self.api.rpc("files/restore", &json!({"path": api_path(path), "rev": rev})),
                || {
                    let Some(now) = self.metadata(path)? else { return Ok(None) };
                    let was = self.api.rpc("files/get_metadata", &json!({"path": format!("rev:{rev}")}))?;
                    let hash = |m: &Value| m.get("content_hash").and_then(Value::as_str).map(str::to_string);
                    Ok((now.get(".tag").and_then(Value::as_str) == Some("file") && hash(&now).is_some() && hash(&now) == hash(&was)).then_some(now))
                },
            )
            .map_err(|f| about(path, f))?;
        let e = Account::metadata_of(&v)?;
        self.note(&[Change::Is(e.clone())]);
        Ok(e)
    }

    // -----------------------------------------------------------------------------------------
    // Storage, links, changes

    pub fn quota(&self) -> Result<Quota> {
        let v = self.api.rpc("users/get_space_usage", &Value::Null).map_err(String::from)?;
        let used = v.get("used").and_then(Value::as_u64).unwrap_or(0);
        let a = v.get("allocation").cloned().unwrap_or(Value::Null);
        let team = a.get(".tag").and_then(Value::as_str) == Some("team");
        let total = if team {
            // A cap on this member, when the team sets one; else the team's whole space.
            match a.get("user_within_team_space_allocated").and_then(Value::as_u64) {
                Some(cap) if cap > 0 => cap,
                _ => a.get("allocated").and_then(Value::as_u64).unwrap_or(0),
            }
        } else {
            a.get("allocated").and_then(Value::as_u64).unwrap_or(0)
        };
        Ok(Quota { used, total, team })
    }

    /// The item's shared link, `None` when it has none yet.
    pub fn link_of(&self, path: &str) -> Result<Option<String>> {
        let v = self.api.rpc("sharing/list_shared_links", &json!({"path": api_path(path), "direct_only": true})).map_err(|f| about(path, f))?;
        Ok(v.pointer("/links/0/url").and_then(Value::as_str).map(str::to_string))
    }

    /// Makes a shared link anyone who has it can open (or the one that's there).
    pub fn create_link(&self, path: &str) -> Result<String> {
        match self.api.rpc("sharing/create_shared_link_with_settings", &json!({"path": api_path(path), "settings": {"audience": "public", "access": "viewer"}})) {
            Ok(v) => v.get("url").and_then(Value::as_str).map(str::to_string).ok_or_else(|| t!("dropbox.dropbox_didnt_send_the_link").into()),
            Err(f) if f.is("shared_link_already_exists") => match f {
                Fail::Route { error, .. } if error.pointer("/shared_link_already_exists/metadata/url").is_some() => Ok(error.pointer("/shared_link_already_exists/metadata/url").and_then(Value::as_str).unwrap_or("").to_string()),
                _ => self.link_of(path)?.ok_or_else(|| t!("dropbox.dropbox_says_the_link_exists").into()),
            },
            Err(f) => Err(about(path, f)),
        }
    }

    /// Takes the item's shared links away. How many there were.
    pub fn remove_link(&self, path: &str) -> Result<usize> {
        let v = self.api.rpc("sharing/list_shared_links", &json!({"path": api_path(path), "direct_only": true})).map_err(|f| about(path, f))?;
        let urls: Vec<String> = v.get("links").and_then(Value::as_array).into_iter().flatten().filter_map(|l| l.get("url").and_then(Value::as_str).map(str::to_string)).collect();
        for url in &urls {
            match self.api.rpc("sharing/revoke_shared_link", &json!({"url": url})) {
                Ok(_) => {}
                Err(f) if f.is("shared_link_not_found") => {}
                Err(f) => return Err(about(path, f)),
            }
        }
        Ok(urls.len())
    }

    /// The system woke from sleep: the longpoll waiting now may have lost its connection without
    /// a word, and the clock its wait is measured by may not count the time asleep, so it no
    /// longer vouches that the kept listings are current, nor does the log's last read. The
    /// next listing reads the log first.
    pub fn woke(&self) {
        *self.watching.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.caught_up.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Waits up to `timeout` seconds (30 to 480) for something to change in the account, without
    /// spending any of its quota of calls (`list_folder/longpoll`), then reads the log: what
    /// changed since the last ask, by this wait or by a folder opening meanwhile.
    ///
    /// One longpoll per account at a time: a call made while another waits doesn't send its
    /// own; it waits for that one to end and answers what changed by then.
    pub fn watch(&self, timeout: u64) -> Result<Changes> {
        let ended = self.polls.load(Ordering::SeqCst);
        let _gate = self.poll_gate.lock().unwrap_or_else(|e| e.into_inner());
        if self.polls.load(Ordering::SeqCst) != ended {
            let (folders, all) = std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner()));
            return Ok(Changes { folders, all, backoff: None });
        }
        self.ensure_log()?;
        let cursor = self.lists().log.clone().unwrap_or_default();
        let timeout = timeout.clamp(30, 480);
        let me = ended + 1;
        *self.watching.lock().unwrap_or_else(|e| e.into_inner()) = Some((me, cursor.clone(), Instant::now(), timeout));
        let polled = self.api.longpoll(&cursor, timeout);
        {
            let mut watching = self.watching.lock().unwrap_or_else(|e| e.into_inner());
            if watching.as_ref().is_some_and(|w| w.0 == me) {
                *watching = None;
            }
        }
        self.polls.store(me, Ordering::SeqCst);
        let polled = match polled {
            Ok(v) => v,
            Err(f) if f.is("reset") => {
                self.start_over("o cursor das mudanças não vale mais (reset)");
                Value::Null
            }
            Err(f) => return Err(f.text()),
        };
        if polled.get("changes").and_then(Value::as_bool).unwrap_or(false) {
            self.catch_up()?;
        }
        let (folders, all) = std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner()));
        self.maybe_save();
        Ok(Changes { folders, all, backoff: polled.get("backoff").and_then(Value::as_u64) })
    }

    // -----------------------------------------------------------------------------------------
    // Keeping the listings

    /// Keeps the listings on disk if they changed and it's been a while.
    fn maybe_save(&self) {
        let due = self.lists().dirty && self.saved_at.lock().unwrap_or_else(|e| e.into_inner()).is_none_or(|at| at.elapsed() >= SAVE_EVERY);
        if due {
            self.save_cache();
        }
    }

    /// Keeps the listings on disk now, if this account keeps them.
    pub fn save_cache(&self) {
        let Some((file, secret)) = &self.kept else { return };
        if self.forgotten.load(Ordering::SeqCst) || cache::cleared_since(self.mark, file) {
            self.lists().dirty = false;
            return;
        }
        let started = Instant::now();
        let body = {
            let mut lists = self.lists();
            lists.dirty = false;
            cache::encode(&lists)
        };
        *self.saved_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        match cache::write_unless(file, secret, &body, &self.forgotten, self.mark) {
            Ok(true) => crate::api::log(&format!("Dropbox cache: {} KB guardados em {} ms", body.len() / 1024, started.elapsed().as_millis())),
            Ok(false) => {}
            Err(e) => {
                crate::api::log(&format!("Dropbox cache: não consegui guardar: {e}"));
                self.lists().dirty = true;
            }
        }
    }

    /// Keeps the listings if they changed since last kept (the app calls it before closing).
    pub fn save_cache_if_changed(&self) {
        if self.lists().dirty {
            self.save_cache();
        }
    }

    /// Ends the login on Dropbox's side: the refresh token stops working.
    pub fn logout(&self) {
        let _ = self.api.rpc("auth/token/revoke", &Value::Null);
    }
}

/// The key a folder's listing is kept under, `None` when it can't be kept: the log names items
/// by Dropbox's own lowercase (`path_lower`), so the key must be that. An ASCII path lowercases
/// the same anywhere; any other is checked against the items' `path_lower`, and a folder with
/// none to check against isn't kept (it's read whole each time it opens, never shown stale).
pub(crate) fn kept_key(asked: &str, entries: &[Entry]) -> Option<String> {
    match entries.first() {
        Some(e) => Some(parent(&e.lower).to_string()),
        None if asked.is_ascii() => Some(asked.to_string()),
        None => None,
    }
}

/// Forgets the listings every open account holds in memory: each folder is read whole again
/// when it opens. What a clear of the cache folder does to memory (see `cache::clear_with`).
pub(crate) fn forget_kept() {
    let open: Vec<Arc<Account>> = OPEN.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
    for a in open {
        a.lists().clear();
    }
}

/// The summary of a failure object of a batch (`{".tag": "path_lookup", "path_lookup": {...}}`)
/// as the API writes `error_summary`: the tags, joined with `/`.
pub(crate) fn failure_summary(v: &Value) -> String {
    let mut out = String::new();
    let mut at = v;
    while let Some(tag) = at.get(".tag").and_then(Value::as_str) {
        out.push_str(tag);
        out.push('/');
        match at.get(tag) {
            Some(inner) if inner.is_object() => at = inner,
            _ => break,
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// The accounts open now

static OPEN: LazyLock<Mutex<HashMap<String, Arc<Account>>>> = LazyLock::new(Mutex::default);
/// One lock per e-mail, so two panes reaching the same account at once open it once.
static OPENING: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = LazyLock::new(Mutex::default);

/// The account open for `email`, if it is.
pub fn cached(email: &str) -> Option<Arc<Account>> {
    OPEN.lock().unwrap_or_else(|e| e.into_inner()).get(&normal_email(email)).cloned()
}

/// The system woke from sleep: no open account takes its kept listings as current any more
/// (see [`Account::woke`]).
pub fn woke() {
    let open: Vec<Arc<Account>> = OPEN.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
    for a in open {
        a.woke();
    }
}

/// The account for `email`: open already, or opened from the refresh token kept in the
/// credential store.
pub fn reach(email: &str) -> Result<Arc<Account>> {
    let email = normal_email(email);
    if let Some(a) = cached(&email) {
        return Ok(a);
    }
    let gate = OPENING.lock().unwrap_or_else(|e| e.into_inner()).entry(email.clone()).or_default().clone();
    let _held = gate.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(a) = cached(&email) {
        return Ok(a);
    }
    let token = store::refresh_token(&email)?;
    let cfg = AppConfig::load()?;
    let account = Arc::new(Account::open(Api::new(Hosts::default(), &cfg.app_key, &token), cache::file_of(&email))?);
    if account.email != email {
        crate::api::log(&format!("Dropbox: a conta {email} agora tem o e-mail {}", account.email));
    }
    OPEN.lock().unwrap_or_else(|e| e.into_inner()).insert(email, account.clone());
    Ok(account)
}

/// Makes `account` the one open for `email` (the app's tests, on the stand-in).
#[cfg(any(test, feature = "fake"))]
pub fn adopt(email: &str, account: Arc<Account>) {
    OPEN.lock().unwrap_or_else(|e| e.into_inner()).insert(normal_email(email), account);
}

/// Opens the account a login just got `tokens` for and keeps its refresh token in the
/// credential store.
pub fn connect(cfg: &AppConfig, tokens: &crate::oauth::Tokens) -> Result<Arc<Account>> {
    let refresh = tokens.refresh_token.as_deref().ok_or(t!("dropbox.dropbox_didnt_send_a_refresh"))?;
    let api = Api::logged_in(Hosts::default(), &cfg.app_key, refresh, &tokens.access_token, tokens.expires_in);
    // Opened first: its e-mail names the file and the credential.
    let probe = Account::open(api, None)?;
    let email = probe.email.clone();
    store::set_refresh_token(&email, refresh)?;
    let Account { api, .. } = probe;
    let account = Arc::new(Account::open(api, cache::file_of(&email))?);
    OPEN.lock().unwrap_or_else(|e| e.into_inner()).insert(email, account.clone());
    Ok(account)
}

/// Keeps the listings of each account open that changed since last kept: the app calls it as
/// it closes.
pub fn save_caches() {
    let open: Vec<Arc<Account>> = OPEN.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
    for a in open {
        a.save_cache_if_changed();
    }
}

/// Forgets account `email`: its refresh token leaves the credential store and its listings the
/// disk at once, and the token is revoked on Dropbox's side on a thread of its own.
pub fn disconnect(email: &str) {
    let email = normal_email(email);
    let open = OPEN.lock().unwrap_or_else(|e| e.into_inner()).remove(&email);
    if let Some(a) = &open {
        a.forgotten.store(true, Ordering::SeqCst);
    }
    if let Some(f) = cache::file_of(&email) {
        cache::forget_file(&f);
    }
    let token = match &open {
        Some(_) => None,
        None => store::refresh_token(&email).ok(),
    };
    store::forget_refresh_token(&email);
    std::thread::spawn(move || match (open, token) {
        (Some(a), _) => a.logout(),
        (None, Some(token)) => {
            if let Ok(cfg) = AppConfig::load() {
                let api = Api::new(Hosts::default(), &cfg.app_key, &token);
                let _ = api.rpc("auth/token/revoke", &Value::Null);
            }
        }
        (None, None) => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::Fake;

    #[test]
    fn a_reopened_folder_costs_one_small_request_and_shows_what_changed() {
        let fake = Fake::start();
        fake.put_file("/Fotos/a.jpg", b"aaa");
        fake.put_file("/Fotos/b.jpg", b"bbbb");
        let a = fake.account();
        let names = |v: Vec<Entry>| {
            let mut n: Vec<String> = v.into_iter().map(|e| e.name).collect();
            n.sort();
            n
        };
        assert_eq!(names(a.list("/Fotos").unwrap()), ["a.jpg", "b.jpg"]);
        // Changes made elsewhere reach the kept listing through the log.
        fake.put_file("/Fotos/c.jpg", b"c");
        fake.remove("/Fotos/a.jpg");
        std::thread::sleep(FRESH);
        let before = fake.calls();
        assert_eq!(names(a.list("/Fotos").unwrap()), ["b.jpg", "c.jpg"]);
        assert_eq!(fake.calls_since(&before), ["files/list_folder/continue"]);
        // Just after: known current, no request at all.
        let before = fake.calls();
        a.list("/Fotos").unwrap();
        assert!(fake.calls_since(&before).is_empty());
        // The app's own changes show at once.
        a.mkdir("/Fotos/Nova").unwrap();
        a.rename("/Fotos/b.jpg", "/Fotos/B2.jpg").unwrap();
        assert_eq!(names(a.list("/Fotos").unwrap()), ["B2.jpg", "Nova", "c.jpg"]);
        assert!(a.stat("/Fotos/Nova").unwrap().unwrap().dir);
        assert!(a.stat("/Fotos/b.jpg").unwrap().is_none());
    }

    #[test]
    fn a_reset_cursor_or_a_long_backlog_reads_the_folders_again() {
        let fake = Fake::start();
        fake.put_file("/a.txt", b"1");
        let a = fake.account();
        a.list("/").unwrap();
        fake.reset_cursors();
        fake.put_file("/b.txt", b"2");
        std::thread::sleep(FRESH);
        let names: Vec<String> = a.list("/").unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.contains(&"b.txt".to_string()), "{names:?}");
        // More changes than a few pages: start over rather than read them all.
        a.list("/").unwrap();
        for i in 0..(MAX_LOG_PAGES * 2000 + 10) / 500 {
            fake.put_many(&format!("/lote{i}"), 500);
        }
        std::thread::sleep(FRESH);
        let before = fake.calls();
        let top = a.list("/").unwrap();
        assert!(top.iter().any(|e| e.name == "lote0"));
        let calls = fake.calls_since(&before);
        assert!(calls.contains(&"files/list_folder".to_string()), "{calls:?}");
    }

    #[test]
    fn the_watcher_hears_changes_without_polling_them() {
        let fake = Fake::start();
        fake.put_file("/Docs/x.txt", b"x");
        let a = Arc::new(fake.account());
        a.list("/Docs").unwrap();
        let w = a.clone();
        let waiting = std::thread::spawn(move || w.watch(30).unwrap());
        std::thread::sleep(Duration::from_millis(300));
        // While the longpoll waits, a reopen needs nothing.
        std::thread::sleep(FRESH);
        let before = fake.calls();
        a.list("/Docs").unwrap();
        assert!(fake.calls_since(&before).is_empty());
        fake.put_file("/Docs/y.txt", b"y");
        let changes = waiting.join().unwrap();
        assert!(changes.touches("/Docs") && !changes.touches("/Outra"), "{changes:?}");
        assert!(a.list("/Docs").unwrap().iter().any(|e| e.name == "y.txt"));
    }

    /// After a sleep the longpoll out vouches for nothing: its connection may be gone. The next
    /// listing reads the log, and the longpoll, once it ends, doesn't clear a newer one's state.
    #[test]
    fn after_a_sleep_a_waiting_longpoll_no_longer_vouches_for_the_listings() {
        let fake = Fake::start();
        fake.put_file("/Docs/x.txt", b"x");
        let a = Arc::new(fake.account());
        a.list("/Docs").unwrap();
        let w = a.clone();
        let waiting = std::thread::spawn(move || w.watch(30).unwrap());
        std::thread::sleep(Duration::from_millis(300));
        std::thread::sleep(FRESH);
        assert!(a.fresh());
        a.woke();
        assert!(!a.fresh());
        let before = fake.calls();
        a.list("/Docs").unwrap();
        assert!(fake.calls_since(&before).contains(&"files/list_folder/continue".to_string()), "{:?}", fake.calls_since(&before));
        fake.put_file("/Docs/y.txt", b"y");
        assert!(waiting.join().unwrap().touches("/Docs"));
    }

    #[test]
    fn two_watchers_at_once_share_one_longpoll_and_neither_clears_the_other() {
        let fake = Fake::start();
        fake.put_file("/Docs/x.txt", b"x");
        let a = Arc::new(fake.account());
        a.list("/Docs").unwrap();
        let (w1, w2) = (a.clone(), a.clone());
        let first = std::thread::spawn(move || w1.watch(30).unwrap());
        std::thread::sleep(Duration::from_millis(200));
        let second = std::thread::spawn(move || w2.watch(30).unwrap());
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(fake.most_longpolls(), 1);
        // Still known current while the one longpoll waits.
        std::thread::sleep(FRESH);
        let before = fake.calls();
        a.list("/Docs").unwrap();
        assert!(fake.calls_since(&before).is_empty());
        fake.put_file("/Docs/y.txt", b"y");
        let (c1, c2) = (first.join().unwrap(), second.join().unwrap());
        assert!(c1.touches("/Docs") && c2.is_empty(), "{c1:?} {c2:?}");
        assert_eq!(fake.count_since(&0, "files/list_folder/longpoll"), 1);
        // The next wait is a longpoll of its own again, and its state stays its own.
        let w = a.clone();
        let third = std::thread::spawn(move || w.watch(30).unwrap());
        std::thread::sleep(Duration::from_millis(300));
        assert!(a.fresh());
        fake.put_file("/Docs/z.txt", b"z");
        assert!(third.join().unwrap().touches("/Docs"));
        assert_eq!(fake.count_since(&0, "files/list_folder/longpoll"), 2);
    }

    #[test]
    fn a_write_whose_answer_was_lost_is_checked_and_not_sent_again() {
        let fake = Fake::start();
        fake.put_file("/A/f.txt", b"f");
        fake.put_file("/A/g.txt", b"g");
        let a = fake.account();
        // Done by Dropbox, the answer lost on the way back: asked about, not sent again (which
        // would fail, not_found or conflict, where the first succeeded).
        fake.lose_answer("files/create_folder_v2");
        let before = fake.calls();
        assert!(a.mkdir("/Nova").unwrap().dir);
        assert_eq!(fake.calls_since(&before), ["files/create_folder_v2", "files/get_metadata"]);
        fake.lose_answer("files/move_v2");
        let before = fake.calls();
        assert_eq!(a.rename("/A/f.txt", "/B/f.txt").unwrap().name, "f.txt");
        assert_eq!(fake.count_since(&before, "files/move_v2"), 1);
        assert!(fake.has("/B/f.txt") && !fake.has("/A/f.txt"));
        fake.lose_answer("files/copy_v2");
        let before = fake.calls();
        a.copy("/A/g.txt", "/C/g.txt").unwrap();
        assert_eq!(fake.count_since(&before, "files/copy_v2"), 1);
        assert_eq!(fake.content("/C/g.txt"), b"g");
        // A deletion gives the revision Desfazer restores, as its answer would have.
        let rev = a.metadata("/A/g.txt").unwrap().unwrap()["rev"].as_str().unwrap().to_string();
        fake.lose_answer("files/delete_v2");
        let before = fake.calls();
        let e = a.delete("/A/g.txt").unwrap();
        assert_eq!((e.dir, e.rev.as_str()), (false, rev.as_str()));
        assert_eq!(fake.count_since(&before, "files/delete_v2"), 1);
        fake.lose_answer("files/restore");
        let before = fake.calls();
        a.restore("/A/g.txt", &e.rev).unwrap();
        assert_eq!(fake.content("/A/g.txt"), b"g");
        assert_eq!(fake.count_since(&before, "files/restore"), 1);
        // Every one of them shows in the kept listings at once.
        let names: Vec<String> = a.list("/").unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.contains(&"Nova".to_string()), "{names:?}");
    }

    #[test]
    fn a_write_done_after_its_check_is_not_reported_as_failed() {
        let fake = Fake::start();
        fake.put_file("/A/f.txt", b"f");
        let a = fake.account();
        // Not done when looked at; done just before it's sent again, which then finds nothing
        // to move.
        fake.late("files/move_v2");
        a.rename("/A/f.txt", "/B/f.txt").unwrap();
        assert!(fake.has("/B/f.txt") && !fake.has("/A/f.txt"));
        // A refusal that isn't that stands.
        fake.put_file("/A/g.txt", b"g");
        fake.put_file("/B/g.txt", b"ja estava");
        fake.late("files/move_v2");
        assert!(a.rename("/A/g.txt", "/C/g.txt").is_ok());
        fake.drop_before("files/move_v2");
        assert!(a.rename("/C/g.txt", "/B/g.txt").unwrap_err().contains("Já existe"));
    }

    #[test]
    fn a_lost_batch_of_deletions_stops_at_the_first_check_that_can_t_reach_dropbox() {
        let fake = Fake::start();
        let paths: Vec<String> = (0..20).map(|i| format!("/D/f{i}.txt")).collect();
        for p in &paths {
            fake.put_file(p, b"x");
        }
        let a = fake.account();
        fake.lose_answer("files/delete_batch");
        fake.drop_many("files/get_metadata", 3);
        let before = fake.calls();
        let r = a.delete_many(&paths).unwrap();
        assert!(r.iter().all(Result::is_err), "{r:?}");
        assert_eq!(fake.count_since(&before, "files/get_metadata"), 3);
        assert_eq!(fake.calls_since(&before).len(), 4);
    }

    #[test]
    fn a_route_given_its_own_time_gives_up_then_and_is_checked() {
        let fake = Fake::start();
        let a = fake.account();
        fake.delay(1500);
        let started = Instant::now();
        let r = a.api.rpc_waiting("files/create_folder_v2", &json!({"path": "/T", "autorename": false}), Duration::from_millis(300));
        assert!(matches!(r, Err(Fail::Lost(_))), "{r:?}");
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
        assert!(fake.has("/T"), "the work was done, its answer late");
    }

    #[test]
    fn a_write_that_never_got_there_goes_again_and_reads_go_again_by_themselves() {
        let fake = Fake::start();
        fake.put_file("/A/f.txt", b"f");
        let a = fake.account();
        fake.drop_before("files/create_folder_v2");
        let before = fake.calls();
        a.mkdir("/Nova").unwrap();
        assert_eq!(fake.calls_since(&before), ["files/create_folder_v2", "files/get_metadata", "files/create_folder_v2"]);
        fake.drop_before("files/move_v2");
        let before = fake.calls();
        a.rename("/A/f.txt", "/Nova/f.txt").unwrap();
        assert_eq!(fake.count_since(&before, "files/move_v2"), 2);
        assert!(fake.has("/Nova/f.txt"));
        fake.drop_before("files/delete_v2");
        let e = a.delete("/Nova/f.txt").unwrap();
        assert!(!e.dir && !fake.has("/Nova/f.txt"));
        // A read is sent again without asking anything.
        fake.drop_before("files/get_metadata");
        let before = fake.calls();
        assert!(a.metadata("/Nova").unwrap().is_some());
        assert_eq!(fake.calls_since(&before), ["files/get_metadata", "files/get_metadata"]);
    }

    #[test]
    fn listings_are_kept_under_dropbox_s_own_lowercase() {
        let e = |lower: &str| Entry { name: last(lower).into(), lower: lower.into(), dir: false, size: 0, modified: None, rev: String::new(), hash: String::new() };
        // Dropbox's lowercase of "İ" may not be Rust's: the items say which it is.
        assert_eq!(kept_key(&key("/İzmir"), &[e("/izmir/a.txt")]).as_deref(), Some("/izmir"));
        assert_eq!(kept_key("/fotos", &[]).as_deref(), Some("/fotos"));
        assert_eq!(kept_key(&key("/İzmir"), &[]), None);
        assert_eq!(kept_key("", &[e("/a.txt")]).as_deref(), Some(""));
    }

    #[test]
    fn an_empty_folder_is_removed_only_while_dropbox_says_so_now() {
        let fake = Fake::start();
        fake.make_dir("/Nova");
        let a = fake.account();
        assert!(a.list("/Nova").unwrap().is_empty());
        // Another device puts a file in while the kept listing still counts as current.
        fake.put_file("/Nova/de-outro-aparelho.txt", b"x");
        assert!(a.list("/Nova").unwrap().is_empty(), "the kept listing hasn't heard yet");
        let err = a.remove_empty_dir("/Nova").unwrap_err();
        assert!(err.contains("não está vazia"), "{err}");
        assert!(fake.has("/Nova/de-outro-aparelho.txt"));
        // The listing that said otherwise is read again.
        assert_eq!(a.list("/Nova").unwrap().len(), 1);
        fake.make_dir("/Vazia");
        let before = fake.calls();
        a.remove_empty_dir("/Vazia").unwrap();
        assert_eq!(fake.calls_since(&before), ["files/list_folder", "files/delete_v2"]);
        assert!(!fake.has("/Vazia"));
    }

    #[test]
    fn atualizar_reads_the_folder_whole_again() {
        let fake = Fake::start();
        fake.put_file("/a.txt", b"1");
        let a = fake.account();
        a.list("/").unwrap();
        a.forget("/");
        let before = fake.calls();
        a.list("/").unwrap();
        assert!(fake.calls_since(&before).contains(&"files/list_folder".to_string()));
    }

    #[test]
    fn team_accounts_send_their_root() {
        let fake = Fake::start();
        fake.set_team("ns-root", "ns-home");
        let a = fake.account();
        assert!(a.team);
        a.list("/").unwrap();
        assert_eq!(fake.last_root().as_deref(), Some(r#"{".tag":"root","root":"ns-root"}"#));
        let q = a.quota().unwrap();
        assert!(q.team && q.total > 0);
    }

    #[test]
    fn links_are_made_found_and_taken_away() {
        let fake = Fake::start();
        fake.put_file("/f.pdf", b"pdf");
        let a = fake.account();
        assert_eq!(a.link_of("/f.pdf").unwrap(), None);
        let url = a.create_link("/f.pdf").unwrap();
        assert_eq!(a.create_link("/f.pdf").unwrap(), url);
        assert_eq!(a.link_of("/f.pdf").unwrap(), Some(url));
        assert_eq!(a.remove_link("/f.pdf").unwrap(), 1);
        assert_eq!(a.link_of("/f.pdf").unwrap(), None);
    }

    #[test]
    fn waits_as_long_as_dropbox_asks_when_it_says_too_many() {
        let fake = Fake::start();
        fake.throttle(2);
        let a = fake.account();
        assert!(a.list("/").is_ok());
        assert_eq!(fake.throttled(), 2);
    }

    #[test]
    fn listings_survive_a_restart_sealed_and_catch_up_from_their_cursor() {
        let fake = Fake::start();
        fake.put_file("/Fotos/a.jpg", b"a");
        let dir = std::env::temp_dir().join(format!("oe-dropbox-restart-{}", std::process::id()));
        let file = cache::file_in(&dir, "ana@exemplo.com");
        {
            let a = fake.account_kept(&file);
            a.list("/Fotos").unwrap();
            a.save_cache();
        }
        fake.put_file("/Fotos/b.jpg", b"b");
        let a = fake.account_kept(&file);
        let before = fake.calls();
        let names: Vec<String> = a.list("/Fotos").unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names.len(), 2);
        assert_eq!(fake.calls_since(&before), ["files/list_folder/continue"]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
