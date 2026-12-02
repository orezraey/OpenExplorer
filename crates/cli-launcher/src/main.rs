//! Console launcher for Open Explorer on Windows (`openexplorer-cli.exe`).
//!
//! `openexplorer.exe` uses the Windows GUI subsystem so opening the app never flashes a terminal.
//! Because GUI-subsystem programs return immediately to PowerShell/cmd, this tiny console wrapper
//! forwards every argument and standard stream to the sibling `openexplorer.exe`, waits for it,
//! and propagates its exit code. A kill-on-close Job Object ensures Ctrl+C also stops the child.

#[cfg(windows)]
fn main() {
    use std::process::Command;

    // Keep the Job Object handle open for the process lifetime: if Ctrl+C terminates this
    // launcher, Windows closes the handle and kills the spawned `openexplorer.exe` too.
    let _job = attach_kill_on_close_job();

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
