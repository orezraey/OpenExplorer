use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use openexplorer_gdrive::{Drive, View};
use openexplorer_i18n::{t, tr};
use openexplorer_remote::{Brand, Item as RemoteItem, Protocol, Server};

use crate::actions::Dialog;
use crate::address::{self, Reached, Root, Target, Way};
use crate::model::{Entry, Location, NAME_SLASH, Space, typed};
use crate::{State, servers};

use super::args::{cli_name, err_unknown_remote_with};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PathSpec<'a> {
    Local(&'a str),
    Remote { name: &'a str, path: &'a str },
}

pub(super) fn parse_spec(raw: &str) -> PathSpec<'_> {
    let b = raw.as_bytes();
    // Windows drive letter (`C:\...`, `C:/...`, `C:`, or drive-relative `C:foo` on Windows).
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (cfg!(windows) || b.len() == 2 || matches!(b[2], b'\\' | b'/')) {
        return PathSpec::Local(raw);
    }
    let Some(colon) = raw.find(':') else {
        return PathSpec::Local(raw);
    };
    let name = &raw[..colon];
    if name.is_empty() || name.contains(['/', '\\']) {
        return PathSpec::Local(raw);
    }
    PathSpec::Remote { name, path: &raw[colon + 1..] }
}

#[derive(Clone, Debug)]
pub(super) enum RemoteKind {
    Drive { email: String },
    Server(Box<Server>),
}

#[derive(Clone, Debug)]
pub(super) struct Remote {
    pub(super) name: String,
    pub(super) service: &'static str,
    pub(super) kind: RemoteKind,
}

fn server_service(sv: &Server) -> &'static str {
    if let Some(brand) = sv.brand {
        return match brand {
            Brand::Nextcloud => "Nextcloud",
            Brand::OwnCloud => "ownCloud",
            other => crate::services::of(other).map_or_else(|| sv.protocol.label(), |s| s.name),
        };
    }
    sv.protocol.label()
}

pub(super) fn server_remote_name(sv: &Server) -> String {
    match sv.protocol {
        Protocol::OneDrive => format!("onedrive-{}", sv.name),
        Protocol::Dropbox => format!("dropbox-{}", sv.user),
        Protocol::Box => format!("box-{}", sv.user),
        Protocol::Mega => format!("mega-{}", sv.user),
        Protocol::B2 => format!("b2-{}", sv.name),
        Protocol::Telegram => format!("telegram-{}", sv.name),
        Protocol::S3 => format!("s3-{}", sv.name),
        Protocol::Seafile => format!("seafile-{}", sv.name),
        Protocol::Ftp | Protocol::Ftps | Protocol::Sftp | Protocol::Smb | Protocol::Dav | Protocol::Davs => sv.name.clone(),
        // Never a remote (see `collect_remotes`): shown as the place it's kept, by `display_location`.
        Protocol::Crypt => format!("crypt-{}", sv.name),
    }
}

pub(super) fn collect_remotes(s: &State) -> Vec<Remote> {
    let mut out = Vec::with_capacity(s.accounts.len() + s.servers.list.len());
    for acc in &s.accounts {
        out.push(Remote {
            name: format!("gdrive-{}", acc.email),
            service: "Google Drive",
            kind: RemoteKind::Drive { email: acc.email.clone() },
        });
    }
    // Not the encrypted folders, as on the Accounts page: they're reached through the folders
    // that hold them (see `server_place`).
    for sv in s.servers.list.iter().filter(|sv| !crate::servers::is_encrypted(sv)) {
        out.push(Remote {
            name: server_remote_name(sv),
            service: server_service(sv),
            kind: RemoteKind::Server(Box::new(sv.clone())),
        });
    }
    out
}

pub(super) fn find_remote(s: &State, name: &str) -> Result<Remote, String> {
    let remotes = collect_remotes(s);
    let matches: Vec<Remote> = remotes.into_iter().filter(|r| r.name == name).collect();
    match matches.len() {
        0 => Err(err_unknown_remote_with(name, &cli_name())),
        1 => Ok(matches.into_iter().next().unwrap()),
        count => Err(tr!("cli.duplicate_remote", name, count)),
    }
}

fn encode_address_path(path: &str) -> String {
    path.replace('%', "%25").replace('?', "%3F").replace('#', "%23")
}

/// Builds the address-bar text for `server` + `rel_path`, and resolves it through
/// `servers::parse_address` + `servers::reach` against that single server, as stored there:
/// use [`server_place`], which goes into an encrypted folder kept on the way.
pub(super) fn server_location(server: &Server, rel_path: &str, raw_spec: &str) -> Result<Location, String> {
    let root = servers::address_text(&servers::folder(server, Vec::new()));
    let clean = rel_path.trim_matches('/');
    let full = if clean.is_empty() {
        root
    } else {
        let encoded = encode_address_path(clean);
        if root.ends_with('/') { format!("{root}{encoded}") } else { format!("{root}/{encoded}") }
    };
    let parsed = servers::parse_address(&full).ok_or_else(|| tr!("cli.invalid_remote_address", path = raw_spec))?;
    let loc = servers::reach(std::slice::from_ref(server), &parsed).map_err(|e| if e.is_empty() { tr!("cli.invalid_remote_address", path = raw_spec) } else { e })?;
    // A `.` step is the folder it's in; a `..` one is refused, for the path to be the one
    // matched against the encrypted folders kept on the server (a server would climb it).
    let Location::Server { server, path, find } = loc else { return Ok(loc) };
    if path.iter().any(|step| step == "..") {
        return Err(tr!("cli.invalid_remote_address", path = raw_spec));
    }
    Ok(Location::Server { server, path: path.into_iter().filter(|step| step != ".").collect(), find })
}

/// [`server_location`] in the encrypted folder kept there or above it, if there's one, as the
/// app's panes go (`encrypted::opened`), with the server it's on and the steps below that
/// server's folder. Those come from the location, never from the account holding it, so the
/// encrypted folder's files are read and written through its encryption, under their real names.
pub(super) fn server_place(s: &State, server: &Server, rel_path: &str, raw_spec: &str) -> Result<(Location, Server, Vec<String>), String> {
    split_place(opened_typed(s, server_location(server, rel_path, raw_spec)?, raw_spec)?, raw_spec)
}

/// `encrypted::opened` for a path typed here. One that names a kept encrypted folder with other
/// capitals is refused: most servers would take it for that folder, and put what's sent there
/// unencrypted among its files.
fn opened_typed(s: &State, loc: Location, raw_spec: &str) -> Result<Location, String> {
    let to = crate::encrypted::opened(s, loc.clone());
    if to != loc {
        return Ok(to);
    }
    let Location::Server { server, path, .. } = &loc else { return Ok(to) };
    let lower = |steps: &[String]| steps.iter().map(|step| step.to_lowercase()).collect::<Vec<_>>();
    let typed = lower(path);
    match s.servers.list.iter().find(|f| crate::servers::is_encrypted(f) && f.base_id == server.id && typed.starts_with(&lower(&f.base_path))) {
        Some(f) => Err(tr!("cli.encrypted_folder_spelled_differently", path = raw_spec, kept = server_spec(f, &[]))),
        None => Ok(to),
    }
}

fn split_place(loc: Location, raw_spec: &str) -> Result<(Location, Server, Vec<String>), String> {
    let Location::Server { server, path, .. } = &loc else {
        return Err(tr!("cli.invalid_remote_address", path = raw_spec));
    };
    let (server, path) = (Server::clone(server), path.clone());
    Ok((loc, server, path))
}

/// The server and steps where a server location's files are stored: an encrypted folder's are
/// on the account that holds it, below its folder there.
fn stored_place(server: &Server, path: &[String]) -> (String, Vec<String>) {
    match server.base.as_deref().filter(|_| crate::servers::is_encrypted(server)) {
        Some(base) => (base.id.clone(), server.base_path.iter().chain(path).cloned().collect()),
        None => (server.id.clone(), path.to_vec()),
    }
}

fn current_local() -> Result<Location, String> {
    std::env::current_dir().map(Location::Local).map_err(|e| tr!("cli.couldnt_read_current_dir", error = e))
}

pub(super) fn parse_local_path(raw: &str) -> Result<PathBuf, String> {
    let here = current_local()?;
    match address::parse(raw, &here, &[])? {
        Target::Local(path) => Ok(path),
        _ => Err(tr!("cli.unsupported_location", path = raw)),
    }
}

pub(super) fn drive_for(s: &mut State, email: &str) -> Result<Arc<Drive>, String> {
    if let Some(d) = s.drives.get(email) {
        return Ok(d.clone());
    }
    let drive = crate::open_drive(email)?;
    s.drives.insert(email.to_string(), drive.clone());
    Ok(drive)
}

pub(super) fn drive_way(email: &str, rel_path: &str) -> Result<Way, String> {
    let clean = rel_path.trim_matches('/');
    let addr = if clean.is_empty() { email.to_string() } else { format!("{email}/{clean}") };
    let accounts = [email.to_string()];
    match address::parse(&addr, &Location::Computer, &accounts)? {
        Target::Drive { way, .. } => Ok(way),
        _ => Err(tr!("cli.invalid_remote_address", path = addr)),
    }
}

fn names_for_drive(step: &str) -> Vec<String> {
    let mut names = Vec::new();
    if step.contains(NAME_SLASH) {
        names.push(typed(step));
    }
    names.push(step.to_string());
    names
}

/// Lists a folder through pane 0's loader (`switch` + `poll`) so the entries match the app.
pub(super) fn list_pane(s: &mut State, loc: Location) -> Result<Vec<Entry>, String> {
    s.status_alert.clear();
    crate::switch(s, 0, loc);
    let mut tx = rune::Tx::default();
    let started = Instant::now();
    while s.panes[0].loading {
        crate::poll(s, started.elapsed().as_secs_f64(), &mut tx);
        if s.panes[0].loading {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    if matches!(&s.dialog, Some(Dialog::SeafileUnlock(_))) {
        s.dialog = None;
    }
    if let Some(err) = &s.panes[0].error {
        return Err(err.clone());
    }
    if !s.status_alert.is_empty() {
        return Err(s.status_alert.clone());
    }
    Ok(s.panes[0].entries.clone())
}

pub(super) fn entry_from_local_file(path: &std::path::Path) -> Result<Entry, String> {
    let meta = std::fs::metadata(path).map_err(|_| tr!("cli.path_not_found", path = path.display()))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(Entry {
        id: name.clone(),
        name,
        is_dir: meta.is_dir(),
        size: (!meta.is_dir()).then_some(meta.len()),
        modified: meta.modified().ok(),
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: None,
    })
}

pub(super) fn server_entry_from_stat(item: RemoteItem, segs: &[String]) -> Entry {
    let mut entry = servers::entry(item);
    if entry.name.is_empty() {
        let last = segs.last().cloned().unwrap_or_default();
        entry.id = last.clone();
        entry.name = last;
    }
    entry
}

pub(super) struct ResolvedSource {
    pub(super) loc: Location,
    pub(super) items: Vec<Entry>,
    pub(super) is_dir: bool,
}

/// Resolves a path for listing (`lsf`, `lsjson`) or copying/moving as source.
/// For a folder, `items` are its children and `is_dir` is `true`; for a single file, `loc` is its
/// parent, `items` has 1 item, and `is_dir` is `false`.
pub(super) fn resolve_source(s: &mut State, raw: &str) -> Result<ResolvedSource, String> {
    match parse_spec(raw) {
        PathSpec::Local(local) => {
            let path = parse_local_path(local)?;
            let Reached { loc, reveal } = address::reach_local(&path)?;
            let entries = list_pane(s, loc.clone())?;
            match reveal {
                None => Ok(ResolvedSource { loc, items: entries, is_dir: true }),
                Some((id, _)) => {
                    let item = match entries.into_iter().find(|e| e.id == id) {
                        Some(found) => found,
                        None => entry_from_local_file(&path)?,
                    };
                    Ok(ResolvedSource { loc, items: vec![item], is_dir: false })
                }
            }
        }
        PathSpec::Remote { name, path } => {
            let remote = find_remote(s, name)?;
            match remote.kind {
                RemoteKind::Drive { email } => {
                    let way = drive_way(&email, path)?;
                    let drive = drive_for(s, &email)?;
                    let Reached { loc, reveal } = address::reach_drive(&drive, email, way)?;
                    let entries = list_pane(s, loc.clone())?;
                    match reveal {
                        None => Ok(ResolvedSource { loc, items: entries, is_dir: true }),
                        Some((id, _)) => {
                            let found = entries
                                .into_iter()
                                .find(|e| e.id == id)
                                .ok_or_else(|| tr!("cli.path_not_found", path = raw))?;
                            Ok(ResolvedSource { loc, items: vec![found], is_dir: false })
                        }
                    }
                }
                RemoteKind::Server(server) => {
                    let (loc, server, segs) = server_place(s, &server, path, raw)?;
                    if segs.is_empty() {
                        let entries = list_pane(s, loc.clone())?;
                        return Ok(ResolvedSource { loc, items: entries, is_dir: true });
                    }
                    let full = server.path(&segs);
                    let st = servers::with(&s.servers.pool, &server, |c| c.stat(&full))?;
                    match st {
                        None => Err(tr!("cli.path_not_found", path = raw)),
                        Some(item) if item.is_dir => {
                            let entries = list_pane(s, loc.clone())?;
                            Ok(ResolvedSource { loc, items: entries, is_dir: true })
                        }
                        Some(item) => {
                            let parent = servers::folder(&server, segs[..segs.len() - 1].to_vec());
                            let entry = server_entry_from_stat(item, &segs);
                            Ok(ResolvedSource { loc: parent, items: vec![entry], is_dir: false })
                        }
                    }
                }
            }
        }
    }
}

fn drive_spec(email: &str, space: &Space, path: &[(String, String)], extra: Option<&str>) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if let Space::Shared { name, .. } = space {
        parts.push("Shared Drives");
        parts.push(name.as_str());
    }
    parts.extend(path.iter().map(|(_, n)| n.as_str()));
    if let Some(name) = extra {
        parts.push(name);
    }
    format!("gdrive-{email}:{}", parts.join("/"))
}

pub(super) fn display_location(loc: &Location) -> String {
    match loc {
        Location::Local(dir) => dir.display().to_string(),
        Location::Server { server, path, .. } => server_spec(server, path),
        Location::Drive { email, space, path } => drive_spec(email, space, path, None),
        _ => address::text(loc),
    }
}

/// `remote:path` for `path` of `server`: an encrypted folder's as the place it's kept, which
/// typed back leads in again (as its address does, see `servers::address_text`).
fn server_spec(server: &Server, path: &[String]) -> String {
    match server.base.as_deref().filter(|_| crate::servers::is_encrypted(server)) {
        Some(base) => server_spec(base, &server.base_path.iter().chain(path).cloned().collect::<Vec<_>>()),
        None => format!("{}:{}", server_remote_name(server), path.join("/")),
    }
}

pub(super) fn display_item(parent: &Location, entry: &Entry) -> String {
    match parent {
        Location::Local(dir) => dir.join(&entry.name).display().to_string(),
        Location::Server { server, path, .. } => {
            let mut segs = path.clone();
            segs.push(entry.name.clone());
            server_spec(server, &segs)
        }
        Location::Drive { email, space, path } => drive_spec(email, space, path, Some(&entry.name)),
        _ => format!("{}/{}", address::text(parent), entry.name),
    }
}

/// Canonicalizes `path`, or its deepest existing ancestor with the remaining components appended.
fn canonical_or_ancestor(path: &std::path::Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let mut tail = Vec::new();
    let mut cur = path;
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else { break };
        if let Ok(mut base) = std::fs::canonicalize(parent) {
            for part in tail.into_iter().rev() {
                base.push(part);
            }
            return base;
        }
        cur = parent;
    }
    path.to_path_buf()
}

fn path_components(path: &std::path::Path) -> Vec<String> {
    path.components()
        .map(|c| {
            let s = c.as_os_str().to_string_lossy();
            #[cfg(windows)]
            {
                s.to_lowercase()
            }
            #[cfg(not(windows))]
            {
                s.into_owned()
            }
        })
        .collect()
}

/// Refuses destinations equal to the source folder, or inside the source folder when `src_is_dir`.
pub(super) fn check_dest_relation(from_loc: &Location, src_is_dir: bool, dest_loc: &Location) -> Result<(), String> {
    match (from_loc, dest_loc) {
        (Location::Local(src), Location::Local(dst)) => {
            let sc = path_components(&canonical_or_ancestor(src));
            let dc = path_components(&canonical_or_ancestor(dst));
            if sc == dc {
                return Err(t!("cli.same_source_and_dest").into());
            }
            if src_is_dir && dc.len() > sc.len() && dc[..sc.len()] == sc[..] {
                return Err(t!("cli.dest_inside_source").into());
            }
        }
        // Where each side's files are stored: an encrypted folder's, in the folder holding it.
        (Location::Server { server: a, path: src, .. }, Location::Server { server: b, path: dst, .. }) => {
            let ((a, src), (b, dst)) = (stored_place(a, src), stored_place(b, dst));
            if a == b && src == dst {
                return Err(t!("cli.same_source_and_dest").into());
            }
            if a == b && src_is_dir && dst.len() > src.len() && dst[..src.len()] == src[..] {
                return Err(t!("cli.dest_inside_source").into());
            }
        }
        (Location::Drive { email: ea, space: sa, path: src }, Location::Drive { email: eb, space: sb, path: dst }) if ea == eb && sa == sb => {
            let src_ids: Vec<&str> = src.iter().map(|(id, _)| id.as_str()).collect();
            let dst_ids: Vec<&str> = dst.iter().map(|(id, _)| id.as_str()).collect();
            if src_ids == dst_ids {
                return Err(t!("cli.same_source_and_dest").into());
            }
            if src_is_dir && dst_ids.len() > src_ids.len() && dst_ids[..src_ids.len()] == src_ids[..] {
                return Err(t!("cli.dest_inside_source").into());
            }
        }
        _ => {
            if from_loc == dest_loc {
                return Err(t!("cli.same_source_and_dest").into());
            }
        }
    }
    Ok(())
}

/// Resolves a path to its exact `(parent_loc, entry)` for single-item operations (`deletefile`, `purge`).
/// Refuses root locations (`C:\`, `/`, remote roots, Drive space roots) with a clear error.
pub(super) fn resolve_item(s: &mut State, raw: &str) -> Result<(Location, Entry), String> {
    resolve_item_inner(s, raw, true)
}

pub(super) fn resolve_item_for_archive(s: &mut State, raw: &str) -> Result<(Location, Entry), String> {
    resolve_item_inner(s, raw, false)
}

fn root_refusal(raw: &str, for_delete: bool) -> String {
    if for_delete {
        tr!("cli.cant_delete_root", path = raw)
    } else {
        tr!("cli.invalid_archive_source", path = raw)
    }
}

fn resolve_item_inner(s: &mut State, raw: &str, for_delete: bool) -> Result<(Location, Entry), String> {
    match parse_spec(raw) {
        PathSpec::Local(local) => {
            let path = parse_local_path(local)?;
            if path.parent().is_none() || path.file_name().is_none() {
                return Err(root_refusal(raw, for_delete));
            }
            if let Some((_, share)) = crate::network::unc(&path)
                && share.is_empty()
            {
                return Err(root_refusal(raw, for_delete));
            }
            let Reached { loc, reveal } = address::reach_local(&path)?;
            match reveal {
                Some((id, _)) => {
                    let entries = list_pane(s, loc.clone())?;
                    let entry = match entries.into_iter().find(|e| e.id == id) {
                        Some(found) => found,
                        None => entry_from_local_file(&path)?,
                    };
                    Ok((loc, entry))
                }
                None => {
                    let Location::Local(dir) = loc else {
                        return Err(tr!("cli.unsupported_location", path = raw));
                    };
                    let Some(parent_dir) = dir.parent().filter(|_| dir.file_name().is_some()) else {
                        return Err(root_refusal(raw, for_delete));
                    };
                    let entry = entry_from_local_file(&dir)?;
                    Ok((Location::Local(parent_dir.to_path_buf()), entry))
                }
            }
        }
        PathSpec::Remote { name, path } => {
            let remote = find_remote(s, name)?;
            match remote.kind {
                RemoteKind::Drive { email } => {
                    let way = drive_way(&email, path)?;
                    let drive = drive_for(s, &email)?;
                    let Reached { loc, reveal } = address::reach_drive(&drive, email, way)?;
                    match reveal {
                        Some((id, _)) => {
                            let entries = list_pane(s, loc.clone())?;
                            let found = entries
                                .into_iter()
                                .find(|e| e.id == id)
                                .ok_or_else(|| tr!("cli.path_not_found", path = raw))?;
                            Ok((loc, found))
                        }
                        None => {
                            let Location::Drive { email, space, mut path } = loc else {
                                return Err(tr!("cli.unsupported_location", path = raw));
                            };
                            let Some((folder_id, _)) = path.pop() else {
                                return Err(root_refusal(raw, for_delete));
                            };
                            let parent = Location::Drive { email, space, path };
                            let entries = list_pane(s, parent.clone())?;
                            let found = entries
                                .into_iter()
                                .find(|e| e.id == folder_id || e.target.as_deref() == Some(folder_id.as_str()))
                                .ok_or_else(|| tr!("cli.path_not_found", path = raw))?;
                            Ok((parent, found))
                        }
                    }
                }
                RemoteKind::Server(server) => {
                    // The item's folder goes into an encrypted folder kept there, not the item:
                    // one named itself is an item of the folder holding it, as its row in a pane
                    // is, and is deleted or moved with what follows it (`encrypted::deleting`).
                    let (_, _, mut segs) = split_place(server_location(&server, path, raw)?, raw)?;
                    // Named with other capitals, refused all the same (see `opened_typed`).
                    opened_typed(s, servers::folder(&server, segs.clone()), raw)?;
                    let Some(last) = segs.pop() else {
                        return Err(root_refusal(raw, for_delete));
                    };
                    let (_, server, mut segs) = split_place(opened_typed(s, servers::folder(&server, segs), raw)?, raw)?;
                    segs.push(last);
                    let full = server.path(&segs);
                    let parent = servers::folder(&server, segs[..segs.len() - 1].to_vec());
                    let entry = if crate::box_cloud::bin_top(&parent) {
                        let last = &segs[segs.len() - 1];
                        let wanted = last.to_lowercase();
                        let trashed = openexplorer_box::reach(&server.user)?.list_trash()?;
                        let ti = trashed
                            .into_iter()
                            .find(|ti| ti.shown_name.to_lowercase() == wanted)
                            .ok_or_else(|| tr!("cli.path_not_found", path = raw))?;
                        crate::box_cloud::trash_entry(ti)
                    } else {
                        let Some(item) = servers::with(&s.servers.pool, &server, |c| c.stat(&full))? else {
                            return Err(tr!("cli.path_not_found", path = raw));
                        };
                        server_entry_from_stat(item, &segs)
                    };
                    Ok((parent, entry))
                }
            }
        }
    }
}

/// Walks a Google Drive path under `root`, creating missing folders when `create` is `true`
/// or recording placeholder segments without creating anything when `create` is `false`.
fn walk_drive_folder(
    drive: &Drive,
    email: String,
    root: Root,
    names: Vec<String>,
    raw: &str,
    create: bool,
) -> Result<Location, String> {
    let mut names = names.into_iter();
    let (space, mut at, mut shared) = match root {
        Root::MyDrive => (Space::MyDrive, "root".to_string(), None),
        Root::SharedDrives => match names.next() {
            None => return Err(tr!("cli.cant_create_here", path = raw)),
            Some(sd_name) => {
                let drives = drive.shared_drives()?;
                let wanted = names_for_drive(&sd_name);
                let found = drives
                    .into_iter()
                    .find(|d| wanted.contains(&d.name))
                    .ok_or_else(|| tr!("address.couldnt_find_the_shared_drive", name = sd_name))?;
                (Space::Shared { id: found.id.clone(), name: found.name }, found.id.clone(), Some(found.id))
            }
        },
        Root::View(View::SharedWithMe | View::Starred | View::Recent | View::Trash) => {
            return Err(tr!("cli.cant_create_here", path = raw));
        }
    };
    let mut built: Vec<(String, String)> = Vec::new();
    let mut missing = false;
    for seg in names {
        if !create && missing {
            let folder_name = if seg.contains(NAME_SLASH) { typed(&seg) } else { seg };
            built.push((String::new(), folder_name));
            continue;
        }
        let mut found = None;
        for wanted in names_for_drive(&seg) {
            found = drive.child_named(&at, shared.as_deref(), &wanted)?;
            if found.is_some() {
                break;
            }
        }
        match found {
            Some(f) if f.is_dir => {
                let id = f.target.clone().unwrap_or(f.id);
                if f.target.is_some() {
                    shared = None;
                }
                at = id.clone();
                built.push((id, f.name));
            }
            Some(_) => return Err(tr!("cli.dest_is_file", path = raw)),
            None => {
                let folder_name = if seg.contains(NAME_SLASH) { typed(&seg) } else { seg };
                if create {
                    let created = drive.create_folder(&folder_name, &at)?;
                    at = created.id.clone();
                    built.push((created.id, created.name));
                } else {
                    missing = true;
                    built.push((String::new(), folder_name));
                }
            }
        }
    }
    Ok(Location::Drive { email, space, path: built })
}

/// Validates `dest` against `from_loc` without creating any folders, and returns the resolved
/// full destination path/location text for display (e.g. `--dry-run`).
pub(super) fn validate_dest(s: &mut State, from_loc: &Location, src_is_dir: bool, dest: &str) -> Result<String, String> {
    match parse_spec(dest) {
        PathSpec::Local(local) => {
            let path = parse_local_path(local)?;
            let loc = if let Ok(meta) = std::fs::metadata(&path) {
                if !meta.is_dir() {
                    return Err(tr!("cli.dest_is_file", path = dest));
                }
                address::reach_local(&path)?.loc
            } else {
                Location::Local(path)
            };
            check_dest_relation(from_loc, src_is_dir, &loc)?;
            Ok(display_location(&loc))
        }
        PathSpec::Remote { name, path } => {
            let remote = find_remote(s, name)?;
            match remote.kind {
                RemoteKind::Drive { email } => {
                    let way = drive_way(&email, path)?;
                    let drive = drive_for(s, &email)?;
                    if let Way::Path { root, names } = way {
                        let loc = walk_drive_folder(&drive, email, root, names, dest, false)?;
                        check_dest_relation(from_loc, src_is_dir, &loc)?;
                        return Ok(display_location(&loc));
                    }
                    if let Ok(Reached { loc, reveal }) = address::reach_drive(&drive, email.clone(), way) {
                        if reveal.is_some() {
                            return Err(tr!("cli.dest_is_file", path = dest));
                        }
                        check_dest_relation(from_loc, src_is_dir, &loc)?;
                        return Ok(display_location(&loc));
                    }
                    Ok(format!("gdrive-{email}:{}", path.trim_matches('/')))
                }
                RemoteKind::Server(server) => {
                    let (loc, server, segs) = server_place(s, &server, path, dest)?;
                    if !segs.is_empty() {
                        let full = server.path(&segs);
                        if let Some(item) = servers::with(&s.servers.pool, &server, |c| c.stat(&full))?
                            && !item.is_dir
                        {
                            return Err(tr!("cli.dest_is_file", path = dest));
                        }
                    }
                    check_dest_relation(from_loc, src_is_dir, &loc)?;
                    Ok(display_location(&loc))
                }
            }
        }
    }
}

/// Ensures the folder at `raw` exists (creating missing segments if needed) and returns its [`Location`].
pub(super) fn ensure_folder(s: &mut State, raw: &str) -> Result<Location, String> {
    match parse_spec(raw) {
        PathSpec::Local(local) => {
            let path = parse_local_path(local)?;
            if let Ok(meta) = std::fs::metadata(&path) {
                if !meta.is_dir() {
                    return Err(tr!("cli.dest_is_file", path = raw));
                }
                return Ok(address::reach_local(&path)?.loc);
            }
            std::fs::create_dir_all(&path).map_err(|e| tr!("cli.couldnt_create_folder", path = path.display(), error = e))?;
            Ok(address::reach_local(&path)?.loc)
        }
        PathSpec::Remote { name, path } => {
            let remote = find_remote(s, name)?;
            match remote.kind {
                RemoteKind::Drive { email } => ensure_drive_folder(s, &email, path, raw),
                RemoteKind::Server(server) => ensure_server_folder(s, &server, path, raw),
            }
        }
    }
}

fn ensure_drive_folder(s: &mut State, email: &str, rel_path: &str, raw: &str) -> Result<Location, String> {
    let way = drive_way(email, rel_path)?;
    let drive = drive_for(s, email)?;
    let Way::Path { root, names } = way else {
        return Err(tr!("cli.cant_create_here", path = raw));
    };
    walk_drive_folder(&drive, email.to_string(), root, names, raw, true)
}

fn ensure_server_folder(s: &mut State, server: &Server, rel_path: &str, raw: &str) -> Result<Location, String> {
    let (loc, server, segs) = server_place(s, server, rel_path, raw)?;
    let server = &server;
    // An encrypted folder is read before anything is written in it, as a pane reads it: a
    // password missing here, or one that no longer opens it, is said now, never as an
    // interrupted transfer or files written with a password its others don't share.
    if crate::servers::is_encrypted(server) {
        servers::with(&s.servers.pool, server, |c| c.list(&server.path(&[])).map(drop))?;
    }
    if segs.is_empty() {
        return Ok(loc);
    }
    let full = server.path(&segs);
    servers::with(&s.servers.pool, server, |c| {
        if let Some(item) = c.stat(&full)? {
            return if item.is_dir { Ok(()) } else { Err(tr!("cli.dest_is_file", path = raw)) };
        }
        for k in 1..=segs.len() {
            let prefix = server.path(&segs[..k]);
            match c.stat(&prefix)? {
                Some(item) if item.is_dir => {}
                Some(_) => return Err(tr!("cli.dest_is_file", path = raw)),
                None => c.mkdir(&prefix)?,
            }
        }
        Ok(())
    })?;
    Ok(loc)
}

/// Whether `path` is a symlink or, on Windows, a junction (std reports both as symlinks). Other
/// reparse points, such as OneDrive's online-only folders, are ordinary folders here, as for
/// the Sync engine and rclone.
pub(super) fn is_local_link(path: &std::path::Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Splits a full target path for `copyto`/`moveto` into `(parent_spec, target_name)`.
/// Refuses roots (no file/folder name).
pub(super) fn split_dest_path(raw: &str) -> Result<(String, String), String> {
    match parse_spec(raw) {
        PathSpec::Local(local) => {
            let path = parse_local_path(local)?;
            if let Some((_, share)) = crate::network::unc(&path)
                && share.is_empty()
            {
                return Err(tr!("cli.invalid_dest_path", path = raw));
            }
            let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()).filter(|n| !n.is_empty()) else {
                return Err(tr!("cli.invalid_dest_path", path = raw));
            };
            let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
                return Err(tr!("cli.invalid_dest_path", path = raw));
            };
            Ok((parent.display().to_string(), name))
        }
        PathSpec::Remote { name: remote, path } => {
            let trimmed = path.trim_matches('/');
            if trimmed.is_empty() {
                return Err(tr!("cli.invalid_dest_path", path = raw));
            }
            match trimmed.rsplit_once('/') {
                Some((parent, leaf)) if !leaf.is_empty() => Ok((format!("{remote}:{parent}"), leaf.to_string())),
                _ => Ok((format!("{remote}:"), trimmed.to_string())),
            }
        }
    }
}

pub(super) fn names_match(loc: &Location, a: &str, b: &str) -> bool {
    match loc {
        Location::Local(_) if crate::ops::IGNORES_CASE => a.to_lowercase() == b.to_lowercase(),
        Location::Server { .. } => a.to_lowercase() == b.to_lowercase(),
        _ => a == b,
    }
}

/// Checks whether `name` already exists in `parent_loc`, letting the local filesystem decide on
/// local disks (exact NTFS case-folding) and falling back to Unicode-aware `names_match`.
pub(super) fn dest_has_name(parent_loc: &Location, entries: &[Entry], name: &str) -> bool {
    if let Location::Local(dir) = parent_loc
        && std::fs::symlink_metadata(dir.join(name)).is_ok()
    {
        return true;
    }
    entries.iter().any(|e| names_match(parent_loc, &e.name, name))
}

pub(super) fn exact_name_matches(parent: &Location, entry_name: &str, target: &str) -> bool {
    entry_name == target || (matches!(parent, Location::Drive { .. }) && crate::model::shown(entry_name) == target)
}

/// Resolves an existing folder location without creating it (`Ok(None)` if it does not exist yet).
pub(super) fn existing_folder_loc(s: &mut State, raw: &str) -> Result<Option<Location>, String> {
    match parse_spec(raw) {
        PathSpec::Local(local) => {
            let path = parse_local_path(local)?;
            match std::fs::metadata(&path) {
                Ok(m) if m.is_dir() => Ok(Some(address::reach_local(&path)?.loc)),
                Ok(_) => Err(tr!("cli.dest_is_file", path = raw)),
                Err(_) => Ok(None),
            }
        }
        PathSpec::Remote { name, path } => {
            let remote = find_remote(s, name)?;
            match remote.kind {
                RemoteKind::Drive { email } => {
                    let way = drive_way(&email, path)?;
                    let drive = drive_for(s, &email)?;
                    match address::reach_drive(&drive, email, way) {
                        Ok(Reached { loc, reveal: None }) => Ok(Some(loc)),
                        Ok(Reached { reveal: Some(_), .. }) => Err(tr!("cli.dest_is_file", path = raw)),
                        Err(_) => Ok(None),
                    }
                }
                RemoteKind::Server(server) => {
                    let (loc, server, segs) = server_place(s, &server, path, raw)?;
                    if segs.is_empty() {
                        return Ok(Some(loc));
                    }
                    let full = server.path(&segs);
                    match servers::with(&s.servers.pool, &server, |c| c.stat(&full))? {
                        Some(item) if item.is_dir => Ok(Some(loc)),
                        Some(_) => Err(tr!("cli.dest_is_file", path = raw)),
                        None => Ok(None),
                    }
                }
            }
        }
    }
}

pub(super) fn child_folder_loc(parent: &Location, entry: &Entry) -> Option<Location> {
    match parent {
        Location::Local(dir) => Some(Location::Local(dir.join(&entry.name))),
        Location::Server { server, path, .. } => {
            let mut segs = path.clone();
            segs.push(entry.name.clone());
            Some(servers::folder(server, segs))
        }
        Location::Drive { email, space, path } => {
            let mut segs = path.clone();
            segs.push((entry.id.clone(), entry.name.clone()));
            Some(Location::Drive { email: email.clone(), space: space.clone(), path: segs })
        }
        _ => None,
    }
}
