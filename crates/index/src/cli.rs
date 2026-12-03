//! The search service's commands. They aren't a program of their own: the app's executable runs
//! them when its first argument is [`ARG`] (`openexplorer index …`), so one file is both the app
//! and the service, as `Everything.exe -svc` is Everything's.
//!
//! - Windows: `index service` is what Windows starts (the service itself); `index install
//!   [--report <arquivo>]` and `index uninstall`, as an administrator (the app asks Windows);
//!   `index console [--walk]`, the service in this window, to try it; `--walk` lists folders
//!   instead of reading the MFT, which needs no administrator (the app then needs
//!   `OE_INDEX_CONSOLE=1`).
//! - Linux: `index serve`, the service (the app starts it when it isn't running); `index
//!   install` and `index uninstall`: start it at login through systemd, or stop that. No root.

/// The first argument that makes the app's executable the search service.
pub const ARG: &str = "index";

/// An argument followed by a language ("pt-BR", "en") that has a command speak it rather than
/// the system's language.
#[cfg(windows)]
pub(crate) const LANGUAGE: &str = "--language";

/// Attaches to the parent terminal in release builds (`windows_subsystem = "windows"`), keeping
/// any standard stream that is already redirected, so CLI commands like
/// `openexplorer index console --walk` and `openexplorer copy -P a b > out.txt` print to
/// PowerShell / cmd. Attached even when every stream is redirected: Ctrl+C reaches only a
/// program in the console, and the launcher leaves stopping to it.
#[cfg(windows)]
pub fn attach_parent_console() {
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const STD_ERROR_HANDLE: u32 = (-12i32) as u32;
    const INVALID_HANDLE: isize = -1;
    unsafe extern "system" {
        fn AttachConsole(dwProcessId: u32) -> i32;
        fn GetStdHandle(nStdHandle: u32) -> isize;
        fn SetStdHandle(nStdHandle: u32, hHandle: isize) -> i32;
    }
    unsafe {
        let streams = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|which| (which, GetStdHandle(which)));
        if AttachConsole(ATTACH_PARENT_PROCESS) != 0 {
            for (which, handle) in streams {
                if handle != 0 && handle != INVALID_HANDLE {
                    let _ = SetStdHandle(which, handle);
                }
            }
        }
    }
}

/// Runs the command in `args` (what follows [`ARG`]) and returns the process's exit code.
#[cfg(windows)]
pub fn run(args: &[String]) -> i32 {
    use crate::service;
    let sub = args.first().map(String::as_str);
    if sub != Some("service") {
        attach_parent_console();
    }
    // The installer the app runs as an administrator speaks the app's language (see
    // `service::install_elevated`). The service itself, and a command typed in a terminal,
    // follow the system's language.
    let asked = args.iter().position(|a| a == LANGUAGE).and_then(|i| args.get(i + 1));
    if !asked.is_some_and(|id| openexplorer_i18n::set_locale(id)) {
        openexplorer_i18n::set_locale(openexplorer_i18n::system_locale());
    }
    if matches!(sub, Some("help" | "--help" | "-h")) {
        println!("{}", openexplorer_i18n::t!("index.usage_openexplorer_index_install_uninstall"));
        return 0;
    }
    let result = match sub {
        None | Some("service") => service::dispatch()
            .map_err(|e| openexplorer_i18n::tr!("index.error_usage_openexplorer_index_install", error = e)),
        Some("install") => service::install(),
        Some("uninstall") => service::uninstall(),
        Some("console") => service::run(args.iter().any(|a| a == "--walk")),
        Some(other) => Err(openexplorer_i18n::tr!("index.unknown_command_command_usage_openexplorer_index_install", command = other)),
    };
    let Err(e) = result else { return 0 };
    // Run elevated, this must not write through a link someone left at that path: only a new
    // file is written.
    if let Some(i) = args.iter().position(|a| a == "--report")
        && let Some(path) = args.get(i + 1)
        && let Ok(mut f) = std::fs::OpenOptions::new().write(true).create_new(true).open(path)
    {
        use std::io::Write;
        let _ = f.write_all(e.as_bytes());
    }
    eprintln!("{e}");
    1
}

/// Runs the command in `args` (what follows [`ARG`]) and returns the process's exit code.
#[cfg(target_os = "linux")]
pub fn run(args: &[String]) -> i32 {
    use crate::unix;
    // The service runs on its own and follows the system's language, as a command typed in a
    // terminal does.
    openexplorer_i18n::set_locale(openexplorer_i18n::system_locale());
    if matches!(args.first().map(String::as_str), Some("help" | "--help" | "-h")) {
        println!("{}", openexplorer_i18n::t!("index.usage_openexplorer_index_serve_install"));
        return 0;
    }
    let result = match args.first().map(String::as_str) {
        None | Some("serve" | "console") => unix::run(),
        Some("install") => unix::install(),
        Some("uninstall") => unix::uninstall(),
        Some(other) => Err(openexplorer_i18n::tr!("index.unknown_command_command_usage_openexplorer", command = other)),
    };
    let Err(e) = result else { return 0 };
    eprintln!("{e}");
    1
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn run(_: &[String]) -> i32 {
    eprintln!("{}", openexplorer_i18n::t!("index.the_search_service_exists_only"));
    1
}
