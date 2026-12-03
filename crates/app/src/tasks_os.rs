//! The scheduled tasks with the app closed: the system's scheduler starts `openexplorer --run-task
//! due` at the tasks' times and `openexplorer --run-task login` at sign-in (see
//! `tasks::run_in_background`). Two jobs at most, each only while an enabled task needs it, never
//! one per task: the times job's triggers are one pure function of the tasks ([`jobs`]), and the
//! run sorts out which task is due (the days, weeks, months, the end). Windows only for now,
//! through Task Scheduler; elsewhere the tasks run while the app is open, as before.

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

/// Whether this copy of the app has the tasks run with it closed: on Windows, a released copy,
/// installed or portable. Every copy reads the same tasks, so the jobs are one set per user,
/// starting the copy that last told them.
pub fn registers() -> bool {
    *REGISTERS.get_or_init(|| cfg!(windows) && RELEASE)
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
    #[cfg(windows)]
    win::ask(want);
    #[cfg(not(windows))]
    let _ = want;
}

/// `openexplorer --remove-tasks`, as the app is uninstalled: removes every job of the app, each
/// user's (the uninstaller runs as an administrator, who may be another user).
pub fn remove() {
    #[cfg(windows)]
    win::remove();
}

/// Whether the system's scheduler refused what this session last asked of it: the tasks run only
/// while the app is open then, as the Agendar tab's foot says.
pub fn refused() -> bool {
    #[cfg(windows)]
    return win::refused();
    #[cfg(not(windows))]
    false
}

/// Whether the system's scheduler refused the job at sign-in this session asked for; None until
/// it answered this session's ask.
pub fn sign_in_refused() -> Option<bool> {
    #[cfg(windows)]
    return win::sign_in_refused();
    #[cfg(not(windows))]
    None
}

/// The tab as a copy whose jobs Task Scheduler refused shows it, for a scene.
pub fn show_refused() {
    #[cfg(windows)]
    win::show_refused();
}

#[cfg(windows)]
mod win {
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use super::{Daily, Jobs};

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

    /// What was asked last, when the system last refused it, whether it answered that ask, and
    /// what each job is as this session last left it (None: not known yet; `Some(None)`: removed).
    struct Reg {
        asked: Option<Jobs>,
        refused: Option<Instant>,
        answered: bool,
        done: [Option<Option<String>>; 2],
    }

    static REG: Mutex<Reg> = Mutex::new(Reg { asked: None, refused: None, answered: false, done: [None, None] });
    /// One thread at a time calls `schtasks`.
    static APPLYING: Mutex<()> = Mutex::new(());

    /// How long the same ask waits after the system refused it (a policy, the service off): the
    /// tasks' file is saved every minute while a task at set times is on, and each save asks.
    /// Changed tasks, or the next start of the app, ask at once.
    const RETRY: Duration = Duration::from_secs(60 * 60);

    fn reg() -> std::sync::MutexGuard<'static, Reg> {
        REG.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn ask(want: Jobs) {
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
    pub(super) fn skip(asked: Option<&Jobs>, refused: Option<Duration>, want: &Jobs) -> bool {
        asked == Some(want) && refused.is_none_or(|ago| ago < RETRY)
    }

    pub fn refused() -> bool {
        reg().refused.is_some()
    }

    /// The job at sign-in was asked for and isn't registered as asked; None before the answer.
    pub fn sign_in_refused() -> Option<bool> {
        let reg = reg();
        reg.answered.then(|| reg.asked.as_ref().is_some_and(|a| a.login) && !matches!(reg.done[1], Some(Some(_))))
    }

    pub fn show_refused() {
        let mut reg = reg();
        (reg.refused, reg.answered) = (Some(Instant::now()), true);
    }

    /// Brings both jobs to what was asked last: a thread that comes late applies the newest ask,
    /// not its own.
    fn apply() {
        let _one = APPLYING.lock().unwrap_or_else(|e| e.into_inner());
        let Some(want) = reg().asked.clone() else { return };
        let (Some(names), Some(user), Ok(exe)) = (names(), user_id(), std::env::current_exe()) else {
            // Nothing can be registered: as refused, so the tab says so and the tasks at login
            // run in the app opened at login.
            openexplorer_gdrive::log("tarefas agendadas: sem nome de usuário ou caminho do programa; nada registrado no Agendador de Tarefas");
            let mut reg = reg();
            if reg.asked.as_ref() == Some(&want) {
                (reg.refused, reg.answered) = (Some(Instant::now()), true);
            }
            return;
        };
        let xmls = [
            (!want.times.is_empty()).then(|| job_xml(&times_triggers(&want.times), &user, &exe, "due")),
            want.login.then(|| job_xml(&logon_trigger(&user), &user, &exe, "login")),
        ];
        let mut failed = false;
        for (i, (name, xml)) in names.iter().zip(xmls).enumerate() {
            if reg().done[i].as_ref() == Some(&xml) {
                continue;
            }
            let done = match &xml {
                Some(xml) => create(name, xml),
                None => delete(name),
            };
            if done {
                reg().done[i] = Some(xml);
            }
            failed |= !done;
        }
        // Refused (the service busy, a policy): asked again later (see [`RETRY`]).
        let mut reg = reg();
        if reg.asked.as_ref() == Some(&want) {
            (reg.refused, reg.answered) = (failed.then(Instant::now), true);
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

    fn escape(text: &str) -> String {
        text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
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

    /// The same ask goes to Task Scheduler once; refused, again only an hour later; a changed one
    /// at once.
    #[cfg(windows)]
    #[test]
    fn a_refused_ask_waits_an_hour() {
        use std::time::Duration;
        let want = Jobs { times: vec![daily("09:00")], login: true };
        let other = Jobs { times: Vec::new(), login: true };
        let minutes = |m: u64| Some(Duration::from_secs(m * 60));
        assert!(!win::skip(None, None, &want), "the first ask was skipped");
        assert!(win::skip(Some(&want), None, &want), "a taken ask went again");
        assert!(win::skip(Some(&want), minutes(10), &want), "a refused ask went again within the hour");
        assert!(!win::skip(Some(&want), minutes(61), &want), "a refused ask never went again");
        assert!(!win::skip(Some(&other), minutes(10), &want), "a changed ask waited");
        assert!(!win::skip(Some(&other), None, &want), "a changed ask was skipped");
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
