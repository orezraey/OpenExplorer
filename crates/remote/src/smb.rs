//! SMB: the shared folders of a NAS or a Windows computer, through the `smb2` crate. Like
//! `sftp.rs`, each connection runs its own single-thread tokio runtime. A server is one shared
//! folder, the first part of its root: `/Photos` or `/Photos/2026`.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use openexplorer_i18n::{t, tr};
use smb2::client::tree::RenameOptions;
use smb2::{ClientConfig, DirectoryEntry, Error, ErrorKind, FileAttributes, FileTimes, FileWriter, ListOptions, SmbClient, Tree, WriteThenRenameOutcome};
use tokio::runtime::Runtime;

use crate::{Conn, Item, Progress, Result, Server, TIMEOUT, unreachable};

pub struct Smb {
    rt: Runtime,
    client: SmbClient,
    tree: Tree,
    share: String,
    /// The folders a walk went through on its way down to where it is, each with only the
    /// folders in it (see [`Conn::list_unless_link`]).
    way: Vec<(String, Folder)>,
}

/// A folder as the server lists it, with the numbers it gives the folder itself (`.`) and the
/// one above it (`..`).
struct Folder {
    here: Option<u64>,
    above: Option<u64>,
    items: Vec<DirectoryEntry>,
}

impl Folder {
    fn shown(&self) -> Vec<Item> {
        self.items.iter().map(|e| item(e.name.clone(), e.is_directory, e.size, e.modified, e.is_link())).collect()
    }

    fn folders(mut self) -> Folder {
        self.items.retain(|e| e.is_directory);
        self
    }
}

fn said(e: Error) -> String {
    match e.kind() {
        ErrorKind::NotFound => t!("remote.it_doesnt_exist_on_the").into(),
        ErrorKind::AccessDenied => t!("remote.the_server_denied_permission").into(),
        ErrorKind::AlreadyExists => t!("remote.theres_already_an_item_with").into(),
        ErrorKind::SharingViolation => t!("remote.the_item_is_locked_on").into(),
        ErrorKind::DiskFull => t!("remote.the_server_is_out_of").into(),
        ErrorKind::InvalidName => tr!("remote.the_server_doesnt_take_that", text = e),
        ErrorKind::TimedOut | ErrorKind::ConnectionLost => t!("remote.the_server_didnt_answer_in").into(),
        _ => tr!("remote.smb_error_error", error = e),
    }
}

/// Why connecting to `host` failed.
fn refused(host: &str, e: Error) -> String {
    match &e {
        Error::HostLookupFailed { .. } => tr!("remote.couldnt_find_the_server_host", host),
        Error::ConnectFailed { attempts, .. } => match attempts.iter().find_map(|a| a.error_kind) {
            Some(kind) => unreachable(host, &kind.into()),
            None => tr!("remote.host_didnt_answer_in_time", host),
        },
        _ => match e.kind() {
            ErrorKind::AuthRequired | ErrorKind::AccessDenied | ErrorKind::GuestSessionRefused | ErrorKind::SigningRequired => {
                tr!("remote.host_refused_the_user_name", host)
            }
            ErrorKind::TimedOut | ErrorKind::ConnectionLost => tr!("remote.host_didnt_answer_in_time", host),
            _ => tr!("remote.couldnt_connect_to_host_error", host, error = e),
        },
    }
}

fn stopped(e: impl std::fmt::Display) -> String {
    tr!("remote.the_transfer_stopped_error", error = e)
}

fn child(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn item(name: String, is_dir: bool, size: u64, modified: smb2::pack::FileTime, link: bool) -> Item {
    Item { name, is_dir, size: (!is_dir).then_some(size), modified: modified.to_system_time(), link }
}

/// A name of its own beside `path`, for a file on its way there.
fn part_of(path: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    // The start of the name is enough to tell whose it is, and always fits in 255 bytes.
    let (folder, name) = split(path);
    let name: String = name.chars().take(48).collect();
    child(folder, &format!("{name}.{}-{}.openexplorer-part", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)))
}

/// Opens the file an upload to `path` writes, beside it under a name of its own: the file at
/// `path`, if any, stays until the new one arrived whole. Answers with that name, where the
/// file goes in the end, and whether it replaces one there.
async fn create(client: &mut SmbClient, tree: &mut Tree, path: &str) -> Result<(FileWriter, String, String, bool)> {
    let mut path = path.to_string();
    let mut old = match client.stat(tree, &path).await {
        Ok(i) => Some(i),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(said(e)),
    };
    if old.as_ref().is_some_and(|i| i.is_link()) {
        // What the link points to is what changes. Samba before 4.23 doesn't tell a link: there
        // the new file takes the link's place, and what it pointed to stays as it was.
        let target = client.resolve(tree, &path).await.map_err(said)?;
        (path, old) = (target.path, Some(target.info));
    }
    // Windows refuses to replace one, but Samba wouldn't.
    if old.as_ref().is_some_and(|i| i.attributes.contains(FileAttributes::READONLY)) {
        return Err(t!("remote.the_server_denied_permission").into());
    }
    let part = part_of(&path);
    let file = client.create_file_writer_exclusive(tree, &part).await.map_err(said)?;
    if old.is_some()
        && let Err(e) = same_access(client, tree, &path, &part).await
    {
        let _ = file.abort().await;
        let _ = client.delete_file(tree, &part).await;
        return Err(said(e));
    }
    Ok((file, part, path, old.is_some()))
}

/// Gives the file at `new` the permissions of the one at `old`, as far as the server keeps them.
async fn same_access(client: &mut SmbClient, tree: &mut Tree, old: &str, new: &str) -> smb2::Result<()> {
    let wanted = client.get_security_descriptor(tree, old).await?;
    if let Some(dacl) = wanted.dacl()
        && !client.get_security_descriptor(tree, new).await?.grants_same_access_as(&wanted)
    {
        client.set_dacl(tree, new, dacl).await?;
    }
    Ok(())
}

impl Smb {
    pub fn connect(server: &Server, secret: &str) -> Result<Smb> {
        let share = server.root.trim_matches('/').split('/').next().unwrap_or_default().to_string();
        if share.is_empty() {
            return Err(t!("remote.say_which_shared_folder").into());
        }
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
        let host = &server.host;
        let (domain, user) = server.user.split_once('\\').unwrap_or(("", &server.user));
        let config = ClientConfig {
            addr: if host.contains(':') { format!("[{host}]:{}", server.port) } else { format!("{host}:{}", server.port) },
            timeout: TIMEOUT,
            // Without a name at all, servers let a visitor in but refuse most of what they write.
            username: if user.is_empty() { "Guest" } else { user }.into(),
            password: secret.into(),
            domain: domain.into(),
            // The pool connects again by itself.
            auto_reconnect: false,
            compression: false,
            dfs_enabled: false,
            ..Default::default()
        };
        let (client, tree) = rt.block_on(async {
            let mut client = SmbClient::connect(config).await.map_err(|e| refused(host, e))?;
            let tree = client.connect_share(&share).await.map_err(|e| match e.kind() {
                ErrorKind::NotFound => tr!("remote.the_folder_root_doesnt_exist", root = share),
                _ => said(e),
            })?;
            Ok::<_, String>((client, tree))
        })?;
        Ok(Smb { rt, client, tree, share, way: Vec::new() })
    }

    /// Where `path`, which starts with the shared folder, is inside it.
    fn within(&self, path: &str) -> Result<String> {
        let path = path.trim_matches('/');
        let (share, rest) = path.split_once('/').unwrap_or((path, ""));
        if share == self.share { Ok(rest.to_string()) } else { Err(t!("remote.it_doesnt_exist_on_the").into()) }
    }

    fn folder(&mut self, dir: &str) -> Result<Folder> {
        let Smb { rt, client, tree, .. } = self;
        let mut items = rt.block_on(client.list_directory_with(tree, dir, ListOptions::new().index_numbers(true))).map_err(said)?;
        let number = |name| items.iter().find(|e: &&DirectoryEntry| e.name == name).and_then(|e| e.index_number);
        let (here, above) = (number("."), number(".."));
        items.retain(|e| e.name != "." && e.name != "..");
        Ok(Folder { here, above, items })
    }

    /// Whether the server says `path` is a link itself, which Samba does only since 4.23; `None`
    /// when there's nothing there.
    fn told_link(&mut self, path: &str) -> Result<Option<bool>> {
        let Smb { rt, client, tree, .. } = self;
        match rt.block_on(client.stat(tree, path)) {
            Ok(i) => Ok(Some(i.is_link())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(said(e)),
        }
    }

    /// Whether the folder at `path`, listed in `parent` and holding `inside`, is or may be a link
    /// to a folder elsewhere. Samba lists such a link as the folder it points to, and older ones
    /// say so nowhere; but its `..` is where that folder really is, and when that's `parent` too,
    /// both have the same number there. Never by name: the one asked for may be out of date.
    fn leads_away(&mut self, path: &str, parent: &Folder, inside: &Folder) -> Result<bool> {
        let (Some(here), Some(above), Some(number)) = (parent.here, inside.above, inside.here) else {
            return Ok(self.told_link(path)? == Some(true));
        };
        if here != above {
            return Ok(true);
        }
        let same: Vec<String> = parent.items.iter().filter(|e| e.is_directory && e.index_number == Some(number)).map(|e| child(split(path).0, &e.name)).collect();
        if same.len() == 1 && number != here {
            return Ok(false);
        }
        if self.told_link(path)? == Some(true) || number == here || same.is_empty() {
            return Ok(true);
        }
        // This is the folder itself if the server says every other one is a link.
        let own = same.iter().find(|o| *o == path).or_else(|| same.iter().find(|o| o.to_lowercase() == path.to_lowercase()));
        for other in same.iter().filter(|o| Some(*o) != own) {
            if self.told_link(other)? == Some(false) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// What the folder `path`, listed in `parent`, holds, or `None` when it is or may be a link.
    fn unless_away(&mut self, path: &str, parent: &Folder) -> Result<Option<Folder>> {
        match self.folder(path) {
            Ok(inside) => Ok((!self.leads_away(path, parent, &inside)?).then_some(inside)),
            // What it pointed to is gone, maybe just now, with the rest of the folder being deleted.
            Err(_) if self.told_link(path)? == Some(true) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// What the folder `path` holds, or `None` when it is or may be a link.
    fn own_folder(&mut self, path: &str) -> Result<Option<Folder>> {
        if self.told_link(path)? == Some(true) {
            return Ok(None);
        }
        let parent = self.folder(split(path).0)?;
        self.unless_away(path, &parent)
    }

    /// Removes the link at `path`, leaving what it points to.
    fn remove_link(&mut self, path: &str) -> Result<()> {
        let Smb { rt, client, tree, .. } = self;
        // A folder goes this way only when it's empty, so nothing is lost if it isn't a link.
        rt.block_on(client.delete_link(tree, path)).map_err(|e| match e.kind() {
            ErrorKind::NotFound | ErrorKind::AccessDenied | ErrorKind::ConnectionLost | ErrorKind::TimedOut => said(e),
            _ => tr!("remote.name_may_be_a_link", name = split(path).1),
        })
    }

    /// Empties folder `path`, which holds `folder`, and removes it, never going through a link.
    fn remove_tree(&mut self, path: &str, folder: Folder) -> Result<()> {
        for e in &folder.items {
            let at = child(path, &e.name);
            if e.is_link() {
                self.remove_link(&at)?;
            } else if e.is_directory {
                match self.unless_away(&at, &folder)? {
                    Some(inside) => self.remove_tree(&at, inside)?,
                    None => self.remove_link(&at)?,
                }
            } else {
                let Smb { rt, client, tree, .. } = self;
                rt.block_on(client.delete_file(tree, &at)).map_err(said)?;
            }
        }
        let Smb { rt, client, tree, .. } = self;
        rt.block_on(client.delete_directory(tree, path)).map_err(said)
    }
}

impl Conn for Smb {
    fn list(&mut self, dir: &str) -> Result<Vec<Item>> {
        let dir = self.within(dir)?;
        // Another walk may start here, and what the last one saw is old.
        self.way.clear();
        Ok(self.folder(&dir)?.shown())
    }

    fn list_unless_link(&mut self, dir: &str) -> Result<Option<Vec<Item>>> {
        let path = self.within(dir)?;
        if path.is_empty() {
            return self.list(dir).map(Some);
        }
        let above = split(&path).0;
        self.way.retain(|(at, _)| at.is_empty() || above == at || above.strip_prefix(at.as_str()).is_some_and(|rest| rest.starts_with('/')));
        let parent = match self.way.pop_if(|(at, _)| at == above) {
            Some((_, parent)) => parent,
            None => self.folder(above)?.folders(),
        };
        let inside = self.unless_away(&path, &parent)?;
        self.way.push((above.to_string(), parent));
        let Some(inside) = inside else { return Ok(None) };
        let items = inside.shown();
        self.way.push((path, inside.folders()));
        Ok(Some(items))
    }

    fn stat(&mut self, path: &str) -> Result<Option<Item>> {
        let path = self.within(path)?;
        let name = split(&path).1.to_string();
        let Smb { rt, client, tree, .. } = self;
        match rt.block_on(client.stat(tree, &path)) {
            // A link shows as what it points to, which the server only says in a listing.
            Ok(i) if i.is_link() => {
                let items = self.folder(split(&path).0)?.items;
                let found = items.iter().find(|e| e.name == name).or_else(|| items.iter().find(|e| e.name.to_lowercase() == name.to_lowercase()));
                Ok(found.map(|e| item(name, e.is_directory, e.size, e.modified, false)))
            }
            Ok(i) => Ok(Some(item(name, i.is_directory, i.size, i.modified, false))),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(said(e)),
        }
    }

    fn is_link(&mut self, path: &str) -> Result<bool> {
        let path = self.within(path)?;
        let Smb { rt, client, tree, .. } = self;
        match rt.block_on(client.stat(tree, &path)) {
            Ok(i) if i.is_directory && !path.is_empty() => Ok(self.own_folder(&path)?.is_none()),
            Ok(i) => Ok(i.is_link()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(said(e)),
        }
    }

    fn mkdir(&mut self, path: &str) -> Result<()> {
        let path = self.within(path)?;
        let Smb { rt, client, tree, .. } = self;
        rt.block_on(client.create_directory(tree, &path)).map_err(said)
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let (from, to) = (self.within(from)?, self.within(to)?);
        let Smb { rt, client, tree, .. } = self;
        // The server refuses a name already taken.
        rt.block_on(client.rename(tree, &from, &to)).map_err(|e| match e.kind() {
            ErrorKind::AlreadyExists => tr!("remote.theres_already_an_item_named", name = split(&to).1),
            _ => said(e),
        })
    }

    fn remove_file(&mut self, path: &str) -> Result<()> {
        let path = self.within(path)?;
        let Smb { rt, client, tree, .. } = self;
        rt.block_on(client.delete_file(tree, &path)).map_err(said)
    }

    fn remove_dir(&mut self, path: &str) -> Result<()> {
        let path = self.within(path)?;
        let Smb { rt, client, tree, .. } = self;
        rt.block_on(client.delete_directory(tree, &path)).map_err(said)
    }

    fn remove(&mut self, path: &str, is_dir: bool) -> Result<()> {
        if !is_dir {
            return self.remove_file(path);
        }
        let path = self.within(path)?;
        if path.is_empty() {
            return Err(t!("remote.the_server_doesnt_allow_that").into());
        }
        match self.own_folder(&path)? {
            Some(folder) => self.remove_tree(&path, folder),
            None => self.remove_link(&path),
        }
    }

    fn download(&mut self, path: &str, out: &mut dyn Write, progress: Progress) -> Result<()> {
        let path = self.within(path)?;
        let Smb { rt, client, tree, .. } = self;
        rt.block_on(async {
            let mut file = client.download(tree, &path).await.map_err(said)?;
            let mut done = 0u64;
            while let Some(chunk) = file.next_chunk().await {
                let chunk = chunk.map_err(stopped)?;
                out.write_all(&chunk).map_err(stopped)?;
                done += chunk.len() as u64;
                if !progress(done) {
                    return Err(crate::CANCELLED.to_string());
                }
            }
            // The stream just ends when the file was cut shorter meanwhile.
            if done < file.size() { Err(t!("remote.the_file_changed_during_the").into()) } else { Ok(()) }
        })
    }

    fn read_range(&mut self, path: &str, _session: u64, start: u64, end: u64, keep_going: &dyn Fn() -> bool) -> Result<Vec<u8>> {
        const STEP: u64 = 1 << 20;
        let path = self.within(path)?;
        let Smb { rt, client, tree, .. } = self;
        rt.block_on(async {
            let mut out = Vec::new();
            if start >= end {
                return Ok(out);
            }
            let file = client.open_file_reader(tree, &path).await.map_err(said)?;
            let mut at = start;
            while at < end {
                if !keep_going() {
                    return Err(crate::CANCELLED.to_string());
                }
                let got = file.read_at(at, STEP.min(end - at)).await.map_err(stopped)?;
                if got.is_empty() {
                    break;
                }
                at += got.len() as u64;
                out.extend_from_slice(&got);
            }
            file.close().await.map_err(stopped)?;
            Ok(out)
        })
    }

    fn upload(&mut self, path: &str, src: &mut dyn Read, _len: u64, progress: Progress) -> Result<()> {
        let path = self.within(path)?;
        let Smb { rt, client, tree, .. } = self;
        rt.block_on(async {
            let most = client.connection().compound_write_limit().min(1 << 20);
            let mut head = Vec::new();
            (&mut *src).take(most).read_to_end(&mut head).map_err(stopped)?;
            if (head.len() as u64) < most {
                // All of it: a new file goes in two requests, and its name is only ever whole.
                if !progress(head.len() as u64) {
                    return Err(crate::CANCELLED.to_string());
                }
                let part = part_of(&path);
                match client.write_file_then_rename(tree, &part, &path, &head).await {
                    Ok(_) => return Ok(()),
                    Err(e) => {
                        let _ = tokio::time::timeout(Duration::from_secs(5), client.delete_file(tree, &part)).await;
                        if !matches!(e, Error::WriteThenRenameFailed { outcome: WriteThenRenameOutcome::NameTaken, .. }) {
                            return Err(said(e));
                        }
                    }
                }
            }
            let mut src = head.as_slice().chain(src);
            let (mut file, part, path, replaces) = create(client, tree, &path).await?;
            let sent: Result<()> = async {
                let mut buf = vec![0u8; 1 << 20];
                let mut done = 0u64;
                loop {
                    let n = src.read(&mut buf).map_err(stopped)?;
                    if n == 0 {
                        return Ok(());
                    }
                    file.write_chunk(&buf[..n]).await.map_err(stopped)?;
                    done += n as u64;
                    if !progress(done) {
                        return Err(crate::CANCELLED.to_string());
                    }
                }
            }
            .await;
            let sent = match sent {
                Ok(()) => file.finish().await.map(|_| ()).map_err(stopped),
                Err(e) => {
                    let _ = tokio::time::timeout(Duration::from_secs(5), file.abort()).await;
                    Err(e)
                }
            };
            let sent = match sent {
                // In one step on the server: the name always has the old file or the new one.
                Ok(()) => client.rename_with(tree, &part, &path, RenameOptions::new().replace_if_exists(replaces)).await.map_err(said),
                sent => sent,
            };
            if sent.is_err() {
                // What arrived of the file is no use.
                let _ = tokio::time::timeout(Duration::from_secs(5), client.delete_file(tree, &part)).await;
            }
            sent
        })
    }

    fn sets_dates(&self) -> bool {
        true
    }

    fn set_modified(&mut self, path: &str, at: SystemTime) -> Result<bool> {
        let path = self.within(path)?;
        let Smb { rt, client, tree, .. } = self;
        match rt.block_on(client.set_times(tree, &path, FileTimes::new().set_modified(at))) {
            Ok(()) => Ok(true),
            Err(e) if matches!(e.kind(), ErrorKind::AccessDenied | ErrorKind::Unsupported) => Ok(false),
            Err(e) => Err(said(e)),
        }
    }

    fn home(&mut self) -> Result<String> {
        Ok(format!("/{}", self.share))
    }

    fn alive(&mut self) -> bool {
        let Smb { rt, client, tree, .. } = self;
        !client.is_disconnected() && rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), client.stat(tree, "")).await }).is_ok_and(|r| r.is_ok())
    }

    fn reusable(&self) -> bool {
        !self.client.is_disconnected()
    }
}

impl Drop for Smb {
    fn drop(&mut self) {
        let Smb { rt, client, tree, .. } = self;
        if !client.is_disconnected() {
            // Politely, but not for long: a dead connection would hold the thread until it times out.
            let _ = rt.block_on(async { tokio::time::timeout(Duration::from_secs(3), client.disconnect_share(tree)).await });
        }
    }
}
