use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::SystemTime;

use openexplorer_i18n::{t, tn, tr};
use openexplorer_remote::Protocol;
use serde::Serialize;

use crate::address::{self, Reached};
use crate::model::{Entry, Location, format_size_exact};
use crate::sync::{self, SyncFilter, SyncLocation};
use crate::{State, servers};

use super::args::Filter;
use super::resolve::{
    PathSpec, RemoteKind, collect_remotes, drive_for, drive_way, entry_from_local_file, find_remote, is_local_link,
    list_pane, parse_local_path, parse_spec, resolve_source, server_entry_from_stat, server_place,
};

pub(super) fn cmd_listremotes(s: &State, long: bool, out: &mut dyn Write) {
    let remotes = collect_remotes(s);
    if !long {
        for r in remotes {
            let _ = writeln!(out, "{}:", r.name);
        }
        return;
    }
    let width = remotes.iter().map(|r| r.name.len() + 1).max().unwrap_or(0);
    for r in remotes {
        let label = format!("{}:", r.name);
        let _ = writeln!(out, "{label:<width$} {}", r.service);
    }
}

struct ListedItem {
    rel_path: String,
    name: String,
    is_dir: bool,
    size: Option<u64>,
    modified: Option<SystemTime>,
}

struct Listing {
    is_local: bool,
    items: Vec<ListedItem>,
}

fn rel_depth(rel: &str) -> usize {
    rel.bytes().filter(|&b| b == b'/').count() + 1
}

pub(super) enum ListingTarget {
    File { entry: Entry, local_path: Option<PathBuf> },
    Dir(Location),
}

pub(super) fn resolve_listing_target(s: &mut State, raw: &str) -> Result<ListingTarget, String> {
    match parse_spec(raw) {
        PathSpec::Local(local) => {
            let path = parse_local_path(local)?;
            let Reached { loc, reveal } = address::reach_local(&path)?;
            match reveal {
                None => Ok(ListingTarget::Dir(loc)),
                Some(_) => Ok(ListingTarget::File { entry: entry_from_local_file(&path)?, local_path: Some(path) }),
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
                        None => Ok(ListingTarget::Dir(loc)),
                        Some((id, _)) => {
                            let entries = list_pane(s, loc)?;
                            let found = entries
                                .into_iter()
                                .find(|e| e.id == id)
                                .ok_or_else(|| tr!("cli.path_not_found", path = raw))?;
                            Ok(ListingTarget::File { entry: found, local_path: None })
                        }
                    }
                }
                RemoteKind::Server(server) => {
                    let (loc, server, segs) = server_place(s, &server, path, raw)?;
                    if segs.is_empty() {
                        return Ok(ListingTarget::Dir(loc));
                    }
                    let full = server.path(&segs);
                    match servers::with(&s.servers.pool, &server, |c| c.stat(&full))? {
                        None => Err(tr!("cli.path_not_found", path = raw)),
                        Some(item) if item.is_dir => Ok(ListingTarget::Dir(loc)),
                        Some(item) => Ok(ListingTarget::File { entry: server_entry_from_stat(item, &segs), local_path: None }),
                    }
                }
            }
        }
    }
}

/// Lists entries under `raw` sorted level by level `(depth, path)`: depth 1 uses the pane loader,
/// deeper/recursive listings reuse `sync::scan_location_limited`. Symlinks and junctions are
/// skipped with a stderr notice, matching rclone without `-L`.
fn list_entries(s: &mut State, raw: &str, recursive: bool, max_depth: Option<usize>, err: &mut dyn Write) -> Result<Listing, String> {
    let walk_tree = match max_depth {
        Some(1) => false,
        Some(_) => true,
        None => recursive,
    };
    if !walk_tree {
        let resolved = resolve_source(s, raw)?;
        let is_local = matches!(resolved.loc, Location::Local(_));
        let local_dir = match &resolved.loc {
            Location::Local(dir) => Some(dir.clone()),
            _ => None,
        };
        let mut entries = resolved.items;
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let mut items = Vec::with_capacity(entries.len());
        for e in entries {
            if let Some(dir) = &local_dir
                && is_local_link(&dir.join(&e.name))
            {
                let _ = writeln!(err, "{}", tr!("cli.notice_skipped_link", path = e.name));
                continue;
            }
            items.push(ListedItem {
                rel_path: e.name.clone(),
                name: e.name,
                is_dir: e.is_dir,
                size: e.size,
                modified: e.modified,
            });
        }
        return Ok(Listing { is_local, items });
    }
    match resolve_listing_target(s, raw)? {
        ListingTarget::File { entry: e, local_path } => {
            let is_local = local_path.is_some();
            if local_path.as_deref().is_some_and(is_local_link) {
                let _ = writeln!(err, "{}", tr!("cli.notice_skipped_link", path = e.name));
                return Ok(Listing { is_local, items: Vec::new() });
            }
            Ok(Listing {
                is_local,
                items: vec![ListedItem {
                    rel_path: e.name.clone(),
                    name: e.name,
                    is_dir: e.is_dir,
                    size: e.size,
                    modified: e.modified,
                }],
            })
        }
        ListingTarget::Dir(loc) => {
            let is_local = matches!(loc, Location::Local(_));
            let local_root = match &loc {
                Location::Local(dir) => Some(dir.clone()),
                _ => None,
            };
            let sync_loc = SyncLocation::from_location(&loc).ok_or_else(|| tr!("cli.unsupported_location", path = raw))?;
            let mut drives = HashMap::new();
            if let SyncLocation::Drive { email, .. } = &sync_loc {
                drives.insert(email.clone(), drive_for(s, email)?);
            }
            let cancel = AtomicBool::new(false);
            let seen = AtomicUsize::new(0);
            let (scanned, hit_max_depth) = sync::scan_location_limited(
                &sync_loc,
                &SyncFilter::default(),
                true,
                max_depth,
                &s.servers.pool,
                &s.servers.list,
                &drives,
                &cancel,
                &seen,
            )?;
            if hit_max_depth {
                let _ = writeln!(err, "{}", tr!("cli.notice_max_depth", max = sync::MAX_DEPTH));
            }
            let mut ordered: Vec<(String, sync::ScannedItem)> = scanned
                .into_iter()
                .filter(|(rel, _)| max_depth.is_none_or(|d| rel_depth(rel) <= d))
                .collect();
            ordered.sort_by(|(a, _), (b, _)| (rel_depth(a), a.as_str()).cmp(&(rel_depth(b), b.as_str())));

            let mut items = Vec::with_capacity(ordered.len());
            for (rel_path, item) in ordered {
                let is_link = item.link || local_root.as_ref().is_some_and(|root| is_local_link(&sync::local_join_rel(root, &rel_path)));
                if is_link {
                    let _ = writeln!(err, "{}", tr!("cli.notice_skipped_link", path = rel_path));
                    continue;
                }
                let name = rel_path.rsplit('/').next().unwrap_or(&rel_path).to_string();
                items.push(ListedItem {
                    rel_path,
                    name,
                    is_dir: item.is_dir,
                    size: item.meta.size,
                    modified: item.meta.modified,
                });
            }
            Ok(Listing { is_local, items })
        }
    }
}

pub(super) fn cmd_lsf(s: &mut State, path: &str, filter: Filter, recursive: bool, max_depth: Option<usize>, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), String> {
    let entries = list_entries(s, path, recursive, max_depth, err)?.items;
    for e in entries {
        match filter {
            Filter::DirsOnly if !e.is_dir => continue,
            Filter::FilesOnly if e.is_dir => continue,
            _ => {}
        }
        if e.is_dir {
            let _ = writeln!(out, "{}/", e.rel_path);
        } else {
            let _ = writeln!(out, "{}", e.rel_path);
        }
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct JsonEntry {
    path: String,
    name: String,
    size: i64,
    mod_time: String,
    is_dir: bool,
}

fn rfc3339(t: Option<SystemTime>) -> String {
    match t {
        Some(st) => {
            let dt: chrono::DateTime<chrono::Utc> = st.into();
            dt.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
        }
        None => String::new(),
    }
}

fn format_lsd_time(t: Option<SystemTime>) -> String {
    match t {
        Some(st) => {
            let dt: chrono::DateTime<chrono::Local> = st.into();
            dt.format("%Y-%m-%d %H:%M:%S").to_string()
        }
        None => "0001-01-01 00:00:00".to_string(),
    }
}

fn format_lsl_time(t: Option<SystemTime>) -> String {
    match t {
        Some(st) => {
            let dt: chrono::DateTime<chrono::Local> = st.into();
            dt.format("%Y-%m-%d %H:%M:%S%.9f").to_string()
        }
        None => "0001-01-01 00:00:00.000000000".to_string(),
    }
}

pub(super) fn cmd_lsjson(s: &mut State, path: &str, recursive: bool, max_depth: Option<usize>, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), String> {
    let entries = list_entries(s, path, recursive, max_depth, err)?.items;
    let list: Vec<JsonEntry> = entries
        .into_iter()
        .map(|e| JsonEntry {
            path: e.rel_path,
            name: e.name,
            size: if e.is_dir { -1 } else { e.size.map_or(-1, |v| v as i64) },
            mod_time: rfc3339(e.modified),
            is_dir: e.is_dir,
        })
        .collect();
    let json = serde_json::to_string_pretty(&list).map_err(|e| e.to_string())?;
    let _ = writeln!(out, "{json}");
    Ok(())
}

pub(super) fn cmd_lsd(s: &mut State, path: &str, recursive: bool, max_depth: Option<usize>, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), String> {
    let listing = list_entries(s, path, recursive, max_depth, err)?;
    let size_col: i64 = if listing.is_local { 0 } else { -1 };
    for e in listing.items {
        if !e.is_dir {
            continue;
        }
        let ts = format_lsd_time(e.modified);
        let _ = writeln!(out, "{size_col:>12} {} {:>9} {}", ts, -1, e.rel_path);
    }
    Ok(())
}

pub(super) fn cmd_ls(s: &mut State, path: &str, max_depth: Option<usize>, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), String> {
    let entries = list_entries(s, path, true, max_depth, err)?.items;
    for e in entries {
        if e.is_dir {
            continue;
        }
        let sz = e.size.map_or(-1i64, |v| v as i64);
        let _ = writeln!(out, "{sz:>9} {}", e.rel_path);
    }
    Ok(())
}

pub(super) fn cmd_lsl(s: &mut State, path: &str, max_depth: Option<usize>, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), String> {
    let entries = list_entries(s, path, true, max_depth, err)?.items;
    for e in entries {
        if e.is_dir {
            continue;
        }
        let sz = e.size.map_or(-1i64, |v| v as i64);
        let ts = format_lsl_time(e.modified);
        let _ = writeln!(out, "{sz:>9} {ts} {}", e.rel_path);
    }
    Ok(())
}

#[derive(Serialize)]
struct SizeJson {
    count: usize,
    bytes: u64,
}

pub(super) fn cmd_size(s: &mut State, path: &str, json: bool, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), String> {
    let entries = list_entries(s, path, true, None, err)?.items;
    let mut count = 0usize;
    let mut bytes = 0u64;
    for e in entries {
        if !e.is_dir {
            count += 1;
            bytes = bytes.saturating_add(e.size.unwrap_or(0));
        }
    }
    if json {
        let encoded = serde_json::to_string(&SizeJson { count, bytes }).map_err(|e| e.to_string())?;
        let _ = writeln!(out, "{encoded}");
    } else {
        let _ = writeln!(out, "{}", tr!("cli.size_objects", count));
        let _ = writeln!(
            out,
            "{}",
            tr!("cli.size_total", size = format_size_exact(bytes), bytes = tn!("cli.bytes_unit", bytes))
        );
    }
    Ok(())
}

#[derive(Serialize)]
struct AboutQuota {
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    used: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    free: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trashed: Option<u64>,
}

pub(super) fn cmd_about(s: &mut State, raw: &str, json: bool, out: &mut dyn Write) -> Result<(), String> {
    let remote = match parse_spec(raw) {
        PathSpec::Remote { name, .. } => find_remote(s, name)?,
        // The disk holding a local path, as rclone's local backend: what the window's Este
        // Computador shows.
        PathSpec::Local(path) => {
            let at = std::path::Path::new(path);
            if !at.exists() {
                return Err(tr!("cli.path_not_found", path));
            }
            // A file: the folder holding it, which Windows asks for.
            let dir = if at.is_dir() { at } else { at.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new(".")) };
            let sp = crate::mounts::space(dir).ok_or_else(|| tr!("cli.disk_space_unknown", path))?;
            return print_about(AboutQuota { total: Some(sp.total), used: Some(sp.total.saturating_sub(sp.free)), free: Some(sp.free), trashed: None }, json, out);
        }
    };
    let quota = match remote.kind {
        RemoteKind::Drive { email } => {
            let q = drive_for(s, &email)?.quota()?;
            AboutQuota { total: q.limit, used: Some(q.usage), free: q.free(), trashed: Some(q.in_trash) }
        }
        RemoteKind::Server(sv) => match sv.protocol {
            Protocol::Mega => {
                let q = openexplorer_mega::reach(&sv.user)?.quota()?;
                AboutQuota {
                    total: Some(q.total),
                    used: Some(q.used),
                    free: Some(q.total.saturating_sub(q.used)),
                    trashed: Some(q.in_rubbish),
                }
            }
            Protocol::Dropbox => {
                let q = openexplorer_dropbox::reach(&sv.user)?.quota()?;
                AboutQuota {
                    total: Some(q.total),
                    used: Some(q.used),
                    free: Some(q.total.saturating_sub(q.used)),
                    trashed: None,
                }
            }
            Protocol::Box => {
                let q = openexplorer_box::reach(&sv.user)?.quota()?;
                AboutQuota {
                    total: q.total,
                    used: Some(q.used),
                    free: q.free(),
                    trashed: None,
                }
            }
            Protocol::OneDrive => {
                let q = openexplorer_onedrive::reach(&sv.user)?.quota()?;
                AboutQuota {
                    total: Some(q.total),
                    used: Some(q.used),
                    free: Some(q.remaining),
                    trashed: Some(q.deleted),
                }
            }
            Protocol::Seafile => {
                let q = openexplorer_seafile::reach(&sv.user)?.quota()?;
                AboutQuota {
                    total: q.limit(),
                    used: Some(q.usage),
                    free: q.free(),
                    trashed: None,
                }
            }
            // Named one by one, so a new protocol doesn't build until someone decides here. An
            // encrypted folder (Crypt) is never a remote: `find_remote` leaves it out.
            Protocol::B2 | Protocol::Telegram | Protocol::S3 | Protocol::Ftp | Protocol::Ftps | Protocol::Sftp | Protocol::Smb | Protocol::Dav | Protocol::Davs | Protocol::Crypt => {
                return Err(t!("cli.about_not_supported").into());
            }
        },
    };
    print_about(quota, json, out)
}

/// `about`'s answer: rows of total, used, free and trashed, or one JSON object in bytes.
fn print_about(quota: AboutQuota, json: bool, out: &mut dyn Write) -> Result<(), String> {
    if json {
        let encoded = serde_json::to_string(&quota).map_err(|e| e.to_string())?;
        let _ = writeln!(out, "{encoded}");
        return Ok(());
    }

    let mut rows: Vec<(&str, String)> = Vec::new();
    match quota.total {
        Some(v) => rows.push((t!("cli.about_total"), format_size_exact(v))),
        None => rows.push((t!("cli.about_total"), t!("cli.about_unlimited").into())),
    }
    if let Some(v) = quota.used {
        rows.push((t!("cli.about_used"), format_size_exact(v)));
    }
    if let Some(v) = quota.free {
        rows.push((t!("cli.about_free"), format_size_exact(v)));
    }
    if let Some(v) = quota.trashed {
        rows.push((t!("cli.about_trashed"), format_size_exact(v)));
    }
    let width = rows.iter().map(|(l, _)| l.chars().count()).max().unwrap_or(0);
    for (label, value) in rows {
        let pad = width.saturating_sub(label.chars().count()) + 1;
        let _ = writeln!(out, "{label}{}{value}", " ".repeat(pad));
    }
    Ok(())
}
