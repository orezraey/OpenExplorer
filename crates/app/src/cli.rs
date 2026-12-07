//! Command-line mode modeled on rclone: `version`, `listremotes`, `lsf`, `lsjson`, `lsd`, `ls`,
//! `lsl`, `size`, `about`, `check`, `speedtest`, `mkdir`, `copy`, `copyto`, `move`, `moveto`,
//! `sync`, `deletefile`, `purge` and `help`, operating on the accounts and servers already
//! connected in Open Explorer without opening a window. `settings.json`, `history.json` and
//! `syncs.json` are never written; the cloud crates keep their usual caches.

use std::collections::{HashMap, HashSet};
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use openexplorer_gdrive::{Drive, View};
use openexplorer_i18n::{t, tn, tr};
use openexplorer_remote::{Brand, Protocol, Server};
use rand::rngs::SmallRng;
use rand::{Rng, SeedableRng};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::actions::{self, ClipMode, Dialog};
use crate::address::{self, Reached, Root, Target, Way};
use crate::conflict::Choice;
use crate::model::{Entry, Location, NAME_SLASH, Space, format_size_exact, typed};
use crate::ops::{Progress, Stage};
use crate::settings::MAX_AT_ONCE;
use crate::sync::{self, FolderPair, RowStatus, SyncAction, SyncFilter, SyncLocation, SyncMode, SyncOptions, SyncPhase};
use crate::{State, servers};

const EXIT_OK: i32 = 0;
const EXIT_ERR: i32 = 1;
const EXIT_USAGE: i32 = 2;

/// Whether `args` invokes the rclone-style CLI rather than the GUI or another startup mode.
pub fn handles(args: &[String]) -> bool {
    matches!(
        args.first().map(String::as_str),
        Some(
            "version"
                | "--version"
                | "-V"
                | "listremotes"
                | "lsf"
                | "lsjson"
                | "lsd"
                | "ls"
                | "lsl"
                | "size"
                | "about"
                | "check"
                | "speedtest"
                | "mkdir"
                | "copy"
                | "copyto"
                | "move"
                | "moveto"
                | "sync"
                | "deletefile"
                | "purge"
                | "help"
                | "--help"
                | "-h"
        )
    )
}

/// Exit code of a command Ctrl+C stopped, as shells give it.
const EXIT_INTERRUPTED: i32 = 130;

/// Set by Ctrl+C (or the console closing, SIGTERM, SIGHUP) while a copy or a sync can stop
/// cleanly: they are cancelled through Cancelar's own path, which takes a half-copied file
/// away, where ending the process at once would leave it under its real name.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Whether a copy or a sync is running that stops cleanly on [`INTERRUPTED`]. Otherwise Ctrl+C
/// ends the process at once, as it always did, and so does a second one.
static STOPPABLE: AtomicBool = AtomicBool::new(false);

/// What Ctrl+C does now: `true` when a running copy will stop cleanly, `false` to end at once.
fn interrupt() -> bool {
    STOPPABLE.load(Ordering::SeqCst) && !INTERRUPTED.swap(true, Ordering::SeqCst)
}

/// Hears Ctrl+C, the console closing, SIGTERM and SIGHUP (see [`INTERRUPTED`]).
#[cfg(windows)]
fn hear_interrupts() {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler};
    unsafe extern "system" fn heard(event: u32) -> windows_sys::core::BOOL {
        if !matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT) {
            return 0;
        }
        if !interrupt() {
            // At once, as Ctrl+C always ended it: `exit` from this thread can wait on locks the
            // command's own threads hold.
            use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
            // SAFETY: ends this process.
            unsafe { TerminateProcess(GetCurrentProcess(), EXIT_INTERRUPTED as u32) };
        }
        if event == CTRL_CLOSE_EVENT {
            // Windows ends the process when this returns, and gives it five seconds at most.
            std::thread::sleep(Duration::from_millis(4500));
        }
        1
    }
    // SAFETY: a handler with the signature Windows calls, for the whole process.
    unsafe { SetConsoleCtrlHandler(Some(heard), 1) };
}

/// The signal that stopped a copy, raised again at the end so the shell sees the command
/// killed by it (a loop around it stops too), as it would without this handler.
#[cfg(unix)]
static HEARD_SIGNAL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

#[cfg(unix)]
fn hear_interrupts() {
    extern "C" fn heard(signal: libc::c_int) {
        if interrupt() {
            HEARD_SIGNAL.store(signal, Ordering::SeqCst);
        } else {
            // At once, by the signal's own default action. SAFETY: all three calls are
            // async-signal-safe; the signal is blocked while its handler runs, hence the unblock.
            unsafe {
                libc::signal(signal, libc::SIG_DFL);
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, signal);
                libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
                libc::raise(signal);
                libc::_exit(128 + signal);
            }
        }
    }
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only touches atomics or ends the process. A signal the parent
        // set to be ignored (`nohup`, a background job) stays ignored.
        unsafe {
            if libc::signal(signal, heard as *const () as libc::sighandler_t) == libc::SIG_IGN {
                libc::signal(signal, libc::SIG_IGN);
            }
        }
    }
}

/// Ends the process by the signal that stopped it, if one did (see [`HEARD_SIGNAL`]).
#[cfg(unix)]
fn raise_heard_signal() {
    let signal = HEARD_SIGNAL.load(Ordering::SeqCst);
    if signal != 0 {
        let _ = std::io::stdout().flush();
        // SAFETY: restores the default action and raises the signal on this thread.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
    }
}

/// Runs the CLI command in `args` and returns its exit code (0 ok, 1 error, 2 usage, 130
/// stopped by Ctrl+C on Windows; on Linux and macOS the process ends by the signal instead).
pub fn run(args: &[String]) -> i32 {
    #[cfg(windows)]
    openexplorer_index::cli::attach_parent_console();

    if !cfg!(test) {
        openexplorer_i18n::set_locale(openexplorer_i18n::system_locale());
        hear_interrupts();
    }
    let code = run_command(args);
    if INTERRUPTED.load(Ordering::SeqCst) {
        let _ = writeln!(std::io::stderr(), "{}", t!("cli.interrupted"));
        #[cfg(unix)]
        raise_heard_signal();
        return EXIT_INTERRUPTED;
    }
    code
}

fn run_command(args: &[String]) -> i32 {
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
    Lsd,
    Ls,
    Lsl,
    Size,
    About,
    Check,
    Speedtest,
    Mkdir,
    Copy,
    CopyTo,
    Move,
    MoveTo,
    Sync,
    DeleteFile,
    Purge,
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
    Lsf { path: String, filter: Filter, recursive: bool, max_depth: Option<usize> },
    LsJson { path: String, recursive: bool, max_depth: Option<usize> },
    Lsd { path: String, recursive: bool, max_depth: Option<usize> },
    Ls { path: String, max_depth: Option<usize> },
    Lsl { path: String, max_depth: Option<usize> },
    Size { path: String, json: bool },
    About { remote: String, json: bool },
    Check { source: String, dest: String, one_way: bool },
    Speedtest { target: String, size: u64, files: usize, transfers: Option<u8>, json: bool },
    Mkdir { path: String },
    Copy { source: String, dest: String, transfers: Option<u8>, verbose: bool, progress: bool, update: bool, json: bool },
    CopyTo { source: String, dest: String, transfers: Option<u8>, verbose: bool, progress: bool, update: bool, json: bool },
    Move { source: String, dest: String, transfers: Option<u8>, verbose: bool, progress: bool, update: bool, dry_run: bool, json: bool },
    MoveTo { source: String, dest: String, transfers: Option<u8>, verbose: bool, progress: bool, update: bool, dry_run: bool, json: bool },
    Sync { source: String, dest: String, dry_run: bool, update: bool, permanent: bool, json: bool },
    DeleteFile { path: String, dry_run: bool, permanent: bool },
    Purge { path: String, dry_run: bool, permanent: bool },
}

fn help_flag(arg: &str) -> bool {
    matches!(arg, "--help" | "-h")
}

fn err_missing_arg(command: &str) -> String {
    err_missing_arg_with(command, &cli_name())
}

fn err_missing_arg_with(command: &str, name: &str) -> String {
    tr!("cli.missing_argument", command, name)
}

fn err_too_many_args(command: &str) -> String {
    err_too_many_args_with(command, &cli_name())
}

fn err_too_many_args_with(command: &str, name: &str) -> String {
    tr!("cli.too_many_arguments", command, name)
}

fn err_unknown_remote_with(remote: &str, name: &str) -> String {
    tr!("cli.unknown_remote", remote, name)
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
                    err_too_many_args("version")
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
                    err_too_many_args("version")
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
                Some("lsd") => HelpTopic::Lsd,
                Some("ls") => HelpTopic::Ls,
                Some("lsl") => HelpTopic::Lsl,
                Some("size") => HelpTopic::Size,
                Some("about") => HelpTopic::About,
                Some("check") => HelpTopic::Check,
                Some("speedtest") => HelpTopic::Speedtest,
                Some("mkdir") => HelpTopic::Mkdir,
                Some("copy") => HelpTopic::Copy,
                Some("copyto") => HelpTopic::CopyTo,
                Some("move") => HelpTopic::Move,
                Some("moveto") => HelpTopic::MoveTo,
                Some("sync") => HelpTopic::Sync,
                Some("deletefile") => HelpTopic::DeleteFile,
                Some("purge") => HelpTopic::Purge,
                Some("help") => HelpTopic::Main,
                Some(other) => return Err(tr!("cli.unknown_command", command = other)),
            };
            if rest.len() > 1 {
                return Err(err_too_many_args("help"));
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
                    _ => return Err(err_too_many_args("listremotes")),
                }
            }
            Ok(Command::ListRemotes { long })
        }
        "lsf" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::Lsf));
            }
            let l = parse_list_args("lsf", true, true, rest)?;
            Ok(Command::Lsf { path: l.path, filter: l.filter, recursive: l.recursive, max_depth: l.max_depth })
        }
        "lsjson" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::LsJson));
            }
            let l = parse_list_args("lsjson", false, true, rest)?;
            Ok(Command::LsJson { path: l.path, recursive: l.recursive, max_depth: l.max_depth })
        }
        "lsd" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::Lsd));
            }
            let l = parse_list_args("lsd", false, true, rest)?;
            Ok(Command::Lsd { path: l.path, recursive: l.recursive, max_depth: l.max_depth })
        }
        "ls" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::Ls));
            }
            let l = parse_list_args("ls", false, false, rest)?;
            Ok(Command::Ls { path: l.path, max_depth: l.max_depth })
        }
        "lsl" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::Lsl));
            }
            let l = parse_list_args("lsl", false, false, rest)?;
            Ok(Command::Lsl { path: l.path, max_depth: l.max_depth })
        }
        "size" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::Size));
            }
            let (path, json) = parse_single_path_json("size", rest)?;
            Ok(Command::Size { path, json })
        }
        "about" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::About));
            }
            let (remote, json) = parse_single_path_json("about", rest)?;
            Ok(Command::About { remote, json })
        }
        "check" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::Check));
            }
            let (source, dest, one_way) = parse_check_args(rest)?;
            Ok(Command::Check { source, dest, one_way })
        }
        "speedtest" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::Speedtest));
            }
            parse_speedtest_args(rest)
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
            let t = parse_transfer_args("copy", false, rest)?;
            Ok(Command::Copy { source: t.source, dest: t.dest, transfers: t.transfers, verbose: t.verbose, progress: t.progress, update: t.update, json: t.json })
        }
        "copyto" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::CopyTo));
            }
            let t = parse_transfer_args("copyto", false, rest)?;
            Ok(Command::CopyTo { source: t.source, dest: t.dest, transfers: t.transfers, verbose: t.verbose, progress: t.progress, update: t.update, json: t.json })
        }
        "move" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::Move));
            }
            let t = parse_transfer_args("move", true, rest)?;
            Ok(Command::Move {
                source: t.source,
                dest: t.dest,
                transfers: t.transfers,
                verbose: t.verbose,
                progress: t.progress,
                update: t.update,
                dry_run: t.dry_run,
                json: t.json,
            })
        }
        "moveto" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::MoveTo));
            }
            let t = parse_transfer_args("moveto", true, rest)?;
            Ok(Command::MoveTo {
                source: t.source,
                dest: t.dest,
                transfers: t.transfers,
                verbose: t.verbose,
                progress: t.progress,
                update: t.update,
                dry_run: t.dry_run,
                json: t.json,
            })
        }
        "sync" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::Sync));
            }
            parse_sync_args(rest)
        }
        "deletefile" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::DeleteFile));
            }
            let (path, dry_run, permanent) = parse_delete_args("deletefile", rest)?;
            Ok(Command::DeleteFile { path, dry_run, permanent })
        }
        "purge" => {
            if rest.iter().any(|a| help_flag(a)) {
                return Ok(Command::Help(HelpTopic::Purge));
            }
            let (path, dry_run, permanent) = parse_delete_args("purge", rest)?;
            Ok(Command::Purge { path, dry_run, permanent })
        }
        other => Err(tr!("cli.unknown_command", command = other)),
    }
}

struct ParsedList {
    path: String,
    filter: Filter,
    recursive: bool,
    max_depth: Option<usize>,
}

fn parse_max_depth(raw: &str) -> Result<usize, String> {
    match raw.parse::<usize>() {
        Ok(n) if n >= 1 => Ok(n),
        _ => Err(tr!("cli.invalid_max_depth", value = raw)),
    }
}

fn parse_list_args(command: &str, allow_filters: bool, allow_recursive: bool, rest: &[String]) -> Result<ParsedList, String> {
    let mut dirs_only = false;
    let mut files_only = false;
    let mut recursive = false;
    let mut max_depth: Option<usize> = None;
    let mut path: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        if allow_filters && arg == "--dirs-only" {
            dirs_only = true;
            i += 1;
        } else if allow_filters && arg == "--files-only" {
            files_only = true;
            i += 1;
        } else if allow_recursive && (arg == "-R" || arg == "--recursive") {
            recursive = true;
            i += 1;
        } else if arg == "--max-depth" {
            let Some(val) = rest.get(i + 1) else {
                return Err(t!("cli.missing_max_depth_value").into());
            };
            max_depth = Some(parse_max_depth(val)?);
            i += 2;
        } else if let Some(val) = arg.strip_prefix("--max-depth=") {
            max_depth = Some(parse_max_depth(val)?);
            i += 1;
        } else if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        } else if path.is_some() {
            return Err(err_too_many_args(command));
        } else {
            path = Some(rest[i].clone());
            i += 1;
        }
    }
    if dirs_only && files_only {
        return Err(t!("cli.dirs_and_files_only").into());
    }
    let path = path.ok_or_else(|| err_missing_arg(command))?;
    let filter = if dirs_only {
        Filter::DirsOnly
    } else if files_only {
        Filter::FilesOnly
    } else {
        Filter::All
    };
    Ok(ParsedList { path, filter, recursive, max_depth })
}

fn parse_single_path_json(command: &str, rest: &[String]) -> Result<(String, bool), String> {
    let mut path: Option<String> = None;
    let mut json = false;
    for arg in rest {
        if arg == "--json" {
            json = true;
        } else if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        } else if path.is_some() {
            return Err(err_too_many_args(command));
        } else {
            path = Some(arg.clone());
        }
    }
    let path = path.ok_or_else(|| err_missing_arg(command))?;
    Ok((path, json))
}

fn parse_check_args(rest: &[String]) -> Result<(String, String, bool), String> {
    let mut positional: Vec<String> = Vec::new();
    let mut one_way = false;
    for arg in rest {
        if arg == "--one-way" {
            one_way = true;
        } else if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        } else {
            positional.push(arg.clone());
        }
    }
    match positional.len() {
        0 | 1 => Err(err_missing_arg("check")),
        2 => Ok((positional.remove(0), positional.remove(0), one_way)),
        _ => Err(err_too_many_args("check")),
    }
}

const DEFAULT_SPEEDTEST_SIZE: u64 = 100 * 1024 * 1024;

fn parse_byte_size(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(tr!("cli.invalid_size", value = raw));
    }
    let split = trimmed.find(|c: char| !c.is_ascii_digit()).unwrap_or(trimmed.len());
    let (num_str, unit) = trimmed.split_at(split);
    let n: u64 = num_str.parse().map_err(|_| tr!("cli.invalid_size", value = raw))?;
    if n == 0 {
        return Err(tr!("cli.invalid_size", value = raw));
    }
    let mult: u64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        _ => return Err(tr!("cli.invalid_size", value = raw)),
    };
    n.checked_mul(mult).ok_or_else(|| tr!("cli.invalid_size", value = raw))
}

fn parse_positive_usize(raw: &str, err_fn: impl FnOnce() -> String) -> Result<usize, String> {
    match raw.parse::<usize>() {
        Ok(n) if n >= 1 => Ok(n),
        _ => Err(err_fn()),
    }
}

fn parse_speedtest_args(rest: &[String]) -> Result<Command, String> {
    let mut target: Option<String> = None;
    let mut size = DEFAULT_SPEEDTEST_SIZE;
    let mut files = 1usize;
    let mut transfers: Option<u8> = None;
    let mut json = false;
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        if arg == "--json" {
            json = true;
            i += 1;
        } else if arg == "--size" {
            let Some(val) = rest.get(i + 1) else {
                return Err(t!("cli.missing_size_value").into());
            };
            size = parse_byte_size(val)?;
            i += 2;
        } else if let Some(val) = arg.strip_prefix("--size=") {
            size = parse_byte_size(val)?;
            i += 1;
        } else if arg == "--files" {
            let Some(val) = rest.get(i + 1) else {
                return Err(t!("cli.missing_files_value").into());
            };
            files = parse_positive_usize(val, || tr!("cli.invalid_files", value = val))?;
            i += 2;
        } else if let Some(val) = arg.strip_prefix("--files=") {
            files = parse_positive_usize(val, || tr!("cli.invalid_files", value = val))?;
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
        } else if target.is_some() {
            return Err(err_too_many_args("speedtest"));
        } else {
            target = Some(rest[i].clone());
            i += 1;
        }
    }
    let target = target.ok_or_else(|| err_missing_arg("speedtest"))?;
    Ok(Command::Speedtest { target, size, files, transfers, json })
}

struct ParsedTransfer {
    source: String,
    dest: String,
    transfers: Option<u8>,
    verbose: bool,
    progress: bool,
    update: bool,
    dry_run: bool,
    json: bool,
}

fn parse_transfer_args(command: &str, allow_dry_run: bool, rest: &[String]) -> Result<ParsedTransfer, String> {
    let mut positional: Vec<String> = Vec::new();
    let mut transfers: Option<u8> = None;
    let mut verbose = false;
    let mut progress = false;
    let mut update = false;
    let mut dry_run = false;
    let mut json = false;
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        if arg == "-v" || arg == "--verbose" {
            verbose = true;
            i += 1;
        } else if arg == "-P" || arg == "--progress" {
            progress = true;
            i += 1;
        } else if arg == "-u" || arg == "--update" {
            update = true;
            i += 1;
        } else if arg == "--json" {
            json = true;
            i += 1;
        } else if allow_dry_run && arg == "--dry-run" {
            dry_run = true;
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
    if json && dry_run {
        return Err(t!("cli.json_and_dry_run").into());
    }
    match positional.len() {
        0 | 1 => Err(err_missing_arg(command)),
        2 => Ok(ParsedTransfer { source: positional.remove(0), dest: positional.remove(0), transfers, verbose, progress, update, dry_run, json }),
        _ => Err(err_too_many_args(command)),
    }
}

fn parse_sync_args(rest: &[String]) -> Result<Command, String> {
    let mut positional: Vec<String> = Vec::new();
    let (mut dry_run, mut update, mut permanent, mut json) = (false, false, false, false);
    for arg in rest {
        match arg.as_str() {
            "--dry-run" => dry_run = true,
            "-u" | "--update" => update = true,
            "--permanent" => permanent = true,
            "--json" => json = true,
            s if s.starts_with('-') => return Err(tr!("cli.unknown_flag", flag = s)),
            _ => positional.push(arg.clone()),
        }
    }
    if json && dry_run {
        return Err(t!("cli.json_and_dry_run").into());
    }
    match positional.len() {
        0 | 1 => Err(err_missing_arg("sync")),
        2 => Ok(Command::Sync { source: positional.remove(0), dest: positional.remove(0), dry_run, update, permanent, json }),
        _ => Err(err_too_many_args("sync")),
    }
}

fn parse_delete_args(command: &str, rest: &[String]) -> Result<(String, bool, bool), String> {
    let mut path: Option<String> = None;
    let mut dry_run = false;
    let mut permanent = false;
    for arg in rest {
        if arg == "--dry-run" {
            dry_run = true;
        } else if arg == "--permanent" {
            permanent = true;
        } else if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        } else if path.is_some() {
            return Err(err_too_many_args(command));
        } else {
            path = Some(arg.clone());
        }
    }
    let path = path.ok_or_else(|| err_missing_arg(command))?;
    Ok((path, dry_run, permanent))
}

fn parse_single_path(command: &str, rest: &[String]) -> Result<String, String> {
    let mut path: Option<String> = None;
    for arg in rest {
        if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        }
        if path.is_some() {
            return Err(err_too_many_args(command));
        }
        path = Some(arg.clone());
    }
    path.ok_or_else(|| err_missing_arg(command))
}

fn parse_transfers(raw: &str) -> Result<u8, String> {
    match raw.parse::<u8>() {
        Ok(n) if (1..=MAX_AT_ONCE).contains(&n) => Ok(n),
        _ => Err(tr!("cli.invalid_transfers", value = raw, max = MAX_AT_ONCE)),
    }
}

const CLI_NAME_ENV: &str = "OPENEXPLORER_CLI_NAME";

fn cli_name() -> String {
    cli_name_from(std::env::var(CLI_NAME_ENV).ok().as_deref())
}

fn cli_name_from(raw: Option<&str>) -> String {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("openexplorer")
        .to_string()
}

fn help_text(topic: HelpTopic) -> String {
    help_text_with(topic, &cli_name())
}

fn help_text_with(topic: HelpTopic, name: &str) -> String {
    match topic {
        HelpTopic::Main => tr!("cli.help_main", name),
        HelpTopic::Version => tr!("cli.help_version", name),
        HelpTopic::ListRemotes => tr!("cli.help_listremotes", name),
        HelpTopic::Lsf => tr!("cli.help_lsf", name),
        HelpTopic::LsJson => tr!("cli.help_lsjson", name),
        HelpTopic::Lsd => tr!("cli.help_lsd", name),
        HelpTopic::Ls => tr!("cli.help_ls", name),
        HelpTopic::Lsl => tr!("cli.help_lsl", name),
        HelpTopic::Size => tr!("cli.help_size", name),
        HelpTopic::About => tr!("cli.help_about", name),
        HelpTopic::Check => tr!("cli.help_check", name),
        HelpTopic::Speedtest => tr!("cli.help_speedtest", name, max = MAX_AT_ONCE),
        HelpTopic::Mkdir => tr!("cli.help_mkdir", name),
        HelpTopic::Copy => tr!("cli.help_copy", name, max = MAX_AT_ONCE),
        HelpTopic::CopyTo => tr!("cli.help_copyto", name, max = MAX_AT_ONCE),
        HelpTopic::Move => tr!("cli.help_move", name, max = MAX_AT_ONCE),
        HelpTopic::MoveTo => tr!("cli.help_moveto", name, max = MAX_AT_ONCE),
        HelpTopic::Sync => tr!("cli.help_sync", name),
        HelpTopic::DeleteFile => tr!("cli.help_deletefile", name),
        HelpTopic::Purge => tr!("cli.help_purge", name),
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
    Server(Box<Server>),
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
        // Never a remote (see `collect_remotes`): shown as the place it's kept, by `display_location`.
        Protocol::Crypt => format!("crypt-{}", sv.name),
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
    // Not the encrypted folders, as on the Accounts page: they're reached through the folders
    // that hold them (see `server_place`).
    for sv in s.servers.list.iter().filter(|sv| !crate::ui::is_encrypted(sv)) {
        out.push(Remote {
            name: server_remote_name(sv),
            service: server_service(sv),
            kind: RemoteKind::Server(Box::new(sv.clone())),
        });
    }
    out
}

fn find_remote(s: &State, name: &str) -> Result<Remote, String> {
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
fn server_place(s: &State, server: &Server, rel_path: &str, raw_spec: &str) -> Result<(Location, Server, Vec<String>), String> {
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
    match s.servers.list.iter().find(|f| crate::ui::is_encrypted(f) && f.base_id == server.id && typed.starts_with(&lower(&f.base_path))) {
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
    match server.base.as_deref().filter(|_| crate::ui::is_encrypted(server)) {
        Some(base) => (base.id.clone(), server.base_path.iter().chain(path).cloned().collect()),
        None => (server.id.clone(), path.to_vec()),
    }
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
        Command::Lsf { path, filter, recursive, max_depth } => match cmd_lsf(s, &path, filter, recursive, max_depth, out, err) {
            Ok(()) => EXIT_OK,
            Err(e) => {
                let _ = writeln!(err, "{e}");
                EXIT_ERR
            }
        },
        Command::LsJson { path, recursive, max_depth } => match cmd_lsjson(s, &path, recursive, max_depth, out, err) {
            Ok(()) => EXIT_OK,
            Err(e) => {
                let _ = writeln!(err, "{e}");
                EXIT_ERR
            }
        },
        Command::Lsd { path, recursive, max_depth } => match cmd_lsd(s, &path, recursive, max_depth, out, err) {
            Ok(()) => EXIT_OK,
            Err(e) => {
                let _ = writeln!(err, "{e}");
                EXIT_ERR
            }
        },
        Command::Ls { path, max_depth } => match cmd_ls(s, &path, max_depth, out, err) {
            Ok(()) => EXIT_OK,
            Err(e) => {
                let _ = writeln!(err, "{e}");
                EXIT_ERR
            }
        },
        Command::Lsl { path, max_depth } => match cmd_lsl(s, &path, max_depth, out, err) {
            Ok(()) => EXIT_OK,
            Err(e) => {
                let _ = writeln!(err, "{e}");
                EXIT_ERR
            }
        },
        Command::Size { path, json } => match cmd_size(s, &path, json, out, err) {
            Ok(()) => EXIT_OK,
            Err(e) => {
                let _ = writeln!(err, "{e}");
                EXIT_ERR
            }
        },
        Command::About { remote, json } => match cmd_about(s, &remote, json, out) {
            Ok(()) => EXIT_OK,
            Err(e) => {
                let _ = writeln!(err, "{e}");
                EXIT_ERR
            }
        },
        Command::Check { source, dest, one_way } => match cmd_check(s, &source, &dest, one_way, err) {
            Ok(0) => EXIT_OK,
            Ok(_) => EXIT_ERR,
            Err(e) => {
                let _ = writeln!(err, "{e}");
                EXIT_ERR
            }
        },
        Command::Speedtest { target, size, files, transfers, json } => match cmd_speedtest(s, &target, size, files, transfers, json, out, err) {
            Ok(true) => EXIT_OK,
            Ok(false) => EXIT_ERR,
            Err(e) if e.is_empty() => EXIT_ERR,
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
        Command::Copy { source, dest, transfers, verbose, progress, update, json } => {
            let opts = TransferOpts { mode: ClipMode::Copy, transfers, verbose, progress, update, dry_run: false, json, err_tty };
            match cmd_transfer(s, &source, &dest, opts, out, err) {
                Ok(0) => EXIT_OK,
                Ok(_) => EXIT_ERR,
                Err(e) => {
                    let _ = writeln!(err, "{e}");
                    EXIT_ERR
                }
            }
        }
        Command::CopyTo { source, dest, transfers, verbose, progress, update, json } => {
            let opts = TransferOpts { mode: ClipMode::Copy, transfers, verbose, progress, update, dry_run: false, json, err_tty };
            match cmd_transfer_to(s, &source, &dest, opts, out, err) {
                Ok(0) => EXIT_OK,
                Ok(_) => EXIT_ERR,
                Err(e) => {
                    let _ = writeln!(err, "{e}");
                    EXIT_ERR
                }
            }
        }
        Command::Move { source, dest, transfers, verbose, progress, update, dry_run, json } => {
            let opts = TransferOpts { mode: ClipMode::Cut, transfers, verbose, progress, update, dry_run, json, err_tty };
            match cmd_transfer(s, &source, &dest, opts, out, err) {
                Ok(0) => EXIT_OK,
                Ok(_) => EXIT_ERR,
                Err(e) => {
                    let _ = writeln!(err, "{e}");
                    EXIT_ERR
                }
            }
        }
        Command::MoveTo { source, dest, transfers, verbose, progress, update, dry_run, json } => {
            let opts = TransferOpts { mode: ClipMode::Cut, transfers, verbose, progress, update, dry_run, json, err_tty };
            match cmd_transfer_to(s, &source, &dest, opts, out, err) {
                Ok(0) => EXIT_OK,
                Ok(_) => EXIT_ERR,
                Err(e) => {
                    let _ = writeln!(err, "{e}");
                    EXIT_ERR
                }
            }
        }
        Command::Sync { source, dest, dry_run, update, permanent, json } => {
            let opts = SyncOpts { dry_run, update, permanent, json };
            match cmd_sync(s, &source, &dest, opts, out, err) {
                Ok(true) => EXIT_OK,
                Ok(false) => EXIT_ERR,
                Err(e) => {
                    let _ = writeln!(err, "{e}");
                    EXIT_ERR
                }
            }
        }
        Command::DeleteFile { path, dry_run, permanent } => match cmd_delete(s, &path, false, dry_run, permanent, out) {
            Ok(()) => EXIT_OK,
            Err(e) => {
                let _ = writeln!(err, "{e}");
                EXIT_ERR
            }
        },
        Command::Purge { path, dry_run, permanent } => match cmd_delete(s, &path, true, dry_run, permanent, out) {
            Ok(()) => EXIT_OK,
            Err(e) => {
                let _ = writeln!(err, "{e}");
                EXIT_ERR
            }
        },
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

struct ResolvedSource {
    loc: Location,
    items: Vec<Entry>,
    is_dir: bool,
}

/// Resolves a path for listing (`lsf`, `lsjson`) or copying/moving as source.
/// For a folder, `items` are its children and `is_dir` is `true`; for a single file, `loc` is its
/// parent, `items` has 1 item, and `is_dir` is `false`.
fn resolve_source(s: &mut State, raw: &str) -> Result<ResolvedSource, String> {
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
                            let mut entry = servers::entry(item);
                            if entry.name.is_empty() {
                                let last = segs.last().cloned().unwrap_or_default();
                                entry.id = last.clone();
                                entry.name = last;
                            }
                            Ok(ResolvedSource { loc: parent, items: vec![entry], is_dir: false })
                        }
                    }
                }
            }
        }
    }
}

fn display_location(loc: &Location) -> String {
    match loc {
        Location::Local(dir) => dir.display().to_string(),
        Location::Server { server, path, .. } => server_spec(server, path),
        Location::Drive { email, space, path } => {
            let mut parts: Vec<&str> = Vec::new();
            if let Space::Shared { name, .. } = space {
                parts.push("Shared Drives");
                parts.push(name.as_str());
            }
            parts.extend(path.iter().map(|(_, n)| n.as_str()));
            format!("gdrive-{email}:{}", parts.join("/"))
        }
        _ => address::text(loc),
    }
}

/// `remote:path` for `path` of `server`: an encrypted folder's as the place it's kept, which
/// typed back leads in again (as its address does, see `servers::address_text`).
fn server_spec(server: &Server, path: &[String]) -> String {
    match server.base.as_deref().filter(|_| crate::ui::is_encrypted(server)) {
        Some(base) => server_spec(base, &server.base_path.iter().chain(path).cloned().collect::<Vec<_>>()),
        None => format!("{}:{}", server_remote_name(server), path.join("/")),
    }
}

fn display_item(parent: &Location, entry: &Entry) -> String {
    match parent {
        Location::Local(dir) => dir.join(&entry.name).display().to_string(),
        Location::Server { server, path, .. } => {
            let mut segs = path.clone();
            segs.push(entry.name.clone());
            server_spec(server, &segs)
        }
        Location::Drive { email, space, path } => {
            let mut parts: Vec<&str> = Vec::new();
            if let Space::Shared { name, .. } = space {
                parts.push("Shared Drives");
                parts.push(name.as_str());
            }
            parts.extend(path.iter().map(|(_, n)| n.as_str()));
            parts.push(entry.name.as_str());
            format!("gdrive-{email}:{}", parts.join("/"))
        }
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
fn check_dest_relation(from_loc: &Location, src_is_dir: bool, dest_loc: &Location) -> Result<(), String> {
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
fn resolve_item(s: &mut State, raw: &str) -> Result<(Location, Entry), String> {
    match parse_spec(raw) {
        PathSpec::Local(local) => {
            let path = parse_local_path(local)?;
            if path.parent().is_none() || path.file_name().is_none() {
                return Err(tr!("cli.cant_delete_root", path = raw));
            }
            if let Some((_, share)) = crate::network::unc(&path)
                && share.is_empty()
            {
                return Err(tr!("cli.cant_delete_root", path = raw));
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
                        return Err(tr!("cli.cant_delete_root", path = raw));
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
                                return Err(tr!("cli.cant_delete_root", path = raw));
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
                        return Err(tr!("cli.cant_delete_root", path = raw));
                    };
                    let (_, server, mut segs) = split_place(opened_typed(s, servers::folder(&server, segs), raw)?, raw)?;
                    segs.push(last);
                    let full = server.path(&segs);
                    let Some(item) = servers::with(&s.servers.pool, &server, |c| c.stat(&full))? else {
                        return Err(tr!("cli.path_not_found", path = raw));
                    };
                    let parent = servers::folder(&server, segs[..segs.len() - 1].to_vec());
                    let mut entry = servers::entry(item);
                    if entry.name.is_empty() {
                        let last = segs.last().cloned().unwrap_or_default();
                        entry.id = last.clone();
                        entry.name = last;
                    }
                    Ok((parent, entry))
                }
            }
        }
    }
}

/// Validates `dest` against `from_loc` without creating any folders, and returns the resolved
/// full destination path/location text for display (e.g. `--dry-run`).
fn validate_dest(s: &mut State, from_loc: &Location, src_is_dir: bool, dest: &str) -> Result<String, String> {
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
                        let mut names = names.into_iter();
                        let (space, mut at, mut shared) = match root {
                            Root::MyDrive => (Space::MyDrive, "root".to_string(), None),
                            Root::SharedDrives => match names.next() {
                                None => return Err(tr!("cli.cant_create_here", path = dest)),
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
                                return Err(tr!("cli.cant_create_here", path = dest));
                            }
                        };
                        let mut built: Vec<(String, String)> = Vec::new();
                        let mut missing = false;
                        for seg in names {
                            if missing {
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
                                Some(_) => return Err(tr!("cli.dest_is_file", path = dest)),
                                None => {
                                    missing = true;
                                    let folder_name = if seg.contains(NAME_SLASH) { typed(&seg) } else { seg };
                                    built.push((String::new(), folder_name));
                                }
                            }
                        }
                        let loc = Location::Drive { email, space, path: built };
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
    let (loc, server, segs) = server_place(s, server, rel_path, raw)?;
    let server = &server;
    // An encrypted folder is read before anything is written in it, as a pane reads it: a
    // password missing here, or one that no longer opens it, is said now, never as an
    // interrupted transfer or files written with a password its others don't share.
    if crate::ui::is_encrypted(server) {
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

/// Joins a `/`-separated relative path onto a local root directory.
fn local_child(root: &std::path::Path, rel: &str) -> PathBuf {
    let mut out = root.to_path_buf();
    for seg in rel.split('/') {
        if !seg.is_empty() {
            out.push(seg);
        }
    }
    out
}

/// Whether `path` is a symlink or, on Windows, a junction (std reports both as symlinks). Other
/// reparse points, such as OneDrive's online-only folders, are ordinary folders here, as for
/// the Sync engine and rclone.
fn is_local_link(path: &std::path::Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

enum ListingTarget {
    File { entry: Entry, local_path: Option<PathBuf> },
    Dir(Location),
}

fn resolve_listing_target(s: &mut State, raw: &str) -> Result<ListingTarget, String> {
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
                        Some(item) => {
                            let mut entry = servers::entry(item);
                            if entry.name.is_empty() {
                                let last = segs.last().cloned().unwrap_or_default();
                                entry.id = last.clone();
                                entry.name = last;
                            }
                            Ok(ListingTarget::File { entry, local_path: None })
                        }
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
                let is_link = item.link || local_root.as_ref().is_some_and(|root| is_local_link(&local_child(root, &rel_path)));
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

fn cmd_lsf(s: &mut State, path: &str, filter: Filter, recursive: bool, max_depth: Option<usize>, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), String> {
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

fn cmd_lsjson(s: &mut State, path: &str, recursive: bool, max_depth: Option<usize>, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), String> {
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

fn cmd_lsd(s: &mut State, path: &str, recursive: bool, max_depth: Option<usize>, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), String> {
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

fn cmd_ls(s: &mut State, path: &str, max_depth: Option<usize>, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), String> {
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

fn cmd_lsl(s: &mut State, path: &str, max_depth: Option<usize>, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), String> {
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

fn cmd_size(s: &mut State, path: &str, json: bool, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), String> {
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

fn cmd_about(s: &mut State, raw: &str, json: bool, out: &mut dyn Write) -> Result<(), String> {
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
            Protocol::OneDrive => {
                let q = openexplorer_onedrive::reach(&sv.user)?.quota()?;
                AboutQuota {
                    total: Some(q.total),
                    used: Some(q.used),
                    free: Some(q.remaining),
                    trashed: Some(q.deleted),
                }
            }
            // Named one by one, so a new protocol doesn't build until someone decides here. An
            // encrypted folder (Crypt) is never a remote: `find_remote` leaves it out.
            Protocol::B2 | Protocol::Telegram | Protocol::Ftp | Protocol::Ftps | Protocol::Sftp | Protocol::Dav | Protocol::Davs | Protocol::Crypt => {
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

fn resolve_sync_folder(s: &mut State, raw: &str) -> Result<SyncLocation, String> {
    match resolve_listing_target(s, raw)? {
        ListingTarget::File { .. } => Err(tr!("cli.check_path_is_file", path = raw)),
        ListingTarget::Dir(loc) => SyncLocation::from_location(&loc).ok_or_else(|| tr!("cli.unsupported_location", path = raw)),
    }
}

/// Compares two folder trees through the app's Sync compare engine and classifies rows by
/// existence and file size (not modification time). Returns the number of differences found.
fn cmd_check(s: &mut State, source: &str, dest: &str, one_way: bool, err: &mut dyn Write) -> Result<usize, String> {
    let left = resolve_sync_folder(s, source)?;
    let right = resolve_sync_folder(s, dest)?;

    s.status_alert.clear();
    s.status.clear();
    s.sync.side_edits.clear();
    s.sync.pairs = vec![FolderPair { id: 1, left: Some(left), right: Some(right) }];
    s.sync.options = SyncOptions::default();

    sync::start_compare(s);
    let mut tx = rune::Tx::default();
    let started = Instant::now();
    while s.sync.phase != SyncPhase::Idle {
        crate::poll(s, started.elapsed().as_secs_f64(), &mut tx);
        if s.sync.phase != SyncPhase::Idle {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    if !s.status_alert.is_empty() {
        return Err(s.status_alert.clone());
    }
    if s.sync.hit_max_depth {
        let _ = writeln!(err, "{}", tr!("cli.notice_max_depth", max = sync::MAX_DEPTH));
    }

    let mut diffs = 0usize;
    let mut matched = 0usize;
    for row in &s.sync.rows {
        if row.status == RowStatus::Filtered {
            continue;
        }
        if row.is_dir {
            // Normal folder rows are not compared as files, but a file-vs-folder collision on the
            // same relative path still reports a difference.
            if let (Some(l), Some(r)) = (&row.left, &row.right)
                && l.size != r.size
            {
                let src_sz = l.size.map_or_else(|| "-".to_string(), |v| v.to_string());
                let dst_sz = r.size.map_or_else(|| "-".to_string(), |v| v.to_string());
                let _ = writeln!(err, "{}", tr!("cli.check_size_differs", path = row.rel_path, src = src_sz, dest = dst_sz));
                diffs += 1;
            }
            continue;
        }
        match (&row.left, &row.right) {
            (Some(_), None) => {
                let _ = writeln!(err, "{}", tr!("cli.check_missing_dest", path = row.rel_path));
                diffs += 1;
            }
            (None, Some(_)) => {
                if !one_way {
                    let _ = writeln!(err, "{}", tr!("cli.check_missing_src", path = row.rel_path));
                    diffs += 1;
                }
            }
            (Some(l), Some(r)) => {
                if l.size != r.size {
                    let src_sz = l.size.map_or_else(|| "-".to_string(), |v| v.to_string());
                    let dst_sz = r.size.map_or_else(|| "-".to_string(), |v| v.to_string());
                    let _ = writeln!(err, "{}", tr!("cli.check_size_differs", path = row.rel_path, src = src_sz, dest = dst_sz));
                    diffs += 1;
                } else {
                    matched += 1;
                }
            }
            (None, None) => {}
        }
    }

    let _ = writeln!(
        err,
        "{}",
        tr!(
            "cli.check_summary",
            diffs = tn!("cli.check_differences", diffs),
            matched = tn!("cli.check_matching", matched)
        )
    );
    Ok(diffs)
}

#[derive(Clone, Copy)]
struct SyncOpts {
    dry_run: bool,
    update: bool,
    permanent: bool,
    json: bool,
}

/// What a `sync` did, for the totals and `--json`. Counts are of files and folders.
#[derive(Default)]
struct SyncTotals {
    bytes: u64,
    elapsed: Duration,
    copied: usize,
    replaced: usize,
    deleted: usize,
    /// Destination files newer than the source, left as they are (`--update`).
    kept: usize,
    /// Destination items whose name differs from the source's only in letter case, not deleted
    /// (see [`case_only_twins`]).
    case_kept: usize,
    errors: usize,
}

/// `sync --json`: field names, never translated text, so it reads the same in every language.
#[derive(Serialize)]
struct SyncStatsJson {
    bytes: u64,
    seconds: f64,
    bytes_per_second: u64,
    copied: usize,
    replaced: usize,
    deleted: usize,
    kept: usize,
    case_kept: usize,
    errors: usize,
}

fn emit_sync_totals(out: &mut dyn Write, err: &mut dyn Write, json: bool, update: bool, st: &SyncTotals) {
    let secs = st.elapsed.as_secs_f64();
    let bps = if st.bytes > 0 && secs > 0.0 { (st.bytes as f64 / secs) as u64 } else { 0 };
    if json {
        let payload = SyncStatsJson {
            bytes: st.bytes,
            seconds: secs,
            bytes_per_second: bps,
            copied: st.copied,
            replaced: st.replaced,
            deleted: st.deleted,
            kept: st.kept,
            case_kept: st.case_kept,
            errors: st.errors,
        };
        if let Ok(encoded) = serde_json::to_string(&payload) {
            let _ = writeln!(out, "{encoded}");
        }
        return;
    }
    let speed = if bps > 0 { format!("{}/s", format_size_exact(bps)) } else { "0 B/s".to_string() };
    let _ = writeln!(err, "{}", tr!("cli.stats_transferred", size = format_size_exact(st.bytes), speed));
    let line = if update {
        tr!("cli.stats_sync_counts_update", copied = st.copied, replaced = st.replaced, deleted = st.deleted, kept = st.kept, errors = st.errors)
    } else {
        tr!("cli.stats_sync_counts", copied = st.copied, replaced = st.replaced, deleted = st.deleted, errors = st.errors)
    };
    let _ = writeln!(err, "{line}");
    if st.case_kept > 0 {
        let _ = writeln!(err, "{}", tn!("cli.stats_sync_case_kept", st.case_kept));
    }
    let _ = writeln!(err, "{}", tr!("cli.stats_elapsed", elapsed = format_elapsed(st.elapsed)));
}

/// The last line of a `sync --dry-run`: what would be copied, replaced and deleted, and with
/// `--update` what stays for being newer at the destination.
fn sync_dry_run_summary(copied: usize, replaced: usize, deleted: usize, kept: usize, bytes: u64, update: bool) -> String {
    let size = format_size_exact(bytes);
    if update {
        tr!("cli.dry_run_sync_summary_update", copied, replaced, deleted, kept, size)
    } else {
        tr!("cli.dry_run_sync_summary", copied, replaced, deleted, size)
    }
}

/// What `sync` changes in the engine's plan for paths that differ only in letter case. The
/// engine pairs such names where it knows a side ignores case (Windows and macOS disks,
/// OneDrive, Dropbox, Telegram), and then this finds nothing. It takes every other server for
/// one that tells case apart, but an FTP, SFTP or WebDAV server on Windows doesn't: there
/// `Docs/a.txt` (only the source's) and `docs/a.txt` (only the destination's) would be a copy
/// and a deletion of the same item, and a link spelled otherwise would not be seen as one.
#[derive(Default)]
struct CaseTwins {
    /// The destination's items kept for a source path spelled otherwise (their twin), as
    /// `(destination row, source row)`: each is said, and counted as `case_kept`.
    kept: Vec<(usize, usize)>,
    /// The rows switched off, never run: the kept items' deletions, twin copies with nothing to
    /// do, and whatever is at or under a link on the other side.
    off: Vec<usize>,
    /// The copies that replace their twin: replacements, not copies.
    replaces: HashSet<usize>,
    /// Twin files `--update` keeps for being newer at the destination.
    newer_kept: usize,
}

/// What the engine decides for a file both sides have, from its dates and sizes, as
/// `sync::decide_by_time` does (the same [`sync::TIME_TOLERANCE`]).
fn twin_file_action(l: &sync::SideMeta, r: &sync::SideMeta, rules: &sync::SyncRules) -> SyncAction {
    match (l.modified, r.modified) {
        (Some(lm), Some(rm)) if lm > rm + sync::TIME_TOLERANCE => rules.left_newer.to_sync_action(),
        (Some(lm), Some(rm)) if rm > lm + sync::TIME_TOLERANCE => rules.right_newer.to_sync_action(),
        _ if l.size != r.size => rules.left_newer.to_sync_action(),
        _ => SyncAction::None,
    }
}

/// Pairs what the engine took for two items where the destination ignores letter case, as it
/// pairs one name spelled alike on both sides:
/// - a destination item and a source path only the source has: one item. Its deletion is
///   switched off. Two folders have nothing to do; two files are decided by date and size
///   under the run's rules (a replacement, nothing, or kept by `--update`). A file against a
///   folder keeps its copy, which fails onto the other kind, so nothing is deleted after it.
/// - a link on one side: nothing at or under the other side's path is copied or deleted, as
///   under a link spelled alike (said by the link's notice).
///
/// On the computer the disk decides, as [`dest_has_name`] lets it: the source's spelling finds
/// the destination's item only where case is ignored. On a server names compare as
/// [`names_match`] does. Google Drive keeps names apart by case, and nothing changes there.
fn case_twins(dest: &Location, rows: &[sync::CompareRow], rules: &sync::SyncRules) -> CaseTwins {
    let mut twins = CaseTwins::default();
    let local_root = match dest {
        Location::Local(root) => Some(root),
        Location::Server { .. } => None,
        _ => return twins,
    };
    let same_item = |src_spelling: &str| local_root.is_none_or(|root| std::fs::symlink_metadata(local_child(root, src_spelling)).is_ok());
    // A link is a filtered row with no filtered row above it (under it is what the other side
    // holds there).
    let filtered: HashSet<&str> = rows.iter().filter(|r| r.status == RowStatus::Filtered).map(|r| r.rel_path.as_str()).collect();
    let is_link = |r: &sync::CompareRow| {
        r.status == RowStatus::Filtered && !r.rel_path.match_indices('/').any(|(at, _)| filtered.contains(&r.rel_path[..at]))
    };
    let mut src_links: HashMap<String, &str> = HashMap::new();
    let mut dest_links: HashSet<String> = HashSet::new();
    let mut src_only: HashMap<String, usize> = HashMap::new();
    for r in rows {
        let folded = r.rel_path.to_lowercase();
        match (&r.left, &r.right) {
            (Some(_), None) if is_link(r) => {
                src_links.insert(folded, r.rel_path.as_str());
            }
            (None, Some(_)) if is_link(r) => {
                dest_links.insert(folded);
            }
            (Some(_), None) if r.status != RowStatus::Filtered => {
                src_only.insert(folded, r.id);
            }
            _ => {}
        }
    }
    let planned = |r: &sync::CompareRow| r.enabled && r.action != SyncAction::None;
    for r in rows.iter().filter(|r| planned(r)) {
        let segs: Vec<&str> = r.rel_path.split('/').collect();
        let folded: Vec<String> = segs.iter().map(|seg| seg.to_lowercase()).collect();
        match r.action {
            // Into a destination link spelled otherwise: it would write where the link points.
            SyncAction::CopyRight => {
                if (1..=segs.len()).any(|k| dest_links.contains(&folded[..k].join("/")) && same_item(&segs[..k].join("/"))) {
                    twins.off.push(r.id);
                }
            }
            SyncAction::DeleteRight => {
                // At or under what is a link at the source: the source read nothing there.
                if (1..=segs.len()).any(|k| src_links.get(&folded[..k].join("/")).is_some_and(|link| same_item(link))) {
                    twins.off.push(r.id);
                    continue;
                }
                let Some(&twin_id) = src_only.get(&folded.join("/")) else { continue };
                let twin = &rows[twin_id];
                if !same_item(&twin.rel_path) {
                    continue;
                }
                twins.kept.push((r.id, twin_id));
                twins.off.push(r.id);
                if twin.is_dir != r.is_dir || !planned(twin) || twin.action != SyncAction::CopyRight {
                    continue;
                }
                let (Some(l), Some(dm)) = (&twin.left, &r.right) else { continue };
                if twin.is_dir {
                    twins.off.push(twin_id);
                } else if twin_file_action(l, dm, rules) == SyncAction::CopyRight {
                    twins.replaces.insert(twin_id);
                } else {
                    twins.off.push(twin_id);
                    if let (Some(lm), Some(rm)) = (l.modified, dm.modified)
                        && rm > lm + sync::TIME_TOLERANCE
                    {
                        twins.newer_kept += 1;
                    }
                }
            }
            _ => {}
        }
    }
    // Switched off once each: a second switch would put it back on.
    twins.off.sort_unstable();
    twins.off.dedup();
    let off = &twins.off;
    twins.replaces.retain(|id| off.binary_search(id).is_err());
    twins
}

/// `sync --dry-run` to a destination that isn't there yet: the source alone is read, with the
/// engine's own reading (links not followed, hidden items as shown, [`sync::MAX_DEPTH`]), and
/// everything in it would be copied. Nothing is created anywhere.
fn sync_dry_run_to_absent_dest(s: &mut State, src: &SyncLocation, update: bool, out: &mut dyn Write, err: &mut dyn Write) -> Result<bool, String> {
    let mut drives = HashMap::new();
    if let SyncLocation::Drive { email, .. } = src {
        drives.insert(email.clone(), drive_for(s, email)?);
    }
    let cancel = AtomicBool::new(false);
    let seen = AtomicUsize::new(0);
    let (scanned, hit_max_depth) =
        sync::scan_location_limited(src, &SyncFilter::default(), s.settings.show_hidden, None, &s.servers.pool, &s.servers.list, &drives, &cancel, &seen)?;
    if hit_max_depth {
        let _ = writeln!(err, "{}", tr!("cli.notice_max_depth", max = sync::MAX_DEPTH));
    }
    let (mut copied, mut bytes) = (0usize, 0u64);
    for (rel, item) in &scanned {
        if item.link {
            let _ = writeln!(err, "{}", tr!("cli.notice_skipped_link", path = rel));
            continue;
        }
        copied += 1;
        let path = if item.is_dir {
            format!("{rel}/")
        } else {
            bytes += item.meta.size.unwrap_or(0);
            rel.clone()
        };
        let _ = writeln!(out, "{}", tr!("cli.dry_run_sync_copy", path));
    }
    if copied == 0 {
        let _ = writeln!(out, "{}", t!("cli.sync_nothing_to_do"));
    } else {
        let _ = writeln!(out, "{}", sync_dry_run_summary(copied, 0, 0, 0, bytes, update));
    }
    Ok(true)
}

/// Polls the app as its window would until the Sync engine's comparison or run is over.
fn wait_sync_idle(s: &mut State) {
    let mut tx = rune::Tx::default();
    let started = Instant::now();
    STOPPABLE.store(true, Ordering::SeqCst);
    while s.sync.phase != SyncPhase::Idle {
        crate::poll(s, started.elapsed().as_secs_f64(), &mut tx);
        if INTERRUPTED.load(Ordering::SeqCst) {
            sync::cancel_current(s);
        }
        if s.sync.phase != SyncPhase::Idle {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    STOPPABLE.store(false, Ordering::SeqCst);
}

/// Whether deleting `rel_path` under the destination `dest` is for good, by the rule the app's
/// Delete and the Sync engine follow there (see [`actions::deletes_for_good`]). On a server it
/// is asked of the item's own folder: MEGA deletes for good in its Rubbish Bin only.
fn sync_deletes_for_good(s: &State, dest: &Location, rel_path: &str) -> bool {
    match dest {
        Location::Server { server, path, .. } => {
            let mut segs = path.clone();
            if let Some((parent, _)) = rel_path.rsplit_once('/') {
                segs.extend(parent.split('/').map(str::to_string));
            }
            actions::deletes_for_good(s, &servers::folder(server, segs))
        }
        _ => actions::deletes_for_good(s, dest),
    }
}

/// Makes `dest` identical to `source`, one way, through the app's Sync engine: one pair, mode
/// Mirror (MirrorUpdate with `--update`, which keeps destination files newer than the source).
/// The source is never changed. Copies and replacements run first, with the deletions switched
/// off; the deletions run only when every copy arrived. Returns whether all that was planned
/// succeeded.
fn cmd_sync(s: &mut State, source: &str, dest: &str, opts: SyncOpts, out: &mut dyn Write, err: &mut dyn Write) -> Result<bool, String> {
    let src_loc = match resolve_listing_target(s, source)? {
        ListingTarget::Dir(loc) => loc,
        ListingTarget::File { .. } => return Err(tr!("cli.sync_source_is_file", path = source)),
    };
    let left = SyncLocation::from_location(&src_loc).ok_or_else(|| tr!("cli.unsupported_location", path = source))?;

    // Overlaps are refused before anything is created or compared: dest the same as src or
    // inside it, as copy and move refuse, and src inside dest, which a mirror would empty.
    validate_dest(s, &src_loc, true, dest)?;
    let existing = existing_folder_loc(s, dest)?;
    if let Some(dest_loc) = &existing {
        check_dest_relation(dest_loc, true, &src_loc).map_err(|_| t!("cli.source_inside_dest").to_string())?;
    }
    let dest_loc = match existing {
        Some(loc) => loc,
        None if opts.dry_run => return sync_dry_run_to_absent_dest(s, &left, opts.update, out, err),
        None => {
            let loc = ensure_folder(s, dest)?;
            check_dest_relation(&src_loc, true, &loc)?;
            loc
        }
    };
    let right = SyncLocation::from_location(&dest_loc).ok_or_else(|| tr!("cli.unsupported_location", path = dest))?;

    // Compare: the engine reads both trees and plans, changing nothing (and refuses overlapping
    // sides once more). Nothing here goes to saved syncs or settings.
    s.status_alert.clear();
    s.status.clear();
    s.sync.side_edits.clear();
    s.sync.active_saved_id = None;
    s.sync.pairs = vec![FolderPair { id: 1, left: Some(left), right: Some(right) }];
    let mode = if opts.update { SyncMode::MirrorUpdate } else { SyncMode::Mirror };
    s.sync.options = SyncOptions { mode, ..SyncOptions::default() };
    sync::start_compare(s);
    wait_sync_idle(s);
    if INTERRUPTED.load(Ordering::SeqCst) {
        // A comparison cut short lists only part of the differences: nothing to act on.
        return Ok(false);
    }
    if !s.status_alert.is_empty() {
        return Err(s.status_alert.clone());
    }
    if s.sync.hit_max_depth {
        let _ = writeln!(err, "{}", tr!("cli.notice_max_depth", max = sync::MAX_DEPTH));
    }

    // A link on either side is a filtered row, with what the other side has under it: left
    // alone, never followed. Said once, for the link itself.
    let filtered: HashSet<&str> = s.sync.rows.iter().filter(|r| r.status == RowStatus::Filtered).map(|r| r.rel_path.as_str()).collect();
    for row in s.sync.rows.iter().filter(|r| r.status == RowStatus::Filtered) {
        let under_another = row.rel_path.match_indices('/').any(|(at, _)| filtered.contains(&row.rel_path[..at]));
        if !under_another {
            let _ = writeln!(err, "{}", tr!("cli.notice_skipped_link", path = row.rel_path));
        }
    }

    let shown = |r: &sync::CompareRow| if r.is_dir { format!("{}/", r.rel_path) } else { r.rel_path.clone() };

    // Where the destination ignores letter case, a name spelled otherwise than at the source
    // is the same item: deleting it would lose what was just copied onto it, replacing it
    // could overwrite what `--update` keeps, and a link spelled otherwise would be written
    // through. Those rows are switched off and never run; see [`case_twins`].
    let twins = case_twins(&dest_loc, &s.sync.rows, &s.sync.options.effective_rules());
    for &(id, twin_id) in &twins.kept {
        let (row, twin) = (&s.sync.rows[id], &s.sync.rows[twin_id]);
        let (path, source) = (shown(row), shown(twin));
        // A file and a folder are not compared: the source's copy fails onto the other kind
        // and is said as an error, and then nothing is deleted.
        let notice = if row.is_dir == twin.is_dir {
            tr!("cli.notice_case_kept", path, source)
        } else {
            tr!("cli.notice_case_kept_other_kind", path, source)
        };
        let _ = writeln!(err, "{notice}");
    }
    for &id in &twins.off {
        s.sync.toggle(id);
    }

    let planned = |r: &&sync::CompareRow| r.enabled && r.action != SyncAction::None;
    let copy_ids: Vec<usize> = s.sync.rows.iter().filter(planned).filter(|r| r.action == SyncAction::CopyRight).map(|r| r.id).collect();
    let delete_ids: Vec<usize> = s.sync.rows.iter().filter(planned).filter(|r| r.action == SyncAction::DeleteRight).map(|r| r.id).collect();
    let replaces = |id: usize, row: &sync::CompareRow| row.right.is_some() || twins.replaces.contains(&id);

    let kept_newer = s
        .sync
        .rows
        .iter()
        .filter(|r| opts.update && !r.is_dir && r.action == SyncAction::None && r.status == RowStatus::Idle)
        .filter(|r| match (r.left.as_ref().and_then(|m| m.modified), r.right.as_ref().and_then(|m| m.modified)) {
            (Some(lm), Some(rm)) => rm > lm + sync::TIME_TOLERANCE,
            _ => false,
        })
        .count();
    let kept = kept_newer + twins.newer_kept;
    let case_kept = twins.kept.len();
    let for_good: Vec<bool> = delete_ids.iter().map(|&id| sync_deletes_for_good(s, &dest_loc, &s.sync.rows[id].rel_path)).collect();
    let permanent_count = for_good.iter().filter(|&&p| p).count();
    if permanent_count > 0 && !opts.permanent {
        return Err(tn!("cli.sync_permanent_refused", permanent_count));
    }

    if opts.dry_run {
        if copy_ids.is_empty() && delete_ids.is_empty() && kept == 0 {
            let _ = writeln!(out, "{}", t!("cli.sync_nothing_to_do"));
            return Ok(true);
        }
        let (mut copied, mut replaced, mut bytes) = (0usize, 0usize, 0u64);
        for &id in &copy_ids {
            let row = &s.sync.rows[id];
            bytes += row.copied_bytes();
            if replaces(id, row) {
                replaced += 1;
                let _ = writeln!(out, "{}", tr!("cli.dry_run_sync_replace", path = shown(row)));
            } else {
                copied += 1;
                let _ = writeln!(out, "{}", tr!("cli.dry_run_sync_copy", path = shown(row)));
            }
        }
        let local = matches!(dest_loc, Location::Local(_));
        for (&id, &gone_for_good) in delete_ids.iter().zip(&for_good) {
            let path = shown(&s.sync.rows[id]);
            let line = if gone_for_good {
                tr!("cli.dry_run_delete_permanent", path)
            } else if local {
                tr!("cli.dry_run_delete_recycle_bin", path)
            } else {
                tr!("cli.dry_run_delete_trash", path)
            };
            let _ = writeln!(out, "{line}");
        }
        let _ = writeln!(out, "{}", sync_dry_run_summary(copied, replaced, delete_ids.len(), kept, bytes, opts.update));
        if case_kept > 0 {
            let _ = writeln!(out, "{}", tn!("cli.stats_sync_case_kept", case_kept));
        }
        return Ok(true);
    }

    if copy_ids.is_empty() && delete_ids.is_empty() {
        // Only what `--update` keeps differs: said with the counts, not as nothing to do.
        if kept == 0 {
            let _ = writeln!(err, "{}", t!("cli.sync_nothing_to_do"));
        }
        if opts.json || kept > 0 {
            emit_sync_totals(out, err, opts.json, opts.update, &SyncTotals { kept, case_kept, ..SyncTotals::default() });
        }
        return Ok(true);
    }

    let started = Instant::now();
    // Copies and replacements first, the deletions switched off until every copy is in.
    s.status_alert.clear();
    if !copy_ids.is_empty() {
        for &id in &delete_ids {
            s.sync.toggle(id);
        }
        sync::start_sync(s);
        wait_sync_idle(s);
    }
    // Ctrl+C during the copies stops the deletions too, said by `run` as stopped.
    let stopped = INTERRUPTED.load(Ordering::SeqCst);
    let copies_ok = !stopped && copy_ids.iter().all(|&id| s.sync.rows[id].status == RowStatus::Done);
    if !delete_ids.is_empty() {
        if copies_ok {
            if !copy_ids.is_empty() {
                for &id in &delete_ids {
                    s.sync.toggle(id);
                }
            }
            sync::start_sync(s);
            wait_sync_idle(s);
        } else if !stopped {
            let _ = writeln!(err, "{}", tn!("cli.sync_deletes_skipped", delete_ids.len()));
        }
    }
    let elapsed = started.elapsed();

    let mut totals = SyncTotals { elapsed, kept, case_kept, ..SyncTotals::default() };
    // The deletions left switched off because a copy failed are said above, not errors.
    let ran = if copies_ok { delete_ids.as_slice() } else { &[] };
    for &id in copy_ids.iter().chain(ran) {
        let row = &s.sync.rows[id];
        match (&row.status, row.action) {
            (RowStatus::Done, SyncAction::CopyRight) => {
                totals.bytes += row.copied_bytes();
                if replaces(id, row) {
                    totals.replaced += 1;
                } else {
                    totals.copied += 1;
                }
            }
            (RowStatus::Done, _) => totals.deleted += 1,
            (RowStatus::Failed(e), _) => {
                totals.errors += 1;
                let _ = writeln!(err, "{}", tr!("cli.item_error", name = shown(row), error = e));
            }
            // A folder to delete that still held something the run didn't delete stays.
            (RowStatus::Skipped, SyncAction::DeleteRight) => {
                totals.errors += 1;
                let _ = writeln!(err, "{}", tr!("cli.sync_folder_kept", path = shown(row)));
            }
            // Planned and never run: not done, so not a success.
            _ => totals.errors += 1,
        }
    }
    emit_sync_totals(out, err, opts.json, opts.update, &totals);
    Ok(totals.errors == 0)
}

fn cmd_mkdir(s: &mut State, path: &str) -> Result<(), String> {
    ensure_folder(s, path).map(|_| ())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DestExisting {
    None,
    File,
    Dir,
}

struct TrackedRow {
    name: String,
    is_dir: bool,
    dest_existing: DestExisting,
    progress: Arc<Progress>,
    reported: bool,
}

impl TrackedRow {
    fn is_type_clash(&self) -> bool {
        (self.is_dir && self.dest_existing == DestExisting::File) || (!self.is_dir && self.dest_existing == DestExisting::Dir)
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnectionsJson {
    One(usize),
    Two(usize, usize),
}

impl Serialize for ConnectionsJson {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match *self {
            ConnectionsJson::One(n) => serializer.serialize_u64(n as u64),
            ConnectionsJson::Two(a, b) => [a, b].serialize(serializer),
        }
    }
}

fn concurrency_used(s: &State, from: &Location, to: &Location) -> (usize, Option<String>, Option<ConnectionsJson>) {
    let transfers = match (from, to) {
        (Location::Local(_) | Location::Found(_), Location::Local(_)) => 1,
        (Location::Local(_) | Location::Found(_), Location::Drive { .. } | Location::Server { .. }) => usize::from(s.settings.uploads),
        (Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. }, Location::Local(_)) => usize::from(s.settings.downloads),
        _ => 1,
    };
    let (connections, connections_json) = match (from, to) {
        (Location::Server { server: a, .. }, Location::Server { server: b, .. }) if a.id == b.id => {
            (Some(a.limit().to_string()), Some(ConnectionsJson::One(a.limit())))
        }
        (Location::Server { server: a, .. }, Location::Server { server: b, .. }) => {
            (Some(format!("{} / {}", a.limit(), b.limit())), Some(ConnectionsJson::Two(a.limit(), b.limit())))
        }
        (Location::Server { server, .. }, _) | (_, Location::Server { server, .. }) => {
            (Some(server.limit().to_string()), Some(ConnectionsJson::One(server.limit())))
        }
        _ => (None, None),
    };
    (transfers, connections, connections_json)
}

struct TransferStats<'a> {
    mode: ClipMode,
    update: bool,
    bytes: u64,
    done: usize,
    replaced: usize,
    skipped: usize,
    partly_moved: usize,
    errors: usize,
    elapsed: Duration,
    transfers: usize,
    connections: Option<&'a str>,
    connections_num: Option<ConnectionsJson>,
}

#[derive(Serialize)]
struct TransferStatsJson {
    bytes: u64,
    seconds: f64,
    bytes_per_second: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    copied: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    moved: Option<usize>,
    replaced: usize,
    skipped: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    partly_moved: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kept: Option<usize>,
    errors: usize,
    transfers: usize,
    connections: Option<ConnectionsJson>,
}

fn write_stats_json(out: &mut dyn Write, st: &TransferStats<'_>) {
    let secs = st.elapsed.as_secs_f64();
    let bps = if st.bytes > 0 && secs > 0.0 {
        (st.bytes as f64 / secs) as u64
    } else {
        0
    };
    let (copied, moved, partly_moved, kept) = match st.mode {
        ClipMode::Copy => (Some(st.done), None, None, None),
        ClipMode::Cut => (None, Some(st.done), Some(st.partly_moved), Some(st.skipped + st.partly_moved + st.errors)),
    };
    let payload = TransferStatsJson {
        bytes: st.bytes,
        seconds: secs,
        bytes_per_second: bps,
        copied,
        moved,
        replaced: st.replaced,
        skipped: st.skipped,
        partly_moved,
        kept,
        errors: st.errors,
        transfers: st.transfers,
        connections: st.connections_num,
    };
    if let Ok(encoded) = serde_json::to_string(&payload) {
        let _ = writeln!(out, "{encoded}");
    }
}

fn emit_stats(out: &mut dyn Write, err: &mut dyn Write, json: bool, st: &TransferStats<'_>) {
    if json {
        write_stats_json(out, st);
    } else {
        write_stats(err, st);
    }
}

fn write_stats(err: &mut dyn Write, st: &TransferStats<'_>) {
    let secs = st.elapsed.as_secs_f64();
    let speed = if st.bytes > 0 && secs > 0.0 {
        format!("{}/s", format_size_exact((st.bytes as f64 / secs) as u64))
    } else {
        "0 B/s".to_string()
    };
    let _ = writeln!(err, "{}", tr!("cli.stats_transferred", size = format_size_exact(st.bytes), speed));
    let show_replaced = st.update || st.replaced > 0;
    match st.mode {
        ClipMode::Copy => {
            let line = if show_replaced {
                tr!("cli.stats_counts_update", copied = st.done, replaced = st.replaced, skipped = st.skipped, errors = st.errors)
            } else {
                tr!("cli.stats_counts", copied = st.done, skipped = st.skipped, errors = st.errors)
            };
            let _ = writeln!(err, "{line}");
        }
        ClipMode::Cut => {
            let kept = st.skipped + st.partly_moved + st.errors;
            let line = if show_replaced {
                tr!("cli.stats_move_counts_update", moved = st.done, replaced = st.replaced, skipped = st.skipped, kept, errors = st.errors)
            } else {
                tr!("cli.stats_move_counts", moved = st.done, skipped = st.skipped, kept, errors = st.errors)
            };
            let _ = writeln!(err, "{line}");
        }
    }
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

/// Records which top-level items in `items` already exist in `dest_loc` (and whether each existing
/// item is a file or folder), so merged 0-byte folders, `--update` replacements, and file/folder
/// clashes are classified honestly without mutating the transfer engines.
fn dest_existing_info(s: &mut State, dest_loc: &Location, items: &[Entry], need_files: bool) -> Result<Vec<DestExisting>, String> {
    if !need_files && !items.iter().any(|e| e.is_dir) {
        return Ok(vec![DestExisting::None; items.len()]);
    }
    match dest_loc {
        Location::Local(dir) => Ok(items
            .iter()
            .map(|e| {
                let meta = std::fs::metadata(dir.join(&e.name))
                    .or_else(|_| std::fs::metadata(dir.join(crate::ops::windows_name(&e.name))));
                match meta {
                    Ok(m) if m.is_dir() => DestExisting::Dir,
                    Ok(_) => DestExisting::File,
                    Err(_) => DestExisting::None,
                }
            })
            .collect()),
        Location::Server { .. } => {
            let map: HashMap<String, bool> = list_pane(s, dest_loc.clone())?
                .into_iter()
                .map(|e| (e.name.to_lowercase(), e.is_dir))
                .collect();
            Ok(items
                .iter()
                .map(|e| match map.get(&e.name.to_lowercase()) {
                    Some(true) => DestExisting::Dir,
                    Some(false) => DestExisting::File,
                    None => DestExisting::None,
                })
                .collect())
        }
        _ => {
            let map: HashMap<String, bool> = list_pane(s, dest_loc.clone())?
                .into_iter()
                .map(|e| (e.name, e.is_dir))
                .collect();
            Ok(items
                .iter()
                .map(|e| match map.get(&e.name) {
                    Some(true) => DestExisting::Dir,
                    Some(false) => DestExisting::File,
                    None => DestExisting::None,
                })
                .collect())
        }
    }
}

#[derive(Clone, Copy)]
struct TransferOpts {
    mode: ClipMode,
    transfers: Option<u8>,
    verbose: bool,
    progress: bool,
    update: bool,
    dry_run: bool,
    json: bool,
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

/// Returns the names of `Stage::Done` top-level folder rows whose source folder still exists
/// after a `ClipMode::Cut` transfer (e.g. a merged folder where some children were skipped).
/// Remote sources issue at most one parent listing at the end, and none if no folder row is Done.
fn remaining_source_dirs(s: &mut State, mode: ClipMode, from_loc: &Location, rows: &[TrackedRow]) -> HashSet<String> {
    let mut still = HashSet::new();
    if mode != ClipMode::Cut {
        return still;
    }
    let done_dirs: Vec<&TrackedRow> = rows.iter().filter(|r| r.is_dir && r.progress.stage() == Stage::Done).collect();
    if done_dirs.is_empty() {
        return still;
    }
    match from_loc {
        Location::Local(src_dir) => {
            for r in done_dirs {
                if src_dir.join(&r.name).exists() {
                    still.insert(r.name.clone());
                }
            }
        }
        _ => {
            match list_pane(s, from_loc.clone()) {
                Ok(entries) => {
                    for r in done_dirs {
                        if entries.iter().any(|e| e.is_dir && e.name == r.name) {
                            still.insert(r.name.clone());
                        }
                    }
                }
                // Unknown: say still at the source rather than claim a move that may not be whole.
                Err(_) => still.extend(done_dirs.iter().map(|r| r.name.clone())),
            }
        }
    }
    still
}

struct TransferRunResult {
    bytes: u64,
    done: usize,
    replaced: usize,
    skipped: usize,
    partly_moved: usize,
    errors: usize,
    elapsed: Duration,
    transfers: usize,
    connections: Option<String>,
    connections_num: Option<ConnectionsJson>,
}

impl TransferRunResult {
    fn as_stats(&self, mode: ClipMode, update: bool) -> TransferStats<'_> {
        TransferStats {
            mode,
            update,
            bytes: self.bytes,
            done: self.done,
            replaced: self.replaced,
            skipped: self.skipped,
            partly_moved: self.partly_moved,
            errors: self.errors,
            elapsed: self.elapsed,
            transfers: self.transfers,
            connections: self.connections.as_deref(),
            connections_num: self.connections_num,
        }
    }
}

fn apply_transfer_limit(s: &mut State, transfers: Option<u8>) {
    if let Some(n) = transfers {
        s.settings.uploads = n;
        s.settings.downloads = n;
        s.upload_slots.set_limit(usize::from(n));
        s.download_slots.set_limit(usize::from(n));
    }
}

/// Runs a transfer of `items` from `from_loc` into `dest_loc` through `actions::transfer_to`,
/// answering conflicts with `Choice::ReplaceNewer` (`opts.update`) or `Choice::Skip`.
fn run_transfer_locs(
    s: &mut State,
    from_loc: Location,
    items: Vec<Entry>,
    dest_loc: Location,
    opts: TransferOpts,
    err: &mut dyn Write,
) -> Result<TransferRunResult, String> {
    let (transfers_used, connections, connections_num) = concurrency_used(s, &from_loc, &dest_loc);
    let started = Instant::now();
    if items.is_empty() {
        return Ok(TransferRunResult {
            bytes: 0,
            done: 0,
            replaced: 0,
            skipped: 0,
            partly_moved: 0,
            errors: 0,
            elapsed: started.elapsed(),
            transfers: transfers_used,
            connections,
            connections_num,
        });
    }

    // As the app does (see `actions::copies_instead`), said here and counted as a copy.
    let mut opts = opts;
    if actions::copies_instead(s, opts.mode, &from_loc, &items, &dest_loc) {
        opts.mode = ClipMode::Copy;
        let _ = writeln!(err, "{}", t!("encrypted.copying_not_moving_it_holds"));
    }
    let existed = dest_existing_info(s, &dest_loc, &items, opts.update)?;
    let before = s.transfers.len();
    s.status.clear();
    s.status_seen.clear();
    s.status_alert.clear();
    actions::transfer_to(s, opts.mode, from_loc.clone(), items.clone(), dest_loc);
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
            dest_existing: existed.get(i).copied().unwrap_or(DestExisting::None),
            progress: t.progress.clone(),
            reported: false,
        })
        .collect();

    let mut tx = rune::Tx::default();
    let mut progress_line = ProgressLine::new(opts.progress, opts.err_tty);
    let defer_remote_dir = opts.mode == ClipMode::Cut && !matches!(from_loc, Location::Local(_));
    let conflict_choice = if opts.update { Choice::ReplaceNewer } else { Choice::Skip };
    let mut clash_renamed: HashMap<String, String> = HashMap::new();

    STOPPABLE.store(true, Ordering::SeqCst);
    loop {
        crate::poll(s, started.elapsed().as_secs_f64(), &mut tx);
        if INTERRUPTED.load(Ordering::SeqCst) {
            for row in &rows {
                row.progress.cancel();
            }
        }
        // Never leave a conflict dialog unanswered (that would hang the worker).
        while let Some(Dialog::Conflict(prompt)) = &mut s.dialog {
            let clash = if opts.update
                && prompt.src.is_dir != prompt.dst.is_dir
                && crate::conflict::apply_choice(conflict_choice, prompt.src.modified, prompt.dst.modified) == crate::conflict::Decision::Replace
            {
                Some((prompt.src.name.clone(), prompt.renamed.clone()))
            } else {
                None
            };
            prompt.apply_all = true;
            actions::answer_conflict(s, Some(conflict_choice));
            if let Some((orig, renamed)) = clash {
                clash_renamed.insert(orig, renamed);
            }
        }
        for row in &mut rows {
            if !row.reported && row.progress.over() {
                if defer_remote_dir && row.is_dir && row.progress.stage() == Stage::Done {
                    continue;
                }
                row.reported = true;
                if row_will_print(row, opts.verbose, opts.update) {
                    progress_line.clear(err);
                }
                let still_at_source = match &from_loc {
                    Location::Local(src_dir) if opts.mode == ClipMode::Cut && row.is_dir => src_dir.join(&row.name).exists(),
                    _ => false,
                };
                report_row(row, opts.mode, opts.update, still_at_source, opts.verbose, clash_renamed.get(&row.name).map(String::as_str), err);
            }
        }
        if rows.iter().all(|r| r.progress.over()) {
            break;
        }
        progress_line.maybe_draw(&rows, started, false, err);
        std::thread::sleep(Duration::from_millis(10));
    }
    STOPPABLE.store(false, Ordering::SeqCst);

    if !opts.err_tty && progress_line.last_draw.is_none() {
        progress_line.maybe_draw(&rows, started, true, err);
    }
    progress_line.clear(err);

    let elapsed = started.elapsed();
    // Drain the batch's trailing Msg::Done so follow-up operations (e.g. copyto rename or
    // speedtest cleanup) don't mistake this transfer's status message for their own.
    let drain_started = Instant::now();
    while s.status.is_empty() && s.status_alert.is_empty() && drain_started.elapsed() < Duration::from_secs(2) {
        crate::poll(s, started.elapsed().as_secs_f64(), &mut tx);
        if s.status.is_empty() && s.status_alert.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let still_dirs = remaining_source_dirs(s, opts.mode, &from_loc, &rows);
    for row in &mut rows {
        if !row.reported {
            row.reported = true;
            report_row(
                row,
                opts.mode,
                opts.update,
                still_dirs.contains(&row.name),
                opts.verbose,
                clash_renamed.get(&row.name).map(String::as_str),
                err,
            );
        }
    }

    let (mut bytes, mut done, mut replaced, mut skipped, mut partly_moved, mut errors) = (0u64, 0usize, 0usize, 0usize, 0usize, 0usize);
    for row in &rows {
        match row.progress.stage() {
            Stage::Done => {
                let moved = row.progress.bytes.load(Ordering::Relaxed);
                if opts.update && row.is_type_clash() {
                    done += 1;
                    bytes = bytes.saturating_add(moved);
                } else if opts.update && !row.is_dir && row.dest_existing == DestExisting::File {
                    replaced += 1;
                    bytes = bytes.saturating_add(moved);
                } else if opts.mode == ClipMode::Cut && row.is_dir && still_dirs.contains(&row.name) {
                    // Still at the source: nothing of it moved is a skip, else a partial move.
                    if moved == 0 {
                        skipped += 1;
                    } else {
                        partly_moved += 1;
                        bytes = bytes.saturating_add(moved);
                    }
                } else if opts.mode == ClipMode::Copy && row.is_dir && moved == 0 && row.dest_existing == DestExisting::Dir {
                    skipped += 1;
                } else {
                    done += 1;
                    bytes = bytes.saturating_add(moved);
                }
            }
            Stage::Skipped => skipped += 1,
            Stage::Failed | Stage::Cancelled | Stage::Waiting | Stage::Running => errors += 1,
        }
    }

    Ok(TransferRunResult {
        bytes,
        done,
        replaced,
        skipped,
        partly_moved,
        errors,
        elapsed,
        transfers: transfers_used,
        connections,
        connections_num,
    })
}

/// Copies or moves `source` into `dest` and returns the count of failed rows.
fn cmd_transfer(s: &mut State, source: &str, dest: &str, opts: TransferOpts, out: &mut dyn Write, err: &mut dyn Write) -> Result<usize, String> {
    apply_transfer_limit(s, opts.transfers);

    let ResolvedSource { loc: from_loc, items, is_dir: src_is_dir } = resolve_source(s, source)?;
    let resolved_dest = validate_dest(s, &from_loc, src_is_dir, dest)?;
    if opts.dry_run {
        if items.is_empty() {
            let _ = writeln!(out, "{}", t!("cli.dry_run_nothing_to_move"));
        } else {
            for item in &items {
                let resolved_src = display_item(&from_loc, item);
                let name = if item.is_dir { format!("{resolved_src}/") } else { resolved_src };
                let _ = writeln!(out, "{}", tr!("cli.dry_run_move", name, dest = resolved_dest));
            }
        }
        return Ok(0);
    }

    let dest_loc = ensure_folder(s, dest)?;
    check_dest_relation(&from_loc, src_is_dir, &dest_loc)?;

    let res = run_transfer_locs(s, from_loc, items, dest_loc, opts, err)?;
    emit_stats(out, err, opts.json, &res.as_stats(opts.mode, opts.update));
    Ok(res.errors)
}

fn row_will_print(row: &TrackedRow, verbose: bool, update: bool) -> bool {
    match row.progress.stage() {
        Stage::Done if update && row.is_type_clash() => true,
        Stage::Done | Stage::Skipped => verbose,
        Stage::Failed | Stage::Cancelled => true,
        Stage::Waiting | Stage::Running => false,
    }
}

fn report_row(
    row: &TrackedRow,
    mode: ClipMode,
    update: bool,
    still_at_source: bool,
    verbose: bool,
    clash_renamed: Option<&str>,
    err: &mut dyn Write,
) {
    match row.progress.stage() {
        Stage::Done => {
            if update && row.is_type_clash() {
                let line = match clash_renamed {
                    Some(renamed) => tr!("cli.item_clash_kept_both_as", name = row.name, renamed),
                    None => tr!("cli.item_clash_kept_both", name = row.name),
                };
                let _ = writeln!(err, "{line}");
                return;
            }
            if verbose {
                let moved = row.progress.bytes.load(Ordering::Relaxed);
                if update && !row.is_dir && row.dest_existing == DestExisting::File {
                    let _ = writeln!(err, "{}", tr!("cli.item_replaced", name = row.name, size = format_size_exact(moved)));
                } else if mode == ClipMode::Cut && row.is_dir && still_at_source && moved == 0 {
                    let _ = writeln!(err, "{}", tr!("cli.item_skipped", name = row.name));
                } else if mode == ClipMode::Cut && row.is_dir && still_at_source {
                    let _ = writeln!(err, "{}", tr!("cli.item_partly_moved", name = row.name));
                } else if mode == ClipMode::Copy && row.is_dir && moved == 0 && row.dest_existing == DestExisting::Dir {
                    let _ = writeln!(err, "{}", tr!("cli.item_skipped", name = row.name));
                } else {
                    let line = match mode {
                        ClipMode::Copy => tr!("cli.item_copied", name = row.name, size = format_size_exact(moved)),
                        ClipMode::Cut => tr!("cli.item_moved", name = row.name, size = format_size_exact(moved)),
                    };
                    let _ = writeln!(err, "{line}");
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

/// Splits a full target path for `copyto`/`moveto` into `(parent_spec, target_name)`.
/// Refuses roots (no file/folder name).
fn split_dest_path(raw: &str) -> Result<(String, String), String> {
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

fn names_match(loc: &Location, a: &str, b: &str) -> bool {
    match loc {
        Location::Local(_) if crate::ops::IGNORES_CASE => a.to_lowercase() == b.to_lowercase(),
        Location::Server { .. } => a.to_lowercase() == b.to_lowercase(),
        _ => a == b,
    }
}

/// Checks whether `name` already exists in `parent_loc`, letting the local filesystem decide on
/// local disks (exact NTFS case-folding) and falling back to Unicode-aware `names_match`.
fn dest_has_name(parent_loc: &Location, entries: &[Entry], name: &str) -> bool {
    if let Location::Local(dir) = parent_loc
        && std::fs::symlink_metadata(dir.join(name)).is_ok()
    {
        return true;
    }
    entries.iter().any(|e| names_match(parent_loc, &e.name, name))
}

fn exact_name_matches(parent: &Location, entry_name: &str, target: &str) -> bool {
    entry_name == target || (matches!(parent, Location::Drive { .. }) && crate::model::shown(entry_name) == target)
}

/// Resolves an existing folder location without creating it (`Ok(None)` if it does not exist yet).
fn existing_folder_loc(s: &mut State, raw: &str) -> Result<Option<Location>, String> {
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

fn child_folder_loc(parent: &Location, entry: &Entry) -> Option<Location> {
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

/// Renames `entry` inside `parent` to `new_name` through the app's `ask_rename_item` +
/// `submit_name` path, then proves via a fresh listing that `new_name` exists.
fn rename_via_app(s: &mut State, parent: Location, entry: Entry, new_name: &str) -> Result<(), String> {
    s.panes[0].loc = parent.clone();
    s.dialog = None;
    s.status.clear();
    s.status_seen.clear();
    s.status_alert.clear();

    actions::ask_rename_item(s, 0, parent.clone(), entry);
    if !matches!(s.dialog, Some(Dialog::Rename { .. })) {
        let msg = if !s.status_alert.is_empty() {
            s.status_alert.clone()
        } else if !s.status.is_empty() {
            s.status.clone()
        } else {
            t!("batch_rename.items_cant_be_renamed_here").into()
        };
        return Err(msg);
    }

    s.name_edit = rune::TextEdit::new(new_name);
    actions::submit_name(s);

    if let Some(Dialog::Rename { error: Some(err), .. }) = s.dialog.take() {
        return Err(err);
    }
    s.dialog = None;

    let expected_ok = [
        tr!("common.renamed_to_name", name = new_name),
        tr!("actions.renamed_to_shown_name", shown_name = new_name),
    ];
    let mut tx = rune::Tx::default();
    let started = Instant::now();
    let timeout = Duration::from_secs(5 * 60);
    while started.elapsed() < timeout {
        crate::poll(s, started.elapsed().as_secs_f64(), &mut tx);
        if !s.status_alert.is_empty() || expected_ok.contains(&s.status) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let alert = s.status_alert.clone();
    let status = s.status.clone();

    let after = list_pane(s, parent.clone())?;
    if after.iter().any(|e| exact_name_matches(&parent, &e.name, new_name)) {
        if !alert.is_empty() {
            return Err(alert);
        }
        return Ok(());
    }
    if !alert.is_empty() {
        Err(alert)
    } else if !status.is_empty() {
        Err(status)
    } else {
        Err(tr!("cli.path_not_found", path = new_name))
    }
}

/// Copies or moves a single file or folder (`source`) to an exact target path/name (`dest`).
fn cmd_transfer_to(s: &mut State, source: &str, dest: &str, opts: TransferOpts, out: &mut dyn Write, err: &mut dyn Write) -> Result<usize, String> {
    apply_transfer_limit(s, opts.transfers);

    let (src_parent, src_entry) = resolve_item(s, source)?;
    let (dest_parent_spec, target_name) = split_dest_path(dest)?;

    // Check folder-into-itself / folder-into-descendant when source is a folder.
    let existing_parent = existing_folder_loc(s, &dest_parent_spec)?;
    let preview_parent_loc = match &existing_parent {
        Some(loc) => loc.clone(),
        None => match parse_spec(&dest_parent_spec) {
            PathSpec::Local(local) => Location::Local(parse_local_path(local)?),
            PathSpec::Remote { name, path } => {
                let remote = find_remote(s, name)?;
                match remote.kind {
                    RemoteKind::Server(sv) => server_place(s, &sv, path, &dest_parent_spec)?.0,
                    RemoteKind::Drive { email } => Location::Drive { email, space: Space::MyDrive, path: Vec::new() },
                }
            }
        },
    };
    if let Some(why) = actions::name_problem(&preview_parent_loc, &target_name) {
        return Err(why);
    }

    if src_entry.is_dir
        && let Some(src_dir_loc) = child_folder_loc(&src_parent, &src_entry)
    {
        let _ = validate_dest(s, &src_dir_loc, true, &dest_parent_spec)?;
    }

    let same_parent = existing_parent.as_ref().is_some_and(|p| p == &src_parent);
    let exact_same_name = src_entry.name == target_name;
    let same_name = names_match(&preview_parent_loc, &src_entry.name, &target_name);
    let in_place_rename = opts.mode == ClipMode::Cut && same_parent && !exact_same_name;
    if same_parent && (exact_same_name || (same_name && !in_place_rename)) {
        return Err(t!("cli.same_source_and_dest").into());
    }

    if let Some(parent_loc) = &existing_parent {
        let dest_entries = list_pane(s, parent_loc.clone())?;
        if in_place_rename {
            // Case-only rename on a case-insensitive place targets the item itself; only refuse
            // when a different entry already holds `target_name`.
            if !same_name && dest_has_name(parent_loc, &dest_entries, &target_name) {
                return Err(tr!("cli.copyto_dest_exists", path = dest));
            }
            if same_name && dest_entries.iter().any(|e| e.id != src_entry.id && e.name == target_name) {
                return Err(tr!("cli.copyto_dest_exists", path = dest));
            }
        } else if !same_name {
            if dest_has_name(parent_loc, &dest_entries, &src_entry.name) {
                return Err(tr!("cli.copyto_source_name_clash", name = src_entry.name));
            }
            if dest_has_name(parent_loc, &dest_entries, &target_name) {
                return Err(tr!("cli.copyto_dest_exists", path = dest));
            }
        }
    }

    if opts.dry_run {
        let resolved_src = display_item(&src_parent, &src_entry);
        let src_label = if src_entry.is_dir { format!("{resolved_src}/") } else { resolved_src };
        let fake_dest_entry = Entry { name: target_name.clone(), ..src_entry.clone() };
        let resolved_dst = display_item(&preview_parent_loc, &fake_dest_entry);
        let _ = writeln!(out, "{}", tr!("cli.dry_run_move", name = src_label, dest = resolved_dst));
        return Ok(0);
    }

    if in_place_rename {
        let started = Instant::now();
        let (transfers_used, connections, connections_num) = concurrency_used(s, &src_parent, &src_parent);
        rename_via_app(s, src_parent, src_entry, &target_name)?;
        emit_stats(
            out,
            err,
            opts.json,
            &TransferStats {
                mode: opts.mode,
                update: opts.update,
                bytes: 0,
                done: 1,
                replaced: 0,
                skipped: 0,
                partly_moved: 0,
                errors: 0,
                elapsed: started.elapsed(),
                transfers: transfers_used,
                connections: connections.as_deref(),
                connections_num,
            },
        );
        return Ok(0);
    }

    let dest_parent = ensure_folder(s, &dest_parent_spec)?;
    if src_entry.is_dir
        && let Some(src_dir_loc) = child_folder_loc(&src_parent, &src_entry)
    {
        check_dest_relation(&src_dir_loc, true, &dest_parent)?;
    }

    let res = run_transfer_locs(s, src_parent, vec![src_entry.clone()], dest_parent.clone(), opts, err)?;
    if res.errors > 0 {
        emit_stats(out, err, opts.json, &res.as_stats(opts.mode, opts.update));
        return Ok(res.errors);
    }
    if res.done == 0 && res.replaced == 0 {
        return Err(tr!("cli.copyto_nothing_transferred", path = dest));
    }
    if same_name {
        emit_stats(out, err, opts.json, &res.as_stats(opts.mode, opts.update));
        return Ok(0);
    }

    // Transfer succeeded under `src_entry.name`; rename to `target_name` via the app's rename path.
    let copied = list_pane(s, dest_parent.clone())?
        .into_iter()
        .find(|e| names_match(&dest_parent, &e.name, &src_entry.name))
        .ok_or_else(|| tr!("cli.path_not_found", path = src_entry.name))?;

    if let Err(e) = rename_via_app(s, dest_parent, copied, &target_name) {
        let msg = match opts.mode {
            ClipMode::Copy => tr!("cli.copyto_rename_failed", name = src_entry.name, error = e),
            ClipMode::Cut => tr!("cli.moveto_rename_failed", name = src_entry.name, error = e),
        };
        return Err(msg);
    }

    emit_stats(out, err, opts.json, &res.as_stats(opts.mode, opts.update));
    Ok(0)
}

/// Permanently deletes `entry` inside `parent` through `Dialog::Purge` → `actions::purge`,
/// polls until completion, and proves via a fresh parent listing that the item is gone.
fn run_purge_and_verify(s: &mut State, parent: Location, entry: Entry, resolved: &str) -> Result<(), String> {
    s.panes[0].loc = parent.clone();
    s.dialog = Some(Dialog::Purge { loc: parent.clone(), items: vec![entry.clone()] });
    s.status.clear();
    s.status_seen.clear();
    s.status_alert.clear();

    let pending = tr!("actions.deleting_forever_items", items = tn!("common.items", 1));
    actions::purge(s);
    let mut tx = rune::Tx::default();
    let started = Instant::now();
    let timeout = Duration::from_secs(30 * 60);
    while started.elapsed() < timeout {
        crate::poll(s, started.elapsed().as_secs_f64(), &mut tx);
        if !s.status_alert.is_empty() || (!s.status.is_empty() && s.status != pending) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let alert = s.status_alert.clone();
    let status = s.status.clone();

    let after = list_pane(s, parent)?;
    if after.iter().any(|e| e.id == entry.id) {
        let msg = if !alert.is_empty() {
            alert
        } else if !status.is_empty() && status != pending {
            status
        } else {
            tr!("cli.delete_still_present", path = resolved)
        };
        return Err(msg);
    }
    if !alert.is_empty() {
        return Err(alert);
    }
    Ok(())
}

/// Moves one file (`expect_dir == false`) or one folder (`expect_dir == true`) to the Recycle Bin
/// or cloud trash. Places without a trash require `--permanent`; places with a trash still use the
/// trash even when `--permanent` is passed. Refuses roots and file/folder mismatches.
fn cmd_delete(s: &mut State, raw: &str, expect_dir: bool, dry_run: bool, permanent: bool, out: &mut dyn Write) -> Result<(), String> {
    let (parent, entry) = resolve_item(s, raw)?;
    let resolved = display_item(&parent, &entry);
    if expect_dir && !entry.is_dir {
        return Err(tr!("cli.expected_folder_not_file", path = raw));
    }
    if !expect_dir && entry.is_dir {
        return Err(tr!("cli.expected_file_not_folder", path = raw));
    }

    s.panes[0].loc = parent.clone();
    s.dialog = None;
    s.status.clear();
    s.status_seen.clear();
    s.status_alert.clear();
    actions::ask_delete_item(s, 0, parent.clone(), entry.clone());

    match s.dialog.as_ref() {
        Some(Dialog::Purge { .. }) => {
            s.dialog = None;
            if !permanent {
                return Err(t!("cli.delete_permanent_refused").into());
            }
            if dry_run {
                let _ = writeln!(out, "{}", tr!("cli.dry_run_delete_permanent", path = resolved));
                return Ok(());
            }
            run_purge_and_verify(s, parent, entry, &resolved)
        }
        Some(Dialog::Delete { loc, .. }) => {
            let local = matches!(loc, Location::Local(_) | Location::Found(_));
            if dry_run {
                s.dialog = None;
                let msg = if local {
                    tr!("cli.dry_run_delete_recycle_bin", path = resolved)
                } else {
                    tr!("cli.dry_run_delete_trash", path = resolved)
                };
                let _ = writeln!(out, "{msg}");
                return Ok(());
            }

            let pending = tr!("actions.deleting_items", items = tn!("common.items", 1));
            actions::delete(s);
            let mut tx = rune::Tx::default();
            let started = Instant::now();
            // Generous: leaving early ends the process mid-delete. A big folder sent to the
            // Recycle Bin can take minutes; this only keeps a stuck delete from hanging forever.
            let timeout = Duration::from_secs(30 * 60);
            while started.elapsed() < timeout {
                crate::poll(s, started.elapsed().as_secs_f64(), &mut tx);
                if !s.status_alert.is_empty() || (!s.status.is_empty() && s.status != pending) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let alert = s.status_alert.clone();
            let status = s.status.clone();

            let after = list_pane(s, parent)?;
            if after.iter().any(|e| e.id == entry.id) {
                let msg = if !alert.is_empty() {
                    alert
                } else if !status.is_empty() && status != pending {
                    status
                } else {
                    tr!("cli.delete_still_present", path = resolved)
                };
                return Err(msg);
            }
            if !alert.is_empty() {
                return Err(alert);
            }
            Ok(())
        }
        _ => {
            s.dialog = None;
            let msg = if !s.status_alert.is_empty() {
                s.status_alert.clone()
            } else if !s.status.is_empty() {
                s.status.clone()
            } else {
                t!("cli.delete_permanent_refused").into()
            };
            Err(msg)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Speedtest

#[derive(Serialize)]
struct SpeedPhaseJson {
    bytes: u64,
    seconds: f64,
    bytes_per_second: u64,
    transfers: usize,
    connections: Option<ConnectionsJson>,
}

#[derive(Serialize)]
struct SpeedtestJson {
    upload: SpeedPhaseJson,
    download: SpeedPhaseJson,
    verified: bool,
}

fn sha256_file(path: &std::path::Path) -> Result<(u64, [u8; 32]), String> {
    let mut file = std::fs::File::open(path).map_err(|e| tr!("common.couldnt_open_local_error", local = path.display(), error = e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|e| tr!("common.couldnt_read_local_error", local = path.display(), error = e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hasher.finalize().into()))
}

fn write_random_file(path: &std::path::Path, size: u64, rng: &mut SmallRng) -> Result<[u8; 32], String> {
    let mut file = std::fs::File::create(path).map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; (size as usize).clamp(1, 1024 * 1024)];
    let mut left = size;
    while left > 0 {
        // Ctrl+C stops it here too (see `cmd_speedtest`): an empty error, and the folder goes.
        if INTERRUPTED.load(Ordering::SeqCst) {
            return Err(String::new());
        }
        let chunk = (left as usize).min(buf.len());
        rng.fill_bytes(&mut buf[..chunk]);
        file.write_all(&buf[..chunk]).map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
        hasher.update(&buf[..chunk]);
        left -= chunk as u64;
    }
    file.flush().map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
    Ok(hasher.finalize().into())
}

fn create_child_folder(s: &mut State, parent: &Location, name: &str) -> Result<Location, String> {
    match parent {
        Location::Local(dir) => {
            let child = dir.join(name);
            std::fs::create_dir(&child).map_err(|e| tr!("cli.couldnt_create_folder", path = child.display(), error = e))?;
            Ok(Location::Local(child))
        }
        Location::Server { server, path, .. } => {
            let mut segs = path.clone();
            segs.push(name.to_string());
            let full = server.path(&segs);
            servers::with(&s.servers.pool, server, |c| c.mkdir(&full))?;
            Ok(servers::folder(server, segs))
        }
        Location::Drive { email, space, path } => {
            let drive = drive_for(s, email)?;
            let parent_id = match path.last() {
                Some((id, _)) => id.as_str(),
                None => match space {
                    Space::MyDrive => "root",
                    Space::Shared { id, .. } => id.as_str(),
                    _ => return Err(tr!("cli.cant_create_here", path = display_location(parent))),
                },
            };
            let created = drive.create_folder(name, parent_id)?;
            let mut segs = path.clone();
            segs.push((created.id, created.name));
            Ok(Location::Drive { email: email.clone(), space: space.clone(), path: segs })
        }
        _ => Err(tr!("cli.cant_create_here", path = display_location(parent))),
    }
}

/// Returns `true` only when every item in `listed` is a file whose name is one we generated
/// (never a folder, never a foreign name). A subset is allowed so partial uploads still clean up.
fn verify_speedtest_folder_contents(listed: &[Entry], expected: &HashSet<String>) -> bool {
    listed.iter().all(|e| !e.is_dir && expected.contains(&e.name))
}

/// Verifies the speedtest remote folder holds only our generated files and permanently deletes it
/// through `Dialog::Purge` → `actions::purge`. Refuses (leaving the folder intact) if any foreign
/// item is present.
fn cleanup_speedtest_remote(
    s: &mut State,
    parent_loc: &Location,
    test_loc: &Location,
    folder_name: &str,
    expected: &HashSet<String>,
) -> Result<(), String> {
    let listed = list_pane(s, test_loc.clone())?;
    if !verify_speedtest_folder_contents(&listed, expected) {
        return Err(tr!("cli.speedtest_cleanup_refused", path = display_location(test_loc)));
    }
    let parent_entries = list_pane(s, parent_loc.clone())?;
    let entry = parent_entries
        .into_iter()
        .find(|e| e.is_dir && names_match(parent_loc, &e.name, folder_name))
        .ok_or_else(|| tr!("cli.path_not_found", path = display_location(test_loc)))?;
    run_purge_and_verify(s, parent_loc.clone(), entry, &display_location(test_loc))
}

fn phase_json(res: &TransferRunResult) -> SpeedPhaseJson {
    let secs = res.elapsed.as_secs_f64();
    let bps = if res.bytes > 0 && secs > 0.0 {
        (res.bytes as f64 / secs) as u64
    } else {
        0
    };
    SpeedPhaseJson {
        bytes: res.bytes,
        seconds: secs,
        bytes_per_second: bps,
        transfers: res.transfers,
        connections: res.connections_num,
    }
}

fn format_speed(bytes: u64, elapsed: Duration) -> String {
    let secs = elapsed.as_secs_f64();
    if bytes > 0 && secs > 0.0 {
        format!("{}/s", format_size_exact((bytes as f64 / secs) as u64))
    } else {
        "0 B/s".to_string()
    }
}

/// Runs a round-trip speedtest (random upload → download → size + SHA-256 verification → safe
/// permanent cleanup) inside `target`. Returns `Ok(true)` if verified and cleaned up, `Ok(false)`
/// if verification failed.
#[allow(clippy::too_many_arguments)]
fn cmd_speedtest(
    s: &mut State,
    target: &str,
    size: u64,
    files: usize,
    transfers: Option<u8>,
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<bool, String> {
    apply_transfer_limit(s, transfers);

    let parent_loc = match resolve_listing_target(s, target)? {
        ListingTarget::Dir(loc) => loc,
        ListingTarget::File { .. } => return Err(tr!("cli.expected_folder_not_file", path = target)),
    };

    let mut rng = SmallRng::seed_from_u64(rand::random());
    let mut suffix = [0u8; 4];
    rng.fill_bytes(&mut suffix);
    let hex_suffix = format!("{:02x}{:02x}{:02x}{:02x}", suffix[0], suffix[1], suffix[2], suffix[3]);
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let folder_name = format!("oe-speedtest-{stamp}-{hex_suffix}");

    // Refuse if the generated folder name somehow already exists.
    let existing = list_pane(s, parent_loc.clone())?;
    if existing.iter().any(|e| names_match(&parent_loc, &e.name, &folder_name)) {
        return Err(tr!("cli.speedtest_folder_exists", path = folder_name));
    }

    struct LocalGuard(PathBuf);
    impl Drop for LocalGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let work_root = std::env::temp_dir().join(format!("{folder_name}-local-{}", std::process::id()));
    let up_dir = work_root.join("up");
    let down_dir = work_root.join("down");
    std::fs::create_dir_all(&up_dir).map_err(|e| tr!("common.couldnt_create_the_temporary_folder", error = e))?;
    std::fs::create_dir_all(&down_dir).map_err(|e| tr!("common.couldnt_create_the_temporary_folder", error = e))?;
    let _local_guard = LocalGuard(work_root);

    let mut expected_files: Vec<(String, u64, [u8; 32])> = Vec::with_capacity(files);
    let mut expected_names: HashSet<String> = HashSet::with_capacity(files);
    // Writing the test data stops cleanly on Ctrl+C, as the transfers do: the guard above takes
    // the local folder away.
    STOPPABLE.store(true, Ordering::SeqCst);
    for idx in 1..=files {
        let name = format!("oe-speedtest-{idx:04}.bin");
        let hash = write_random_file(&up_dir.join(&name), size, &mut rng)?;
        expected_names.insert(name.clone());
        expected_files.push((name, size, hash));
    }
    STOPPABLE.store(false, Ordering::SeqCst);

    let test_loc = create_child_folder(s, &parent_loc, &folder_name)?;
    let up_items = list_pane(s, Location::Local(up_dir.clone()))?;
    let quiet_opts = TransferOpts {
        mode: ClipMode::Copy,
        transfers,
        verbose: false,
        progress: false,
        update: false,
        dry_run: false,
        json: false,
        err_tty: false,
    };

    let run_io = (|| -> Result<(TransferRunResult, TransferRunResult), String> {
        let up_res = run_transfer_locs(s, Location::Local(up_dir), up_items, test_loc.clone(), quiet_opts, err)?;
        // Ctrl+C stops the test where it is: an empty error cleans up and prints no result, and
        // `run` says it was stopped.
        let stopped = || if INTERRUPTED.load(Ordering::SeqCst) { Err(String::new()) } else { Ok(()) };
        stopped()?;
        let remote_items: Vec<Entry> = list_pane(s, test_loc.clone())?
            .into_iter()
            .filter(|e| !e.is_dir && expected_names.contains(&e.name))
            .collect();
        let down_res = run_transfer_locs(s, test_loc.clone(), remote_items, Location::Local(down_dir.clone()), quiet_opts, err)?;
        stopped()?;
        Ok((up_res, down_res))
    })();

    let (up_res, down_res) = match run_io {
        Ok(pair) => pair,
        Err(run_err) => {
            if let Err(clean_err) = cleanup_speedtest_remote(s, &parent_loc, &test_loc, &folder_name, &expected_names) {
                return Err(if run_err.is_empty() { clean_err } else { format!("{run_err}\n{clean_err}") });
            }
            return Err(run_err);
        }
    };

    let mut verified = up_res.errors == 0 && down_res.errors == 0;
    if verified {
        for (name, exp_size, exp_hash) in &expected_files {
            match sha256_file(&down_dir.join(name)) {
                Ok((got_size, got_hash)) if got_size == *exp_size && got_hash == *exp_hash => {}
                _ => {
                    verified = false;
                    break;
                }
            }
        }
    }

    // Cleanup remote folder permanently only after proving it contains solely our generated files.
    cleanup_speedtest_remote(s, &parent_loc, &test_loc, &folder_name, &expected_names)?;

    if json {
        let payload = SpeedtestJson {
            upload: phase_json(&up_res),
            download: phase_json(&down_res),
            verified,
        };
        let encoded = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
        let _ = writeln!(out, "{encoded}");
    } else {
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "cli.speedtest_upload",
                size = format_size_exact(up_res.bytes),
                elapsed = format_elapsed(up_res.elapsed),
                speed = format_speed(up_res.bytes, up_res.elapsed)
            )
        );
        match up_res.connections.as_deref() {
            Some(c) => {
                let _ = writeln!(out, "{}", tr!("cli.stats_transfers_connections", transfers = up_res.transfers, connections = c));
            }
            None => {
                let _ = writeln!(out, "{}", tr!("cli.stats_transfers", transfers = up_res.transfers));
            }
        }
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "cli.speedtest_download",
                size = format_size_exact(down_res.bytes),
                elapsed = format_elapsed(down_res.elapsed),
                speed = format_speed(down_res.bytes, down_res.elapsed)
            )
        );
        match down_res.connections.as_deref() {
            Some(c) => {
                let _ = writeln!(out, "{}", tr!("cli.stats_transfers_connections", transfers = down_res.transfers, connections = c));
            }
            None => {
                let _ = writeln!(out, "{}", tr!("cli.stats_transfers", transfers = down_res.transfers));
            }
        }
        if verified {
            let _ = writeln!(out, "{}", t!("cli.speedtest_verified"));
        } else {
            let _ = writeln!(err, "{}", t!("cli.speedtest_verify_failed"));
        }
    }
    Ok(verified)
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
    use crate::actions::Act;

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

    /// Whether the command line does what a right-click menu action does.
    enum Parity {
        /// The commands that do it.
        Cli(&'static [&'static str]),
        /// Why only the window does it, in a few words.
        GuiOnly(&'static str),
    }

    /// Every right-click menu action ([`Act`]) against the command line as it is. A new `Act`
    /// doesn't build until it is answered here: name the commands that do the same (the test
    /// below checks each is a real command), or say why the window keeps it to itself. No `_`
    /// arm, on purpose.
    fn parity(a: Act) -> Parity {
        use Parity::{Cli, GuiOnly};
        match a {
            Act::Open => GuiOnly("opens the file in its app, or the folder in the pane"),
            Act::ShowInFolder => GuiOnly("leaves a search's results for the item's folder; the command line doesn't search"),
            Act::Cut => Cli(&["move", "moveto"]),
            Act::Copy => Cli(&["copy", "copyto"]),
            Act::Paste => Cli(&["copy", "copyto", "move", "moveto"]),
            // A file with deletefile, a folder with purge: to the Recycle Bin or the cloud's
            // trash where there is one, for good with --permanent where there isn't.
            Act::Delete => Cli(&["deletefile", "purge"]),
            // moveto to a new name in the same folder renames in place.
            Act::Rename => Cli(&["moveto"]),
            Act::BatchRename => GuiOnly("rules and a preview in a dialog"),
            Act::AddStar | Act::RemoveStar => GuiOnly("Drive's stars have no command"),
            Act::CopyLink => GuiOnly("puts a sharing or public link on the clipboard; no command makes links"),
            Act::Share => GuiOnly("Drive's sharing dialog"),
            Act::RemoveLink => GuiOnly("no command makes or removes links"),
            Act::DeleteEveryVersion => GuiOnly("B2's older versions have no command"),
            Act::UnfinishedUploads => GuiOnly("a dialog of a B2 bucket's unfinished uploads"),
            Act::NewFolder => Cli(&["mkdir"]),
            // Made or found in the window, where its password is asked; the command line then
            // goes through an encrypted folder the app keeps.
            Act::NewEncryptedFolder | Act::OpenAsEncryptedFolder => GuiOnly("asks for the encrypted folder's password in a dialog"),
            Act::DeletedItems => GuiOnly("a dialog of what a Dropbox folder lost, to bring back"),
            Act::Properties => GuiOnly("a dialog of details; size and lsjson print some of them"),
            Act::Restore | Act::EmptyTrash => GuiOnly("the command line has no trash commands"),
            // Shown in a trash, it takes items out of it for good. deletefile and purge do that
            // with --permanent in MEGA's Rubbish Bin only, where every delete is for good;
            // Drive's trash can't be reached by a path (address.rs), and elsewhere they still
            // send to a trash wherever there is one.
            Act::DeletePermanently => Cli(&["deletefile", "purge"]),
            Act::Expand | Act::Collapse => GuiOnly("opens or closes a folder in the tree on screen"),
            // `about` reads any account's space; which tiles Este Computador shows is the screen's.
            Act::ShowInDrives => GuiOnly("picks which accounts Este Computador's Clouds show on screen"),
        }
    }

    /// Each command [`parity`] names is one the command line runs and has help for; each
    /// action left to the window says why.
    #[test]
    fn menu_actions_name_real_commands() {
        for a in Act::ALL {
            match parity(a) {
                Parity::Cli(names) => {
                    assert!(!names.is_empty(), "{a:?} names no command");
                    for &name in names {
                        assert!(handles(&s_vec(&[name])), "{a:?}: `{name}` isn't a command");
                        let help = parse_args(&s_vec(&["help", name]));
                        assert!(matches!(help, Ok(Command::Help(topic)) if topic != HelpTopic::Main), "{a:?}: `help {name}` gives {help:?}");
                    }
                }
                Parity::GuiOnly(why) => assert!(!why.trim().is_empty(), "{a:?} says no reason"),
            }
        }
    }

    #[test]
    fn argument_and_spec_parsing() {
        assert!(handles(&s_vec(&["version"])));
        assert!(handles(&s_vec(&["--version"])));
        assert!(handles(&s_vec(&["-V"])));
        assert!(handles(&s_vec(&["listremotes"])));
        assert!(handles(&s_vec(&["lsf", "."])));
        assert!(handles(&s_vec(&["lsjson", "."])));
        assert!(handles(&s_vec(&["lsd", "."])));
        assert!(handles(&s_vec(&["ls", "."])));
        assert!(handles(&s_vec(&["lsl", "."])));
        assert!(handles(&s_vec(&["size", "."])));
        assert!(handles(&s_vec(&["about", "NAS:"])));
        assert!(handles(&s_vec(&["check", "a", "b"])));
        assert!(handles(&s_vec(&["mkdir", "a"])));
        assert!(handles(&s_vec(&["copy", "a", "b"])));
        assert!(handles(&s_vec(&["copyto", "a", "b"])));
        assert!(handles(&s_vec(&["move", "a", "b"])));
        assert!(handles(&s_vec(&["moveto", "a", "b"])));
        assert!(handles(&s_vec(&["deletefile", "a"])));
        assert!(handles(&s_vec(&["purge", "a"])));
        assert!(handles(&s_vec(&["speedtest", "a"])));
        assert!(handles(&s_vec(&["help"])));
        assert!(!handles(&s_vec(&["rmdir", "a"])));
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
            Ok(Command::Lsf { path: "NAS:docs".into(), filter: Filter::DirsOnly, recursive: false, max_depth: None })
        );
        assert_eq!(
            parse_args(&s_vec(&["lsf", "NAS:docs", "-R", "--max-depth", "2"])),
            Ok(Command::Lsf { path: "NAS:docs".into(), filter: Filter::All, recursive: true, max_depth: Some(2) })
        );
        assert_eq!(
            parse_args(&s_vec(&["lsjson", "NAS:docs", "-R", "--max-depth=3"])),
            Ok(Command::LsJson { path: "NAS:docs".into(), recursive: true, max_depth: Some(3) })
        );
        assert_eq!(
            parse_args(&s_vec(&["lsd", "NAS:docs", "-R"])),
            Ok(Command::Lsd { path: "NAS:docs".into(), recursive: true, max_depth: None })
        );
        assert_eq!(
            parse_args(&s_vec(&["ls", "NAS:docs", "--max-depth", "2"])),
            Ok(Command::Ls { path: "NAS:docs".into(), max_depth: Some(2) })
        );
        assert_eq!(
            parse_args(&s_vec(&["lsl", "NAS:docs", "--max-depth=1"])),
            Ok(Command::Lsl { path: "NAS:docs".into(), max_depth: Some(1) })
        );
        assert_eq!(
            parse_args(&s_vec(&["size", "NAS:docs", "--json"])),
            Ok(Command::Size { path: "NAS:docs".into(), json: true })
        );
        assert_eq!(
            parse_args(&s_vec(&["about", "NAS:", "--json"])),
            Ok(Command::About { remote: "NAS:".into(), json: true })
        );
        assert_eq!(
            parse_args(&s_vec(&["check", "a", "b", "--one-way"])),
            Ok(Command::Check { source: "a".into(), dest: "b".into(), one_way: true })
        );
        assert_eq!(
            parse_args(&s_vec(&["copy", "a", "b", "--transfers", "4", "-v"])),
            Ok(Command::Copy { source: "a".into(), dest: "b".into(), transfers: Some(4), verbose: true, progress: false, update: false, json: false })
        );
        assert_eq!(
            parse_args(&s_vec(&["copy", "a", "b", "--transfers=2", "-P", "--json", "-u"])),
            Ok(Command::Copy { source: "a".into(), dest: "b".into(), transfers: Some(2), verbose: false, progress: true, update: true, json: true })
        );
        assert_eq!(
            parse_args(&s_vec(&["copy", "--progress", "--update", "a", "b"])),
            Ok(Command::Copy { source: "a".into(), dest: "b".into(), transfers: None, verbose: false, progress: true, update: true, json: false })
        );
        assert_eq!(
            parse_args(&s_vec(&["copyto", "a", "b", "-u", "-v"])),
            Ok(Command::CopyTo { source: "a".into(), dest: "b".into(), transfers: None, verbose: true, progress: false, update: true, json: false })
        );
        assert_eq!(
            parse_args(&s_vec(&["move", "a", "b", "--transfers", "3", "-v", "-P", "--update", "--json"])),
            Ok(Command::Move {
                source: "a".into(),
                dest: "b".into(),
                transfers: Some(3),
                verbose: true,
                progress: true,
                update: true,
                dry_run: false,
                json: true,
            })
        );
        assert_eq!(
            parse_args(&s_vec(&["moveto", "a", "b", "-u", "--dry-run"])),
            Ok(Command::MoveTo {
                source: "a".into(),
                dest: "b".into(),
                transfers: None,
                verbose: false,
                progress: false,
                update: true,
                dry_run: true,
                json: false,
            })
        );
        assert!(parse_args(&s_vec(&["move", "a", "b", "--json", "--dry-run"])).is_err());
        assert!(parse_args(&s_vec(&["moveto", "a", "b", "--json", "--dry-run"])).is_err());
        assert!(parse_args(&s_vec(&["copy", "a", "b", "--json", "--dry-run"])).is_err());
        assert!(parse_args(&s_vec(&["copyto", "a", "b", "--dry-run"])).is_err());
        assert_eq!(
            parse_args(&s_vec(&["move", "--dry-run", "a", "b"])),
            Ok(Command::Move {
                source: "a".into(),
                dest: "b".into(),
                transfers: None,
                verbose: false,
                progress: false,
                update: false,
                dry_run: true,
                json: false,
            })
        );
        assert_eq!(
            parse_args(&s_vec(&["deletefile", "a"])),
            Ok(Command::DeleteFile { path: "a".into(), dry_run: false, permanent: false })
        );
        assert_eq!(
            parse_args(&s_vec(&["deletefile", "--dry-run", "--permanent", "a"])),
            Ok(Command::DeleteFile { path: "a".into(), dry_run: true, permanent: true })
        );
        assert_eq!(
            parse_args(&s_vec(&["purge", "a"])),
            Ok(Command::Purge { path: "a".into(), dry_run: false, permanent: false })
        );
        assert_eq!(
            parse_args(&s_vec(&["purge", "a", "--dry-run", "--permanent"])),
            Ok(Command::Purge { path: "a".into(), dry_run: true, permanent: true })
        );
        assert_eq!(
            parse_args(&s_vec(&["speedtest", "NAS:"])),
            Ok(Command::Speedtest {
                target: "NAS:".into(),
                size: DEFAULT_SPEEDTEST_SIZE,
                files: 1,
                transfers: None,
                json: false,
            })
        );
        assert_eq!(
            parse_args(&s_vec(&["speedtest", "NAS:Tmp", "--size", "20M", "--files=4", "--transfers", "3", "--json"])),
            Ok(Command::Speedtest {
                target: "NAS:Tmp".into(),
                size: 20 * 1024 * 1024,
                files: 4,
                transfers: Some(3),
                json: true,
            })
        );
        assert_eq!(parse_byte_size("512K"), Ok(512 * 1024));
        assert_eq!(parse_byte_size("20m"), Ok(20 * 1024 * 1024));
        assert_eq!(parse_byte_size("2G"), Ok(2 * 1024 * 1024 * 1024));
        assert_eq!(parse_byte_size("1024"), Ok(1024));
        assert!(parse_byte_size("0").is_err());
        assert!(parse_byte_size("0M").is_err());
        assert!(parse_byte_size("10T").is_err());
        assert!(parse_byte_size("abc").is_err());
        assert_eq!(parse_args(&s_vec(&["help", "lsd"])), Ok(Command::Help(HelpTopic::Lsd)));
        assert_eq!(parse_args(&s_vec(&["help", "ls"])), Ok(Command::Help(HelpTopic::Ls)));
        assert_eq!(parse_args(&s_vec(&["help", "lsl"])), Ok(Command::Help(HelpTopic::Lsl)));
        assert_eq!(parse_args(&s_vec(&["help", "size"])), Ok(Command::Help(HelpTopic::Size)));
        assert_eq!(parse_args(&s_vec(&["help", "about"])), Ok(Command::Help(HelpTopic::About)));
        assert_eq!(parse_args(&s_vec(&["help", "check"])), Ok(Command::Help(HelpTopic::Check)));
        assert_eq!(parse_args(&s_vec(&["help", "copyto"])), Ok(Command::Help(HelpTopic::CopyTo)));
        assert_eq!(parse_args(&s_vec(&["help", "move"])), Ok(Command::Help(HelpTopic::Move)));
        assert_eq!(parse_args(&s_vec(&["help", "moveto"])), Ok(Command::Help(HelpTopic::MoveTo)));
        assert_eq!(parse_args(&s_vec(&["help", "deletefile"])), Ok(Command::Help(HelpTopic::DeleteFile)));
        assert_eq!(parse_args(&s_vec(&["help", "purge"])), Ok(Command::Help(HelpTopic::Purge)));
        assert_eq!(parse_args(&s_vec(&["help", "speedtest"])), Ok(Command::Help(HelpTopic::Speedtest)));
        assert_eq!(parse_args(&s_vec(&["lsd", "--help"])), Ok(Command::Help(HelpTopic::Lsd)));
        assert_eq!(parse_args(&s_vec(&["ls", "-h"])), Ok(Command::Help(HelpTopic::Ls)));
        assert_eq!(parse_args(&s_vec(&["lsl", "--help"])), Ok(Command::Help(HelpTopic::Lsl)));
        assert_eq!(parse_args(&s_vec(&["size", "-h"])), Ok(Command::Help(HelpTopic::Size)));
        assert_eq!(parse_args(&s_vec(&["about", "--help"])), Ok(Command::Help(HelpTopic::About)));
        assert_eq!(parse_args(&s_vec(&["check", "-h"])), Ok(Command::Help(HelpTopic::Check)));
        assert_eq!(parse_args(&s_vec(&["copyto", "--help"])), Ok(Command::Help(HelpTopic::CopyTo)));
        assert_eq!(parse_args(&s_vec(&["move", "--help"])), Ok(Command::Help(HelpTopic::Move)));
        assert_eq!(parse_args(&s_vec(&["moveto", "-h"])), Ok(Command::Help(HelpTopic::MoveTo)));
        assert_eq!(parse_args(&s_vec(&["deletefile", "-h"])), Ok(Command::Help(HelpTopic::DeleteFile)));
        assert_eq!(parse_args(&s_vec(&["purge", "--help"])), Ok(Command::Help(HelpTopic::Purge)));
        assert_eq!(parse_args(&s_vec(&["speedtest", "-h"])), Ok(Command::Help(HelpTopic::Speedtest)));

        // Usage errors.
        assert!(parse_args(&s_vec(&["lsf", "a", "--dirs-only", "--files-only"])).is_err());
        assert!(parse_args(&s_vec(&["lsf", "a", "--max-depth", "0"])).is_err());
        assert!(parse_args(&s_vec(&["lsf", "a", "--max-depth", "abc"])).is_err());
        assert!(parse_args(&s_vec(&["lsf", "a", "--max-depth"])).is_err());
        assert!(parse_args(&s_vec(&["ls", "a", "-R"])).is_err());
        assert!(parse_args(&s_vec(&["ls"])).is_err());
        assert!(parse_args(&s_vec(&["lsl"])).is_err());
        assert!(parse_args(&s_vec(&["lsd"])).is_err());
        assert!(parse_args(&s_vec(&["size"])).is_err());
        assert!(parse_args(&s_vec(&["size", "a", "--bad-flag"])).is_err());
        assert!(parse_args(&s_vec(&["about"])).is_err());
        assert!(parse_args(&s_vec(&["about", "a", "b"])).is_err());
        assert!(parse_args(&s_vec(&["check", "only-one"])).is_err());
        assert!(parse_args(&s_vec(&["check", "a", "b", "c"])).is_err());
        assert!(parse_args(&s_vec(&["check", "a", "b", "--bad-flag"])).is_err());
        assert!(parse_args(&s_vec(&["copy", "a", "b", "--transfers", "0"])).is_err());
        assert!(parse_args(&s_vec(&["copy", "a", "b", "--transfers", "99"])).is_err());
        assert!(parse_args(&s_vec(&["copy", "a", "b", "--bad-flag"])).is_err());
        assert!(parse_args(&s_vec(&["copy", "a", "b", "--dry-run"])).is_err());
        assert!(parse_args(&s_vec(&["copy", "only-one"])).is_err());
        assert!(parse_args(&s_vec(&["move", "only-one"])).is_err());
        assert!(parse_args(&s_vec(&["move", "a", "b", "--bad-flag"])).is_err());
        assert!(parse_args(&s_vec(&["deletefile"])).is_err());
        assert!(parse_args(&s_vec(&["deletefile", "a", "b"])).is_err());
        assert!(parse_args(&s_vec(&["deletefile", "a", "--bad-flag"])).is_err());
        assert!(parse_args(&s_vec(&["purge"])).is_err());
        assert!(parse_args(&s_vec(&["purge", "a", "b"])).is_err());
        assert!(parse_args(&s_vec(&["purge", "a", "--bad-flag"])).is_err());
        assert!(parse_args(&s_vec(&["speedtest"])).is_err());
        assert!(parse_args(&s_vec(&["speedtest", "a", "b"])).is_err());
        assert!(parse_args(&s_vec(&["speedtest", "a", "--size", "0"])).is_err());
        assert!(parse_args(&s_vec(&["speedtest", "a", "--size"])).is_err());
        assert!(parse_args(&s_vec(&["speedtest", "a", "--files", "0"])).is_err());
        assert!(parse_args(&s_vec(&["speedtest", "a", "--files"])).is_err());
        assert!(parse_args(&s_vec(&["speedtest", "a", "--transfers", "0"])).is_err());
        assert!(parse_args(&s_vec(&["speedtest", "a", "--bad-flag"])).is_err());
        assert!(parse_args(&s_vec(&["copyto", "only-one"])).is_err());
        assert!(parse_args(&s_vec(&["moveto", "only-one"])).is_err());
        assert!(parse_args(&s_vec(&["rmdir", "a"])).is_err());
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
            base_id: String::new(),
            base_path: Vec::new(),
            base: None,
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

    fn assert_move_counts(err: &str, moved: usize, skipped: usize, kept: usize, errors: usize) {
        let expected = tr!("cli.stats_move_counts", moved, skipped, kept, errors);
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
            base_id: String::new(),
            base_path: Vec::new(),
            base: None,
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

        // WebDAV keeps no trash: deletefile and purge must refuse and leave files intact.
        let refused: String = t!("cli.delete_permanent_refused").into();
        let (code, _, err) = run_on(&mut s, &["deletefile", "LocalDAV:Upload/file.bin"]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&refused), "{err}");
        assert!(served.join("Upload/file.bin").is_file(), "refused deletefile must not delete file");

        let (code, _, err) = run_on(&mut s, &["purge", "LocalDAV:Upload/sub"]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&refused), "{err}");
        assert!(served.join("Upload/sub/info.txt").is_file(), "refused purge must not delete folder");

        // With --permanent, deletefile removes the file on WebDAV.
        let (code, _, err) = run_on(&mut s, &["deletefile", "LocalDAV:Upload/file.bin", "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!served.join("Upload/file.bin").exists(), "permanent deletefile must remove file");

        // speedtest round-trip on WebDAV verifies SHA-256 and leaves no oe-speedtest-* folder behind.
        let (code, out, err) = run_on(&mut s, &["speedtest", "LocalDAV:", "--size", "4M", "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(&out).expect("speedtest json");
        assert_eq!(v["verified"], true, "{v}");
        assert_eq!(v["upload"]["bytes"], 4 * 1024 * 1024);
        assert_eq!(v["download"]["bytes"], 4 * 1024 * 1024);
        let leftovers: Vec<_> = std::fs::read_dir(&served)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("oe-speedtest-"))
            .collect();
        assert!(leftovers.is_empty(), "speedtest must clean up its remote folder: {leftovers:?}");
    }

    #[test]
    fn move_local_removes_arrived_keeps_skipped_and_dry_run_changes_nothing() {
        let tmp = TempDir::new("move-local");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        let fresh_dst = tmp.path().join("not-created");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("go.txt"), b"move me").unwrap();
        std::fs::write(src.join("keep.txt"), b"incoming").unwrap();
        std::fs::write(src.join("sub/inner.txt"), b"nested").unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("keep.txt"), b"stay").unwrap();

        let mut s = clean_state();

        // --dry-run on a missing dest prints resolved paths/locations and creates/moves nothing.
        let (code, out, err) = run_on(&mut s, &["move", &src.display().to_string(), &fresh_dst.display().to_string(), "--dry-run"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let src_canon = address::reach_local(&src).unwrap().loc;
        let expected_go = display_item(&src_canon, &entry_from_local_file(&src.join("go.txt")).unwrap());
        assert!(out.contains(&expected_go), "{out}");
        assert!(out.contains("keep.txt") && out.contains("sub/"), "{out}");
        assert!(out.contains(&fresh_dst.display().to_string()), "{out}");
        assert!(!fresh_dst.exists(), "dry-run must not create destination folder");
        assert!(src.join("go.txt").is_file() && src.join("sub/inner.txt").is_file());

        // Real move: contents move, source folder stays, skipped item stays at source.
        let (code, _, err) = run_on(&mut s, &["move", &src.display().to_string(), &dst.display().to_string(), "-v"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(src.is_dir(), "move moves contents of src; src folder itself stays");
        assert!(!src.join("go.txt").exists(), "moved file must leave source");
        assert!(!src.join("sub").exists(), "moved folder must leave source");
        assert_eq!(std::fs::read(src.join("keep.txt")).unwrap(), b"incoming", "skipped file must stay at source");
        assert_eq!(std::fs::read(dst.join("go.txt")).unwrap(), b"move me");
        assert_eq!(std::fs::read(dst.join("sub/inner.txt")).unwrap(), b"nested");
        assert_eq!(std::fs::read(dst.join("keep.txt")).unwrap(), b"stay");
        assert_move_counts(&err, 2, 1, 1, 0);

        // Merged folder with a skipped child: msrc{a.txt, b.txt, sub/s1.txt, sub/s2.txt} -> mdst{b.txt, sub/s2.txt}.
        // `sub` still holds s2.txt at source, so it must be reported "partly moved", counted in
        // "kept at source", and NOT counted in "moved".
        let msrc = tmp.path().join("msrc");
        let mdst = tmp.path().join("mdst");
        std::fs::create_dir_all(msrc.join("sub")).unwrap();
        std::fs::create_dir_all(mdst.join("sub")).unwrap();
        std::fs::write(msrc.join("a.txt"), b"aaaa").unwrap();
        std::fs::write(msrc.join("b.txt"), b"src-b").unwrap();
        std::fs::write(msrc.join("sub/s1.txt"), b"1111").unwrap();
        std::fs::write(msrc.join("sub/s2.txt"), b"src-s2").unwrap();
        std::fs::write(mdst.join("b.txt"), b"dst-b").unwrap();
        std::fs::write(mdst.join("sub/s2.txt"), b"dst-s2").unwrap();

        let (code, _, err) = run_on(&mut s, &["move", &msrc.display().to_string(), &mdst.display().to_string(), "-v"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!msrc.join("a.txt").exists());
        assert_eq!(std::fs::read(mdst.join("a.txt")).unwrap(), b"aaaa");
        assert_eq!(std::fs::read(msrc.join("b.txt")).unwrap(), b"src-b");
        assert_eq!(std::fs::read(mdst.join("b.txt")).unwrap(), b"dst-b");
        assert!(!msrc.join("sub/s1.txt").exists());
        assert_eq!(std::fs::read(mdst.join("sub/s1.txt")).unwrap(), b"1111");
        assert_eq!(std::fs::read(msrc.join("sub/s2.txt")).unwrap(), b"src-s2");
        assert_eq!(std::fs::read(mdst.join("sub/s2.txt")).unwrap(), b"dst-s2");

        let partly_line = tr!("cli.item_partly_moved", name = "sub");
        assert!(err.lines().any(|l| l == partly_line), "expected {partly_line:?} in:\n{err}");
        assert_move_counts(&err, 1, 1, 2, 0);

        // A merged folder whose every child was skipped moved nothing: a skip, not a partial move.
        let asrc = tmp.path().join("asrc");
        let adst = tmp.path().join("adst");
        std::fs::create_dir_all(asrc.join("sub")).unwrap();
        std::fs::create_dir_all(adst.join("sub")).unwrap();
        std::fs::write(asrc.join("sub/s.txt"), b"src-s").unwrap();
        std::fs::write(adst.join("sub/s.txt"), b"dst-s").unwrap();
        let (code, _, err) = run_on(&mut s, &["move", &asrc.display().to_string(), &adst.display().to_string(), "-v"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(asrc.join("sub/s.txt")).unwrap(), b"src-s");
        let skipped_line = tr!("cli.item_skipped", name = "sub");
        assert!(err.lines().any(|l| l == skipped_line), "expected {skipped_line:?} in:\n{err}");
        assert_move_counts(&err, 0, 1, 1, 0);
    }

    #[test]
    fn move_refuses_dest_inside_source_up_front() {
        let tmp = TempDir::new("dest-inside-src");
        let a = tmp.path().join("a");
        let sub = a.join("sub");
        let fresh_sub = a.join("newsub").join("deep");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(a.join("file.txt"), b"hello").unwrap();

        let mut s = clean_state();
        let inside_err: String = t!("cli.dest_inside_source").into();

        // Existing subfolder: refused in --dry-run and real run, nothing moved.
        for args in [
            &["move", &a.display().to_string(), &sub.display().to_string(), "--dry-run"][..],
            &["move", &a.display().to_string(), &sub.display().to_string()][..],
        ] {
            let (code, _, err) = run_on(&mut s, args);
            assert_eq!(code, EXIT_ERR, "{args:?}: {err}");
            assert!(err.contains(&inside_err), "{args:?}: {err}");
            assert!(a.join("file.txt").is_file(), "source file must remain untouched");
        }

        // Non-existent nested subfolder: refused up front without creating it.
        let (code, _, err) = run_on(&mut s, &["move", &a.display().to_string(), &fresh_sub.display().to_string()]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&inside_err), "{err}");
        assert!(!a.join("newsub").exists(), "refused move must not create destination folder");

        // Moving a single file into a subfolder of its parent IS allowed.
        let (code, _, err) = run_on(&mut s, &["move", &a.join("file.txt").display().to_string(), &sub.display().to_string()]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!a.join("file.txt").exists());
        assert_eq!(std::fs::read(sub.join("file.txt")).unwrap(), b"hello");

        // Remote same server: dest segments starting with src segments are refused.
        let fake = DropboxFake::start();
        let email = "cli-inside@cli.teste";
        openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
        s.servers.list = vec![Server::dropbox(email)];
        let seed = tmp.path().join("seed");
        std::fs::create_dir_all(&seed).unwrap();
        std::fs::write(seed.join("x.txt"), b"x").unwrap();
        let area = format!("dropbox-{email}:Area");
        let area_sub = format!("dropbox-{email}:Area/sub");
        let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &area]);
        assert_eq!(code, EXIT_OK, "{err}");

        for args in [&["move", &area, &area_sub, "--dry-run"][..], &["move", &area, &area_sub][..]] {
            let (code, _, err) = run_on(&mut s, args);
            assert_eq!(code, EXIT_ERR, "{args:?}: {err}");
            assert!(err.contains(&inside_err), "{args:?}: {err}");
            assert!(fake.has("/Area/x.txt"));
        }

        // Drive: same email + space and dest path IDs starting with src path IDs are refused.
        let drive_src = Location::Drive {
            email: "a@gmail.com".into(),
            space: Space::MyDrive,
            path: vec![("id1".into(), "Photos".into())],
        };
        let drive_sub = Location::Drive {
            email: "a@gmail.com".into(),
            space: Space::MyDrive,
            path: vec![("id1".into(), "Photos".into()), ("id2".into(), "2026".into())],
        };
        let drive_sibling = Location::Drive {
            email: "a@gmail.com".into(),
            space: Space::MyDrive,
            path: vec![("id9".into(), "Other".into())],
        };
        let drive_other_acct = Location::Drive {
            email: "b@gmail.com".into(),
            space: Space::MyDrive,
            path: vec![("id1".into(), "Photos".into()), ("id2".into(), "2026".into())],
        };
        assert_eq!(check_dest_relation(&drive_src, true, &drive_sub).unwrap_err(), inside_err);
        assert!(check_dest_relation(&drive_src, false, &drive_sub).is_ok());
        assert!(check_dest_relation(&drive_src, true, &drive_sibling).is_ok());
        assert!(check_dest_relation(&drive_src, true, &drive_other_acct).is_ok());
    }

    #[test]
    fn move_upload_and_download_on_dropbox_fake() {
        let fake = DropboxFake::start();
        let email = "cli-move@cli.teste";
        openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
        let mut s = clean_state();
        s.servers.list = vec![Server::dropbox(email)];

        let tmp = TempDir::new("move-dropbox");
        let seed = tmp.path().join("seed");
        let up = tmp.path().join("up");
        let down = tmp.path().join("down");
        std::fs::create_dir_all(&seed).unwrap();
        std::fs::create_dir_all(&up).unwrap();
        std::fs::create_dir_all(&down).unwrap();

        // Pre-populate Dropbox with one conflicting file for upload and two files for download.
        std::fs::write(seed.join("stay-local.txt"), b"remote original").unwrap();
        let remote_box = format!("dropbox-{email}:Box");
        let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &remote_box]);
        assert_eq!(code, EXIT_OK, "{err}");

        std::fs::write(up.join("oe-cli3-test-move-up.txt"), b"move upload ok").unwrap();
        std::fs::write(up.join("stay-local.txt"), b"local duplicate").unwrap();

        // Move upload: arrived file leaves local (to Recycle Bin); skipped file stays at local.
        let (code, _, err) = run_on(&mut s, &["move", &up.display().to_string(), &remote_box, "--transfers", "2", "-v"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(fake.has("/Box/oe-cli3-test-move-up.txt"));
        assert!(!up.join("oe-cli3-test-move-up.txt").exists(), "moved upload must leave local source");
        assert_eq!(std::fs::read(up.join("stay-local.txt")).unwrap(), b"local duplicate", "skipped upload must stay at local");
        assert_move_counts(&err, 1, 1, 1, 0);

        // Move download: arrived file leaves Dropbox; skipped file stays on Dropbox and locally.
        std::fs::write(down.join("stay-local.txt"), b"keep local").unwrap();
        let (code, _, err) = run_on(&mut s, &["move", &remote_box, &down.display().to_string(), "--transfers", "2", "-v"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(down.join("oe-cli3-test-move-up.txt")).unwrap(), b"move upload ok");
        assert_eq!(std::fs::read(down.join("stay-local.txt")).unwrap(), b"keep local");
        assert!(!fake.has("/Box/oe-cli3-test-move-up.txt"), "moved download must be deleted from Dropbox");
        assert!(fake.has("/Box/stay-local.txt"), "skipped download must stay on Dropbox");
        assert_move_counts(&err, 1, 1, 1, 0);
    }

    #[test]
    fn deletefile_and_purge_on_dropbox_fake_and_dry_run() {
        let fake = DropboxFake::start();
        let email = "cli-del@cli.teste";
        openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
        let mut s = clean_state();
        s.servers.list = vec![Server::dropbox(email)];

        let tmp = TempDir::new("del-dropbox");
        let seed = tmp.path().join("seed");
        std::fs::create_dir_all(seed.join("folder")).unwrap();
        std::fs::write(seed.join("solo.txt"), b"bye").unwrap();
        std::fs::write(seed.join("folder/inside.txt"), b"nested").unwrap();

        let root = format!("dropbox-{email}:Area");
        let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &root]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(fake.has("/Area/solo.txt") && fake.has("/Area/folder/inside.txt"));

        let file_spec = format!("dropbox-{email}:Area/solo.txt");
        let dir_spec = format!("dropbox-{email}:Area/folder");

        // Dry-run deletefile prints resolved remote path and leaves file untouched.
        let (code, out, err) = run_on(&mut s, &["deletefile", &file_spec, "--dry-run"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains(&file_spec), "{out}");
        assert!(fake.has("/Area/solo.txt"));

        // Real deletefile removes file and proves via relist.
        let (code, _, err) = run_on(&mut s, &["deletefile", &file_spec]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!fake.has("/Area/solo.txt"));
        let (code, out, err) = run_on(&mut s, &["lsf", &root]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!out.contains("solo.txt") && out.contains("folder/"), "{out}");

        // Dry-run purge prints resolved remote path and leaves folder untouched.
        let (code, out, err) = run_on(&mut s, &["purge", &dir_spec, "--dry-run"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains(&dir_spec), "{out}");
        assert!(fake.has("/Area/folder/inside.txt"));

        // Real purge removes folder and its contents and proves via relist.
        let (code, _, err) = run_on(&mut s, &["purge", &dir_spec]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!fake.has("/Area/folder/inside.txt"));
        let (code, out, err) = run_on(&mut s, &["lsf", &root]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.trim().is_empty(), "expected empty Area after purge, got:\n{out}");
    }

    #[test]
    fn delete_refuses_permanent_places_roots_and_type_mismatches() {
        let tg_fake = Arc::new(TelegramFake::new());
        let tg_id = 7102;
        openexplorer_telegram::open::adopt(
            tg_id,
            Arc::new(openexplorer_telegram::Account::open(tg_id, "CliTGDel", Box::new(tg_fake.clone()), None)),
        );
        let db_fake = DropboxFake::start();
        let db_email = "cli-refuse@cli.teste";
        openexplorer_dropbox::account::adopt(db_email, Arc::new(db_fake.account()));

        let mut s = clean_state();
        s.servers.list = vec![Server::telegram(tg_id, "CliTGDel"), Server::dropbox(db_email)];

        let tmp = TempDir::new("del-refuse");
        let seed = tmp.path().join("seed");
        std::fs::create_dir_all(seed.join("sub")).unwrap();
        std::fs::write(seed.join("file.txt"), b"keep").unwrap();
        std::fs::write(seed.join("sub/child.txt"), b"keep2").unwrap();

        let (code, _, err) = run_on(&mut s, &["mkdir", "telegram-CliTGDel:Area"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), "telegram-CliTGDel:Area"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let db_area = format!("dropbox-{db_email}:Area");
        let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &db_area]);
        assert_eq!(code, EXIT_OK, "{err}");

        let refused: String = t!("cli.delete_permanent_refused").into();

        // Permanent remote (Telegram): deletefile, dry-run, and purge all refuse and leave items intact.
        for args in [
            &["deletefile", "telegram-CliTGDel:Area/file.txt"][..],
            &["deletefile", "telegram-CliTGDel:Area/file.txt", "--dry-run"][..],
            &["purge", "telegram-CliTGDel:Area/sub"][..],
        ] {
            let (code, _, err) = run_on(&mut s, args);
            assert_eq!(code, EXIT_ERR, "{args:?}: {err}");
            assert!(err.contains(&refused), "{args:?}: {err}");
        }
        let (code, out, err) = run_on(&mut s, &["lsf", "telegram-CliTGDel:Area"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains("file.txt") && out.contains("sub/"), "{out}");

        // Local with skip_recycle_bin = true: permanent delete is refused.
        s.settings.skip_recycle_bin = true;
        let local_file = seed.join("file.txt").display().to_string();
        let local_dir = seed.join("sub").display().to_string();
        let (code, _, err) = run_on(&mut s, &["deletefile", &local_file]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&refused), "{err}");
        assert!(seed.join("file.txt").is_file());
        let (code, _, err) = run_on(&mut s, &["purge", &local_dir]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&refused), "{err}");
        assert!(seed.join("sub/child.txt").is_file());

        // Local dry-run with Recycle Bin enabled reports Recycle Bin and leaves items intact.
        s.settings.skip_recycle_bin = false;
        let (code, out, err) = run_on(&mut s, &["deletefile", &local_file, "--dry-run"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains("file.txt"), "{out}");
        assert!(seed.join("file.txt").is_file());
        let (code, out, err) = run_on(&mut s, &["purge", &local_dir, "--dry-run"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains("sub"), "{out}");
        assert!(seed.join("sub/child.txt").is_file());

        // Roots refused.
        let local_root = if cfg!(windows) { r"C:\" } else { "/" };
        let (code, _, err) = run_on(&mut s, &["purge", local_root, "--dry-run"]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(local_root), "{err}");

        let db_root = format!("dropbox-{db_email}:");
        let (code, _, err) = run_on(&mut s, &["purge", &db_root]);
        assert_eq!(code, EXIT_ERR, "{err}");
        let (code, _, err) = run_on(&mut s, &["deletefile", &db_root]);
        assert_eq!(code, EXIT_ERR, "{err}");

        // File vs folder type mismatches refused (local and remote).
        let (code, _, err) = run_on(&mut s, &["deletefile", &local_dir]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(seed.join("sub/child.txt").is_file());

        let (code, _, err) = run_on(&mut s, &["purge", &local_file]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(seed.join("file.txt").is_file());

        let (code, _, err) = run_on(&mut s, &["deletefile", &format!("dropbox-{db_email}:Area/sub")]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(db_fake.has("/Area/sub/child.txt"));

        let (code, _, err) = run_on(&mut s, &["purge", &format!("dropbox-{db_email}:Area/file.txt")]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(db_fake.has("/Area/file.txt"));
    }

    /// Creates a directory link (junction on Windows, symlink on Unix) from `link` to `target`.
    /// Returns `false` if the OS refuses link creation so the test skips only that assertion.
    fn try_dir_link(link: &Path, target: &Path) -> bool {
        #[cfg(windows)]
        {
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J", &link.display().to_string(), &target.display().to_string()])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|st| st.success())
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (link, target);
            false
        }
    }

    /// Creates a file symlink from `link` to `target`. Returns `false` if the OS refuses symlink
    /// creation (e.g. Windows without Developer Mode or elevation).
    fn try_file_link(link: &Path, target: &Path) -> bool {
        #[cfg(windows)]
        {
            std::process::Command::new("cmd")
                .args(["/C", "mklink", &link.display().to_string(), &target.display().to_string()])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|st| st.success())
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (link, target);
            false
        }
    }

    #[test]
    fn recursive_listings_depth_hidden_and_links_not_followed() {
        let tmp = TempDir::new("rec-local");
        let root = tmp.path().join("tree");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(root.join("sub/deep")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("top.txt"), b"12345").unwrap();
        std::fs::write(root.join(".env"), b"K=1").unwrap();
        let hidden = root.join("hidden.txt");
        std::fs::write(&hidden, b"hi").unwrap();
        #[cfg(windows)]
        mark_hidden(&hidden);
        std::fs::write(root.join("sub/mid.txt"), b"0123456789").unwrap();
        std::fs::write(root.join("sub/deep/leaf.txt"), b"abcd").unwrap();
        std::fs::write(outside.join("outside_secret.txt"), b"should-not-appear").unwrap();

        let dir_linked = try_dir_link(&root.join("linkdir"), &outside);
        let file_linked = try_file_link(&root.join("linkfile.txt"), &outside.join("outside_secret.txt"));

        let mut s = clean_state();
        let root_str = root.display().to_string();

        // Depth 1 lsf: links (junction and file symlink) are absent, with stderr notices.
        let (code, out, err) = run_on(&mut s, &["lsf", &root_str]);
        assert_eq!(code, EXIT_OK, "{err}");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines, vec![".env", "hidden.txt", "sub/", "top.txt"], "{out}");
        if dir_linked {
            assert!(!lines.iter().any(|l| l.contains("linkdir")), "junction must be skipped at depth 1: {out}");
            assert!(err.contains(&tr!("cli.notice_skipped_link", path = "linkdir")), "{err}");
        }
        if file_linked {
            assert!(!lines.iter().any(|l| l.contains("linkfile.txt")), "file symlink must be skipped at depth 1: {out}");
            assert!(err.contains(&tr!("cli.notice_skipped_link", path = "linkfile.txt")), "{err}");
        }

        // lsf -R: level-by-level (depth, path) ordering; hidden/dot included; links absent + noticed.
        let (code, out, err) = run_on(&mut s, &["lsf", &root_str, "-R"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines,
            vec![".env", "hidden.txt", "sub/", "top.txt", "sub/deep/", "sub/mid.txt", "sub/deep/leaf.txt"],
            "{out}"
        );
        if dir_linked {
            assert!(!out.contains("linkdir") && !out.contains("outside_secret.txt"), "{out}");
            assert!(err.contains(&tr!("cli.notice_skipped_link", path = "linkdir")), "{err}");
        }
        if file_linked {
            assert!(!out.contains("linkfile.txt"), "{out}");
            assert!(err.contains(&tr!("cli.notice_skipped_link", path = "linkfile.txt")), "{err}");
        }

        // lsf -R --max-depth 2: excludes depth 3 (`sub/deep/leaf.txt`), still level by level.
        let (code, out, err) = run_on(&mut s, &["lsf", &root_str, "-R", "--max-depth", "2"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines, vec![".env", "hidden.txt", "sub/", "top.txt", "sub/deep/", "sub/mid.txt"], "{out}");

        // lsf --max-depth 1: depth 1 only.
        let (code, out, err) = run_on(&mut s, &["lsf", &root_str, "--max-depth=1"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(out.lines().collect::<Vec<_>>(), vec![".env", "hidden.txt", "sub/", "top.txt"], "{out}");

        // lsjson -R --max-depth 2: level-by-level order, Path is relative with `/`, Name is last segment.
        let (code, out, err) = run_on(&mut s, &["lsjson", &root_str, "-R", "--max-depth", "2"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let arr: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap();
        let paths: Vec<&str> = arr.iter().map(|v| v["Path"].as_str().unwrap()).collect();
        assert_eq!(paths, vec![".env", "hidden.txt", "sub", "top.txt", "sub/deep", "sub/mid.txt"]);
        let mid = arr.iter().find(|v| v["Path"] == "sub/mid.txt").expect("sub/mid.txt in lsjson");
        assert_eq!(mid["Name"], "mid.txt");
        assert_eq!(mid["Size"], 10);
        assert_eq!(mid["IsDir"], false);

        // lsd depth 1 vs -R: local dirs show 0 in column 1, links skipped, level-by-level order.
        let (code, out, err) = run_on(&mut s, &["lsd", &root_str]);
        assert_eq!(code, EXIT_OK, "{err}");
        let d_lines: Vec<&str> = out.lines().collect();
        assert_eq!(d_lines.len(), 1, "{out}");
        assert!(d_lines[0].starts_with("           0 ") && d_lines[0].ends_with("        -1 sub"), "{out}");

        let (code, out, err) = run_on(&mut s, &["lsd", &root_str, "-R"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let d_lines: Vec<&str> = out.lines().collect();
        assert_eq!(d_lines.len(), 2, "{out}");
        assert!(d_lines[0].starts_with("           0 ") && d_lines[0].ends_with("        -1 sub"), "{out}");
        assert!(d_lines[1].starts_with("           0 ") && d_lines[1].ends_with("        -1 sub/deep"), "{out}");

        // ls: recursive by default, files only, width-9 right-aligned size, level-by-level, no links.
        let (code, out, err) = run_on(&mut s, &["ls", &root_str]);
        assert_eq!(code, EXIT_OK, "{err}");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines,
            vec![
                "        3 .env",
                "        2 hidden.txt",
                "        5 top.txt",
                "       10 sub/mid.txt",
                "        4 sub/deep/leaf.txt",
            ],
            "{out}"
        );

        let (code, out, err) = run_on(&mut s, &["ls", &root_str, "--max-depth", "2"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains("sub/mid.txt") && !out.contains("sub/deep/leaf.txt"), "{out}");

        // lsl: recursive files only, level-by-level, size + nanosecond timestamp + path.
        let (code, out, err) = run_on(&mut s, &["lsl", &root_str]);
        assert_eq!(code, EXIT_OK, "{err}");
        let lsl_paths: Vec<&str> = out.lines().map(|l| l.split_whitespace().last().unwrap()).collect();
        assert_eq!(lsl_paths, vec![".env", "hidden.txt", "top.txt", "sub/mid.txt", "sub/deep/leaf.txt"]);
        let mid_line = out.lines().find(|l| l.ends_with(" sub/mid.txt")).expect("sub/mid.txt in lsl");
        assert!(mid_line.starts_with("       10 "), "{mid_line}");
        let parts: Vec<&str> = mid_line.split_whitespace().collect();
        assert_eq!(parts.len(), 4, "{mid_line}");
        assert_eq!(parts[0], "10");
        assert_eq!(parts[1].len(), 10, "date YYYY-MM-DD: {mid_line}");
        assert_eq!(parts[2].len(), 18, "time HH:MM:SS.NNNNNNNNN: {mid_line}");
        assert_eq!(parts[3], "sub/mid.txt");

        // size & size --json: 5 files totaling 5 + 3 + 2 + 10 + 4 = 24 bytes (excluding links & targets).
        let (code, out, err) = run_on(&mut s, &["size", &root_str, "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let sz: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(sz["count"], 5);
        assert_eq!(sz["bytes"], 24);
        if dir_linked {
            assert!(err.contains(&tr!("cli.notice_skipped_link", path = "linkdir")), "{err}");
        }

        let (code, out, err) = run_on(&mut s, &["size", &root_str]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains("5") && out.contains("24"), "{out}");
    }

    #[test]
    fn recursive_listings_on_dropbox_fake() {
        let fake = DropboxFake::start();
        let email = "cli-rec@cli.teste";
        openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
        let mut s = clean_state();
        s.servers.list = vec![Server::dropbox(email)];

        let tmp = TempDir::new("rec-dropbox");
        let src = tmp.path().join("src");
        std::fs::create_dir_all(src.join("a/b")).unwrap();
        std::fs::write(src.join("root.txt"), b"hello").unwrap();
        std::fs::write(src.join("a/mid.txt"), b"world!!").unwrap();
        std::fs::write(src.join("a/b/deep.txt"), b"xyz").unwrap();

        let remote = format!("dropbox-{email}:Tree");
        let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &remote]);
        assert_eq!(code, EXIT_OK, "{err}");

        let (code, out, err) = run_on(&mut s, &["lsf", &remote, "-R"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines, vec!["a/", "root.txt", "a/b/", "a/mid.txt", "a/b/deep.txt"], "{out}");

        let (code, out, err) = run_on(&mut s, &["lsd", &remote, "-R"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let d_lines: Vec<&str> = out.lines().collect();
        assert_eq!(d_lines.len(), 2, "{out}");
        assert!(d_lines[0].starts_with("          -1 ") && d_lines[0].ends_with("        -1 a"), "{out}");
        assert!(d_lines[1].starts_with("          -1 ") && d_lines[1].ends_with("        -1 a/b"), "{out}");

        let (code, out, err) = run_on(&mut s, &["lsf", &remote, "-R", "--max-depth", "2"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains("a/mid.txt") && out.contains("a/b/") && !out.contains("a/b/deep.txt"), "{out}");

        let (code, out, err) = run_on(&mut s, &["lsjson", &remote, "-R"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let arr: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap();
        let deep = arr.iter().find(|v| v["Path"] == "a/b/deep.txt").unwrap();
        assert_eq!(deep["Name"], "deep.txt");
        assert_eq!(deep["Size"], 3);

        let (code, out, err) = run_on(&mut s, &["ls", &remote]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains("        5 root.txt") && out.contains("        7 a/mid.txt") && out.contains("        3 a/b/deep.txt"), "{out}");

        let (code, out, err) = run_on(&mut s, &["size", &remote, "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let sz: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(sz["count"], 3);
        assert_eq!(sz["bytes"], 15);
    }

    #[test]
    fn check_classifies_by_existence_and_size_and_supports_one_way() {
        let tmp = TempDir::new("check");
        let left = tmp.path().join("left");
        let right = tmp.path().join("right");
        std::fs::create_dir_all(left.join("sub")).unwrap();
        std::fs::create_dir_all(right.join("sub")).unwrap();
        std::fs::write(left.join("same.txt"), b"12345").unwrap();
        std::fs::write(right.join("same.txt"), b"12345").unwrap();
        std::fs::write(left.join("sub/nested.txt"), b"abc").unwrap();
        std::fs::write(right.join("sub/nested.txt"), b"abc").unwrap();

        // Give `right/same.txt` a much older mtime so Sync's modtime logic would plan a copy,
        // proving `check` classifies by existence and file size, not `row.action`.
        let older = SystemTime::now() - Duration::from_secs(3600);
        let f = std::fs::File::options().write(true).open(right.join("same.txt")).unwrap();
        let _ = f.set_modified(older);

        let mut s = clean_state();
        let l_str = left.display().to_string();
        let r_str = right.display().to_string();

        // Identical trees -> exit 0.
        let (code, _, err) = run_on(&mut s, &["check", &l_str, &r_str]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(err.contains(&tn!("cli.check_differences", 0)), "{err}");
        assert!(err.contains(&tn!("cli.check_matching", 2)), "{err}");

        // Extra file on destination only -> exit 1 normally, exit 0 with --one-way.
        std::fs::write(right.join("extra.txt"), b"only-right").unwrap();
        let (code, _, err) = run_on(&mut s, &["check", &l_str, &r_str]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains("extra.txt"), "{err}");
        assert!(err.contains(&tn!("cli.check_differences", 1)), "{err}");

        let (code, _, err) = run_on(&mut s, &["check", &l_str, &r_str, "--one-way"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!err.contains("extra.txt"), "{err}");
        assert!(err.contains(&tn!("cli.check_differences", 0)), "{err}");

        // Missing on dest + size differs + extra on dest -> 3 diffs normally, 2 with --one-way.
        std::fs::write(left.join("only_left.txt"), b"missing-dst").unwrap();
        std::fs::write(right.join("sub/nested.txt"), b"longer-bytes").unwrap();

        let (code, _, err) = run_on(&mut s, &["check", &l_str, &r_str]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains("only_left.txt") && err.contains("extra.txt") && err.contains("sub/nested.txt"), "{err}");
        assert!(err.contains(&tn!("cli.check_differences", 3)), "{err}");
        assert!(err.contains(&tn!("cli.check_matching", 1)), "{err}");

        let (code, _, err) = run_on(&mut s, &["check", &l_str, &r_str, "--one-way"]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains("only_left.txt") && err.contains("sub/nested.txt") && !err.contains("extra.txt"), "{err}");
        assert!(err.contains(&tn!("cli.check_differences", 2)), "{err}");

        // Overlapping folders refused by Sync's overlap guard.
        let (code, _, err) = run_on(&mut s, &["check", &l_str, &left.join("sub").display().to_string()]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(!err.is_empty());
    }

    #[test]
    fn about_returns_quota_on_dropbox_fake_and_refuses_unsupported() {
        let fake = DropboxFake::start();
        let email = "cli-about@cli.teste";
        openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
        let webdav = Server {
            id: "about-dav".into(),
            name: "LocalDAV".into(),
            protocol: Protocol::Dav,
            brand: None,
            host: "127.0.0.1".into(),
            port: 8080,
            user: String::new(),
            root: "/".into(),
            key: None,
            host_key: None,
            cert: None,
            connections: 4,
            implicit: false,
            base_id: String::new(),
            base_path: Vec::new(),
            base: None,
        };
        let mut s = clean_state();
        s.servers.list = vec![Server::dropbox(email), webdav, Server::telegram(7199, "CliTGAbout")];

        let tmp = TempDir::new("about");
        let seed = tmp.path().join("seed");
        std::fs::create_dir_all(&seed).unwrap();
        std::fs::write(seed.join("payload.bin"), vec![b'A'; 1234]).unwrap();

        let remote_root = format!("dropbox-{email}:");
        let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &format!("{remote_root}Data")]);
        assert_eq!(code, EXIT_OK, "{err}");

        // Human output on Dropbox fake.
        let (code, out, err) = run_on(&mut s, &["about", &remote_root]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains(t!("cli.about_total")) && out.contains(t!("cli.about_used")) && out.contains(t!("cli.about_free")), "{out}");
        assert!(!out.contains(t!("cli.about_trashed")), "Dropbox has no trash quota figure: {out}");

        // JSON output on Dropbox fake.
        let (code, out, err) = run_on(&mut s, &["about", &remote_root, "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let q: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(q["total"], 2u64 << 30);
        assert_eq!(q["used"], 1234);
        assert_eq!(q["free"], (2u64 << 30) - 1234);
        assert!(q.get("trashed").is_none() || q["trashed"].is_null(), "{q}");

        // A local path: the disk holding it, as Este Computador shows it.
        let (code, out, err) = run_on(&mut s, &["about", &seed.display().to_string(), "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let q: serde_json::Value = serde_json::from_str(&out).unwrap();
        let (total, used, free) = (q["total"].as_u64().unwrap(), q["used"].as_u64().unwrap(), q["free"].as_u64().unwrap());
        assert!(total > 0 && free <= total && used + free == total, "{q}");
        assert!(q.get("trashed").is_none(), "{q}");
        let (code, out, err) = run_on(&mut s, &["about", &seed.display().to_string()]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains(t!("cli.about_total")) && out.contains(t!("cli.about_used")) && out.contains(t!("cli.about_free")), "{out}");
        // A file: the disk holding it.
        let (code, out, err) = run_on(&mut s, &["about", &seed.join("payload.bin").display().to_string(), "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["total"], total, "{out}");
        // A path that isn't there says so.
        let gone = tmp.path().join("gone").display().to_string();
        let (code, _, err) = run_on(&mut s, &["about", &gone]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&tr!("cli.path_not_found", path = gone.as_str())), "{err}");

        // Unsupported places: WebDAV, Telegram.
        let unsupported: String = t!("cli.about_not_supported").into();
        for target in ["LocalDAV:".to_string(), "telegram-CliTGAbout:".to_string()] {
            let (code, _, err) = run_on(&mut s, &["about", &target]);
            assert_eq!(code, EXIT_ERR, "{target}: {err}");
            assert!(err.contains(&unsupported), "{target}: {err}");
        }
    }

    #[test]
    fn copy_and_move_json_output_is_machine_readable() {
        let tmp = TempDir::new("json-stats");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), b"hello world").unwrap();
        std::fs::write(src.join("b.txt"), b"12345").unwrap();

        let mut s = clean_state();

        // copy --json -v: JSON on stdout, -v lines on stderr, no human stats block on stderr.
        let (code, out, err) = run_on(&mut s, &["copy", &src.display().to_string(), &dst.display().to_string(), "--json", "-v"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(&out).expect("stdout must be valid JSON");
        assert_eq!(v["bytes"], 16);
        assert!(v["seconds"].is_number() && v["bytes_per_second"].is_number(), "{v}");
        assert_eq!(v["copied"], 2);
        assert!(v.get("moved").is_none());
        assert_eq!(v["skipped"], 0);
        assert!(v.get("partly_moved").is_none(), "copy --json must omit partly_moved: {v}");
        assert!(v.get("kept").is_none(), "copy --json must omit kept: {v}");
        assert_eq!(v["errors"], 0);
        assert_eq!(v["transfers"], 1);
        assert!(v["connections"].is_null());
        assert!(err.contains("a.txt"), "-v lines stay on stderr: {err}");
        assert!(!err.contains(&tr!("cli.stats_counts", copied = 2, skipped = 0, errors = 0)), "human stats must not print with --json:\n{err}");

        // move --json --dry-run is a usage error (exit 2).
        let (code, _, _) = run_on(&mut s, &["move", &src.display().to_string(), &dst.display().to_string(), "--json", "--dry-run"]);
        assert_eq!(code, EXIT_USAGE);

        // Two different servers emit `[a, b]` for JSON connections, one server emits a number.
        let sv_a = Server {
            id: "sv-a".into(),
            name: "A".into(),
            protocol: Protocol::Dav,
            brand: None,
            host: "10.0.0.1".into(),
            port: 80,
            user: String::new(),
            root: "/".into(),
            key: None,
            host_key: None,
            cert: None,
            connections: 3,
            implicit: false,
            base_id: String::new(),
            base_path: Vec::new(),
            base: None,
        };
        let sv_b = Server { id: "sv-b".into(), name: "B".into(), connections: 5, ..sv_a.clone() };
        let loc_a = servers::folder(&sv_a, Vec::new());
        let loc_b = servers::folder(&sv_b, Vec::new());
        let (_, text_two, json_two) = concurrency_used(&s, &loc_a, &loc_b);
        assert_eq!(text_two.as_deref(), Some("3 / 5"));
        assert_eq!(serde_json::to_value(json_two).unwrap(), serde_json::json!([3, 5]));
        let (_, text_one, json_one) = concurrency_used(&s, &loc_a, &loc_a);
        assert_eq!(text_one.as_deref(), Some("3"));
        assert_eq!(serde_json::to_value(json_one).unwrap(), serde_json::json!(3));

        // move --json with one moved, one skipped, one partly moved folder.
        let msrc = tmp.path().join("msrc");
        let mdst = tmp.path().join("mdst");
        std::fs::create_dir_all(msrc.join("sub")).unwrap();
        std::fs::create_dir_all(mdst.join("sub")).unwrap();
        std::fs::write(msrc.join("go.txt"), b"aaaa").unwrap();
        std::fs::write(msrc.join("keep.txt"), b"src").unwrap();
        std::fs::write(msrc.join("sub/s1.txt"), b"1111").unwrap();
        std::fs::write(msrc.join("sub/s2.txt"), b"src2").unwrap();
        std::fs::write(mdst.join("keep.txt"), b"dst").unwrap();
        std::fs::write(mdst.join("sub/s2.txt"), b"dst2").unwrap();

        let (code, out, err) = run_on(&mut s, &["move", &msrc.display().to_string(), &mdst.display().to_string(), "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(&out).expect("stdout must be valid JSON");
        assert_eq!(v["bytes"], 8);
        assert_eq!(v["moved"], 1);
        assert!(v.get("copied").is_none());
        assert_eq!(v["skipped"], 1);
        assert_eq!(v["partly_moved"], 1);
        assert_eq!(v["kept"], 2);
        assert_eq!(v["errors"], 0);
        assert_eq!(v["transfers"], 1);
        assert!(v["connections"].is_null());
        assert!(err.trim().is_empty(), "stderr must stay quiet without -v or errors:\n{err}");

        // Remote copy --json populates `connections` as a number.
        let fake = DropboxFake::start();
        let email = "cli-json@cli.teste";
        openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
        s.servers.list = vec![Server::dropbox(email)];
        let (code, out, err) = run_on(&mut s, &["copy", &src.display().to_string(), &format!("dropbox-{email}:JsonTest"), "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["copied"], 2);
        assert!(v["connections"].as_u64().is_some_and(|n| n > 0), "expected numeric connections: {v}");
    }

    #[test]
    fn help_uses_cli_name_env_var() {
        assert_eq!(cli_name_from(None), "openexplorer");
        assert_eq!(cli_name_from(Some("   ")), "openexplorer");
        assert_eq!(cli_name_from(Some("openexplorer-cli")), "openexplorer-cli");

        let default_help = help_text_with(HelpTopic::Main, "openexplorer");
        assert!(default_help.contains("openexplorer ") && !default_help.contains("openexplorer-cli"), "{default_help}");
        let launcher_help = help_text_with(HelpTopic::Main, "openexplorer-cli");
        assert!(launcher_help.contains("openexplorer-cli <"), "{launcher_help}");
        let check_help = help_text_with(HelpTopic::Check, "openexplorer-cli");
        assert!(check_help.contains("openexplorer-cli check "), "{check_help}");

        assert!(err_missing_arg_with("lsf", "openexplorer-cli").contains("openexplorer-cli lsf --help"));
        assert!(err_too_many_args_with("version", "openexplorer-cli").contains("openexplorer-cli version --help"));
        assert!(err_unknown_remote_with("nosuch", "openexplorer-cli").contains("openexplorer-cli listremotes"));
    }

    fn set_mtime(path: &Path, time: std::time::SystemTime) {
        let f = std::fs::File::options().write(true).open(path).unwrap();
        f.set_modified(time).unwrap();
    }

    #[test]
    fn deletes_for_good_predicate_matches_gui_delete_vs_purge_cases() {
        let mut s = clean_state();
        let tmp = TempDir::new("del-pred");
        let local_loc = Location::Local(tmp.path().to_path_buf());
        let dummy_file = Entry {
            id: "f1".into(),
            name: "f.txt".into(),
            is_dir: false,
            size: Some(4),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        };

        // Helper asserting deletes_for_good and ask_delete_item agree on Delete vs Purge.
        let check = |s: &mut State, loc: &Location, expected_permanent: bool, label: &str| {
            assert_eq!(actions::deletes_for_good(s, loc), expected_permanent, "{label}: deletes_for_good");
            s.dialog = None;
            actions::ask_delete_item(s, 0, loc.clone(), dummy_file.clone());
            let got_purge = matches!(s.dialog, Some(Dialog::Purge { .. }));
            let got_delete = matches!(s.dialog, Some(Dialog::Delete { .. }));
            assert!(got_purge || got_delete, "{label}: expected Delete or Purge dialog, got {:?}", s.dialog.is_some());
            assert_eq!(got_purge, expected_permanent, "{label}: ask_delete_item dialog mismatch");
        };

        // Local disk with Recycle Bin on vs off.
        s.settings.skip_recycle_bin = false;
        check(&mut s, &local_loc, false, "local recycle bin on");
        s.settings.skip_recycle_bin = true;
        check(&mut s, &local_loc, true, "local skip_recycle_bin");
        s.settings.skip_recycle_bin = false;

        // Windows network UNC path is always permanent.
        #[cfg(windows)]
        {
            let unc = Location::Local(PathBuf::from(r"\\server\share\dir"));
            check(&mut s, &unc, true, "windows unc");
        }

        // WebDAV server has no trash -> permanent.
        let dav = Server {
            id: "pred-dav".into(),
            name: "DAV".into(),
            protocol: Protocol::Dav,
            brand: None,
            host: "127.0.0.1".into(),
            port: 8080,
            user: String::new(),
            root: "/".into(),
            key: None,
            host_key: None,
            cert: None,
            connections: 2,
            implicit: false,
            base_id: String::new(),
            base_path: Vec::new(),
            base: None,
        };
        check(&mut s, &servers::folder(&dav, vec!["Sub".into()]), true, "webdav");

        // Telegram has no trash -> permanent.
        let tg = Server::telegram(7200, "PredTG");
        check(&mut s, &servers::folder(&tg, vec!["Area".into()]), true, "telegram");

        // Dropbox keeps deleted items -> not permanent.
        let db = Server::dropbox("pred@cli.teste");
        check(&mut s, &servers::folder(&db, vec!["Area".into()]), false, "dropbox");

        // MEGA: Cloud Drive goes to Rubbish Bin (false), Rubbish Bin & inside Incoming share delete for good (true).
        let mega_sv = Server::mega("pred-mega@cli.teste");
        check(&mut s, &servers::folder(&mega_sv, vec!["Cloud Drive".into()]), false, "mega cloud drive");
        assert!(actions::deletes_for_good(&s, &servers::folder(&mega_sv, vec!["Rubbish Bin".into()])));
        check(
            &mut s,
            &servers::folder(&mega_sv, vec!["Incoming shares".into(), "TheirFolder".into()]),
            true,
            "mega incoming share subfolder",
        );
    }

    #[test]
    fn permanent_delete_and_purge_require_flag_and_delete_for_good() {
        let tg_fake = Arc::new(TelegramFake::new());
        let tg_id = 7201;
        openexplorer_telegram::open::adopt(
            tg_id,
            Arc::new(openexplorer_telegram::Account::open(tg_id, "CliTGPerm", Box::new(tg_fake.clone()), None)),
        );

        let mut s = clean_state();
        s.servers.list = vec![Server::telegram(tg_id, "CliTGPerm")];

        let tmp = TempDir::new("perm-del");
        let dir = tmp.path().join("work");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), b"local-a").unwrap();
        std::fs::write(dir.join("sub/b.txt"), b"local-b").unwrap();

        // Seed Telegram fake as well.
        let (code, _, err) = run_on(&mut s, &["mkdir", "telegram-CliTGPerm:Area"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let (code, _, err) = run_on(&mut s, &["copy", &dir.display().to_string(), "telegram-CliTGPerm:Area"]);
        assert_eq!(code, EXIT_OK, "{err}");

        let refused: String = t!("cli.delete_permanent_refused").into();

        // 1. Local with skip_recycle_bin = true: refused without --permanent.
        s.settings.skip_recycle_bin = true;
        let a_path = dir.join("a.txt").display().to_string();
        let sub_path = dir.join("sub").display().to_string();
        let (code, _, err) = run_on(&mut s, &["deletefile", &a_path]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&refused), "{err}");
        assert!(dir.join("a.txt").is_file());

        // --dry-run --permanent prints permanent message and leaves intact.
        let (code, out, err) = run_on(&mut s, &["deletefile", &a_path, "--dry-run", "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains("a.txt"), "{out}");
        assert!(dir.join("a.txt").is_file());

        // --permanent actually deletes file & folder permanently.
        let (code, _, err) = run_on(&mut s, &["deletefile", &a_path, "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!dir.join("a.txt").exists());

        let (code, _, err) = run_on(&mut s, &["purge", &sub_path, "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!dir.join("sub").exists());

        // 2. Telegram (always permanent): refused without --permanent, allowed with --permanent.
        let (code, _, err) = run_on(&mut s, &["deletefile", "telegram-CliTGPerm:Area/a.txt"]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&refused), "{err}");

        let (code, out, err) = run_on(&mut s, &["deletefile", "telegram-CliTGPerm:Area/a.txt", "--dry-run", "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains("Area/a.txt"), "{out}");

        let (code, _, err) = run_on(&mut s, &["deletefile", "telegram-CliTGPerm:Area/a.txt", "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");

        let (code, _, err) = run_on(&mut s, &["purge", "telegram-CliTGPerm:Area/sub", "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");

        let (code, out, err) = run_on(&mut s, &["lsf", "telegram-CliTGPerm:Area"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.trim().is_empty(), "expected empty Area after permanent delete/purge, got:\n{out}");

        // 3. Roots and type mismatches are still refused even with --permanent.
        let (code, _, err) = run_on(&mut s, &["purge", "telegram-CliTGPerm:", "--permanent"]);
        assert_eq!(code, EXIT_ERR, "{err}");
        std::fs::write(dir.join("still_file.txt"), b"x").unwrap();
        let (code, _, err) = run_on(&mut s, &["purge", &dir.join("still_file.txt").display().to_string(), "--permanent"]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(dir.join("still_file.txt").is_file());
        let (code, _, err) = run_on(&mut s, &["deletefile", &dir.display().to_string(), "--permanent"]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(dir.is_dir());
    }

    #[test]
    fn update_replaces_only_newer_reports_clash_and_move_keeps_older() {
        let tmp = TempDir::new("update-flag");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(dst.join("clash")).unwrap();

        let now = std::time::SystemTime::now();
        let t_old = now - Duration::from_secs(7200);
        let t_mid = now - Duration::from_secs(3600);
        let t_new = now - Duration::from_secs(60);

        // newer.txt: src newer than dst -> should replace
        std::fs::write(src.join("newer.txt"), b"from-src-newer").unwrap();
        std::fs::write(dst.join("newer.txt"), b"old-dst").unwrap();
        set_mtime(&src.join("newer.txt"), t_new);
        set_mtime(&dst.join("newer.txt"), t_old);

        // older.txt: src older than dst -> should skip
        std::fs::write(src.join("older.txt"), b"from-src-older").unwrap();
        std::fs::write(dst.join("older.txt"), b"newer-dst").unwrap();
        set_mtime(&src.join("older.txt"), t_old);
        set_mtime(&dst.join("older.txt"), t_new);

        // same.txt: same mtime -> should skip
        std::fs::write(src.join("same.txt"), b"from-src-same").unwrap();
        std::fs::write(dst.join("same.txt"), b"dst-same").unwrap();
        set_mtime(&src.join("same.txt"), t_mid);
        set_mtime(&dst.join("same.txt"), t_mid);

        // fresh.txt: missing at dst -> should copy
        std::fs::write(src.join("fresh.txt"), b"brand-new").unwrap();
        set_mtime(&src.join("fresh.txt"), t_mid);

        // clash: file at src newer than folder at dst -> kept both as "clash (2)" and reported
        // unconditionally on stderr (never silently counted as replaced).
        std::fs::write(dst.join("clash/inside.txt"), b"stay").unwrap();
        std::fs::write(src.join("clash"), b"clash-file").unwrap();
        set_mtime(&src.join("clash"), now + Duration::from_secs(10));

        let mut s = clean_state();
        let (code, out, err) = run_on(&mut s, &["copy", &src.display().to_string(), &dst.display().to_string(), "--update", "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(&out).expect("copy --update --json");
        assert_eq!(v["replaced"], 1, "{v}");
        assert_eq!(v["copied"], 2, "{v}"); // fresh.txt + clash (kept both as clash (2))
        assert_eq!(v["skipped"], 2, "{v}"); // older.txt + same.txt
        assert_eq!(v["errors"], 0, "{v}");
        // Clash notice must appear on stderr even without -v.
        assert!(err.contains("clash"), "expected file/folder clash notice on stderr, got:\n{err}");

        assert_eq!(std::fs::read(dst.join("newer.txt")).unwrap(), b"from-src-newer");
        assert_eq!(std::fs::read(dst.join("older.txt")).unwrap(), b"newer-dst");
        assert_eq!(std::fs::read(dst.join("same.txt")).unwrap(), b"dst-same");
        assert_eq!(std::fs::read(dst.join("fresh.txt")).unwrap(), b"brand-new");
        assert!(dst.join("clash").is_dir() && dst.join("clash/inside.txt").is_file());

        // Human output with -v mentions replaced count.
        let src2 = tmp.path().join("src2");
        let dst2 = tmp.path().join("dst2");
        std::fs::create_dir_all(&src2).unwrap();
        std::fs::create_dir_all(&dst2).unwrap();
        std::fs::write(src2.join("up.txt"), b"v2").unwrap();
        std::fs::write(dst2.join("up.txt"), b"v1").unwrap();
        set_mtime(&src2.join("up.txt"), t_new);
        set_mtime(&dst2.join("up.txt"), t_old);
        let (code, _, err) = run_on(&mut s, &["copy", &src2.display().to_string(), &dst2.display().to_string(), "-u", "-v"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(err.contains(&tr!("cli.item_replaced", name = "up.txt", size = format_size_exact(2))), "{err}");
        assert!(err.contains(&tr!("cli.stats_counts_update", copied = 0, replaced = 1, skipped = 0, errors = 0)), "{err}");

        // move --update removes moved/replaced sources and keeps older source at source.
        let msrc = tmp.path().join("msrc");
        let mdst = tmp.path().join("mdst");
        std::fs::create_dir_all(&msrc).unwrap();
        std::fs::create_dir_all(&mdst).unwrap();
        std::fs::write(msrc.join("newer.txt"), b"move-newer").unwrap();
        std::fs::write(mdst.join("newer.txt"), b"old-dst").unwrap();
        set_mtime(&msrc.join("newer.txt"), t_new);
        set_mtime(&mdst.join("newer.txt"), t_old);

        std::fs::write(msrc.join("older.txt"), b"move-older").unwrap();
        std::fs::write(mdst.join("older.txt"), b"keep-dst").unwrap();
        set_mtime(&msrc.join("older.txt"), t_old);
        set_mtime(&mdst.join("older.txt"), t_new);

        let (code, out, err) = run_on(&mut s, &["move", &msrc.display().to_string(), &mdst.display().to_string(), "--update", "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(&out).expect("move --update --json");
        assert_eq!(v["replaced"], 1, "{v}");
        assert_eq!(v["moved"], 0, "{v}");
        assert_eq!(v["skipped"], 1, "{v}");
        assert_eq!(v["kept"], 1, "{v}");
        assert!(!msrc.join("newer.txt").exists(), "replaced source must be removed by move --update");
        assert_eq!(std::fs::read(mdst.join("newer.txt")).unwrap(), b"move-newer");
        assert!(msrc.join("older.txt").is_file(), "skipped older source must remain at source");
        assert_eq!(std::fs::read(mdst.join("older.txt")).unwrap(), b"keep-dst");
    }

    #[test]
    fn speedtest_local_and_dropbox_fake_and_foreign_file_blocks_cleanup() {
        let tmp = TempDir::new("speedtest");
        let local_target = tmp.path().join("target");
        std::fs::create_dir_all(&local_target).unwrap();

        let mut s = clean_state();

        // 1. Local speedtest (--json) with 2 files of 128K each.
        let (code, out, err) = run_on(
            &mut s,
            &["speedtest", &local_target.display().to_string(), "--size", "128K", "--files", "2", "--json"],
        );
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(&out).expect("speedtest json");
        assert_eq!(v["verified"], true, "{v}");
        assert_eq!(v["upload"]["bytes"], 256 * 1024);
        assert_eq!(v["download"]["bytes"], 256 * 1024);
        assert!(v["upload"]["seconds"].as_f64().is_some());
        assert!(v["download"]["seconds"].as_f64().is_some());
        assert_eq!(std::fs::read_dir(&local_target).unwrap().count(), 0, "no leftover speedtest folder");

        // 2. Dropbox fake speedtest (--json) reports numeric connections and cleans up permanently.
        let fake = DropboxFake::start();
        let email = "cli-speed-db@cli.teste";
        openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
        s.servers.list = vec![Server::dropbox(email)];
        let db_target = format!("dropbox-{email}:SpeedArea");
        let (code, _, err) = run_on(&mut s, &["mkdir", &db_target]);
        assert_eq!(code, EXIT_OK, "{err}");

        let (code, out, err) = run_on(&mut s, &["speedtest", &db_target, "--size", "64K", "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(&out).expect("dropbox speedtest json");
        assert_eq!(v["verified"], true, "{v}");
        assert_eq!(v["upload"]["bytes"], 64 * 1024);
        assert_eq!(v["download"]["bytes"], 64 * 1024);
        assert!(v["upload"]["connections"].as_u64().is_some_and(|n| n > 0), "{v}");
        let (code, out, err) = run_on(&mut s, &["lsf", &db_target]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.trim().is_empty(), "expected empty SpeedArea after speedtest, got:\n{out}");

        // 3. Foreign item or subfolder inside speedtest folder blocks cleanup and leaves folder intact.
        let folder_name = "oe-speedtest-20260101-000000-deadbeef";
        let test_dir = local_target.join(folder_name);
        std::fs::create_dir_all(&test_dir).unwrap();
        std::fs::write(test_dir.join("oe-speedtest-0001.bin"), b"ours").unwrap();
        std::fs::write(test_dir.join("user-note.txt"), b"foreign").unwrap();

        let parent_loc = address::reach_local(&local_target).unwrap().loc;
        let test_loc = address::reach_local(&test_dir).unwrap().loc;
        let mut expected = HashSet::new();
        expected.insert("oe-speedtest-0001.bin".to_string());
        expected.insert("oe-speedtest-0002.bin".to_string());
        let res = cleanup_speedtest_remote(&mut s, &parent_loc, &test_loc, folder_name, &expected);
        assert!(res.is_err(), "cleanup must refuse when a foreign item is present");
        let msg = res.unwrap_err();
        assert!(msg.contains(folder_name), "error must name folder path: {msg}");
        assert!(test_dir.join("user-note.txt").is_file(), "foreign file must stay untouched");
        assert!(test_dir.join("oe-speedtest-0001.bin").is_file(), "folder must stay intact when cleanup refuses");

        // Subfolder matching a generated name must also be refused.
        std::fs::remove_file(test_dir.join("user-note.txt")).unwrap();
        std::fs::create_dir_all(test_dir.join("oe-speedtest-0002.bin")).unwrap();
        let res = cleanup_speedtest_remote(&mut s, &parent_loc, &test_loc, folder_name, &expected);
        assert!(res.is_err(), "cleanup must refuse when a subfolder is present");
        std::fs::remove_dir(test_dir.join("oe-speedtest-0002.bin")).unwrap();

        // 4. Subset of generated files (e.g. partial upload: only 1 of 2 files) still cleans up cleanly.
        let res = cleanup_speedtest_remote(&mut s, &parent_loc, &test_loc, folder_name, &expected);
        assert!(res.is_ok(), "subset of generated files must clean up: {res:?}");
        assert!(!test_dir.exists(), "speedtest folder with subset of our files must be removed");
    }

    #[test]
    fn copyto_and_moveto_rename_and_refuse_clashes() {
        let tmp = TempDir::new("copyto-moveto");
        let src_dir = tmp.path().join("src");
        let dst_dir = tmp.path().join("dst");
        std::fs::create_dir_all(src_dir.join("folder")).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::write(src_dir.join("a.txt"), b"hello-a").unwrap();
        std::fs::write(src_dir.join("folder/inner.txt"), b"inside-folder").unwrap();

        let mut s = clean_state();

        // 1. copyto file rename.
        let (code, _, err) = run_on(
            &mut s,
            &["copyto", &src_dir.join("a.txt").display().to_string(), &dst_dir.join("b.txt").display().to_string()],
        );
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(dst_dir.join("b.txt")).unwrap(), b"hello-a");
        assert!(!dst_dir.join("a.txt").exists());
        assert!(src_dir.join("a.txt").is_file());

        // 2. copyto folder rename.
        let (code, _, err) = run_on(
            &mut s,
            &["copyto", &src_dir.join("folder").display().to_string(), &dst_dir.join("renamed_dir").display().to_string()],
        );
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(dst_dir.join("renamed_dir/inner.txt")).unwrap(), b"inside-folder");
        assert!(!dst_dir.join("folder").exists());

        // 3. copyto refuses when destination already exists.
        let (code, _, err) = run_on(
            &mut s,
            &["copyto", &src_dir.join("a.txt").display().to_string(), &dst_dir.join("b.txt").display().to_string()],
        );
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains("b.txt"), "{err}");

        // 4. copyto refuses when source's own name already exists in dest parent.
        std::fs::write(dst_dir.join("a.txt"), b"unrelated").unwrap();
        let (code, _, err) = run_on(
            &mut s,
            &["copyto", &src_dir.join("a.txt").display().to_string(), &dst_dir.join("c.txt").display().to_string()],
        );
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains("a.txt"), "{err}");
        assert!(!dst_dir.join("c.txt").exists());
        assert_eq!(std::fs::read(dst_dir.join("a.txt")).unwrap(), b"unrelated");

        // 5. moveto across folders moves and renames.
        std::fs::write(src_dir.join("m.txt"), b"move-data").unwrap();
        let (code, _, err) = run_on(
            &mut s,
            &["moveto", &src_dir.join("m.txt").display().to_string(), &dst_dir.join("moved_new.txt").display().to_string()],
        );
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!src_dir.join("m.txt").exists());
        assert_eq!(std::fs::read(dst_dir.join("moved_new.txt")).unwrap(), b"move-data");

        // 6. moveto in-place rename (same folder), including case-only rename.
        let (code, _, err) = run_on(
            &mut s,
            &["moveto", &dst_dir.join("moved_new.txt").display().to_string(), &dst_dir.join("in_place.txt").display().to_string()],
        );
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!dst_dir.join("moved_new.txt").exists());
        assert_eq!(std::fs::read(dst_dir.join("in_place.txt")).unwrap(), b"move-data");

        let (code, _, err) = run_on(
            &mut s,
            &["moveto", &dst_dir.join("in_place.txt").display().to_string(), &dst_dir.join("IN_PLACE.txt").display().to_string()],
        );
        assert_eq!(code, EXIT_OK, "{err}");
        let exact_names: Vec<String> = std::fs::read_dir(&dst_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(exact_names.iter().any(|n| n == "IN_PLACE.txt"), "case-only rename did not change case: {exact_names:?}");
        assert_eq!(std::fs::read(dst_dir.join("IN_PLACE.txt")).unwrap(), b"move-data");

        // 6b. copyto with 0 items transferred (same name already exists without -u) exits 1, never silent 0.
        let (code, _, err) = run_on(
            &mut s,
            &["copyto", &src_dir.join("a.txt").display().to_string(), &dst_dir.join("a.txt").display().to_string()],
        );
        assert_eq!(code, EXIT_ERR, "0-copied copyto must exit 1: {err}");

        // 7. copyto and moveto on Dropbox fake.
        let fake = DropboxFake::start();
        let email = "cli-copyto-db@cli.teste";
        openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
        s.servers.list = vec![Server::dropbox(email)];
        let (code, _, err) = run_on(&mut s, &["mkdir", &format!("dropbox-{email}:Dest")]);
        assert_eq!(code, EXIT_OK, "{err}");

        let (code, _, err) = run_on(
            &mut s,
            &["copyto", &src_dir.join("a.txt").display().to_string(), &format!("dropbox-{email}:Dest/remote_b.txt")],
        );
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(fake.has("/Dest/remote_b.txt"));
        assert!(!fake.has("/Dest/a.txt"));

        let (code, _, err) = run_on(
            &mut s,
            &["moveto", &format!("dropbox-{email}:Dest/remote_b.txt"), &format!("dropbox-{email}:Dest/remote_c.txt")],
        );
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(fake.has("/Dest/remote_c.txt"));
        assert!(!fake.has("/Dest/remote_b.txt"));
    }

    #[test]
    fn permanent_flag_still_uses_trash_where_trash_exists() {
        let mut s = clean_state();

        // 1. Local disk with Recycle Bin enabled: --permanent must still use the Recycle Bin.
        s.settings.skip_recycle_bin = false;
        let tmp = TempDir::new("perm-with-trash");
        let unique_name = format!("oe-cli-perm-trash-{}.txt", std::process::id());
        let local_file = tmp.path().join(&unique_name);
        std::fs::write(&local_file, b"bin").unwrap();

        let (code, out, err) = run_on(&mut s, &["deletefile", &local_file.display().to_string(), "--dry-run", "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let expected_local_dry = tr!(
            "cli.dry_run_delete_recycle_bin",
            path = display_item(&address::reach_local(tmp.path()).unwrap().loc, &entry_from_local_file(&local_file).unwrap())
        );
        assert!(out.contains(&expected_local_dry), "expected Recycle Bin dry-run wording, got:\n{out}");
        assert!(local_file.is_file());

        let undo_before = s.undo.lens().0;
        let (code, _, err) = run_on(&mut s, &["deletefile", &local_file.display().to_string(), "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!local_file.exists(), "file should be removed from folder");
        let expected_bin_status = tr!("actions.moved_to_the_recycle_bin", items = tn!("common.items", 1));
        assert_eq!(s.status, expected_bin_status, "expected Recycle Bin status, not permanent purge");
        assert_eq!(s.undo.lens().0, undo_before + 1, "Recycle Bin delete must record an undo step");

        // 2. Dropbox fake (keeps trash): --permanent must still take the trash/delete_v2 route.
        let fake = DropboxFake::start();
        let email = "cli-perm-trash-db@cli.teste";
        openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
        s.servers.list = vec![Server::dropbox(email)];
        let seed = tmp.path().join("seed");
        std::fs::create_dir_all(&seed).unwrap();
        std::fs::write(seed.join("note.txt"), b"hello").unwrap();
        let db_area = format!("dropbox-{email}:Area");
        let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &db_area]);
        assert_eq!(code, EXIT_OK, "{err}");

        let db_file = format!("{db_area}/note.txt");
        let (code, out, err) = run_on(&mut s, &["deletefile", &db_file, "--dry-run", "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains(&tr!("cli.dry_run_delete_trash", path = db_file)), "expected trash dry-run wording, got:\n{out}");
        assert!(fake.has("/Area/note.txt"));

        let undo_before = s.undo.lens().0;
        let (code, _, err) = run_on(&mut s, &["deletefile", &db_file, "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!fake.has("/Area/note.txt"));
        assert_eq!(s.undo.lens().0, undo_before + 1, "Dropbox delete with --permanent must still use dropbox::delete (undoable trash route)");
    }

    #[cfg(windows)]
    #[test]
    fn copyto_and_moveto_unicode_case_clash_refused() {
        let tmp = TempDir::new("unicode-clash");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();

        let now = std::time::SystemTime::now();
        std::fs::write(src.join("ção.txt"), b"from-src").unwrap();
        std::fs::write(dst.join("ÇÃO.txt"), b"unrelated-stay").unwrap();
        set_mtime(&src.join("ção.txt"), now - Duration::from_secs(10));
        set_mtime(&dst.join("ÇÃO.txt"), now - Duration::from_secs(3600));

        let mut s = clean_state();

        let expected_clash = tr!("cli.copyto_source_name_clash", name = "ção.txt");
        // 1. Local NTFS: copyto, copyto -u, and moveto -u must all refuse and keep ÇÃO.txt intact.
        for args in [
            vec!["copyto", "src", "dst"],
            vec!["copyto", "src", "dst", "-u"],
            vec!["moveto", "src", "dst", "-u"],
        ] {
            let src_s = src.join("ção.txt").display().to_string();
            let dst_s = dst.join("novo.txt").display().to_string();
            let mut cmd: Vec<&str> = vec![args[0], &src_s, &dst_s];
            if args.len() > 3 {
                cmd.push(args[3]);
            }
            let (code, _, err) = run_on(&mut s, &cmd);
            assert_eq!(code, EXIT_ERR, "{cmd:?} must refuse Unicode clash: {err}");
            assert!(err.contains(&expected_clash), "{cmd:?} expected clash refusal, got: {err}");
            assert!(!dst.join("novo.txt").exists(), "{cmd:?} must not create target");
            assert_eq!(std::fs::read(dst.join("ÇÃO.txt")).unwrap(), b"unrelated-stay", "{cmd:?} corrupted unrelated file");
            assert!(src.join("ção.txt").is_file(), "{cmd:?} must leave source intact");
        }

        // 2. Remote server (DropboxFake, no local fs shortcut): names_match must catch ção.txt vs ÇÃO.txt.
        let fake = DropboxFake::start();
        let email = "cli-unicode-db@cli.teste";
        openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
        s.servers.list = vec![Server::dropbox(email)];
        let (code, _, err) = run_on(&mut s, &["copy", &dst.display().to_string(), &format!("dropbox-{email}:Dest")]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(fake.has("/Dest/ÇÃO.txt"));

        let (code, _, err) = run_on(
            &mut s,
            &["copyto", &src.join("ção.txt").display().to_string(), &format!("dropbox-{email}:Dest/novo.txt"), "-u"],
        );
        assert_eq!(code, EXIT_ERR, "remote copyto -u must refuse Unicode source-name clash: {err}");
        assert!(err.contains(&expected_clash), "expected source-name clash refusal, got: {err}");
        assert!(fake.has("/Dest/ÇÃO.txt"));
        assert!(!fake.has("/Dest/novo.txt"));
    }

    #[test]
    fn max_depth_notice_printed_once_for_lsf_and_check_and_absent_with_max_depth_flag() {
        let tmp = TempDir::new("max-depth");
        let tree = tmp.path().join("t");
        let other = tmp.path().join("o");
        std::fs::create_dir_all(&other).unwrap();
        let mut cur = tree.clone();
        for _ in 0..66 {
            cur = cur.join("a");
        }
        std::fs::create_dir_all(&cur).unwrap();
        std::fs::write(cur.join("leaf.txt"), b"deep").unwrap();

        let mut s = clean_state();
        let notice = tr!("cli.notice_max_depth", max = sync::MAX_DEPTH);

        // 1. lsf -R prints MAX_DEPTH notice exactly once on stderr.
        let (code, _, err) = run_on(&mut s, &["lsf", &tree.display().to_string(), "-R"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(err.matches(&notice).count(), 1, "expected notice once in lsf -R stderr:\n{err}");

        // 2. check prints MAX_DEPTH notice exactly once on stderr.
        let (code, _, err) = run_on(&mut s, &["check", &tree.display().to_string(), &other.display().to_string()]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(err.matches(&notice).count(), 1, "expected notice once in check stderr:\n{err}");

        // 3. lsf -R --max-depth 3 must NOT emit the MAX_DEPTH notice.
        let (code, _, err) = run_on(&mut s, &["lsf", &tree.display().to_string(), "-R", "--max-depth", "3"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!err.contains(&notice), "user --max-depth 3 must not emit MAX_DEPTH notice:\n{err}");
    }

    /// Every file and folder under `root` by its path from there with `/`, a file with its size.
    fn tree_of(root: &Path) -> std::collections::BTreeMap<String, Option<u64>> {
        let mut out = std::collections::BTreeMap::new();
        let mut stack = vec![(root.to_path_buf(), String::new())];
        while let Some((dir, rel)) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap() {
                let e = e.unwrap();
                let name = e.file_name().to_string_lossy().into_owned();
                let path = if rel.is_empty() { name } else { format!("{rel}/{name}") };
                let meta = std::fs::symlink_metadata(e.path()).unwrap();
                if meta.is_dir() {
                    out.insert(path.clone(), None);
                    stack.push((e.path(), path));
                } else {
                    out.insert(path, Some(meta.len()));
                }
            }
        }
        out
    }

    /// Size and date of the app's saved syncs file, if there is one: read only, to prove a run
    /// leaves it as it was.
    fn saved_syncs_stamp() -> Option<(u64, SystemTime)> {
        let meta = std::fs::metadata(openexplorer_gdrive::config_dir().join("syncs.json")).ok()?;
        Some((meta.len(), meta.modified().ok()?))
    }

    #[test]
    fn sync_arguments_and_help() {
        assert!(handles(&s_vec(&["sync", "a", "b"])));
        assert_eq!(
            parse_args(&s_vec(&["sync", "a", "b"])),
            Ok(Command::Sync { source: "a".into(), dest: "b".into(), dry_run: false, update: false, permanent: false, json: false })
        );
        assert_eq!(
            parse_args(&s_vec(&["sync", "--dry-run", "a", "-u", "b", "--permanent"])),
            Ok(Command::Sync { source: "a".into(), dest: "b".into(), dry_run: true, update: true, permanent: true, json: false })
        );
        assert_eq!(
            parse_args(&s_vec(&["sync", "a", "b", "--update", "--json"])),
            Ok(Command::Sync { source: "a".into(), dest: "b".into(), dry_run: false, update: true, permanent: false, json: true })
        );
        assert_eq!(parse_args(&s_vec(&["sync", "--help"])), Ok(Command::Help(HelpTopic::Sync)));
        assert_eq!(parse_args(&s_vec(&["help", "sync"])), Ok(Command::Help(HelpTopic::Sync)));
        assert!(parse_args(&s_vec(&["sync", "a", "b", "--json", "--dry-run"])).is_err());
        assert!(parse_args(&s_vec(&["sync", "only-one"])).is_err());
        assert!(parse_args(&s_vec(&["sync", "a", "b", "c"])).is_err());
        assert!(parse_args(&s_vec(&["sync", "a", "b", "--transfers", "2"])).is_err());

        let help = help_text_with(HelpTopic::Sync, "openexplorer-cli");
        assert!(help.contains("openexplorer-cli sync "), "{help}");
        let main = help_text_with(HelpTopic::Main, "openexplorer-cli");
        assert!(main.contains("  sync <"), "{main}");
        assert!(err_missing_arg_with("sync", "openexplorer-cli").contains("openexplorer-cli sync --help"));
    }

    /// Deletions at the destination are made permanent (Recycle Bin skipped, as in Options) so
    /// the test never fills the maintainer's Recycle Bin: that also makes `--permanent` needed.
    #[test]
    fn sync_mirrors_local_and_permanent_deletes_need_the_flag() {
        let tmp = TempDir::new("sync-mirror");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        std::fs::create_dir_all(src.join("sub/deep")).unwrap();
        std::fs::create_dir_all(src.join("empty")).unwrap();
        std::fs::write(src.join("a.txt"), b"alpha").unwrap();
        std::fs::write(src.join("sub/b.txt"), b"beta-beta").unwrap();
        std::fs::write(src.join("sub/deep/c.bin"), vec![7u8; 300]).unwrap();
        std::fs::create_dir_all(dst.join("sub")).unwrap();
        std::fs::create_dir_all(dst.join("oldsub")).unwrap();
        std::fs::write(dst.join("a.txt"), b"old").unwrap();
        set_mtime(&dst.join("a.txt"), SystemTime::now() - Duration::from_secs(3600));
        std::fs::write(dst.join("extra.txt"), b"extra").unwrap();
        std::fs::write(dst.join("oldsub/x.txt"), b"x").unwrap();
        std::fs::write(dst.join("sub/stale.txt"), b"stale").unwrap();
        let src_tree = tree_of(&src);

        let mut s = clean_state();
        s.settings.skip_recycle_bin = true;
        let saved_before = s.sync.saved.len();
        let stamp_before = saved_syncs_stamp();
        let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());

        // Without --permanent: refused before anything changes, saying how many would go.
        let dst_before = tree_of(&dst);
        let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&tn!("cli.sync_permanent_refused", 4)), "{err}");
        assert_eq!(tree_of(&dst), dst_before, "a refused sync must change nothing");
        assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), b"old");

        // With --permanent: dest becomes identical to src, src untouched.
        let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(tree_of(&dst), src_tree, "dest must list as src does");
        assert_eq!(tree_of(&src), src_tree, "src must never change");
        assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), b"alpha");
        let counts = tr!("cli.stats_sync_counts", copied = 4, replaced = 1, deleted = 4, errors = 0);
        assert!(err.lines().any(|l| l == counts), "expected {counts:?} in:\n{err}");

        // Already identical: nothing to do, exit 0.
        let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(err.contains(t!("cli.sync_nothing_to_do")), "{err}");

        // Nothing went to saved syncs, in memory or on disk.
        assert_eq!(s.sync.saved.len(), saved_before);
        assert!(s.sync.active_saved_id.is_none());
        assert_eq!(saved_syncs_stamp(), stamp_before, "syncs.json must not be written");
    }

    #[test]
    fn sync_update_keeps_newer_destination_files() {
        let tmp = TempDir::new("sync-update");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let now = SystemTime::now();
        let (old, new) = (now - Duration::from_secs(7200), now - Duration::from_secs(60));
        std::fs::write(src.join("keep.txt"), b"src-old").unwrap();
        std::fs::write(dst.join("keep.txt"), b"dst-newer").unwrap();
        set_mtime(&src.join("keep.txt"), old);
        set_mtime(&dst.join("keep.txt"), new);
        std::fs::write(src.join("take.txt"), b"src-newer").unwrap();
        std::fs::write(dst.join("take.txt"), b"dst-old").unwrap();
        set_mtime(&src.join("take.txt"), new);
        set_mtime(&dst.join("take.txt"), old);

        let mut s = clean_state();
        let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());
        let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "-u", "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(&out).expect("sync --json");
        assert_eq!((v["replaced"].as_u64(), v["kept"].as_u64(), v["copied"].as_u64()), (Some(1), Some(1), Some(0)), "{v}");
        assert_eq!(std::fs::read(dst.join("keep.txt")).unwrap(), b"dst-newer", "--update keeps a newer dest file");
        assert_eq!(std::fs::read(dst.join("take.txt")).unwrap(), b"src-newer");

        // Only the newer dest file differs now: the counts say it is kept, not "nothing to do".
        let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "-u"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!err.contains(t!("cli.sync_nothing_to_do")), "{err}");
        let counts = tr!("cli.stats_sync_counts_update", copied = 0, replaced = 0, deleted = 0, kept = 1, errors = 0);
        assert!(err.lines().any(|l| l == counts), "expected {counts:?} in:\n{err}");
        let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "-u", "--dry-run"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let summary = tr!("cli.dry_run_sync_summary_update", copied = 0, replaced = 0, deleted = 0, kept = 1, size = format_size_exact(0));
        assert!(out.lines().any(|l| l == summary), "expected {summary:?} in:\n{out}");

        // Without --update a mirror replaces the newer dest file too.
        let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(dst.join("keep.txt")).unwrap(), b"src-old");
    }

    #[test]
    fn sync_deletes_nothing_when_a_copy_fails() {
        let tmp = TempDir::new("sync-failed-copy");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("ok.txt"), b"fine").unwrap();
        let locked = src.join("locked.txt");
        std::fs::write(&locked, b"cannot read me").unwrap();
        std::fs::write(dst.join("extra.txt"), b"must stay").unwrap();

        // Held open with no sharing, so copying it fails.
        #[cfg(windows)]
        let _lock = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).share_mode(0).open(&locked).unwrap()
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            if std::fs::read(&locked).is_ok() {
                return; // root reads it anyway: no way to make the copy fail here.
            }
        }

        let mut s = clean_state();
        s.settings.skip_recycle_bin = true;
        let (code, _, err) = run_on(&mut s, &["sync", &src.display().to_string(), &dst.display().to_string(), "--permanent"]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(dst.join("extra.txt").is_file(), "a failed copy must leave every deletion undone:\n{err}");
        assert!(err.contains(&tn!("cli.sync_deletes_skipped", 1)), "{err}");
        assert!(err.contains("locked.txt"), "{err}");
        assert_eq!(std::fs::read(dst.join("ok.txt")).unwrap(), b"fine", "the copies that can go still go");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644));
        }
    }

    #[test]
    fn sync_dry_run_changes_nothing() {
        let tmp = TempDir::new("sync-dry-run");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        let missing = tmp.path().join("not-created");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), b"alpha").unwrap();
        std::fs::write(src.join("sub/b.txt"), b"beta").unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("a.txt"), b"different").unwrap();
        std::fs::write(dst.join("extra.txt"), b"extra").unwrap();
        let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());

        let mut s = clean_state();
        s.settings.skip_recycle_bin = true;
        let before = tree_of(&dst);
        let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--dry-run", "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(tree_of(&dst), before, "--dry-run must change nothing");
        let lines: Vec<&str> = out.lines().collect();
        for want in [
            tr!("cli.dry_run_sync_replace", path = "a.txt"),
            tr!("cli.dry_run_sync_copy", path = "sub/"),
            tr!("cli.dry_run_sync_copy", path = "sub/b.txt"),
            tr!("cli.dry_run_delete_permanent", path = "extra.txt"),
            // Without --update the summary says nothing of what --update would keep.
            tr!("cli.dry_run_sync_summary", copied = 2, replaced = 1, deleted = 1, size = format_size_exact(9)),
        ] {
            assert!(lines.contains(&want.as_str()), "expected {want:?} in:\n{out}");
        }

        // Without --permanent the dry run refuses as the real run would.
        let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--dry-run"]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&tn!("cli.sync_permanent_refused", 1)), "{err}");

        // Where there is a Recycle Bin, a dry run says the deletions go there.
        s.settings.skip_recycle_bin = false;
        let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--dry-run"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains(&tr!("cli.dry_run_delete_recycle_bin", path = "extra.txt")), "{out}");
        assert_eq!(tree_of(&dst), before);

        // A destination not there yet is not created; everything would be copied.
        let (code, out, err) = run_on(&mut s, &["sync", &src_s, &missing.display().to_string(), "--dry-run"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(!missing.exists(), "--dry-run must not create the destination");
        assert!(out.contains(&tr!("cli.dry_run_sync_copy", path = "a.txt")), "{out}");

        // --json with --dry-run is a usage error, as for copy.
        let (code, _, _) = run_on(&mut s, &["sync", &src_s, &dst_s, "--dry-run", "--json"]);
        assert_eq!(code, EXIT_USAGE);
    }

    /// Each refusal is checked by its own message: the engine's comparison refuses overlapping
    /// sides as well, but only after an absent destination would have been created.
    #[test]
    fn sync_refuses_overlaps_before_changing_anything() {
        let tmp = TempDir::new("sync-overlap");
        let a = tmp.path().join("a");
        let sub = a.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(a.join("file.txt"), b"hello").unwrap();
        std::fs::write(sub.join("s.txt"), b"inner").unwrap();
        let (a_s, sub_s) = (a.display().to_string(), sub.display().to_string());
        let fresh = a.join("newsub").display().to_string();

        let mut s = clean_state();
        s.settings.skip_recycle_bin = true;
        let before = tree_of(&a);
        let same: String = t!("cli.same_source_and_dest").into();
        let inside: String = t!("cli.dest_inside_source").into();
        let around: String = t!("cli.source_inside_dest").into();
        for (args, want) in [
            (vec!["sync", &a_s, &a_s, "--permanent"], &same),
            (vec!["sync", &a_s, &sub_s, "--permanent"], &inside),
            (vec!["sync", &a_s, &fresh, "--permanent"], &inside),
            (vec!["sync", &sub_s, &a_s, "--permanent"], &around),
            (vec!["sync", &sub_s, &a_s, "--permanent", "--dry-run"], &around),
        ] {
            let (code, _, err) = run_on(&mut s, &args);
            assert_eq!(code, EXIT_ERR, "{args:?}: {err}");
            assert!(err.contains(want.as_str()), "{args:?}: expected {want:?} in {err}");
            assert_eq!(tree_of(&a), before, "{args:?} must change nothing");
        }
    }

    #[test]
    fn sync_does_not_follow_links() {
        let tmp = TempDir::new("sync-links");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(src.join("real.txt"), b"real").unwrap();
        std::fs::write(outside.join("secret.txt"), b"not to be copied").unwrap();
        if !try_dir_link(&src.join("linkdir"), &outside) {
            return; // The OS refused the link: nothing to check.
        }
        // dest has a real folder where src has the link: left alone, not deleted.
        std::fs::create_dir_all(dst.join("linkdir")).unwrap();
        std::fs::write(dst.join("linkdir/keep.txt"), b"keep").unwrap();

        let mut s = clean_state();
        s.settings.skip_recycle_bin = true;
        let (code, _, err) = run_on(&mut s, &["sync", &src.display().to_string(), &dst.display().to_string(), "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(dst.join("real.txt")).unwrap(), b"real");
        assert!(!dst.join("linkdir/secret.txt").exists(), "the link must not be followed");
        assert!(dst.join("linkdir/keep.txt").is_file(), "what dest has at a link's path stays");
        let notice = tr!("cli.notice_skipped_link", path = "linkdir");
        assert_eq!(err.matches(&notice).count(), 1, "expected the link notice once in:\n{err}");
        assert!(outside.join("secret.txt").is_file());
    }

    /// The JSON has fixed English field names: tests run in Portuguese, so a translated name
    /// would show here.
    #[test]
    fn sync_json_and_cloud_places_on_fakes() {
        assert_eq!(openexplorer_i18n::locale().id(), "pt-BR", "tests run in Portuguese");
        let fake = DropboxFake::start();
        let email = "cli-sync@cli.teste";
        openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
        let tg_fake = Arc::new(TelegramFake::new());
        let tg_id = 7301;
        openexplorer_telegram::open::adopt(tg_id, Arc::new(openexplorer_telegram::Account::open(tg_id, "CliTGSync", Box::new(tg_fake.clone()), None)));
        let mut s = clean_state();
        s.servers.list = vec![Server::dropbox(email), Server::telegram(tg_id, "CliTGSync")];

        let tmp = TempDir::new("sync-cloud");
        let seed = tmp.path().join("seed");
        let src = tmp.path().join("src");
        std::fs::create_dir_all(&seed).unwrap();
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(seed.join("a.txt"), b"old").unwrap();
        std::fs::write(seed.join("extra.txt"), b"extra").unwrap();
        std::fs::write(src.join("a.txt"), b"alpha-new").unwrap();
        std::fs::write(src.join("b.txt"), b"beta").unwrap();
        let src_s = src.display().to_string();

        // Dropbox keeps what is deleted: no --permanent needed, the deletion goes to its trash.
        let area = format!("dropbox-{email}:Mirror");
        let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &area]);
        assert_eq!(code, EXIT_OK, "{err}");
        let (code, out, err) = run_on(&mut s, &["sync", &src_s, &area, "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(out.trim()).expect("stdout must be one JSON object");
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        let mut want = vec!["bytes", "seconds", "bytes_per_second", "copied", "replaced", "deleted", "kept", "case_kept", "errors"];
        want.sort_unstable();
        let mut got = keys.clone();
        got.sort_unstable();
        assert_eq!(got, want, "{v}");
        assert_eq!((v["copied"].as_u64(), v["replaced"].as_u64(), v["deleted"].as_u64(), v["errors"].as_u64()), (Some(1), Some(1), Some(1), Some(0)), "{v}");
        assert_eq!(v["bytes"], 13);
        assert!(!fake.has("/Mirror/extra.txt") && fake.has("/Mirror/b.txt"));

        // Telegram keeps no trash: refused without --permanent, then done with it.
        let tg_area = "telegram-CliTGSync:Area";
        let (code, _, err) = run_on(&mut s, &["mkdir", tg_area]);
        assert_eq!(code, EXIT_OK, "{err}");
        let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), tg_area]);
        assert_eq!(code, EXIT_OK, "{err}");
        let (code, _, err) = run_on(&mut s, &["sync", &src_s, tg_area]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&tn!("cli.sync_permanent_refused", 1)), "{err}");
        let (_, listed, _) = run_on(&mut s, &["lsf", tg_area]);
        assert!(listed.lines().any(|l| l == "extra.txt"), "{listed}");
        let (code, _, err) = run_on(&mut s, &["sync", &src_s, tg_area, "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let (_, listed, _) = run_on(&mut s, &["lsf", tg_area]);
        let mut names: Vec<&str> = listed.lines().collect();
        names.sort_unstable();
        assert_eq!(names, vec!["a.txt", "b.txt"], "{listed}");
    }

    /// Stops the `rclone` it holds when dropped.
    struct Kill(std::process::Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// `rclone serve webdav` of `served` on `port`, listening, and the server "SyncDAV" that
    /// reaches it. The server stops when the returned [`Kill`] drops.
    fn serve_webdav(served: &Path, port: u16) -> (Kill, Server) {
        let child = std::process::Command::new("rclone")
            .args(["serve", "webdav", &served.display().to_string(), "--addr", &format!("127.0.0.1:{port}")])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("rclone on PATH");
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
            id: "cli-sync-webdav-test".into(),
            name: "SyncDAV".into(),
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
            base_id: String::new(),
            base_path: Vec::new(),
            base: None,
        };
        (guard, server)
    }

    /// `sync` to a local `rclone serve webdav`: WebDAV keeps no trash, so deletions need
    /// `--permanent`, and then dest lists as src does.
    /// Run with: `mbx test -p openexplorer -- --ignored cli::tests::sync_webdav_rclone_roundtrip`
    #[test]
    #[ignore]
    fn sync_webdav_rclone_roundtrip() {
        let tmp = TempDir::new("sync-rclone-webdav");
        let served = tmp.path().join("served");
        let src = tmp.path().join("src");
        std::fs::create_dir_all(served.join("Mirror/oldsub")).unwrap();
        std::fs::write(served.join("Mirror/extra.txt"), b"extra").unwrap();
        std::fs::write(served.join("Mirror/oldsub/x.txt"), b"x").unwrap();
        std::fs::write(served.join("Mirror/a.txt"), b"old").unwrap();
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), b"alpha-new").unwrap();
        std::fs::write(src.join("sub/b.txt"), b"beta").unwrap();

        let (_rclone, server) = serve_webdav(&served, 28592);
        let mut s = clean_state();
        s.servers.list = vec![server];
        let src_s = src.display().to_string();

        let before = tree_of(&served);
        let (code, _, err) = run_on(&mut s, &["sync", &src_s, "SyncDAV:Mirror"]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&tn!("cli.sync_permanent_refused", 3)), "{err}");
        assert_eq!(tree_of(&served), before, "a refused sync must change nothing");

        let (code, out, err) = run_on(&mut s, &["sync", &src_s, "SyncDAV:Mirror", "--permanent", "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
        assert_eq!((v["copied"].as_u64(), v["replaced"].as_u64(), v["deleted"].as_u64(), v["errors"].as_u64()), (Some(2), Some(1), Some(3), Some(0)), "{v}");
        assert_eq!(tree_of(&served.join("Mirror")), tree_of(&src));
        assert_eq!(std::fs::read(served.join("Mirror/a.txt")).unwrap(), b"alpha-new");
    }

    /// A WebDAV server on a disk that ignores case (`rclone serve webdav` of a Windows or macOS
    /// folder): the engine takes a server for one that tells case apart, so the command line's
    /// own guard keeps `docs/…` and `oe-qa-sync-case.txt` as the source's twins, replaced and
    /// said, never copied onto and then deleted.
    /// Run with: `mbx test -p openexplorer -- --ignored cli::tests::sync_keeps_case_twins_on_a_webdav_server_that_ignores_case`
    #[test]
    #[ignore]
    fn sync_keeps_case_twins_on_a_webdav_server_that_ignores_case() {
        let tmp = TempDir::new("sync-case-webdav");
        let (src, served) = (tmp.path().join("src"), tmp.path().join("served"));
        write_case_shape(&src, &served.join("Mirror"));
        if !served.join("Mirror/DOCS").exists() {
            return; // Case matters on this disk: two items, nothing to guard.
        }
        let (_rclone, server) = serve_webdav(&served, 28593);
        let mut s = clean_state();
        s.servers.list = vec![server];
        let src_s = src.display().to_string();

        let (code, out, err) = run_on(&mut s, &["sync", &src_s, "SyncDAV:Mirror", "--permanent", "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
        assert_eq!(std::fs::read(served.join("Mirror/docs/oe-qa-sync-in.txt")).unwrap(), b"source in", "{v}\n{err}");
        assert_eq!(std::fs::read(served.join("Mirror/oe-qa-sync-case.txt")).unwrap(), b"source case", "{v}\n{err}");
        assert_eq!(["copied", "replaced", "deleted", "case_kept", "errors"].map(|k| v[k].as_u64().unwrap()), [0, 2, 0, 3, 0], "{v}");
        assert!(err.contains(&tr!("cli.notice_case_kept", path = "docs/", source = "Docs/")), "{err}");
    }

    /// QA's case: `Docs/…` (source) and `docs/…` (destination) are one item where case is
    /// ignored, never a copy plus a deletion of it (the engine pairs them, see `sync::keyed`).
    fn write_case_shape(src: &Path, dst_seed: &Path) {
        std::fs::create_dir_all(src.join("Docs")).unwrap();
        std::fs::write(src.join("Docs/oe-qa-sync-in.txt"), b"source in").unwrap();
        std::fs::write(src.join("oe-qa-sync-Case.txt"), b"source case").unwrap();
        std::fs::create_dir_all(dst_seed.join("docs")).unwrap();
        std::fs::write(dst_seed.join("docs/oe-qa-sync-in.txt"), b"old in").unwrap();
        std::fs::write(dst_seed.join("oe-qa-sync-case.txt"), b"old case").unwrap();
    }

    #[test]
    fn sync_keeps_destination_names_differing_only_in_case_local() {
        let tmp = TempDir::new("sync-case-local");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        write_case_shape(&src, &dst);
        let case_insensitive = dst.join("DOCS").exists();

        // The source an hour older: its files still replace the twins, by size.
        let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
        set_mtime(&src.join("Docs/oe-qa-sync-in.txt"), hour_ago);
        set_mtime(&src.join("oe-qa-sync-Case.txt"), hour_ago);

        let mut s = clean_state();
        s.settings.skip_recycle_bin = true;
        let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());
        if !case_insensitive {
            // Where case matters the two names are two items: an ordinary mirror.
            let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent"]);
            assert_eq!(code, EXIT_OK, "{err}");
            assert_eq!(tree_of(&dst), tree_of(&src));
            return;
        }

        // A dry run: two replacements, no copy of the folder there, no deletion of them.
        let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent", "--dry-run"]);
        assert_eq!(code, EXIT_OK, "{err}");
        for path in ["docs/oe-qa-sync-in.txt", "oe-qa-sync-case.txt"] {
            let line = tr!("cli.dry_run_sync_replace", path);
            assert!(out.lines().any(|l| l == line), "expected {line:?} in:\n{out}");
        }
        assert!(!out.lines().any(|l| l == tr!("cli.dry_run_sync_copy", path = "Docs/")), "{out}");
        for path in ["docs/", "docs/oe-qa-sync-in.txt", "oe-qa-sync-case.txt"] {
            let delete = tr!("cli.dry_run_delete_permanent", path);
            assert!(!out.lines().any(|l| l == delete), "{delete:?} must not be planned:\n{out}");
        }
        assert!(out.lines().any(|l| l == tr!("cli.dry_run_sync_summary", copied = 0, replaced = 2, deleted = 0, size = format_size_exact(20))), "{out}");

        let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent", "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
        assert_eq!(std::fs::read(dst.join("docs/oe-qa-sync-in.txt")).unwrap(), b"source in", "{err}");
        assert_eq!(std::fs::read(dst.join("oe-qa-sync-case.txt")).unwrap(), b"source case", "{err}");
        let counts = |v: &serde_json::Value| ["copied", "replaced", "deleted", "errors"].map(|k| v[k].as_u64().unwrap());
        assert_eq!(counts(&v), [0, 2, 0, 0], "{v}");

        // Once alike, as one name spelled alike: nothing to do.
        let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent", "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
        assert_eq!(counts(&v), [0, 0, 0, 0], "{v}\n{err}");
    }

    /// QA's case: a file at the destination newer than its twin at the source, spelled
    /// otherwise. `-u` keeps it, as it keeps a newer file spelled alike; a mirror replaces it.
    #[test]
    fn sync_update_keeps_a_newer_case_twin() {
        let tmp = TempDir::new("sync-case-update");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let now = std::time::SystemTime::now();
        std::fs::write(src.join("oe-qa-sync-Case.txt"), b"src old").unwrap();
        set_mtime(&src.join("oe-qa-sync-Case.txt"), now - Duration::from_secs(2 * 3600));
        std::fs::write(dst.join("oe-qa-sync-case.txt"), b"dst NEWER edit").unwrap();
        set_mtime(&dst.join("oe-qa-sync-case.txt"), now - Duration::from_secs(60));
        if !dst.join("OE-QA-SYNC-CASE.TXT").exists() {
            return; // Case matters here: two items, nothing to guard.
        }
        let mut s = clean_state();
        s.settings.skip_recycle_bin = true;
        let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());
        let counts = |v: &serde_json::Value| ["copied", "replaced", "deleted", "kept", "errors"].map(|k| v[k].as_u64().unwrap());

        let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "-u", "--permanent", "--dry-run"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let summary = tr!("cli.dry_run_sync_summary_update", copied = 0, replaced = 0, deleted = 0, kept = 1, size = format_size_exact(0));
        assert!(out.lines().any(|l| l == summary), "expected {summary:?} in:\n{out}");

        let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "-u", "--permanent", "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
        assert_eq!(std::fs::read(dst.join("oe-qa-sync-case.txt")).unwrap(), b"dst NEWER edit", "-u must keep the newer file: {v}\n{err}");
        assert_eq!(counts(&v), [0, 0, 0, 1, 0], "{v}");

        let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent", "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
        assert_eq!(std::fs::read(dst.join("oe-qa-sync-case.txt")).unwrap(), b"src old", "a mirror replaces it: {v}\n{err}");
        assert_eq!(counts(&v), [0, 1, 0, 0, 0], "{v}");
    }

    /// A file at one side and a folder at the other, spelled otherwise: not one item, so not
    /// compared. The destination's stays as it was, and the failed copy is an error.
    #[test]
    fn sync_keeps_a_case_twin_of_the_other_kind() {
        let tmp = TempDir::new("sync-case-kind");
        std::fs::write(tmp.path().join("probe"), b"").unwrap();
        if !tmp.path().join("PROBE").exists() {
            return; // Case matters here: two items, nothing to guard.
        }
        let mut s = clean_state();
        s.settings.skip_recycle_bin = true;
        // (source file, destination folder) and (source folder, destination file).
        for (case, src_is_dir) in [("file-onto-folder", false), ("folder-onto-file", true)] {
            let (src, dst) = (tmp.path().join(format!("src-{case}")), tmp.path().join(format!("dst-{case}")));
            std::fs::create_dir_all(&src).unwrap();
            std::fs::create_dir_all(&dst).unwrap();
            let (src_name, dst_name) = ("oe-qa-sync-X", "oe-qa-sync-x");
            if src_is_dir {
                std::fs::create_dir_all(src.join(src_name)).unwrap();
                std::fs::write(src.join(src_name).join("in.txt"), b"source in").unwrap();
                std::fs::write(dst.join(dst_name), b"dest file").unwrap();
            } else {
                std::fs::write(src.join(src_name), b"source file").unwrap();
                std::fs::create_dir_all(dst.join(dst_name)).unwrap();
                std::fs::write(dst.join(dst_name).join("inner.txt"), b"dest inner").unwrap();
            }
            let before = tree_of(&dst);
            let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());
            let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent"]);
            assert_eq!(code, EXIT_ERR, "{case}: the failed copy is an error:\n{err}");
            assert_eq!(tree_of(&dst), before, "{case}: the destination's item stays as it was:\n{err}");
        }
    }

    /// QA's case: a link at the source (`Lnk`) and a real folder at the destination spelled
    /// otherwise (`lnk/…`). As under a link spelled alike, nothing there is deleted.
    #[test]
    fn sync_leaves_alone_a_destination_folder_whose_case_twin_is_a_source_link() {
        let tmp = TempDir::new("sync-case-src-link");
        let (src, dst, outside) = (tmp.path().join("src"), tmp.path().join("dst"), tmp.path().join("outside"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(dst.join("lnk")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("o.txt"), b"outside").unwrap();
        std::fs::write(dst.join("lnk/oe-qa-sync-keep.txt"), b"keep me").unwrap();
        if !dst.join("LNK").exists() {
            return; // Case matters here: two items, nothing to guard.
        }
        if !try_dir_link(&src.join("Lnk"), &outside) {
            eprintln!("skipped: no link could be made here");
            return;
        }
        let mut s = clean_state();
        s.settings.skip_recycle_bin = true;
        let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());
        let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent", "--dry-run"]);
        assert_eq!(code, EXIT_OK, "{err}");
        for path in ["lnk/", "lnk/oe-qa-sync-keep.txt"] {
            let delete = tr!("cli.dry_run_delete_permanent", path);
            assert!(!out.lines().any(|l| l == delete), "{delete:?} must not be planned:\n{out}");
        }
        // One item on both sides, named as the engine spells its row (the destination's here).
        assert!(err.contains(&tr!("cli.notice_skipped_link", path = "lnk")), "{err}");

        let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent", "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(dst.join("lnk/oe-qa-sync-keep.txt")).unwrap(), b"keep me", "{out}\n{err}");
        assert_eq!(std::fs::read(outside.join("o.txt")).unwrap(), b"outside");
    }

    /// QA's case: a link at the destination (`lnk` → a folder outside it) and a real folder at
    /// the source spelled otherwise (`Lnk/…`). Nothing is written through the link, as nothing
    /// is under a link spelled alike; both end the same, with exit 0 and the link's notice.
    #[test]
    fn sync_never_writes_through_a_destination_link_spelled_otherwise() {
        let tmp = TempDir::new("sync-case-dest-link");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        if !tmp.path().join("OUTSIDE").exists() {
            return; // Case matters here: two items, nothing to guard.
        }
        let mut s = clean_state();
        s.settings.skip_recycle_bin = true;
        for (case, src_name) in [("otherwise", "Lnk"), ("alike", "lnk")] {
            std::fs::write(outside.join("oe-qa-sync-f.txt"), b"PRECIOUS outside").unwrap();
            let (src, dst) = (tmp.path().join(format!("src-{case}")), tmp.path().join(format!("dst-{case}")));
            std::fs::create_dir_all(src.join(src_name)).unwrap();
            std::fs::write(src.join(src_name).join("oe-qa-sync-f.txt"), b"source f").unwrap();
            std::fs::create_dir_all(&dst).unwrap();
            if !try_dir_link(&dst.join("lnk"), &outside) {
                eprintln!("skipped: no link could be made here");
                return;
            }
            let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());
            let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent", "--json"]);
            assert_eq!(code, EXIT_OK, "{case}: {err}");
            assert_eq!(std::fs::read(outside.join("oe-qa-sync-f.txt")).unwrap(), b"PRECIOUS outside", "{case}: written through the link:\n{out}\n{err}");
            let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
            assert_eq!(["copied", "replaced", "deleted", "errors"].map(|k| v[k].as_u64().unwrap()), [0, 0, 0, 0], "{case}: {v}");
            assert!(err.contains(&tr!("cli.notice_skipped_link", path = "lnk")), "{case}: {err}");
            assert!(std::fs::symlink_metadata(dst.join("lnk")).is_ok_and(|m| !m.is_dir() || m.file_type().is_symlink()), "{case}: the link stays");
        }
    }

    #[test]
    fn sync_keeps_destination_names_differing_only_in_case_on_dropbox_fake() {
        let fake = DropboxFake::start();
        let email = "cli-sync-case@cli.teste";
        openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
        let mut s = clean_state();
        s.servers.list = vec![Server::dropbox(email)];

        let tmp = TempDir::new("sync-case-dropbox");
        let src = tmp.path().join("src");
        let seed = tmp.path().join("seed");
        write_case_shape(&src, &seed);
        let area = format!("dropbox-{email}:Area");
        let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &area]);
        assert_eq!(code, EXIT_OK, "{err}");

        let (code, out, err) = run_on(&mut s, &["sync", &src.display().to_string(), &area, "--json"]);
        assert_eq!(code, EXIT_OK, "{err}");
        let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
        assert!(fake.has("/Area/docs/oe-qa-sync-in.txt") && fake.has("/Area/oe-qa-sync-case.txt"), "dest must not end empty: {v}\n{err}");
        assert_eq!(fake.content("/Area/docs/oe-qa-sync-in.txt"), b"source in");
        assert_eq!(fake.content("/Area/oe-qa-sync-case.txt"), b"source case");
        assert_eq!(["copied", "replaced", "deleted", "errors"].map(|k| v[k].as_u64().unwrap()), [0, 2, 0, 0], "{v}");
    }

    #[test]
    fn sync_and_check_say_a_file_is_not_a_folder() {
        let tmp = TempDir::new("sync-file-arg");
        let file = tmp.path().join("one.txt");
        std::fs::write(&file, b"x").unwrap();
        let (file_s, dir_s) = (file.display().to_string(), tmp.path().join("d").display().to_string());
        let mut s = clean_state();
        let (code, _, err) = run_on(&mut s, &["sync", &file_s, &dir_s]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&tr!("cli.sync_source_is_file", path = file_s)), "{err}");
        assert!(!tmp.path().join("d").exists());
        let (code, _, err) = run_on(&mut s, &["check", &file_s, &tmp.path().display().to_string()]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&tr!("cli.check_path_is_file", path = file_s)), "{err}");
    }

    const CHILD_SRC: &str = "OE_CLI_SYNC_CHILD_SRC";
    const CHILD_DEST: &str = "OE_CLI_SYNC_CHILD_DEST";

    /// A `--dry-run` to an absent destination whose source holds the system temp folder (a
    /// home folder, a drive root): nothing may be made in the source, and nothing may stand
    /// for the destination there. The temp folder is the process's, so the run happens in a
    /// child process of this test binary with TMP and TEMP inside the source; the other tests,
    /// running at the same time, keep theirs.
    #[test]
    fn sync_dry_run_to_absent_dest_with_temp_inside_src() {
        let tmp = TempDir::new("sync-temp-inside");
        let src = tmp.path().join("src");
        let inner_temp = src.join("tmp");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::create_dir_all(&inner_temp).unwrap();
        std::fs::write(src.join("a.txt"), b"alpha").unwrap();
        std::fs::write(src.join("sub/b.txt"), b"beta").unwrap();
        let dest = tmp.path().join("absent");

        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "cli::tests::sync_dry_run_child_with_temp_inside_src", "--nocapture", "--test-threads=1"])
            .env("TMP", &inner_temp)
            .env("TEMP", &inner_temp)
            .env("TMPDIR", &inner_temp)
            .env(CHILD_SRC, &src)
            .env(CHILD_DEST, &dest)
            .output()
            .unwrap();
        let said = format!("{}{}", String::from_utf8_lossy(&child.stdout), String::from_utf8_lossy(&child.stderr));
        assert!(child.status.success(), "{said}");
        assert!(said.contains("1 passed"), "the child must have run the check:\n{said}");
        assert!(!dest.exists());
    }

    /// Run only by [`sync_dry_run_to_absent_dest_with_temp_inside_src`], in a child process;
    /// does nothing without its variables.
    #[test]
    #[ignore]
    fn sync_dry_run_child_with_temp_inside_src() {
        let (Some(src), Some(dest)) = (std::env::var_os(CHILD_SRC), std::env::var_os(CHILD_DEST)) else { return };
        let (src, dest) = (PathBuf::from(src), PathBuf::from(dest));
        assert!(std::env::temp_dir().starts_with(&src), "temp {} must be inside {}", std::env::temp_dir().display(), src.display());
        let mut s = clean_state();
        let before = tree_of(&src);
        let (code, out, err) = run_on(&mut s, &["sync", &src.display().to_string(), &dest.display().to_string(), "--dry-run"]);
        assert_eq!(code, EXIT_OK, "{err}");
        for path in ["a.txt", "sub/", "sub/b.txt"] {
            let line = tr!("cli.dry_run_sync_copy", path);
            assert!(out.lines().any(|l| l == line), "expected {line:?} in:\n{out}");
        }
        assert_eq!(tree_of(&src), before, "the source must not change");
        assert!(!dest.exists(), "--dry-run must not create the destination");
    }

    #[test]
    fn sync_reports_max_depth_like_check() {
        let tmp = TempDir::new("sync-max-depth");
        let tree = tmp.path().join("t");
        let other = tmp.path().join("o");
        std::fs::create_dir_all(&other).unwrap();
        let mut cur = tree.clone();
        for _ in 0..66 {
            cur = cur.join("a");
        }
        std::fs::create_dir_all(&cur).unwrap();
        let mut s = clean_state();
        let notice = tr!("cli.notice_max_depth", max = sync::MAX_DEPTH);
        let (code, _, err) = run_on(&mut s, &["sync", &tree.display().to_string(), &other.display().to_string(), "--dry-run"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(err.matches(&notice).count(), 1, "expected notice once in sync stderr:\n{err}");
    }

    fn segs(path: &[&str]) -> Vec<String> {
        path.iter().map(|p| p.to_string()).collect()
    }

    /// Server `NAS` holding encrypted folder `Docs/Private`.
    fn nas_with_private() -> (State, Server, Server) {
        let nas = Server {
            id: "nas".into(),
            name: "NAS".into(),
            protocol: Protocol::Sftp,
            brand: None,
            host: "10.0.0.1".into(),
            port: 22,
            user: "ana".into(),
            root: "/".into(),
            key: None,
            host_key: None,
            cert: None,
            connections: 4,
            implicit: false,
            base_id: String::new(),
            base_path: Vec::new(),
            base: None,
        };
        let private = crate::encrypted::folder_on(&nas, segs(&["Docs", "Private"]), "Private".into());
        let mut s = clean_state();
        s.servers.list = vec![nas.clone(), private.clone()];
        (s, nas, private)
    }

    /// An encrypted folder isn't a remote of its own, as it isn't an account on the Accounts
    /// page: it's reached through the folder that holds it.
    #[test]
    fn an_encrypted_folder_is_not_a_remote() {
        let (mut s, _, private) = nas_with_private();
        let (code, out, err) = run_on(&mut s, &["listremotes", "--long"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains("NAS:"), "{out}");
        assert_eq!(out.lines().count(), 1, "{out}");
        assert!(find_remote(&s, &server_remote_name(&private)).is_err());
    }

    /// A server path at or inside a kept encrypted folder is that encrypted folder's own place,
    /// the path below it kept; shown, it's the place it's kept; one beside it stays as stored;
    /// and a folder copied into the encrypted folder it holds is a copy into itself.
    #[test]
    fn a_server_path_in_an_encrypted_folder_goes_into_it() {
        let (s, nas, private) = nas_with_private();
        let place = |rel: &str| server_place(&s, &nas, rel, rel).unwrap();
        let (loc, server, path) = place("Docs/Private/Sub/x");
        assert_eq!(loc, servers::folder(&private, segs(&["Sub", "x"])));
        assert_eq!((server.id.as_str(), path), (private.id.as_str(), segs(&["Sub", "x"])));
        assert_eq!(place("Docs/Private").0, servers::folder(&private, Vec::new()));
        assert_eq!(place("Docs/Other").0, servers::folder(&nas, segs(&["Docs", "Other"])));
        assert_eq!(place("Docs/PrivateX").0, servers::folder(&nas, segs(&["Docs", "PrivateX"])));
        assert_eq!(display_location(&place("Docs/Private/Sub").0), "NAS:Docs/Private/Sub");
        let docs = servers::folder(&nas, segs(&["Docs"]));
        assert_eq!(check_dest_relation(&docs, true, &place("Docs/Private/Sub").0).unwrap_err(), t!("cli.dest_inside_source"));
        assert!(check_dest_relation(&docs, true, &place("Other").0).is_ok());
        // Read as typed: `.` steps dropped, `..` ones refused; other capitals refused too.
        assert_eq!(place("Docs/./Private/Sub").0, servers::folder(&private, segs(&["Sub"])));
        assert_eq!(server_place(&s, &nas, "Docs/X/../Private", "p").unwrap_err(), tr!("cli.invalid_remote_address", path = "p"));
        let other_case = tr!("cli.encrypted_folder_spelled_differently", path = "p", kept = "NAS:Docs/Private");
        assert_eq!(server_place(&s, &nas, "docs/PRIVATE/Sub", "p").unwrap_err(), other_case);
        assert_eq!(server_place(&s, &nas, "Docs/private", "p").unwrap_err(), other_case);
    }

    /// Through the command line, a kept encrypted folder is used as the app uses it: a copy
    /// into it is stored encrypted, listed and read back under its real names, an item in it
    /// is the encrypted folder's, the folder itself an item of the one holding it, and a file
    /// deleted in it goes through its encryption.
    #[test]
    fn a_kept_encrypted_folder_is_used_through_its_encryption() {
        let fake = DropboxFake::start();
        let email = "cli-crypt@cli.teste";
        openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
        let account = Server::dropbox(email);
        fake.make_dir("/Docs/Private");
        let private = Server {
            id: format!("teste-cli-crypt-{}", std::process::id()),
            ..crate::encrypted::folder_on(&account, segs(&["Docs", "Private"]), "Private".into())
        };
        openexplorer_remote::store::hold(&private.id, "s3nha");
        let mut s = clean_state();
        s.servers.list = vec![account.clone(), private.clone()];

        let tmp = TempDir::new("crypt");
        let src = tmp.path().join("up");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("secret.txt"), b"plain words").unwrap();
        let inside = format!("dropbox-{email}:Docs/Private");
        let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &inside]);
        assert_eq!(code, EXIT_OK, "{err}");
        // Stored under a name and with bytes only its password reads.
        assert!(!fake.has("/Docs/Private/secret.txt"));
        let stored = servers::with(&s.servers.pool, &account, |c| c.list("/Docs/Private")).unwrap();
        assert_eq!(stored.len(), 1, "{stored:?}");
        assert_ne!(fake.content(&format!("/Docs/Private/{}", stored[0].name)), b"plain words");

        let (code, out, err) = run_on(&mut s, &["lsf", &inside]);
        assert_eq!((code, out.trim()), (EXIT_OK, "secret.txt"), "{err}");
        let down = tmp.path().join("down");
        let (code, _, err) = run_on(&mut s, &["copy", &inside, &down.display().to_string()]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(std::fs::read(down.join("secret.txt")).unwrap(), b"plain words");
        // Moved to another place under a new name, it's copied there as the app copies it (its
        // stored files, as kept), the original left in place.
        let got = tmp.path().join("got");
        let (code, _, err) = run_on(&mut s, &["moveto", &inside, &got.display().to_string()]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(err.contains(&*t!("encrypted.copying_not_moving_it_holds")), "{err}");
        let copied: Vec<_> = std::fs::read_dir(&got).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(copied, [std::ffi::OsString::from(&stored[0].name)]);
        assert_eq!(servers::with(&s.servers.pool, &account, |c| c.list("/Docs/Private")).unwrap().len(), 1);
        // One whose password isn't kept here says so.
        fake.make_dir("/Docs/Locked");
        let locked = Server { id: format!("{}-locked", private.id), ..crate::encrypted::folder_on(&account, segs(&["Docs", "Locked"]), "Locked".into()) };
        s.servers.list.push(locked);
        let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &format!("dropbox-{email}:Docs/Locked")]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&*t!("remote.crypt_password_needed")), "{err}");
        assert!(!fake.has("/Docs/Locked/secret.txt"));
        // One whose kept password no longer opens it (rewritten with another): nothing written.
        openexplorer_remote::store::hold(&private.id, "other");
        s.servers.pool.forget(&private.id);
        let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &format!("{inside}/Sub")]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&*t!("remote.crypt_wrong_password")), "{err}");
        assert_eq!(servers::with(&s.servers.pool, &account, |c| c.list("/Docs/Private")).unwrap().len(), 1);
        openexplorer_remote::store::hold(&private.id, "s3nha");
        s.servers.pool.forget(&private.id);
        // Spelled with other capitals, which Dropbox takes for the same folder: refused.
        let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &format!("dropbox-{email}:docs/private")]);
        assert_eq!(code, EXIT_ERR, "{err}");
        assert!(err.contains(&format!("dropbox-{email}:Docs/Private")), "{err}");
        assert!(!fake.has("/Docs/Private/secret.txt"));
        assert_eq!(servers::with(&s.servers.pool, &account, |c| c.list("/Docs/Private")).unwrap().len(), 1);
        // The folder itself named so, to move or delete it: refused too.
        let other_case = tr!("cli.encrypted_folder_spelled_differently", path = format!("dropbox-{email}:docs/private"), kept = inside.clone());
        assert_eq!(resolve_item(&mut s, &format!("dropbox-{email}:docs/private")).unwrap_err(), other_case);

        let (parent, item) = resolve_item(&mut s, &format!("{inside}/secret.txt")).unwrap();
        assert_eq!((parent, item.name.as_str()), (servers::folder(&private, Vec::new()), "secret.txt"));
        let (parent, item) = resolve_item(&mut s, &inside).unwrap();
        assert_eq!((parent, item.name.as_str(), item.is_dir), (servers::folder(&account, segs(&["Docs"])), "Private", true));

        let (code, _, err) = run_on(&mut s, &["deletefile", &format!("{inside}/secret.txt"), "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(servers::with(&s.servers.pool, &account, |c| c.list("/Docs/Private")).unwrap().is_empty());
        assert!(fake.has("/Docs/Private"));
    }
}
