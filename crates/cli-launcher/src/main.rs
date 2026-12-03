//! Console launcher for Open Explorer on Windows (`openexplorer-cli.exe`).
//!
//! `openexplorer.exe` uses the Windows GUI subsystem so opening the app never flashes a terminal.
//! Because GUI-subsystem programs return immediately to PowerShell/cmd, this tiny console wrapper
//! forwards every argument and standard stream to the sibling `openexplorer.exe`, waits for it,
//! and propagates its exit code. Ctrl+C reaches the child too, which stops a copy cleanly and
//! exits; the launcher waits for it. A kill-on-close Job Object ends the child with the launcher
//! when the launcher is ended some other way.

#[cfg(windows)]
fn main() {
    use std::process::Command;

    // Keep the Job Object handle open for the process lifetime: if this launcher is ended,
    // Windows closes the handle and kills the spawned `openexplorer.exe` too.
    let _job = attach_kill_on_close_job();
    wait_for_the_child_on_ctrl_c();

    let exe = match std::env::current_exe() {
        Ok(path) => path.with_file_name("openexplorer.exe"),
        Err(e) => {
            eprintln!("openexplorer-cli: couldn't locate launcher executable: {e}");
            std::process::exit(1);
        }
    };
    if !exe.is_file() {
        eprintln!("openexplorer-cli: openexplorer.exe not found at {}", exe.display());
        std::process::exit(1);
    }

    // With no command the app would open its window, tied to this terminal and its job: show
    // the command line's help instead.
    let mut args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        args.push("help".into());
    }
    let status = match Command::new(&exe)
        .env("OPENEXPLORER_CLI_NAME", "openexplorer-cli")
        .args(&args)
        .status()
    {
        Ok(s) => s,
        Err(e) => {
            eprintln!("openexplorer-cli: couldn't run {}: {e}", exe.display());
            std::process::exit(1);
        }
    };
    std::process::exit(status.code().unwrap_or(1));
}

/// Ctrl+C goes to every program in the console, the child included: the child stops its copy
/// cleanly (taking a half-copied file away) and exits, and this launcher waits for it instead
/// of ending first and taking the child down with it through the job. A child still running
/// ten seconds on is ended through the job, as before; a big file's half is in a part file. On
/// the console closing it waits as long as Windows lets it (five seconds).
#[cfg(windows)]
fn wait_for_the_child_on_ctrl_c() {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler};
    unsafe extern "system" fn heard(event: u32) -> windows_sys::core::BOOL {
        // Returning 0 hands the event to Windows, which ends this launcher. Until then the main
        // thread ends the process itself as soon as the child exits.
        let grace = match event {
            CTRL_C_EVENT | CTRL_BREAK_EVENT => 10_000,
            CTRL_CLOSE_EVENT => 4_500,
            _ => 0,
        };
        std::thread::sleep(std::time::Duration::from_millis(grace));
        0
    }
    // SAFETY: a handler with the signature Windows calls, for the whole process.
    unsafe { SetConsoleCtrlHandler(Some(heard), 1) };
}

#[cfg(windows)]
fn attach_kill_on_close_job() -> windows_sys::Win32::Foundation::HANDLE {
    use std::mem::{size_of, zeroed};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    // SAFETY: Standard Win32 Job Object setup on the current process before spawning any child.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job.is_null() {
            return null_mut();
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let _ = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        let _ = AssignProcessToJobObject(job, GetCurrentProcess());
        job
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Windows only; run openexplorer directly");
    std::process::exit(1);
}
