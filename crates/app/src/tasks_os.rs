//! The scheduled tasks with the app closed: the system's scheduler starts `openexplorer --run-task
//! due` at the tasks' times and `openexplorer --run-task login` at sign-in (see
//! `tasks::run_in_background`). Two jobs at most, each only while an enabled task needs it, never
//! one per task: the times job's triggers are one pure function of the tasks ([`jobs`]), and the
//! run sorts out which task is due (the days, weeks, months, the end). On Windows through Task
//! Scheduler; on Linux a systemd user timer and an XDG autostart entry; on macOS two launchd
//! agents; elsewhere the tasks run while the app is open, as before.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::NaiveTime;

use crate::tasks::{Task, Trigger};
use crate::tasks_ui::TasksUi;

/// Task Scheduler takes at most 48 triggers in one task.
const MAX_TRIGGERS: usize = 48;

/// A daily trigger of the times job: at `at`, and then every `every` minutes for `span` minutes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Daily {
    pub at: NaiveTime,
    pub repeat: Option<Every>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Every {
    pub every: u32,
    pub span: u32,
}

/// What the system's scheduler holds: the times job's triggers (no job when there are none), and
/// whether there is a job at sign-in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Jobs {
    pub times: Vec<Daily>,
    pub login: bool,
}

/// The jobs `tasks` need: a daily trigger for each distinct start time of an enabled task at set
/// times, repeated as the task repeats within the day (one more minute, so a run falling exactly
/// at the window's end comes); past [`MAX_TRIGGERS`], one at midnight repeated every minute all
/// day. A job at sign-in while an enabled task at login exists.
pub fn jobs(tasks: &[Task]) -> Jobs {
    let mut times: Vec<Daily> = tasks
        .iter()
        .filter(|t| t.enabled && t.trigger == Trigger::At)
        .map(|t| {
            // As `tasks::next_run` reads it: kept within one day, and nothing more when the first
            // repeat would fall past the window.
            let repeat = t.schedule.within_day.map(|w| (w.every_min, w.for_min.min(24 * 60))).filter(|&(every, span)| every > 0 && every <= span);
            Daily { at: t.schedule.start.time(), repeat: repeat.map(|(every, span)| Every { every, span: span + 1 }) }
        })
        .collect();
    times.sort();
    times.dedup();
    if times.len() > MAX_TRIGGERS {
        times = vec![Daily { at: NaiveTime::MIN, repeat: Some(Every { every: 1, span: 24 * 60 }) }];
    }
    Jobs { times, login: tasks.iter().any(|t| t.enabled && t.trigger == Trigger::Login) }
}

/// The jobs the system's scheduler should hold for the tasks on `ui`; None when this copy of the
/// app mustn't change them: their file couldn't be read (its list reads empty, and would remove
/// every job), a scene's sample tasks are on screen, or another copy runs the tasks.
pub(crate) fn wanted(ui: &TasksUi) -> Option<Jobs> {
    (!ui.sched.off && ui.unreadable.is_none() && ui.sched.runs_here()).then(|| jobs(&ui.file.tasks))
}

static REGISTERS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Set only by the release workflow's build (`.github/workflows/release.yml`), never in a build of
/// the source: one would leave jobs starting a program that goes (a copy, or one in a build cache,
/// whatever its folder is called). Build with `OPENEXPLORER_RELEASE` set, to any value, to try the
/// jobs by hand.
const RELEASE: bool = option_env!("OPENEXPLORER_RELEASE").is_some();

/// Whether this copy of the app has the tasks run with it closed: a released copy on Windows
/// (installed or portable), Linux or macOS (there, one in its `.app`: see [`stays`]). Every copy
/// reads the same tasks, so the jobs are one set per user, starting the copy that last told them.
pub fn registers() -> bool {
    *REGISTERS.get_or_init(|| {
        RELEASE && (cfg!(windows) || cfg!(target_os = "linux") || (cfg!(target_os = "macos") && std::env::current_exe().is_ok_and(|exe| stays(&exe))))
    })
}

/// Whether a job can start the program at `exe` again on macOS: it is in an `.app`, not run where
/// macOS put an app opened from its download folder unmoved (App Translocation): a read-only copy
/// at a random path, gone when the app quits.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn stays(exe: &std::path::Path) -> bool {
    let exe = exe.to_string_lossy();
    exe.contains(".app/Contents/MacOS/") && !exe.contains("/AppTranslocation/")
}

/// The tab as a copy that registers its jobs shows it, for a scene: nothing is registered in one (see
/// [`reconcile`]).
pub fn show_registered() {
    let _ = REGISTERS.set(true);
}

/// Tells the system's scheduler what the tasks on `ui` need, off the window's thread, when it
/// changed since it was last told in this session. Never in tests, headless or in a scene.
pub fn reconcile(ui: &TasksUi) {
    if cfg!(test) || rune::is_headless() || crate::in_scene() || !registers() {
        return;
    }
    let Some(want) = wanted(ui) else { return };
    ask(want);
}

/// `openexplorer --remove-tasks`, as the app is uninstalled on Windows: removes every job of the
/// app, each user's (the uninstaller runs as an administrator, who may be another user).
pub fn remove() {
    #[cfg(windows)]
    win::remove();
}

/// What was asked last, when the system last refused it, whether it answered that ask, and what
/// each job is as this session last left it, as its system's text (None: not known yet;
/// `Some(None)`: removed).
struct Reg {
    asked: Option<Jobs>,
    refused: Option<Instant>,
    answered: bool,
    done: [Option<Option<String>>; 2],
}

static REG: Mutex<Reg> = Mutex::new(Reg { asked: None, refused: None, answered: false, done: [None, None] });
/// One thread at a time asks the system's scheduler.
static APPLYING: Mutex<()> = Mutex::new(());

/// How long the same ask waits after the system refused it (a policy, the service off): the
/// tasks' file is saved every minute while a task at set times is on, and each save asks.
/// Changed tasks, or the next start of the app, ask at once.
const RETRY: Duration = Duration::from_secs(60 * 60);

fn reg() -> std::sync::MutexGuard<'static, Reg> {
    REG.lock().unwrap_or_else(|e| e.into_inner())
}

fn ask(want: Jobs) {
    {
        let mut reg = reg();
        if skip(reg.asked.as_ref(), reg.refused.map(|at| at.elapsed()), &want) {
            return;
        }
        (reg.asked, reg.refused) = (Some(want), None);
    }
    std::thread::spawn(apply);
}

/// Whether `want` needs no ask: it is what was `asked` last, and the system took it, or
/// `refused` it less than [`RETRY`] ago.
fn skip(asked: Option<&Jobs>, refused: Option<Duration>, want: &Jobs) -> bool {
    asked == Some(want) && refused.is_none_or(|ago| ago < RETRY)
}

/// Whether the system's scheduler refused what this session last asked of it: the tasks run only
/// while the app is open then, as the Agendar tab's foot says.
pub fn refused() -> bool {
    reg().refused.is_some()
}

/// Whether the system's scheduler refused the job at sign-in this session asked for: it was asked
/// for and isn't there as asked. None until it answered this session's ask.
pub fn sign_in_refused() -> Option<bool> {
    let reg = reg();
    reg.answered.then(|| reg.asked.as_ref().is_some_and(|a| a.login) && !matches!(reg.done[1], Some(Some(_))))
}

/// The tab as a copy whose jobs the system refused shows it, for a scene.
pub fn show_refused() {
    let mut reg = reg();
    (reg.refused, reg.answered) = (Some(Instant::now()), true);
}

/// Brings both jobs to what was asked last: a thread that comes late applies the newest ask, not
/// its own. Each system says what its jobs are as text (`sys::texts`), and puts or removes one
/// (`sys::put`).
fn apply() {
    let _one = APPLYING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(want) = reg().asked.clone() else { return };
    let Some(texts) = sys::texts(&want) else {
        // Nothing can be registered: as refused, so the tab says so and the tasks at login run in
        // the app opened at login.
        openexplorer_gdrive::log("tarefas agendadas: sem usuário ou caminho do programa; nada registrado no agendador do sistema");
        let mut reg = reg();
        if reg.asked.as_ref() == Some(&want) {
            (reg.refused, reg.answered) = (Some(Instant::now()), true);
        }
        return;
    };
    let mut failed = false;
    for (i, text) in texts.into_iter().enumerate() {
        if reg().done[i].as_ref() == Some(&text) {
            continue;
        }
        let done = sys::put(i, text.as_deref());
        // Failed, the job may be neither as before nor as asked (a put may take back what it
        // wrote): unknown, so the same ask later puts it again.
        reg().done[i] = done.then_some(text);
        failed |= !done;
    }
    // Refused (the service busy, a policy): asked again later (see [`RETRY`]).
    let mut reg = reg();
    if reg.asked.as_ref() == Some(&want) {
        (reg.refused, reg.answered) = (failed.then(Instant::now), true);
    }
}

#[cfg(windows)]
use win as sys;
#[cfg(target_os = "linux")]
use linux as sys;
#[cfg(target_os = "macos")]
use macos as sys;

/// Elsewhere nothing registers (see [`registers`]).
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod sys {
    pub fn texts(_: &super::Jobs) -> Option<[Option<String>; 2]> {
        None
    }

    pub fn put(_: usize, _: Option<&str>) -> bool {
        false
    }
}

/// The most start times of a day the times job lists one by one, on Linux and macOS; past them it
/// starts every minute (see [`minutes`]).
const MAX_TIMES: usize = 96;

/// Every time of a day the times job starts at, the repeats within the day spelt out (a repeat
/// past midnight wraps to the morning), each once and in order; None past [`MAX_TIMES`]: every
/// minute. For a system whose calendar lists times, not repeats (Linux, macOS).
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn minutes(times: &[Daily]) -> Option<Vec<NaiveTime>> {
    let mut all = Vec::new();
    for d in times {
        // `span` holds one minute more than the window (see `jobs`): the starts are those before it.
        let (every, span) = d.repeat.map_or((1, 1), |r| (r.every, r.span));
        all.extend((0..span).step_by(every.max(1) as usize).map(|off| d.at + chrono::TimeDelta::minutes(i64::from(off))));
    }
    all.sort();
    all.dedup();
    (all.len() <= MAX_TIMES).then_some(all)
}

/// Between the service's text and the timer's in the times job's text on Linux.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const UNITS_SPLIT: &str = "\n#--\n";

/// The times job on Linux, as systemd's user manager reads it: a service that starts `exe
/// --run-task due`, then [`UNITS_SPLIT`] and the timer that starts it at `times` (every minute
/// when None), not late after the computer was off. An active run isn't started again. None when
/// systemd can't start a program at `exe`: it refuses a path with a quote or a backslash.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn units(exe: &std::path::Path, times: Option<&[NaiveTime]>) -> Option<String> {
    let exe = exe.to_string_lossy();
    if exe.contains(['"', '\'', '\\']) {
        return None;
    }
    let calendars: String = match times {
        Some(times) => times.iter().map(|t| format!("OnCalendar=*-*-* {}\n", t.format("%H:%M:%S"))).collect(),
        None => "OnCalendar=*-*-* *:*:00\n".to_string(),
    };
    // In quotes, with `%` doubled: systemd reads `%` as a specifier everywhere, and `$` as a
    // variable only in the arguments.
    let exe = exe.replace('%', "%%");
    Some(format!(
        "[Unit]\nDescription=Open Explorer scheduled tasks\n\n[Service]\nType=oneshot\nExecStart=\"{exe}\" --run-task due\n{UNITS_SPLIT}[Unit]\nDescription=Open Explorer scheduled tasks\n\n[Timer]\n{calendars}AccuracySec=1s\nPersistent=false\n\n[Install]\nWantedBy=timers.target\n"
    ))
}

#[cfg(target_os = "linux")]
mod linux {
    use std::path::PathBuf;

    use openexplorer_i18n::t;

    use super::Jobs;

    /// The times job's units, `openexplorer-tasks.service` and `.timer`.
    const UNIT: &str = "openexplorer-tasks";
    /// The job at sign-in's XDG autostart entry, `openexplorer-tasks.desktop`: the app's own
    /// (Opções › Abrir com o sistema) is another.
    const AUTOSTART: &str = "openexplorer-tasks";

    pub fn texts(want: &Jobs) -> Option<[Option<String>; 2]> {
        let exe = std::env::current_exe().ok()?;
        let times = (!want.times.is_empty()).then(|| {
            super::units(&exe, super::minutes(&want.times).as_deref()).unwrap_or_else(|| {
                // A text with no units in it: `put_units` refuses it, writing nothing.
                openexplorer_gdrive::log(&format!("tarefas agendadas: o systemd não inicia um programa em {}: o caminho tem aspas ou barra invertida", exe.display()));
                String::new()
            })
        });
        Some([times, want.login.then(|| format!("autostart {}", exe.display()))])
    }

    pub fn put(i: usize, text: Option<&str>) -> bool {
        if i == 0 { put_units(UNIT, text) } else { put_autostart(text.is_some()) }
    }

    /// Where the user's own units go.
    fn unit_dir() -> Option<PathBuf> {
        let config = std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty()).map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
        Some(config.join("systemd").join("user"))
    }

    /// `systemctl --user args`; whether it did it.
    fn systemctl(args: &[&str]) -> bool {
        match std::process::Command::new("systemctl").arg("--user").args(args).output() {
            Ok(out) if out.status.success() => true,
            Ok(out) => {
                openexplorer_gdrive::log(&format!("tarefas agendadas: systemctl --user {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
                false
            }
            Err(e) => {
                openexplorer_gdrive::log(&format!("tarefas agendadas: systemctl não rodou: {e}"));
                false
            }
        }
    }

    /// Writes the units `name`.service and .timer from `text` (see [`super::units`]) and starts the
    /// timer, now and at each sign-in; with None, stops and removes them. Whether it did. Restarting
    /// the timer takes a changed schedule, and starts no run.
    pub(super) fn put_units(name: &str, text: Option<&str>) -> bool {
        let Some(dir) = unit_dir() else { return false };
        let (service, timer) = (dir.join(format!("{name}.service")), dir.join(format!("{name}.timer")));
        let timer_unit = format!("{name}.timer");
        let Some(text) = text else {
            if !service.exists() && !timer.exists() {
                return true;
            }
            systemctl(&["disable", "--now", &timer_unit]);
            let _ = std::fs::remove_file(&service);
            let _ = std::fs::remove_file(&timer);
            systemctl(&["daemon-reload"]);
            return !service.exists() && !timer.exists();
        };
        let Some((service_text, timer_text)) = text.split_once(super::UNITS_SPLIT) else { return false };
        if let Err(e) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&service, service_text)).and_then(|()| std::fs::write(&timer, timer_text)) {
            openexplorer_gdrive::log(&format!("tarefas agendadas: {} não gravado: {e}", dir.display()));
            return false;
        }
        let started = systemctl(&["daemon-reload"]) && systemctl(&["enable", &timer_unit]) && systemctl(&["restart", &timer_unit]);
        if !started {
            // No user manager to take them (no systemd, no session bus): none left behind.
            put_units(name, None);
        }
        started
    }

    /// Puts (`on`) or removes the XDG autostart entry that starts `--run-task login` as the user
    /// signs in to the desktop, through Rune's login item, as Opções › Abrir com o sistema does.
    fn put_autostart(on: bool) -> bool {
        let options = rune::LoginItemOptions::new().app_id(AUTOSTART).display_name(t!("tasks_os.open_explorer_tasks_at_sign_in").to_string()).args(["--run-task", "login"]);
        match rune::login_item::set_enabled_with(on, &options) {
            Ok(status) => status.is_enabled() == on,
            Err(e) => {
                openexplorer_gdrive::log(&format!("tarefas agendadas: entrada de início automático não gravada: {e}"));
                false
            }
        }
    }
}

/// `text` for XML, as Task Scheduler's job and launchd's property list hold it.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A launchd job on macOS, as `launchctl` reads it: `label` starts `exe --run-task mode` as the
/// keys in `when` say. launchd starts no second run while one goes. No `ProcessType`: launchd's
/// light limits on a background job's CPU and disk, as Task Scheduler's job runs below normal.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn plist(label: &str, exe: &std::path::Path, mode: &str, when: &str) -> String {
    let exe = escape(&exe.to_string_lossy());
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key><string>{label}</string>\n  <key>ProgramArguments</key>\n  <array><string>{exe}</string><string>--run-task</string><string>{mode}</string></array>\n{when}</dict>\n</plist>\n"
    )
}

/// When the times job starts on macOS, as launchd's keys: at each of `times` every day (one with
/// seconds at the next minute, as launchd's calendar has none: a run takes a start up to
/// `tasks::LATE` late), or every minute when None. A start missed asleep comes as the Mac wakes,
/// and the run records it skipped when it is too late.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn calendar(times: Option<&[NaiveTime]>) -> String {
    use chrono::Timelike;
    let Some(times) = times else { return "  <key>StartInterval</key><integer>60</integer>\n".to_string() };
    let mut minutes: Vec<(u32, u32)> = times
        .iter()
        .map(|&t| if t.second() > 0 || t.nanosecond() > 0 { t + chrono::TimeDelta::minutes(1) } else { t })
        .map(|t| (t.hour(), t.minute()))
        .collect();
    minutes.sort();
    minutes.dedup();
    let dicts: String = minutes.iter().map(|(h, m)| format!("    <dict><key>Hour</key><integer>{h}</integer><key>Minute</key><integer>{m}</integer></dict>\n")).collect();
    format!("  <key>StartCalendarInterval</key>\n  <array>\n{dicts}  </array>\n")
}

#[cfg(target_os = "macos")]
mod macos {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::Jobs;

    /// The jobs' labels, by the app's bundle identifier: the times job's, then the one at
    /// sign-in's. Each is `<label>.plist` in the user's LaunchAgents.
    const LABELS: [&str; 2] = ["io.github.openexplorer.tasks", "io.github.openexplorer.tasks-login"];

    pub fn texts(want: &Jobs) -> Option<[Option<String>; 2]> {
        let exe = std::env::current_exe().ok()?;
        let times = (!want.times.is_empty()).then(|| super::plist(LABELS[0], &exe, "due", &super::calendar(super::minutes(&want.times).as_deref())));
        let login = want.login.then(|| super::plist(LABELS[1], &exe, "login", "  <key>RunAtLoad</key><true/>\n"));
        Some([times, login])
    }

    /// Writes job `i`'s file from `text`, or removes it with None; whether it did. launchd reads a
    /// job's file only as it loads it: the times job is taken out and loaded again at once; the job
    /// at sign-in loads as the user next signs in (loaded now, it would run now).
    pub fn put(i: usize, text: Option<&str>) -> bool {
        let Some(home) = std::env::var_os("HOME") else { return false };
        let dir = PathBuf::from(home).join("Library").join("LaunchAgents");
        let file = dir.join(format!("{}.plist", LABELS[i]));
        // SAFETY: getuid has no preconditions and never fails.
        let domain = format!("gui/{}", unsafe { libc::getuid() });
        if i == 0 {
            // Fails when it isn't loaded: nothing to take out. It would stop a run going, but only
            // the app holding the tasks' lock puts a job, and a run then finds it held and ends.
            launchctl(&["bootout", &format!("{domain}/{}", LABELS[0])], false);
        }
        let Some(text) = text else {
            let _ = std::fs::remove_file(&file);
            return !file.exists();
        };
        if let Err(e) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&file, text)) {
            openexplorer_gdrive::log(&format!("tarefas agendadas: {} não gravado: {e}", file.display()));
            return false;
        }
        if i == 1 {
            return true;
        }
        let path = file.to_string_lossy();
        // Right after a bootout launchd may still be taking the old job out: once more, a moment
        // later.
        let loaded = launchctl(&["bootstrap", &domain, &path], false) || {
            std::thread::sleep(Duration::from_millis(500));
            launchctl(&["bootstrap", &domain, &path], true)
        };
        if !loaded {
            // Not left to load at the next sign-in either, while the tab says the tasks run only
            // with the app open.
            let _ = std::fs::remove_file(&file);
        }
        loaded
    }

    /// `launchctl args`; whether it did it, its failure logged when `log`.
    fn launchctl(args: &[&str], log: bool) -> bool {
        match std::process::Command::new("launchctl").args(args).output() {
            Ok(out) if out.status.success() => true,
            Ok(out) => {
                if log {
                    openexplorer_gdrive::log(&format!("tarefas agendadas: launchctl {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
                }
                false
            }
            Err(e) => {
                openexplorer_gdrive::log(&format!("tarefas agendadas: launchctl não rodou: {e}"));
                false
            }
        }
    }
}

#[cfg(windows)]
mod win {
    use std::os::windows::process::CommandExt;
    use std::path::Path;

    use super::{Daily, Jobs, escape};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// The jobs' names, by the user's: the times job's, then the one at sign-in's.
    fn names() -> Option<[String; 2]> {
        let user = std::env::var("USERNAME").ok().filter(|u| !u.is_empty())?;
        Some([format!(r"Open Explorer\Scheduled tasks ({user})"), format!(r"Open Explorer\Tasks at sign-in ({user})")])
    }

    /// The user the jobs run as, `DOMAIN\name`.
    fn user_id() -> Option<String> {
        let user = std::env::var("USERNAME").ok().filter(|u| !u.is_empty())?;
        Some(match std::env::var("USERDOMAIN") {
            Ok(domain) if !domain.is_empty() => format!(r"{domain}\{user}"),
            _ => user,
        })
    }

    /// The two jobs as Task Scheduler reads them; None without a user or a path to start.
    pub fn texts(want: &Jobs) -> Option<[Option<String>; 2]> {
        let (_, user, exe) = (names()?, user_id()?, std::env::current_exe().ok()?);
        Some([
            (!want.times.is_empty()).then(|| job_xml(&times_triggers(&want.times), &user, &exe, "due")),
            want.login.then(|| job_xml(&logon_trigger(&user), &user, &exe, "login")),
        ])
    }

    /// Registers job `i` from its `xml`, or removes it; whether it did.
    pub fn put(i: usize, xml: Option<&str>) -> bool {
        let Some(names) = names() else { return false };
        match xml {
            Some(xml) => create(&names[i], xml),
            None => delete(&names[i]),
        }
    }

    /// Where the jobs are, in Task Scheduler's library.
    const FOLDER: &str = r"\Open Explorer\";

    /// Removes every job in [`FOLDER`], whoever's it is.
    pub fn remove() {
        let Ok(out) = schtasks(&["/Query".as_ref(), "/FO".as_ref(), "CSV".as_ref(), "/NH".as_ref()]) else { return };
        for name in ours(&oem(&out.stdout)) {
            delete(&name);
        }
    }

    /// The jobs in [`FOLDER`] in `csv`, `schtasks /Query /FO CSV /NH`'s list of every job (one
    /// a line, its name first, in quotes), each once.
    pub(super) fn ours(csv: &str) -> Vec<String> {
        let mut names: Vec<String> = csv.lines().filter_map(|line| line.strip_prefix('"')?.split('"').next()).filter(|name| name.starts_with(FOLDER)).map(String::from).collect();
        names.sort();
        names.dedup();
        names
    }

    /// `schtasks`' output as text: it writes in the console's OEM code page (850 on a Portuguese
    /// Windows), and a job's name holds the user's, such as Cauã.
    fn oem(bytes: &[u8]) -> String {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MultiByteToWideChar(code_page: u32, flags: u32, text: *const u8, len: i32, wide: *mut u16, wide_len: i32) -> i32;
        }
        const CP_OEMCP: u32 = 1;
        let Ok(len) = i32::try_from(bytes.len()) else { return String::new() };
        if len == 0 {
            return String::new();
        }
        // SAFETY: `bytes` holds `len` bytes; the first call only measures, and the second writes
        // at most `wide.len()` units into `wide`.
        let need = unsafe { MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
        let mut wide = vec![0u16; usize::try_from(need).unwrap_or(0)];
        let got = unsafe { MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), i32::try_from(wide.len()).unwrap_or(0)) };
        wide.truncate(usize::try_from(got).unwrap_or(0));
        String::from_utf16_lossy(&wide)
    }

    fn schtasks(args: &[&std::ffi::OsStr]) -> std::io::Result<std::process::Output> {
        let exe = std::env::var_os("SystemRoot").map_or_else(|| "schtasks.exe".into(), |root| Path::new(&root).join(r"System32\schtasks.exe"));
        std::process::Command::new(exe).args(args).creation_flags(CREATE_NO_WINDOW).output()
    }

    /// Registers job `name` from `xml`, over the one there; whether it did.
    fn create(name: &str, xml: &str) -> bool {
        let file = std::env::temp_dir().join(format!("openexplorer-task-{}.xml", std::process::id()));
        if let Err(e) = std::fs::write(&file, utf16(xml)) {
            openexplorer_gdrive::log(&format!("tarefas agendadas: {} não gravado: {e}", file.display()));
            return false;
        }
        let out = schtasks(&["/Create".as_ref(), "/TN".as_ref(), name.as_ref(), "/XML".as_ref(), file.as_os_str(), "/F".as_ref()]);
        let _ = std::fs::remove_file(&file);
        match out {
            Ok(out) if out.status.success() => true,
            Ok(out) => {
                let said = oem(&out.stderr);
                openexplorer_gdrive::log(&format!("tarefas agendadas: \"{name}\" não registrada no Agendador de Tarefas: {}", said.trim()));
                false
            }
            Err(e) => {
                openexplorer_gdrive::log(&format!("tarefas agendadas: schtasks não rodou: {e}"));
                false
            }
        }
    }

    /// Removes job `name`; whether it is gone, one that wasn't there being gone too.
    fn delete(name: &str) -> bool {
        let ran = |args: &[&std::ffi::OsStr]| schtasks(args).ok().map(|out| out.status.success());
        gone(ran(&["/Delete".as_ref(), "/TN".as_ref(), name.as_ref(), "/F".as_ref()]), || ran(&["/Query".as_ref(), "/TN".as_ref(), name.as_ref()]))
    }

    /// Whether a job is gone after `schtasks /Delete` `deleted` it (None: it couldn't run): it
    /// did, or else `/Query`, asked only then, couldn't `found` it (refused, or not there:
    /// `schtasks` says which only in the system's language). A query that couldn't run says
    /// nothing: not gone.
    pub(super) fn gone(deleted: Option<bool>, found: impl FnOnce() -> Option<bool>) -> bool {
        deleted == Some(true) || found() == Some(false)
    }

    /// The times job's triggers: daily from a fixed date, so the text is the same for the same
    /// tasks (the run filters the days).
    pub(super) fn times_triggers(times: &[Daily]) -> String {
        let mut out = String::new();
        for d in times {
            out += "    <CalendarTrigger>\n";
            out += &format!("      <StartBoundary>2026-01-01T{}</StartBoundary>\n", d.at.format("%H:%M:%S"));
            if let Some(r) = d.repeat {
                out += &format!("      <Repetition>\n        <Interval>PT{}M</Interval>\n        <Duration>PT{}M</Duration>\n      </Repetition>\n", r.every, r.span);
            }
            out += "      <ScheduleByDay>\n        <DaysInterval>1</DaysInterval>\n      </ScheduleByDay>\n";
            out += "    </CalendarTrigger>\n";
        }
        out
    }

    pub(super) fn logon_trigger(user: &str) -> String {
        format!("    <LogonTrigger>\n      <UserId>{}</UserId>\n    </LogonTrigger>\n", escape(user))
    }

    /// The job, as Task Scheduler reads it: `triggers` start `exe --run-task mode` as `user`, only
    /// while they are signed in, without raised rights, one at a time, on battery too, with no
    /// time limit; a start missed (the computer off or asleep) doesn't come late.
    pub(super) fn job_xml(triggers: &str, user: &str, exe: &Path, mode: &str) -> String {
        let user = escape(user);
        let exe = escape(&exe.to_string_lossy());
        [
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n",
            "<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n",
            "  <RegistrationInfo>\n    <Author>Open Explorer</Author>\n  </RegistrationInfo>\n",
            "  <Triggers>\n",
            triggers,
            "  </Triggers>\n",
            &format!("  <Principals>\n    <Principal id=\"Author\">\n      <UserId>{user}</UserId>\n      <LogonType>InteractiveToken</LogonType>\n      <RunLevel>LeastPrivilege</RunLevel>\n    </Principal>\n  </Principals>\n"),
            "  <Settings>\n",
            "    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n",
            "    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n",
            "    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n",
            "    <StartWhenAvailable>false</StartWhenAvailable>\n",
            "    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\n",
            "    <Priority>5</Priority>\n",
            "  </Settings>\n",
            &format!("  <Actions Context=\"Author\">\n    <Exec>\n      <Command>\"{exe}\"</Command>\n      <Arguments>--run-task {mode}</Arguments>\n    </Exec>\n  </Actions>\n"),
            "</Task>\n",
        ]
        .concat()
    }

    /// `text` as UTF-16 little-endian with its byte order mark, as the XML's first line says.
    pub(super) fn utf16(text: &str) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        bytes
    }
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDateTime;

    use super::*;
    use crate::tasks::{Repeat, Schedule, WithinDay};

    fn at(hm: &str) -> NaiveTime {
        NaiveTime::parse_from_str(hm, "%H:%M").unwrap()
    }

    /// An enabled task every day at `hm`, repeated within the day as `within`.
    fn task(hm: &str, within: Option<(u32, u32)>) -> Task {
        let start = NaiveDateTime::parse_from_str(&format!("2027-01-01 {hm}"), "%Y-%m-%d %H:%M").unwrap();
        let within_day = within.map(|(every_min, for_min)| WithinDay { every_min, for_min });
        Task { id: hm.into(), enabled: true, schedule: Schedule { start, repeat: Repeat::Days { every: 1 }, within_day, end: None }, ..Task::default() }
    }

    fn daily(hm: &str) -> Daily {
        Daily { at: at(hm), repeat: None }
    }

    #[test]
    fn one_time_is_one_daily_trigger() {
        // Two tasks at the same time, and one turned off: still one trigger.
        let off = Task { enabled: false, ..task("07:00", None) };
        assert_eq!(jobs(&[task("09:00", None), task("09:00", None), off]), Jobs { times: vec![daily("09:00")], login: false });
        assert_eq!(jobs(&[]), Jobs::default());
    }

    #[test]
    fn past_48_times_one_trigger_every_minute() {
        let times = |n: u32| (0..n).map(|i| task(&format!("{:02}:{:02}", i / 60, i % 60), None)).collect::<Vec<_>>();
        let set = jobs(&times(48));
        assert_eq!(set.times.len(), 48);
        assert_eq!((set.times[0], set.times[47]), (daily("00:00"), daily("00:47")));
        assert_eq!(jobs(&times(49)).times, [Daily { at: at("00:00"), repeat: Some(Every { every: 1, span: 24 * 60 }) }]);
    }

    #[test]
    fn repeats_within_the_day() {
        // Every hour for ten hours: the run at the tenth hour comes.
        assert_eq!(jobs(&[task("10:00", Some((60, 600)))]).times, [Daily { at: at("10:00"), repeat: Some(Every { every: 60, span: 601 }) }]);
        // Every 12 hours for one hour: never again that day.
        assert_eq!(jobs(&[task("09:00", Some((720, 60)))]).times, [daily("09:00")]);
        // A window over midnight starts at its time and runs past it.
        assert_eq!(jobs(&[task("23:00", Some((60, 120)))]).times, [Daily { at: at("23:00"), repeat: Some(Every { every: 60, span: 121 }) }]);
    }

    #[test]
    fn a_job_at_sign_in_only_with_a_task_at_login() {
        let login = |enabled| Task { trigger: Trigger::Login, enabled, ..task("09:00", None) };
        assert_eq!(jobs(&[login(true)]), Jobs { times: Vec::new(), login: true });
        assert_eq!(jobs(&[login(false), task("08:00", None)]), Jobs { times: vec![daily("08:00")], login: false });
    }

    #[cfg(windows)]
    #[test]
    fn the_job_as_task_scheduler_reads_it() {
        let triggers = win::times_triggers(&[Daily { at: at("23:00"), repeat: Some(Every { every: 60, span: 121 }) }]);
        let xml = win::job_xml(&triggers, r"PC\João & Ana", std::path::Path::new(r"C:\Program Files\OpenExplorer\openexplorer.exe"), "due");
        let want = [
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>",
            "<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">",
            "  <RegistrationInfo>",
            "    <Author>Open Explorer</Author>",
            "  </RegistrationInfo>",
            "  <Triggers>",
            "    <CalendarTrigger>",
            "      <StartBoundary>2026-01-01T23:00:00</StartBoundary>",
            "      <Repetition>",
            "        <Interval>PT60M</Interval>",
            "        <Duration>PT121M</Duration>",
            "      </Repetition>",
            "      <ScheduleByDay>",
            "        <DaysInterval>1</DaysInterval>",
            "      </ScheduleByDay>",
            "    </CalendarTrigger>",
            "  </Triggers>",
            "  <Principals>",
            "    <Principal id=\"Author\">",
            "      <UserId>PC\\João &amp; Ana</UserId>",
            "      <LogonType>InteractiveToken</LogonType>",
            "      <RunLevel>LeastPrivilege</RunLevel>",
            "    </Principal>",
            "  </Principals>",
            "  <Settings>",
            "    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>",
            "    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>",
            "    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>",
            "    <StartWhenAvailable>false</StartWhenAvailable>",
            "    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
            "    <Priority>5</Priority>",
            "  </Settings>",
            "  <Actions Context=\"Author\">",
            "    <Exec>",
            "      <Command>\"C:\\Program Files\\OpenExplorer\\openexplorer.exe\"</Command>",
            "      <Arguments>--run-task due</Arguments>",
            "    </Exec>",
            "  </Actions>",
            "</Task>",
        ];
        assert_eq!(xml.lines().collect::<Vec<_>>(), want);
        assert_eq!(win::logon_trigger("PC\\Ana"), "    <LogonTrigger>\n      <UserId>PC\\Ana</UserId>\n    </LogonTrigger>\n");

        // UTF-16 little-endian behind its byte order mark: "<?" and then "ã" as one unit.
        let bytes = win::utf16("<?ã");
        assert_eq!(bytes, [0xFF, 0xFE, b'<', 0, b'?', 0, 0xE3, 0]);
    }

    /// The same ask goes to the system's scheduler once; refused, again only an hour later; a
    /// changed one at once.
    #[test]
    fn a_refused_ask_waits_an_hour() {
        let want = Jobs { times: vec![daily("09:00")], login: true };
        let other = Jobs { times: Vec::new(), login: true };
        let ago = |m: u64| Some(Duration::from_secs(m * 60));
        assert!(!skip(None, None, &want), "the first ask was skipped");
        assert!(skip(Some(&want), None, &want), "a taken ask went again");
        assert!(skip(Some(&want), ago(10), &want), "a refused ask went again within the hour");
        assert!(!skip(Some(&want), ago(61), &want), "a refused ask never went again");
        assert!(!skip(Some(&other), ago(10), &want), "a changed ask waited");
        assert!(!skip(Some(&other), None, &want), "a changed ask was skipped");
    }

    /// The times listed one by one, as systemd and launchd take them: the repeats within the day
    /// spelt out, one past midnight in the morning, each once; past 96 times, every minute.
    #[test]
    fn the_times_of_a_day_one_by_one() {
        let times = |list: &[Daily]| minutes(list).map(|t| t.iter().map(|t| t.format("%H:%M").to_string()).collect::<Vec<_>>());
        let every = |hm: &str, every: u32, for_min: u32| Daily { at: at(hm), repeat: Some(Every { every, span: for_min + 1 }) };
        assert_eq!(times(&[daily("09:00")]).unwrap(), ["09:00"]);
        // Every hour for two hours from 23:00, and 09:00 twice: once.
        assert_eq!(times(&[every("23:00", 60, 120), daily("09:00"), every("09:00", 30, 30)]).unwrap(), ["00:00", "01:00", "09:00", "09:30", "23:00"]);
        // A run at the window's very end comes; none after it.
        assert_eq!(times(&[every("10:00", 15, 45)]).unwrap(), ["10:00", "10:15", "10:30", "10:45"]);
        assert_eq!(times(&[every("00:00", 10, 95 * 10)]).map(|t| t.len()), Some(96));
        assert_eq!(times(&[every("00:00", 10, 96 * 10)]), None, "97 times weren't every minute");
        // As `jobs` writes it past 48 start times: every minute all day.
        assert_eq!(times(&[every("00:00", 1, 24 * 60)]), None);
    }

    /// The times job on Linux: the service with its program quoted for systemd (`%` doubled, `$`
    /// as it is: systemd expands it only in the arguments), and the timer. A path systemd won't
    /// start a program at, with a quote or a backslash, gives none.
    #[test]
    fn the_units_as_systemd_reads_them() {
        let text = units(std::path::Path::new("/home/ana/Open Explorer/100% ação/$x"), Some(&[at("09:00"), at("23:30")])).unwrap();
        let (service, timer) = text.split_once(UNITS_SPLIT).unwrap();
        assert_eq!(service, "[Unit]\nDescription=Open Explorer scheduled tasks\n\n[Service]\nType=oneshot\nExecStart=\"/home/ana/Open Explorer/100%% ação/$x\" --run-task due\n");
        assert_eq!(timer, "[Unit]\nDescription=Open Explorer scheduled tasks\n\n[Timer]\nOnCalendar=*-*-* 09:00:00\nOnCalendar=*-*-* 23:30:00\nAccuracySec=1s\nPersistent=false\n\n[Install]\nWantedBy=timers.target\n");
        assert!(units(std::path::Path::new("/x"), None).unwrap().contains("\nOnCalendar=*-*-* *:*:00\nAccuracySec"));
        for path in ["/home/ana/it's", "/home/ana/say \"hi\"", "/home/ana/back\\slash"] {
            assert_eq!(units(std::path::Path::new(path), None), None, "{path}");
        }
    }

    /// The times job on macOS as launchd reads it: the program and its arguments, any path written
    /// as XML; a time with seconds at the next minute, past midnight too, each minute once.
    #[test]
    fn the_jobs_as_launchd_reads_them() {
        let hms = |h, m, s| NaiveTime::from_hms_opt(h, m, s).unwrap();
        let when = calendar(Some(&[hms(9, 0, 0), hms(9, 0, 30), hms(9, 1, 0), hms(23, 59, 1)]));
        let exe = std::path::Path::new("/Users/ana/A&B <1>/Open Explorer.app/Contents/MacOS/openexplorer");
        assert_eq!(
            plist("io.github.openexplorer.tasks", exe, "due", &when),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key><string>io.github.openexplorer.tasks</string>\n  <key>ProgramArguments</key>\n  <array><string>/Users/ana/A&amp;B &lt;1&gt;/Open Explorer.app/Contents/MacOS/openexplorer</string><string>--run-task</string><string>due</string></array>\n  <key>StartCalendarInterval</key>\n  <array>\n    <dict><key>Hour</key><integer>0</integer><key>Minute</key><integer>0</integer></dict>\n    <dict><key>Hour</key><integer>9</integer><key>Minute</key><integer>0</integer></dict>\n    <dict><key>Hour</key><integer>9</integer><key>Minute</key><integer>1</integer></dict>\n  </array>\n</dict>\n</plist>\n"
        );
        assert_eq!(calendar(None), "  <key>StartInterval</key><integer>60</integer>\n");
    }

    /// On macOS only a copy in its `.app`, and not one macOS runs from a translocated copy, has
    /// jobs that can start it again.
    #[test]
    fn a_job_starts_only_an_app_that_stays() {
        for (exe, stays_there) in [
            ("/Applications/Open Explorer.app/Contents/MacOS/openexplorer", true),
            ("/Users/ana/Downloads/Open Explorer.app/Contents/MacOS/openexplorer", true),
            ("/private/var/folders/x/T/AppTranslocation/1A2B/d/Open Explorer.app/Contents/MacOS/openexplorer", false),
            ("/Users/ana/src/openexplorer/target/release/openexplorer", false),
        ] {
            assert_eq!(stays(std::path::Path::new(exe)), stays_there, "{exe}");
        }
    }

    /// The times job in this user's own systemd, for real (WSL archlinux has a user manager), under
    /// a test name: a changed time takes effect, putting it starts no run, the units are valid, and
    /// removing them leaves nothing. Run only by its full path:
    /// `cargo test -p openexplorer -- --ignored tasks_os::tests::a_timer_in_this_users_systemd`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "puts a timer in this user's systemd"]
    fn a_timer_in_this_users_systemd() {
        const NAME: &str = "openexplorer-tasks-test";
        let show = |unit: &str, what: &str| {
            let out = std::process::Command::new("systemctl").args(["--user", "show", unit, "-p", what, "--value"]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        // A run of this test that failed leaves its service's start time in the user manager.
        let _ = std::process::Command::new("systemctl").args(["--user", "reset-failed", &format!("{NAME}.service")]).status();
        // A program at a path with a space, `%` and `$` in it, which writes what it was given.
        let folder = std::env::temp_dir().join(format!("oe test 100% $HOME {}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (program, said) = (folder.join("run me"), folder.join("said"));
        std::fs::write(&program, format!("#!/bin/sh\necho \"$0|$*\" > '{}'\n", said.display())).unwrap();
        std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let text = |hm: &str| units(&program, Some(&[at(hm)])).unwrap();
        assert!(linux::put_units(NAME, Some(&text("03:00"))), "the timer wasn't put");
        let first = show(&format!("{NAME}.timer"), "NextElapseUSecRealtime");
        assert!(linux::put_units(NAME, Some(&text("04:00"))));
        let second = show(&format!("{NAME}.timer"), "NextElapseUSecRealtime");
        assert!(!first.is_empty() && first != second, "a changed time didn't take: {first} / {second}");
        assert_eq!(show(&format!("{NAME}.timer"), "ActiveState"), "active");
        assert_eq!(show(&format!("{NAME}.service"), "ExecMainStartTimestampMonotonic"), "0", "putting the timer ran the job");
        // Started by hand, the service runs its program, which gets `--run-task due`.
        let started = std::process::Command::new("systemctl").args(["--user", "start", &format!("{NAME}.service")]).status().unwrap();
        assert!(started.success());
        assert_eq!(show(&format!("{NAME}.service"), "Result"), "success");
        assert_eq!(std::fs::read_to_string(&said).unwrap().trim(), format!("{}|--run-task due", program.display()));
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(linux::put_units(NAME, None), "the timer wasn't removed");
        let dir = std::path::PathBuf::from(std::env::var("HOME").unwrap()).join(".config/systemd/user");
        assert!(!dir.join(format!("{NAME}.timer")).exists() && !dir.join(format!("{NAME}.service")).exists());
        assert_eq!(show(&format!("{NAME}.timer"), "LoadState"), "not-found");
    }

    /// The job at sign-in on Linux, for real: an XDG autostart entry of its own that starts this
    /// program with `--run-task login`, and none once removed. It replaces the user's own entry
    /// while it runs: run it only where no released copy registered one, by its full path:
    /// `cargo test -p openexplorer -- --ignored tasks_os::tests::an_autostart_entry_for_sign_in`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "writes this user's XDG autostart entry"]
    fn an_autostart_entry_for_sign_in() {
        let config = std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(std::env::var("HOME").unwrap()).join(".config"));
        let file = config.join("autostart/openexplorer-tasks.desktop");
        assert!(linux::put(1, Some("autostart")), "the entry wasn't put");
        let entry = std::fs::read_to_string(&file).unwrap();
        let exe = std::env::current_exe().unwrap();
        assert!(entry.lines().any(|l| l.starts_with("Exec=") && l.contains(&*exe.to_string_lossy()) && l.ends_with("--run-task login")), "{entry}");
        assert!(linux::put(1, None), "the entry wasn't removed");
        assert!(!file.exists());
    }

    /// A job is gone when `/Delete` did it, or when `/Query` (asked only then) finds none; a
    /// query that couldn't run proves nothing.
    #[cfg(windows)]
    #[test]
    fn a_job_is_gone_only_when_schtasks_says_so() {
        assert!(win::gone(Some(true), || panic!("queried after a delete that worked")));
        assert!(win::gone(Some(false), || Some(false)), "a job that wasn't there isn't gone");
        assert!(win::gone(None, || Some(false)));
        assert!(!win::gone(Some(false), || Some(true)), "a refused delete counted as gone");
        assert!(!win::gone(Some(false), || None), "a query that couldn't run counted as gone");
        assert!(!win::gone(None, || None));
    }

    /// The uninstaller removes the jobs in Open Explorer's folder, each user's, and no other.
    #[cfg(windows)]
    #[test]
    fn the_uninstaller_finds_every_job_of_the_app() {
        let csv = concat!(
            "\"\\AMDRyzenMasterSDKTask\",\"N/A\",\"Pronto\"\r\n",
            "\"\\Open Explorer\\Scheduled tasks (Cauã)\",\"03/12/2026 09:00:00\",\"Pronto\"\r\n",
            "\"\\Open Explorer\\Tasks at sign-in (Cauã)\",\"N/A\",\"Em execução\"\r\n",
            "\"\\Open Explorer\\Scheduled tasks (Ana)\",\"N/A\",\"Desabilitado\"\r\n",
            "\"\\Open Explorer Backup\\Job\",\"N/A\",\"Pronto\"\r\n",
            "\"\\Microsoft\\Windows\\Open Explorer\\x\",\"N/A\",\"Pronto\"\r\n",
            "\"\\Open Explorer\\Scheduled tasks (Ana)\",\"N/A\",\"Desabilitado\"\r\n",
            "\r\n",
            "INFO: no other line\r\n",
        );
        assert_eq!(win::ours(csv), [
            r"\Open Explorer\Scheduled tasks (Ana)",
            r"\Open Explorer\Scheduled tasks (Cauã)",
            r"\Open Explorer\Tasks at sign-in (Cauã)"
        ]);
        assert!(win::ours("").is_empty());
    }
}
