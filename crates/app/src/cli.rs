//! Command-line mode modeled on rclone: `version`, `listremotes`, `lsf`, `lsjson`, `mkdir`,
//! `copy` and `help`, operating on the accounts and servers already connected in Open Explorer
//! without opening a window. `settings.json` and `history.json` are never written; the cloud
//! crates keep their usual caches.

use std::collections::HashSet;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime};

use openexplorer_gdrive::{Drive, View};
use openexplorer_i18n::{t, tn, tr};
use openexplorer_remote::{Brand, Protocol, Server};
use serde::Serialize;

use crate::actions::{self, ClipMode, Dialog};
use crate::address::{self, Reached, Root, Target, Way};
use crate::conflict::Choice;
use crate::model::{Entry, Location, NAME_SLASH, Space, format_size_exact, typed};
use crate::ops::{Progress, Stage};
use crate::settings::MAX_AT_ONCE;
use crate::{State, servers};

const EXIT_OK: i32 = 0;
const EXIT_ERR: i32 = 1;
const EXIT_USAGE: i32 = 2;

/// Whether `args` invokes the rclone-style CLI rather than the GUI or another startup mode.
pub fn handles(args: &[String]) -> bool {
    matches!(
        args.first().map(String::as_str),
        Some("version" | "--version" | "-V" | "listremotes" | "lsf" | "lsjson" | "mkdir" | "copy" | "help" | "--help" | "-h")
    )
}

/// Runs the CLI command in `args` and returns its exit code (0 ok, 1 error, 2 usage).
pub fn run(args: &[String]) -> i32 {
    #[cfg(windows)]
    openexplorer_index::cli::attach_parent_console();

    if !cfg!(test) {
        openexplorer_i18n::set_locale(openexplorer_i18n::system_locale());
    }

    let mut out = std::io::stdout();
    let mut err = std::io::stderr();

    let cmd = match parse_args(args) {
        Ok(c) => c,
        Err(msg) => {
            let _ = writeln!(err, "{msg}");
            return EXIT_USAGE;
        }
    };

    match cmd {
        Command::Version => {
            let _ = writeln!(out, "openexplorer {}", crate::updater::VERSION);
            return EXIT_OK;
        }
        Command::Help(topic) => {
            let _ = writeln!(out, "{}", help_text(topic));
            return EXIT_OK;
        }
        _ => {}
    }

    let err_tty = err.is_terminal();
    crate::accounts::start();
    let mut s = init_state();
    execute(&mut s, cmd, &mut out, &mut err, err_tty)
}

fn init_state() -> State {
    let mut s = crate::init();
    if !cfg!(test) {
        openexplorer_i18n::set_locale(openexplorer_i18n::system_locale());
    }
    s.cache = crate::cache::Cache::memory_only();
    s.history = crate::history::History::default();
    s.settings.clear_completed = false;
    s.settings.show_hidden = true;
    s
}

// ---------------------------------------------------------------------------------------------
// Argument parsing

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelpTopic {
    Main,
    Version,
    ListRemotes,
    Lsf,
    LsJson,
    Mkdir,
    Copy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Filter {
    All,
    DirsOnly,
    FilesOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Command {
    Version,
    Help(HelpTopic),
    ListRemotes { long: bool },
    Lsf { path: String, filter: Filter },
    LsJson { path: String },
    Mkdir { path: String },
    Copy { source: String, dest: String, transfers: Option<u8>, verbose: bool, progress: bool },
}

fn help_flag(arg: &str) -> bool {
    matches!(arg, "--help" | "-h")
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    let Some((first, rest)) = args.split_first() else {
        return Ok(Command::Help(HelpTopic::Main));
    };
    match first.as_str() {
        "--version" | "-V" => {
            if let Some(bad) = rest.first() {
                return Err(if bad.starts_with('-') {
                    tr!("cli.unknown_flag", flag = bad)
                } else {
                    tr!("cli.too_many_arguments", command = "version")
                });
            }
            Ok(Command::Version)
        }
        "version" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::Version));
            }
            if let Some(bad) = rest.first() {
                return Err(if bad.starts_with('-') {
                    tr!("cli.unknown_flag", flag = bad)
                } else {
                    tr!("cli.too_many_arguments", command = "version")
                });
            }
            Ok(Command::Version)
        }
        "help" | "--help" | "-h" => {
            let topic = match rest.first().map(String::as_str) {
                None => HelpTopic::Main,
                Some("version") => HelpTopic::Version,
                Some("listremotes") => HelpTopic::ListRemotes,
                Some("lsf") => HelpTopic::Lsf,
                Some("lsjson") => HelpTopic::LsJson,
                Some("mkdir") => HelpTopic::Mkdir,
                Some("copy") => HelpTopic::Copy,
                Some("help") => HelpTopic::Main,
                Some(other) => return Err(tr!("cli.unknown_command", command = other)),
            };
            if rest.len() > 1 {
                return Err(tr!("cli.too_many_arguments", command = "help"));
            }
            Ok(Command::Help(topic))
        }
        "listremotes" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::ListRemotes));
            }
            let mut long = false;
            for arg in rest {
                match arg.as_str() {
                    "--long" => long = true,
                    s if s.starts_with('-') => return Err(tr!("cli.unknown_flag", flag = s)),
                    _ => return Err(tr!("cli.too_many_arguments", command = "listremotes")),
                }
            }
            Ok(Command::ListRemotes { long })
        }
        "lsf" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::Lsf));
            }
            let mut dirs_only = false;
            let mut files_only = false;
            let mut path: Option<String> = None;
            for arg in rest {
                match arg.as_str() {
                    "--dirs-only" => dirs_only = true,
                    "--files-only" => files_only = true,
                    s if s.starts_with('-') => return Err(tr!("cli.unknown_flag", flag = s)),
                    _ if path.is_none() => path = Some(arg.clone()),
                    _ => return Err(tr!("cli.too_many_arguments", command = "lsf")),
                }
            }
            if dirs_only && files_only {
                return Err(t!("cli.dirs_and_files_only").into());
            }
            let Some(path) = path else {
                return Err(tr!("cli.missing_argument", command = "lsf"));
            };
            let filter = if dirs_only {
                Filter::DirsOnly
            } else if files_only {
                Filter::FilesOnly
            } else {
                Filter::All
            };
            Ok(Command::Lsf { path, filter })
        }
        "lsjson" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::LsJson));
            }
            let path = parse_single_path("lsjson", rest)?;
            Ok(Command::LsJson { path })
        }
        "mkdir" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::Mkdir));
            }
            let path = parse_single_path("mkdir", rest)?;
            Ok(Command::Mkdir { path })
        }
        "copy" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::Copy));
            }
            let mut positional: Vec<String> = Vec::new();
            let mut transfers: Option<u8> = None;
            let mut verbose = false;
            let mut progress = false;
            let mut i = 0;
            while i < rest.len() {
                let arg = rest[i].as_str();
                if arg == "-v" || arg == "--verbose" {
                    verbose = true;
                    i += 1;
                } else if arg == "-P" || arg == "--progress" {
                    progress = true;
                    i += 1;
                } else if arg == "--transfers" {
                    let Some(val) = rest.get(i + 1) else {
                        return Err(tr!("cli.missing_transfers_value", max = MAX_AT_ONCE));
                    };
                    transfers = Some(parse_transfers(val)?);
                    i += 2;
                } else if let Some(val) = arg.strip_prefix("--transfers=") {
                    transfers = Some(parse_transfers(val)?);
                    i += 1;
                } else if arg.starts_with('-') {
                    return Err(tr!("cli.unknown_flag", flag = arg));
                } else {
                    positional.push(rest[i].clone());
                    i += 1;
                }
            }
            match positional.len() {
                0 | 1 => Err(tr!("cli.missing_argument", command = "copy")),
                2 => Ok(Command::Copy { source: positional.remove(0), dest: positional.remove(0), transfers, verbose, progress }),
                _ => Err(tr!("cli.too_many_arguments", command = "copy")),
            }
        }
        other => Err(tr!("cli.unknown_command", command = other)),
    }
}

fn parse_single_path(command: &str, rest: &[String]) -> Result<String, String> {
    let mut path: Option<String> = None;
    for arg in rest {
        if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        }
        if path.is_some() {
            return Err(tr!("cli.too_many_arguments", command));
        }
        path = Some(arg.clone());
    }
    path.ok_or_else(|| tr!("cli.missing_argument", command))
}

fn parse_transfers(raw: &str) -> Result<u8, String> {
    match raw.parse::<u8>() {
        Ok(n) if (1..=MAX_AT_ONCE).contains(&n) => Ok(n),
        _ => Err(tr!("cli.invalid_transfers", value = raw, max = MAX_AT_ONCE)),
    }
}

fn help_text(topic: HelpTopic) -> String {
    match topic {
        HelpTopic::Main => t!("cli.help_main").into(),
        HelpTopic::Version => t!("cli.help_version").into(),
        HelpTopic::ListRemotes => t!("cli.help_listremotes").into(),
        HelpTopic::Lsf => t!("cli.help_lsf").into(),
        HelpTopic::LsJson => t!("cli.help_lsjson").into(),
        HelpTopic::Mkdir => t!("cli.help_mkdir").into(),
        HelpTopic::Copy => tr!("cli.help_copy", max = MAX_AT_ONCE),
    }
}

// ---------------------------------------------------------------------------------------------
// Remotes & path specs

#[derive(Clone, Debug, PartialEq, Eq)]
enum PathSpec<'a> {
    Local(&'a str),
    Remote { name: &'a str, path: &'a str },
}

fn parse_spec(raw: &str) -> PathSpec<'_> {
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
enum RemoteKind {
    Drive { email: String },
    Server(Server),
}

#[derive(Clone, Debug)]
struct Remote {
    name: String,
    service: &'static str,
    kind: RemoteKind,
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

fn server_remote_name(sv: &Server) -> String {
    match sv.protocol {
        Protocol::OneDrive => format!("onedrive-{}", sv.name),
        Protocol::Dropbox => format!("dropbox-{}", sv.user),
        Protocol::Mega => format!("mega-{}", sv.user),
        Protocol::B2 => format!("b2-{}", sv.name),
        Protocol::Telegram => format!("telegram-{}", sv.name),
        Protocol::Ftp | Protocol::Ftps | Protocol::Sftp | Protocol::Dav | Protocol::Davs => sv.name.clone(),
    }
}

fn collect_remotes(s: &State) -> Vec<Remote> {
    let mut out = Vec::with_capacity(s.accounts.len() + s.servers.list.len());
    for acc in &s.accounts {
        out.push(Remote {
            name: format!("gdrive-{}", acc.email),
            service: "Google Drive",
            kind: RemoteKind::Drive { email: acc.email.clone() },
        });
    }
    for sv in &s.servers.list {
        out.push(Remote {
            name: server_remote_name(sv),
            service: server_service(sv),
            kind: RemoteKind::Server(sv.clone()),
        });
    }
    out
}

fn find_remote(s: &State, name: &str) -> Result<Remote, String> {
    let remotes = collect_remotes(s);
    let matches: Vec<Remote> = remotes.into_iter().filter(|r| r.name == name).collect();
    match matches.len() {
        0 => Err(tr!("cli.unknown_remote", name)),
        1 => Ok(matches.into_iter().next().unwrap()),
        count => Err(tr!("cli.duplicate_remote", name, count)),
    }
}

fn encode_address_path(path: &str) -> String {
    path.replace('%', "%25").replace('?', "%3F").replace('#', "%23")
}

/// Builds the address-bar text for `server` + `rel_path`, and resolves it through
/// `servers::parse_address` + `servers::reach` against that single server.
fn server_location(server: &Server, rel_path: &str, raw_spec: &str) -> Result<Location, String> {
    let root = servers::address_text(&servers::folder(server, Vec::new()));
    let clean = rel_path.trim_matches('/');
    let full = if clean.is_empty() {
        root
    } else {
        let encoded = encode_address_path(clean);
        if root.ends_with('/') { format!("{root}{encoded}") } else { format!("{root}/{encoded}") }
    };
    let parsed = servers::parse_address(&full).ok_or_else(|| tr!("cli.invalid_remote_address", path = raw_spec))?;
    servers::reach(std::slice::from_ref(server), &parsed).map_err(|e| if e.is_empty() { tr!("cli.invalid_remote_address", path = raw_spec) } else { e })
}

fn current_local() -> Result<Location, String> {
    std::env::current_dir().map(Location::Local).map_err(|e| tr!("cli.couldnt_read_current_dir", error = e))
}

fn parse_local_path(raw: &str) -> Result<PathBuf, String> {
    let here = current_local()?;
    match address::parse(raw, &here, &[])? {
        Target::Local(path) => Ok(path),
        _ => Err(tr!("cli.unsupported_location", path = raw)),
    }
}

fn drive_for(s: &mut State, email: &str) -> Result<Arc<Drive>, String> {
    if let Some(d) = s.drives.get(email) {
        return Ok(d.clone());
    }
    let drive = crate::open_drive(email)?;
    s.drives.insert(email.to_string(), drive.clone());
    Ok(drive)
}

fn drive_way(email: &str, rel_path: &str) -> Result<Way, String> {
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

// ---------------------------------------------------------------------------------------------
// Command execution

fn execute(s: &mut State, cmd: Command, out: &mut dyn Write, err: &mut dyn Write, err_tty: bool) -> i32 {
    match cmd {
        Command::Version => {
            let _ = writeln!(out, "openexplorer {}", crate::updater::VERSION);
            EXIT_OK
        }
        Command::Help(topic) => {
            let _ = writeln!(out, "{}", help_text(topic));
            EXIT_OK
        }
        Command::ListRemotes { long } => {
            cmd_listremotes(s, long, out);
            EXIT_OK
        }
        Command::Lsf { path, filter } => match cmd_lsf(s, &path, filter, out) {
            Ok(()) => EXIT_OK,
            Err(e) => {
                let _ = writeln!(err, "{e}");
                EXIT_ERR
            }
        },
        Command::LsJson { path } => match cmd_lsjson(s, &path, out) {
            Ok(()) => EXIT_OK,
            Err(e) => {
                let _ = writeln!(err, "{e}");
                EXIT_ERR
            }
        },
        Command::Mkdir { path } => match cmd_mkdir(s, &path) {
            Ok(()) => EXIT_OK,
            Err(e) => {
                let _ = writeln!(err, "{e}");
                EXIT_ERR
            }
        },
        Command::Copy { source, dest, transfers, verbose, progress } => {
            let opts = CopyOpts { transfers, verbose, progress, err_tty };
            match cmd_copy(s, &source, &dest, opts, err) {
                Ok(0) => EXIT_OK,
                Ok(_) => EXIT_ERR,
                Err(e) => {
                    let _ = writeln!(err, "{e}");
                    EXIT_ERR
                }
            }
        }
    }
}

fn cmd_listremotes(s: &State, long: bool, out: &mut dyn Write) {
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

/// Lists a folder through pane 0's loader (`switch` + `poll`) so the entries match the app.
fn list_pane(s: &mut State, loc: Location) -> Result<Vec<Entry>, String> {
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
    if let Some(err) = &s.panes[0].error {
        return Err(err.clone());
    }
    if !s.status_alert.is_empty() {
        return Err(s.status_alert.clone());
    }
    Ok(s.panes[0].entries.clone())
}

fn entry_from_local_file(path: &std::path::Path) -> Result<Entry, String> {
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

/// Resolves a path for listing (`lsf`, `lsjson`) or copying as source: returns `(parent_loc, entries)`.
/// For a folder, `entries` are its children; for a single file, `parent_loc` is its parent and `entries` has 1 item.
fn resolve_source(s: &mut State, raw: &str) -> Result<(Location, Vec<Entry>), String> {
    match parse_spec(raw) {
        PathSpec::Local(local) => {
            let path = parse_local_path(local)?;
            let Reached { loc, reveal } = address::reach_local(&path)?;
            let entries = list_pane(s, loc.clone())?;
            match reveal {
                None => Ok((loc, entries)),
                Some((id, _)) => {
                    if let Some(found) = entries.into_iter().find(|e| e.id == id) {
                        Ok((loc, vec![found]))
                    } else {
                        Ok((loc, vec![entry_from_local_file(&path)?]))
                    }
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
                        None => Ok((loc, entries)),
                        Some((id, _)) => {
                            let found = entries
                                .into_iter()
                                .find(|e| e.id == id)
                                .ok_or_else(|| tr!("cli.path_not_found", path = raw))?;
                            Ok((loc, vec![found]))
                        }
                    }
                }
                RemoteKind::Server(server) => {
                    let loc = server_location(&server, path, raw)?;
                    let segs = match &loc {
                        Location::Server { path, .. } => path.clone(),
                        _ => Vec::new(),
                    };
                    if segs.is_empty() {
                        let entries = list_pane(s, loc.clone())?;
                        return Ok((loc, entries));
                    }
                    let full = server.path(&segs);
                    let st = servers::with(&s.servers.pool, &server, |c| c.stat(&full))?;
                    match st {
                        None => Err(tr!("cli.path_not_found", path = raw)),
                        Some(item) if item.is_dir => {
                            let entries = list_pane(s, loc.clone())?;
                            Ok((loc, entries))
                        }
                        Some(item) => {
                            let parent = servers::folder(&server, segs[..segs.len() - 1].to_vec());
                            let mut entry = servers::entry(item);
                            if entry.name.is_empty() {
                                let last = segs.last().cloned().unwrap_or_default();
                                entry.id = last.clone();
                                entry.name = last;
                            }
                            Ok((parent, vec![entry]))
                        }
                    }
                }
            }
        }
    }
}

/// Ensures the folder at `raw` exists (creating missing segments if needed) and returns its [`Location`].
fn ensure_folder(s: &mut State, raw: &str) -> Result<Location, String> {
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
    for seg in names {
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
                let created = drive.create_folder(&folder_name, &at)?;
                at = created.id.clone();
                built.push((created.id, created.name));
            }
        }
    }
    Ok(Location::Drive { email: email.to_string(), space, path: built })
}

fn ensure_server_folder(s: &mut State, server: &Server, rel_path: &str, raw: &str) -> Result<Location, String> {
    let loc = server_location(server, rel_path, raw)?;
    let segs = match &loc {
        Location::Server { path, .. } => path.clone(),
        _ => Vec::new(),
    };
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

fn cmd_lsf(s: &mut State, path: &str, filter: Filter, out: &mut dyn Write) -> Result<(), String> {
    let (_, entries) = resolve_source(s, path)?;
    for e in entries {
        match filter {
            Filter::DirsOnly if !e.is_dir => continue,
            Filter::FilesOnly if e.is_dir => continue,
            _ => {}
        }
        if e.is_dir {
            let _ = writeln!(out, "{}/", e.name);
        } else {
            let _ = writeln!(out, "{}", e.name);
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

fn cmd_lsjson(s: &mut State, path: &str, out: &mut dyn Write) -> Result<(), String> {
    let (_, entries) = resolve_source(s, path)?;
    let list: Vec<JsonEntry> = entries
        .into_iter()
        .map(|e| JsonEntry {
            path: e.name.clone(),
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

fn cmd_mkdir(s: &mut State, path: &str) -> Result<(), String> {
    ensure_folder(s, path).map(|_| ())
}

struct TrackedRow {
    name: String,
    is_dir: bool,
    existed: bool,
    progress: Arc<Progress>,
    reported: bool,
}

fn format_elapsed(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 60.0 {
        format!("{secs:.2}s")
    } else if secs < 3600.0 {
        let mins = (secs / 60.0).floor() as u64;
        format!("{mins}m {:.1}s", secs - (mins as f64) * 60.0)
    } else {
        let total = secs as u64;
        format!("{}h {}m {}s", total / 3600, (total % 3600) / 60, total % 60)
    }
}

fn concurrency_used(s: &State, from: &Location, to: &Location) -> (usize, Option<String>) {
    let transfers = match (from, to) {
        (Location::Local(_) | Location::Found(_), Location::Local(_)) => 1,
        (Location::Local(_) | Location::Found(_), Location::Drive { .. } | Location::Server { .. }) => usize::from(s.settings.uploads),
        (Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. }, Location::Local(_)) => usize::from(s.settings.downloads),
        _ => 1,
    };
    let connections = match (from, to) {
        (Location::Server { server: a, .. }, Location::Server { server: b, .. }) if a.id == b.id => Some(a.limit().to_string()),
        (Location::Server { server: a, .. }, Location::Server { server: b, .. }) => Some(format!("{} / {}", a.limit(), b.limit())),
        (Location::Server { server, .. }, _) | (_, Location::Server { server, .. }) => Some(server.limit().to_string()),
        _ => None,
    };
    (transfers, connections)
}

struct CopyStats<'a> {
    bytes: u64,
    copied: usize,
    skipped: usize,
    errors: usize,
    elapsed: Duration,
    transfers: usize,
    connections: Option<&'a str>,
}

fn write_stats(err: &mut dyn Write, st: &CopyStats<'_>) {
    let secs = st.elapsed.as_secs_f64();
    let speed = if st.bytes > 0 && secs > 0.0 {
        format!("{}/s", format_size_exact((st.bytes as f64 / secs) as u64))
    } else {
        "0 B/s".to_string()
    };
    let _ = writeln!(err, "{}", tr!("cli.stats_transferred", size = format_size_exact(st.bytes), speed));
    let _ = writeln!(err, "{}", tr!("cli.stats_counts", copied = st.copied, skipped = st.skipped, errors = st.errors));
    let _ = writeln!(err, "{}", tr!("cli.stats_elapsed", elapsed = format_elapsed(st.elapsed)));
    match st.connections {
        Some(conns) => {
            let _ = writeln!(err, "{}", tr!("cli.stats_transfers_connections", transfers = st.transfers, connections = conns));
        }
        None => {
            let _ = writeln!(err, "{}", tr!("cli.stats_transfers", transfers = st.transfers));
        }
    }
}

/// Records which top-level folder items in `items` already exist in `dest_loc`, so a merged
/// folder that moved 0 bytes is counted as skipped without misclassifying new empty/zero-byte
/// folders.
fn dest_existing_flags(s: &mut State, dest_loc: &Location, items: &[Entry]) -> Result<Vec<bool>, String> {
    if !items.iter().any(|e| e.is_dir) {
        return Ok(vec![false; items.len()]);
    }
    match dest_loc {
        Location::Local(dir) => Ok(items
            .iter()
            .map(|e| e.is_dir && (dir.join(&e.name).exists() || dir.join(crate::ops::windows_name(&e.name)).exists()))
            .collect()),
        Location::Server { .. } => {
            let names: HashSet<String> = list_pane(s, dest_loc.clone())?.into_iter().map(|e| e.name.to_lowercase()).collect();
            Ok(items.iter().map(|e| e.is_dir && names.contains(&e.name.to_lowercase())).collect())
        }
        _ => {
            let names: HashSet<String> = list_pane(s, dest_loc.clone())?.into_iter().map(|e| e.name).collect();
            Ok(items.iter().map(|e| e.is_dir && names.contains(&e.name)).collect())
        }
    }
}

#[derive(Clone, Copy)]
struct CopyOpts {
    transfers: Option<u8>,
    verbose: bool,
    progress: bool,
    err_tty: bool,
}

#[derive(Clone, Copy, Debug)]
struct ProgressSnap {
    done_bytes: u64,
    total_bytes: u64,
    all_sized: bool,
    items_done: usize,
    items_total: usize,
    speed_bps: f64,
    elapsed: Duration,
}

fn summarize_progress(rows: &[TrackedRow], speed_bps: f64, elapsed: Duration) -> ProgressSnap {
    let mut done_bytes = 0u64;
    let mut total_bytes = 0u64;
    let mut all_sized = true;
    let mut items_done = 0usize;
    for row in rows {
        let p = &row.progress;
        let stage = p.stage();
        if p.over() {
            items_done += 1;
        }
        if stage == Stage::Skipped {
            continue;
        }
        done_bytes = done_bytes.saturating_add(p.bytes.load(Ordering::Relaxed));
        total_bytes = total_bytes.saturating_add(p.total.load(Ordering::Relaxed));
        if !p.sized.load(Ordering::Relaxed) && !p.over() {
            all_sized = false;
        }
    }
    ProgressSnap { done_bytes, total_bytes, all_sized, items_done, items_total: rows.len(), speed_bps, elapsed }
}

/// Formats one live progress line for `-P` / `--progress`.
///
/// - When `total_bytes > 0`: `done / total`, `%` (or `-` while unsized), speed, ETA (only when
///   every row is `sized`, else `-`), elapsed.
/// - When `total_bytes == 0` and `done_bytes > 0` (unsized stream): bytes moved, speed, ETA `-`,
///   elapsed.
/// - When `total_bytes == 0` and `done_bytes == 0` (e.g. Drive server-side copies): items done /
///   items, elapsed, with no fake percentage.
fn format_progress_line(snap: &ProgressSnap) -> String {
    let elapsed = format_elapsed(snap.elapsed);
    let speed = if snap.speed_bps > 0.0 {
        format!("{}/s", format_size_exact(snap.speed_bps as u64))
    } else {
        "-".to_string()
    };
    if snap.total_bytes > 0 {
        let pair = crate::transfers::pair(snap.done_bytes, snap.total_bytes);
        let (percent, eta) = if snap.all_sized {
            let frac = (snap.done_bytes as f64 / snap.total_bytes as f64).min(1.0);
            let pct = format!("{}%", (frac * 100.0).floor() as u64);
            let eta = if snap.done_bytes >= snap.total_bytes {
                crate::transfers::hms(0.0)
            } else if snap.speed_bps > 0.0 {
                crate::transfers::hms(snap.total_bytes.saturating_sub(snap.done_bytes) as f64 / snap.speed_bps)
            } else {
                "-".to_string()
            };
            (pct, eta)
        } else {
            ("-".to_string(), "-".to_string())
        };
        return tr!("cli.progress_bytes", pair, percent, speed, eta, elapsed);
    }
    if snap.done_bytes > 0 {
        return tr!("cli.progress_unsized", size = format_size_exact(snap.done_bytes), speed, elapsed);
    }
    tr!("cli.progress_items", done = snap.items_done, items = tn!("common.items", snap.items_total), elapsed)
}

struct ProgressLine {
    enabled: bool,
    tty: bool,
    interval: Duration,
    last_draw: Option<Instant>,
    last_len: usize,
    shown_inline: bool,
}

impl ProgressLine {
    fn new(enabled: bool, tty: bool) -> ProgressLine {
        ProgressLine {
            enabled,
            tty,
            interval: if tty { Duration::from_millis(200) } else { Duration::from_secs(1) },
            last_draw: None,
            last_len: 0,
            shown_inline: false,
        }
    }

    fn clear(&mut self, err: &mut dyn Write) {
        if self.shown_inline {
            let _ = write!(err, "\r{}\r", " ".repeat(self.last_len));
            let _ = err.flush();
            self.shown_inline = false;
            self.last_len = 0;
        }
    }

    fn maybe_draw(&mut self, rows: &[TrackedRow], started: Instant, force: bool, err: &mut dyn Write) {
        if !self.enabled {
            return;
        }
        let now = Instant::now();
        let ready = match self.last_draw {
            Some(prev) => force || now.duration_since(prev) >= self.interval,
            None => {
                force
                    || now.duration_since(started) >= Duration::from_millis(200)
                    || rows.iter().any(|r| r.progress.sized.load(Ordering::Relaxed) || r.progress.bytes.load(Ordering::Relaxed) > 0)
            }
        };
        if !ready {
            return;
        }
        let done_now: u64 = rows
            .iter()
            .filter(|r| r.progress.stage() != Stage::Skipped)
            .map(|r| r.progress.bytes.load(Ordering::Relaxed))
            .sum();
        // The average since the start: uploads count their bytes in big jumps, so a speed over
        // the last redraw alone read 0 B/s for seconds while data flowed, then spiked. Unknown
        // ("-") for the first second, when one jump would read as a burst.
        let elapsed = now.duration_since(started);
        let secs = elapsed.as_secs_f64();
        let speed_bps = if secs >= 1.0 { done_now as f64 / secs } else { 0.0 };
        self.last_draw = Some(now);

        let snap = summarize_progress(rows, speed_bps, elapsed);
        let mut line = format_progress_line(&snap);
        if self.tty {
            // One row of an 80-column console at most: a longer line wraps, and `\r` would
            // only go back to its last row.
            if line.chars().count() > 79 {
                line = line.chars().take(79).collect();
            }
            let chars = line.chars().count();
            let pad = self.last_len.saturating_sub(chars);
            let _ = write!(err, "\r{line}{}", " ".repeat(pad));
            let _ = err.flush();
            self.last_len = chars;
            self.shown_inline = true;
        } else {
            let _ = writeln!(err, "{line}");
            let _ = err.flush();
        }
    }
}

/// Copies `source` into `dest` and returns the count of failed rows.
fn cmd_copy(s: &mut State, source: &str, dest: &str, opts: CopyOpts, err: &mut dyn Write) -> Result<usize, String> {
    if let Some(n) = opts.transfers {
        s.settings.uploads = n;
        s.settings.downloads = n;
        s.upload_slots.set_limit(usize::from(n));
        s.download_slots.set_limit(usize::from(n));
    }

    let (from_loc, items) = resolve_source(s, source)?;
    let dest_loc = ensure_folder(s, dest)?;
    if from_loc == dest_loc {
        return Err(t!("cli.same_source_and_dest").into());
    }

    let (transfers_used, connections) = concurrency_used(s, &from_loc, &dest_loc);
    let started = Instant::now();
    if items.is_empty() {
        write_stats(
            err,
            &CopyStats { bytes: 0, copied: 0, skipped: 0, errors: 0, elapsed: started.elapsed(), transfers: transfers_used, connections: connections.as_deref() },
        );
        return Ok(0);
    }

    let existed = dest_existing_flags(s, &dest_loc, &items)?;
    let before = s.transfers.len();
    s.status.clear();
    actions::transfer_to(s, ClipMode::Copy, from_loc, items.clone(), dest_loc);
    if s.transfers.len() == before {
        let msg = if s.status.is_empty() { t!("actions.cant_paste_here").into() } else { s.status.clone() };
        return Err(msg);
    }

    let mut rows: Vec<TrackedRow> = s.transfers[before..]
        .iter()
        .enumerate()
        .map(|(i, t)| TrackedRow {
            name: items.get(i).map_or_else(|| t.from.text.clone(), |e| e.name.clone()),
            is_dir: items.get(i).is_some_and(|e| e.is_dir),
            existed: existed.get(i).copied().unwrap_or(false),
            progress: t.progress.clone(),
            reported: false,
        })
        .collect();

    let mut tx = rune::Tx::default();
    let mut progress_line = ProgressLine::new(opts.progress, opts.err_tty);

    loop {
        crate::poll(s, started.elapsed().as_secs_f64(), &mut tx);
        // Never leave a conflict dialog unanswered (that would hang the worker).
        while let Some(Dialog::Conflict(prompt)) = &mut s.dialog {
            prompt.apply_all = true;
            actions::answer_conflict(s, Some(Choice::Skip));
        }
        for row in &mut rows {
            if !row.reported && row.progress.over() {
                row.reported = true;
                if row_will_print(row, opts.verbose) {
                    progress_line.clear(err);
                }
                report_row(row, opts.verbose, err);
            }
        }
        if rows.iter().all(|r| r.progress.over()) {
            break;
        }
        progress_line.maybe_draw(&rows, started, false, err);
        std::thread::sleep(Duration::from_millis(10));
    }

    if !opts.err_tty && progress_line.last_draw.is_none() {
        progress_line.maybe_draw(&rows, started, true, err);
    }
    progress_line.clear(err);

    let elapsed = started.elapsed();
    let (mut bytes, mut copied, mut skipped, mut errors) = (0u64, 0usize, 0usize, 0usize);
    for row in &rows {
        match row.progress.stage() {
            Stage::Done => {
                let moved = row.progress.bytes.load(Ordering::Relaxed);
                if row.is_dir && moved == 0 && row.existed {
                    skipped += 1;
                } else {
                    copied += 1;
                    bytes = bytes.saturating_add(moved);
                }
            }
            Stage::Skipped => skipped += 1,
            Stage::Failed | Stage::Cancelled | Stage::Waiting | Stage::Running => errors += 1,
        }
    }

    write_stats(err, &CopyStats { bytes, copied, skipped, errors, elapsed, transfers: transfers_used, connections: connections.as_deref() });
    Ok(errors)
}

fn row_will_print(row: &TrackedRow, verbose: bool) -> bool {
    match row.progress.stage() {
        Stage::Done | Stage::Skipped => verbose,
        Stage::Failed | Stage::Cancelled => true,
        Stage::Waiting | Stage::Running => false,
    }
}

fn report_row(row: &TrackedRow, verbose: bool, err: &mut dyn Write) {
    match row.progress.stage() {
        Stage::Done => {
            if verbose {
                let moved = row.progress.bytes.load(Ordering::Relaxed);
                if row.is_dir && moved == 0 && row.existed {
                    let _ = writeln!(err, "{}", tr!("cli.item_skipped", name = row.name));
                } else {
                    let _ = writeln!(err, "{}", tr!("cli.item_copied", name = row.name, size = format_size_exact(moved)));
                }
            }
        }
        Stage::Skipped => {
            if verbose {
                let _ = writeln!(err, "{}", tr!("cli.item_skipped", name = row.name));
            }
        }
        Stage::Failed | Stage::Cancelled => {
            let reason = row.progress.error();
            let _ = writeln!(err, "{}", tr!("cli.item_error", name = row.name, error = reason));
        }
        Stage::Waiting | Stage::Running => {}
    }
}

// ---------------------------------------------------------------------------------------------
// Tests

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use openexplorer_dropbox::fake::Fake as DropboxFake;
    use openexplorer_gdrive::store::StoredAccount;
    use openexplorer_remote::{Protocol, Server};
    use openexplorer_telegram::fake::Fake as TelegramFake;

    use super::*;

    fn s_vec(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    fn run_on(s: &mut State, args: &[&str]) -> (i32, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = match parse_args(&s_vec(args)) {
            Ok(cmd) => execute(s, cmd, &mut out, &mut err, false),
            Err(msg) => {
                let _ = writeln!(err, "{msg}");
                EXIT_USAGE
            }
        };
        (code, String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned())
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let dir = std::env::temp_dir().join(format!("oe-cli-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn clean_state() -> State {
        let mut s = init_state();
        s.accounts.clear();
        s.servers.list.clear();
        s
    }

    #[test]
    fn argument_and_spec_parsing() {
        assert!(handles(&s_vec(&["version"])));
        assert!(handles(&s_vec(&["--version"])));
        assert!(handles(&s_vec(&["-V"])));
        assert!(handles(&s_vec(&["listremotes"])));
        assert!(handles(&s_vec(&["lsf", "."])));
        assert!(handles(&s_vec(&["lsjson", "."])));
        assert!(handles(&s_vec(&["mkdir", "a"])));
        assert!(handles(&s_vec(&["copy", "a", "b"])));
        assert!(handles(&s_vec(&["help"])));
        assert!(!handles(&s_vec(&["--scene", "stress"])));
        assert!(!handles(&s_vec(&[])));

        assert_eq!(parse_spec(r"C:\Photos\2026"), PathSpec::Local(r"C:\Photos\2026"));
        assert_eq!(parse_spec("C:/Photos"), PathSpec::Local("C:/Photos"));
        assert_eq!(parse_spec("C:"), PathSpec::Local("C:"));
        assert_eq!(parse_spec("./local/dir"), PathSpec::Local("./local/dir"));
        assert_eq!(parse_spec("/tmp/a:b"), PathSpec::Local("/tmp/a:b"));
        assert_eq!(
            parse_spec("gdrive-ana@gmail.com:Photos/2026"),
            PathSpec::Remote { name: "gdrive-ana@gmail.com", path: "Photos/2026" }
        );
        assert_eq!(parse_spec("NAS:"), PathSpec::Remote { name: "NAS", path: "" });
        assert_eq!(
            parse_spec("My Server:docs/file.txt"),
            PathSpec::Remote { name: "My Server", path: "docs/file.txt" }
        );

        assert_eq!(parse_args(&s_vec(&["listremotes", "--long"])), Ok(Command::ListRemotes { long: true }));
        assert_eq!(
            parse_args(&s_vec(&["lsf", "NAS:docs", "--dirs-only"])),
            Ok(Command::Lsf { path: "NAS:docs".into(), filter: Filter::DirsOnly })
        );
        assert_eq!(
            parse_args(&s_vec(&["copy", "a", "b", "--transfers", "4", "-v"])),
            Ok(Command::Copy { source: "a".into(), dest: "b".into(), transfers: Some(4), verbose: true, progress: false })
        );
        assert_eq!(
            parse_args(&s_vec(&["copy", "a", "b", "--transfers=2", "-P"])),
            Ok(Command::Copy { source: "a".into(), dest: "b".into(), transfers: Some(2), verbose: false, progress: true })
        );
        assert_eq!(
            parse_args(&s_vec(&["copy", "--progress", "a", "b"])),
            Ok(Command::Copy { source: "a".into(), dest: "b".into(), transfers: None, verbose: false, progress: true })
        );

        // Usage errors.
        assert!(parse_args(&s_vec(&["lsf", "a", "--dirs-only", "--files-only"])).is_err());
        assert!(parse_args(&s_vec(&["copy", "a", "b", "--transfers", "0"])).is_err());
        assert!(parse_args(&s_vec(&["copy", "a", "b", "--transfers", "99"])).is_err());
        assert!(parse_args(&s_vec(&["copy", "a", "b", "--bad-flag"])).is_err());
        assert!(parse_args(&s_vec(&["copy", "only-one"])).is_err());
        assert!(parse_args(&s_vec(&["lsjson"])).is_err());
        assert!(parse_args(&s_vec(&["mkdir"])).is_err());
        let ver_err = parse_args(&s_vec(&["--version", "extra"])).unwrap_err();
        assert!(ver_err.contains("openexplorer version --help"), "{ver_err}");
    }

    #[test]
    fn progress_line_formatting_for_sized_unsized_and_zero_byte_cases() {
        // Sized: bytes done/total, %, speed, ETA and elapsed.
        let mib = 1024 * 1024;
        let sized = format_progress_line(&ProgressSnap {
            done_bytes: 50 * mib,
            total_bytes: 200 * mib,
            all_sized: true,
            items_done: 1,
            items_total: 4,
            speed_bps: (10 * mib) as f64,
            elapsed: Duration::from_secs(5),
        });
        assert!(sized.contains("50,00 / 200,00 MB") && sized.contains("(25%)"), "{sized}");
        assert!(sized.contains("10,00 MB/s") && sized.contains("0h 0m 15s") && sized.contains("5.00s"), "{sized}");

        // Unsized with partial total: no fake % and ETA is "-".
        let unsized_partial = format_progress_line(&ProgressSnap {
            done_bytes: 50 * mib,
            total_bytes: 200 * mib,
            all_sized: false,
            items_done: 0,
            items_total: 4,
            speed_bps: (10 * mib) as f64,
            elapsed: Duration::from_secs(5),
        });
        assert!(unsized_partial.contains("50,00 / 200,00 MB") && unsized_partial.contains("(-)"), "{unsized_partial}");
        assert!(unsized_partial.contains("restante -") && !unsized_partial.contains('%'), "{unsized_partial}");

        // Unsized stream with total == 0 and bytes > 0: bytes moved, speed, ETA "-".
        let unsized_stream = format_progress_line(&ProgressSnap {
            done_bytes: 12 * mib,
            total_bytes: 0,
            all_sized: false,
            items_done: 0,
            items_total: 2,
            speed_bps: (4 * mib) as f64,
            elapsed: Duration::from_secs(3),
        });
        assert!(unsized_stream.contains("12,00 MB") && unsized_stream.contains("4,00 MB/s") && unsized_stream.contains("restante -"), "{unsized_stream}");
        assert!(!unsized_stream.contains('%'), "{unsized_stream}");

        // 0-byte / Drive server-side copy: items done / items, no fake %.
        let drive_like = format_progress_line(&ProgressSnap {
            done_bytes: 0,
            total_bytes: 0,
            all_sized: false,
            items_done: 2,
            items_total: 5,
            speed_bps: 0.0,
            elapsed: Duration::from_secs(3),
        });
        assert!(drive_like.contains("2 / 5 itens") && drive_like.contains("3.00s"), "{drive_like}");
        assert!(!drive_like.contains('%'), "{drive_like}");
    }

    #[test]
    fn duplicate_remote_name_is_refused() {
        let mut s = clean_state();
        s.accounts.push(StoredAccount { email: "ana@gmail.com".into(), name: "Ana".into(), client_id: String::new() });
        let sv1 = Server {
            id: "s1".into(),
            name: "NAS".into(),
            protocol: Protocol::Dav,
            brand: None,
            host: "10.0.0.1".into(),
            port: 80,
            user: String::new(),
            root: "/".into(),
            key: None,
            host_key: None,
            cert: None,
            connections: 4,
            implicit: false,
        };
        let sv2 = Server { id: "s2".into(), host: "10.0.0.2".into(), ..sv1.clone() };
        s.servers.list = vec![sv1, sv2, Server::dropbox("ana@db.test")];

        let (code, out, _) = run_on(&mut s, &["listremotes", "--long"]);
        assert_eq!(code, EXIT_OK);
        assert!(out.contains("gdrive-ana@gmail.com:"));
        assert!(out.contains("Google Drive"));
        assert!(out.contains("dropbox-ana@db.test:"));
        assert!(out.contains("Dropbox"));

        let err = find_remote(&s, "NAS").unwrap_err();
        assert!(err.contains("NAS") && err.contains('2'), "unexpected error: {err}");

        let (code, _, stderr) = run_on(&mut s, &["lsf", "NAS:"]);
        assert_eq!(code, EXIT_ERR);
        assert!(stderr.contains("NAS"), "{stderr}");
    }

    fn assert_counts(err: &str, copied: usize, skipped: usize, errors: usize) {
        let expected = tr!("cli.stats_counts", copied, skipped, errors);
        assert!(err.lines().any(|l| l == expected), "expected line {expected:?} in:\n{err}");
    }

    #[cfg(windows)]
    fn mark_hidden(path: &Path) {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let ok = unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
        assert_ne!(ok, 0, "SetFileAttributesW failed for {}", path.display());
    }

    #[test]
    fn hidden_and_dot_files_are_listed_and_copied() {
        let tmp = TempDir::new("hidden");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join(".env"), b"KEY=1").unwrap();
        std::fs::write(src.join("visible.txt"), b"hello").unwrap();
        let hidden_file = src.join("secret.txt");
        std::fs::write(&hidden_file, b"hidden").unwrap();
        #[cfg(windows)]
        mark_hidden(&hidden_file);

        let mut s = clean_state();

        let (code, out, err) = run_on(&mut s, &["lsf", &src.display().to_string()]);
        assert_eq!(code, EXIT_OK, "{err}");
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines.contains(&".env"), "lsf missed .env: {out}");
        assert!(lines.contains(&"secret.txt"), "lsf missed hidden file: {out}");
        assert!(lines.contains(&"visible.txt"), "lsf missed visible file: {out}");

        let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &dst.display().to_string(), "-v"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(dst.join(".env")).unwrap(), b"KEY=1");
        assert_eq!(std::fs::read(dst.join("secret.txt")).unwrap(), b"hidden");
        assert_eq!(std::fs::read(dst.join("visible.txt")).unwrap(), b"hello");
        assert_counts(&err, 3, 0, 0);
    }

    #[test]
    fn new_empty_and_zero_byte_folders_count_as_copied_alongside_conflict() {
        let tmp = TempDir::new("zero-dirs");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        std::fs::create_dir_all(src.join("empty_dir")).unwrap();
        std::fs::create_dir_all(src.join("zero_dir")).unwrap();
        std::fs::write(src.join("zero_dir/z1.txt"), b"").unwrap();
        std::fs::write(src.join("zero_dir/z2.txt"), b"").unwrap();
        std::fs::write(src.join("conflict.txt"), b"incoming").unwrap();

        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("conflict.txt"), b"keep").unwrap();

        let mut s = clean_state();
        let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &dst.display().to_string(), "-v"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(dst.join("conflict.txt")).unwrap(), b"keep");
        assert!(dst.join("empty_dir").is_dir());
        assert_eq!(std::fs::read(dst.join("zero_dir/z1.txt")).unwrap(), b"");
        assert_eq!(std::fs::read(dst.join("zero_dir/z2.txt")).unwrap(), b"");
        assert_counts(&err, 2, 1, 0);
    }

    #[test]
    fn local_lsf_lsjson_mkdir_copy_and_skip_on_second_run() {
        let tmp = TempDir::new("local");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        let made = tmp.path().join("nested/created");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("alpha.txt"), b"hello world").unwrap();
        std::fs::write(src.join("sub/beta.bin"), vec![b'B'; 4096]).unwrap();

        let mut s = clean_state();

        // mkdir (creates nested folders, idempotent).
        let (code, _, err) = run_on(&mut s, &["mkdir", &made.display().to_string()]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(made.is_dir());
        let (code, _, err) = run_on(&mut s, &["mkdir", &made.display().to_string()]);
        assert_eq!(code, EXIT_OK, "{err}");

        // lsf with filters.
        let (code, out, err) = run_on(&mut s, &["lsf", &src.display().to_string()]);
        assert_eq!(code, EXIT_OK, "{err}");
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines.contains(&"sub/") && lines.contains(&"alpha.txt"), "{out}");

        let (code, out, _) = run_on(&mut s, &["lsf", &src.display().to_string(), "--dirs-only"]);
        assert_eq!(code, EXIT_OK);
        assert_eq!(out.lines().collect::<Vec<_>>(), vec!["sub/"]);

        let (code, out, _) = run_on(&mut s, &["lsf", &src.display().to_string(), "--files-only"]);
        assert_eq!(code, EXIT_OK);
        assert_eq!(out.lines().collect::<Vec<_>>(), vec!["alpha.txt"]);

        // lsjson schema.
        let (code, out, err) = run_on(&mut s, &["lsjson", &src.display().to_string()]);
        assert_eq!(code, EXIT_OK, "{err}");
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        let arr = parsed.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        let alpha = arr.iter().find(|v| v["Name"] == "alpha.txt").unwrap();
        assert_eq!(alpha["Path"], "alpha.txt");
        assert_eq!(alpha["Size"], 11);
        assert_eq!(alpha["IsDir"], false);
        assert!(alpha["ModTime"].as_str().unwrap().ends_with('Z'));
        let sub = arr.iter().find(|v| v["Name"] == "sub").unwrap();
        assert_eq!(sub["Size"], -1);
        assert_eq!(sub["IsDir"], true);

        // First copy: creates missing dst and copies contents.
        let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &dst.display().to_string(), "-v"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(dst.join("alpha.txt")).unwrap(), b"hello world");
        assert_eq!(std::fs::read(dst.join("sub/beta.bin")).unwrap(), vec![b'B'; 4096]);
        assert_counts(&err, 2, 0, 0);

        // Second copy into the same folder: skips all existing items and reports it.
        std::fs::write(dst.join("alpha.txt"), b"original").unwrap();
        let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &dst.display().to_string(), "-v"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(dst.join("alpha.txt")).unwrap(), b"original", "existing file must stay untouched");
        assert!(err.contains("0 B"), "second copy must move 0 B: {err}");
        assert_counts(&err, 0, 2, 0);

        // Single-file copy into a missing destination folder.
        let single_dst = tmp.path().join("single_dst");
        let (code, _, err) = run_on(&mut s, &["copy", &src.join("alpha.txt").display().to_string(), &single_dst.display().to_string()]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(single_dst.join("alpha.txt")).unwrap(), b"hello world");
        assert_counts(&err, 1, 0, 0);
    }

    #[test]
    fn dropbox_fake_upload_list_skip_and_download() {
        let fake = DropboxFake::start();
        let email = "cli-roundtrip@cli.teste";
        openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
        let server = Server::dropbox(email);
        let mut s = clean_state();
        s.servers.list = vec![server];

        let tmp = TempDir::new("dropbox");
        let src = tmp.path().join("up");
        let down = tmp.path().join("down");
        std::fs::create_dir_all(src.join("nested")).unwrap();
        std::fs::write(src.join("one.txt"), b"dropbox payload").unwrap();
        std::fs::write(src.join("nested/two.txt"), b"second file").unwrap();

        let remote_dir = format!("dropbox-{email}:Backup/Run1");
        let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &remote_dir, "--transfers", "2", "-v"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(fake.has("/Backup/Run1/one.txt"));
        assert!(fake.has("/Backup/Run1/nested/two.txt"));
        assert_counts(&err, 2, 0, 0);

        // Listing the uploaded remote folder.
        let (code, out, err) = run_on(&mut s, &["lsf", &remote_dir]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains("one.txt") && out.contains("nested/"), "{out}");

        // Second upload skips existing files.
        let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &remote_dir]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(err.contains("0 B"), "{err}");
        assert_counts(&err, 0, 2, 0);

        // Download back to a local folder.
        let (code, _, err) = run_on(&mut s, &["copy", &remote_dir, &down.display().to_string(), "--transfers", "2"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(down.join("one.txt")).unwrap(), b"dropbox payload");
        assert_eq!(std::fs::read(down.join("nested/two.txt")).unwrap(), b"second file");
        assert_counts(&err, 2, 0, 0);
    }

    #[test]
    fn telegram_fake_upload_list_skip_and_download() {
        let fake = Arc::new(TelegramFake::new());
        let id = 7101;
        openexplorer_telegram::open::adopt(id, Arc::new(openexplorer_telegram::Account::open(id, "CliTG", Box::new(fake.clone()), None)));
        let server = Server::telegram(id, "CliTG");
        let mut s = clean_state();
        s.servers.list = vec![server];

        let tmp = TempDir::new("telegram");
        let src = tmp.path().join("up");
        let down = tmp.path().join("down");
        std::fs::create_dir_all(src.join("docs")).unwrap();
        std::fs::write(src.join("hello.txt"), b"telegram payload").unwrap();
        std::fs::write(src.join("docs/note.txt"), b"nested telegram").unwrap();

        let remote_dir = "telegram-CliTG:Archive";
        let (code, _, err) = run_on(&mut s, &["mkdir", remote_dir]);
        assert_eq!(code, EXIT_OK, "{err}");

        let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), remote_dir, "--transfers", "2", "-v"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_counts(&err, 2, 0, 0);

        let (code, out, err) = run_on(&mut s, &["lsf", remote_dir]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains("hello.txt") && out.contains("docs/"), "{out}");

        // Second upload skips existing files.
        let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), remote_dir]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(err.contains("0 B"), "{err}");
        assert_counts(&err, 0, 2, 0);

        // Download back to a local folder.
        let (code, _, err) = run_on(&mut s, &["copy", remote_dir, &down.display().to_string(), "--transfers", "2"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(down.join("hello.txt")).unwrap(), b"telegram payload");
        assert_eq!(std::fs::read(down.join("docs/note.txt")).unwrap(), b"nested telegram");
        assert_counts(&err, 2, 0, 0);
    }

    /// End-to-end CLI test against a local `rclone serve webdav` instance.
    /// Run with: `mbx test -p openexplorer -- --ignored cli::tests::webdav_rclone_cli_roundtrip`
    #[test]
    #[ignore]
    fn webdav_rclone_cli_roundtrip() {
        let tmp = TempDir::new("rclone-webdav");
        let served = tmp.path().join("served");
        let src = tmp.path().join("src");
        let down = tmp.path().join("down");
        std::fs::create_dir_all(&served).unwrap();
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("file.bin"), vec![b'X'; 512 * 1024]).unwrap();
        std::fs::write(src.join("sub/info.txt"), b"webdav ok").unwrap();

        let port: u16 = 28591;
        let child = std::process::Command::new("rclone")
            .args([
                "serve",
                "webdav",
                &served.display().to_string(),
                "--addr",
                &format!("127.0.0.1:{port}"),
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("rclone on PATH");
        struct Kill(std::process::Child);
        impl Drop for Kill {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut guard = Kill(child);
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            if let Ok(Some(status)) = guard.0.try_wait() {
                panic!("rclone serve webdav exited early with {status}");
            }
            assert!(Instant::now() < deadline, "rclone serve webdav did not listen on 127.0.0.1:{port} within 10s");
            std::thread::sleep(Duration::from_millis(100));
        }

        let server = Server {
            id: "cli-webdav-test".into(),
            name: "LocalDAV".into(),
            protocol: Protocol::Dav,
            brand: None,
            host: "127.0.0.1".into(),
            port,
            user: String::new(),
            root: "/".into(),
            key: None,
            host_key: None,
            cert: None,
            connections: 4,
            implicit: false,
        };
        let mut s = clean_state();
        s.servers.list = vec![server];

        let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), "LocalDAV:Upload", "--transfers", "2", "-v"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(served.join("Upload/file.bin").is_file());
        assert_eq!(std::fs::read(served.join("Upload/sub/info.txt")).unwrap(), b"webdav ok");
        assert_counts(&err, 2, 0, 0);

        let (code, out, err) = run_on(&mut s, &["lsjson", "LocalDAV:Upload"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let arr: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(arr.as_array().unwrap().len(), 2);

        let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), "LocalDAV:Upload"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(err.contains("0 B"), "{err}");
        assert_counts(&err, 0, 2, 0);

        let (code, _, err) = run_on(&mut s, &["copy", "LocalDAV:Upload", &down.display().to_string(), "--transfers", "2"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(down.join("file.bin")).unwrap().len(), 512 * 1024);
        assert_eq!(std::fs::read(down.join("sub/info.txt")).unwrap(), b"webdav ok");
        assert_counts(&err, 2, 0, 0);
    }
}
