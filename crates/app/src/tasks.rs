//! Scheduled tasks: a copy, a move or a saved sync that runs at set times while the app is open
//! (or hidden in the tray). This file holds the tasks as stored in `tasks.json` and the pure
//! schedule math; times are the user's local wall time, as `NaiveDateTime`, so the math and its
//! tests don't depend on the machine's zone. A run whose time passed while the app was closed is
//! not run late: it is recorded as skipped.
//!
//! It also runs them: [`Scheduler::look`] says what is due, [`Job`] does one run (a comparison
//! and a run of the Sync tab's engine, off the window's thread), and [`tick`] ties both to the
//! window's `poll`. One run goes at a time across the app, the Sync tab's included. With the app
//! closed, the system's scheduler starts [`run_in_background`] (see `tasks_os`), which does the
//! same with no window.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use chrono::{DateTime, Datelike, Days, Local, LocalResult, NaiveDate, NaiveDateTime, TimeDelta, TimeZone};
use openexplorer_i18n::{t, tn, tr};
use rune::Tx;
use serde::{Deserialize, Serialize};

use crate::sync::{self, CompareRow, FolderPair, LeftOnlyAction, NewerAction, RightOnlyAction, RowStatus, SavedSync, Setup, SyncAction, SyncLocation, SyncMode, SyncOptions, SyncRules};
use crate::{Msg, State};

/// How many runs each task remembers, newest last.
const HISTORY_MAX: usize = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Op {
    #[default]
    Copy,
    Move,
    Sync,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Trigger {
    /// At the schedule's times.
    #[default]
    At,
    /// Once at each sign-in: by the system's job at sign-in where the app registers one, or by
    /// the app the system opened at login.
    Login,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Task {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub op: Op,
    pub source: Option<SyncLocation>,
    pub dest: Option<SyncLocation>,
    /// The `SavedSync` id an `Op::Sync` task runs.
    pub saved_sync: Option<String>,
    pub replace: bool,
    pub trigger: Trigger,
    pub schedule: Schedule,
    /// Where to write the run's log; `{DATE}` becomes the day's date (see [`log_path`]).
    pub log: Option<String>,
    pub history: Vec<RunRecord>,
}

impl Task {
    /// A new task as Nova tarefa opens it: on, a copy, every day at `start`'s time.
    pub fn new(id: String, start: NaiveDateTime) -> Task {
        Task { id, enabled: true, schedule: Schedule { start, repeat: Repeat::Days { every: 1 }, within_day: None, end: None }, ..Task::default() }
    }

    /// Adds a run to the history, keeping only the last [`HISTORY_MAX`].
    pub fn record(&mut self, run: RunRecord) {
        self.history.push(run);
        let extra = self.history.len().saturating_sub(HISTORY_MAX);
        self.history.drain(..extra);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Schedule {
    /// The first start: its date anchors the repeat, its time of day is every start's time.
    #[serde(with = "wall")]
    pub start: NaiveDateTime,
    pub repeat: Repeat,
    pub within_day: Option<WithinDay>,
    /// No run after this time.
    #[serde(with = "wall_opt")]
    pub end: Option<NaiveDateTime>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Repeat {
    #[default]
    Once,
    Days { every: u32 },
    /// `days` runs Monday to Sunday; weeks count from the start's week.
    Weeks { every: u32, days: [bool; 7] },
    /// `months` runs January to December.
    Months { months: [bool; 12], day: MonthDay },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MonthDay {
    /// Day 1 to 31; a month without that day is skipped.
    Nth(u8),
    Last,
}

/// After each start, run again every `every_min` minutes until `for_min` minutes have passed
/// (a run falling exactly at `for_min` counts). Kept within one day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WithinDay {
    pub every_min: u32,
    pub for_min: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunRecord {
    /// Unix seconds.
    pub started: i64,
    pub secs: u32,
    pub result: RunResult,
    pub copied: u64,
    pub skipped: u64,
    pub errors: u64,
    pub bytes: u64,
    pub message: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunResult {
    #[default]
    Done,
    Warnings,
    Failed,
    Skipped,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TasksFile {
    pub tasks: Vec<Task>,
    /// Unix seconds of the last time the app was seen running, to find the runs missed since.
    pub last_alive: Option<i64>,
}

/// Where the tasks are kept. Tests keep theirs in a file of their own, never the user's.
pub(crate) fn tasks_file() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("oe-tasks-test-{}-{:?}.json", std::process::id(), std::thread::current().id()));
    }
    openexplorer_gdrive::config_dir().join("tasks.json")
}

/// The lock the copy of the app that runs the tasks holds. Tests keep theirs beside their file.
fn lock_file() -> PathBuf {
    if cfg!(test) {
        return tasks_file().with_extension("lock");
    }
    openexplorer_gdrive::config_dir().join("tasks.lock")
}

/// `path` with `end` added to its name: `tasks.json` and `.bak` make `tasks.json.bak`.
fn beside(path: &Path, end: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(end);
    PathBuf::from(name)
}

impl TasksFile {
    /// The tasks in `tasks.json`; none when there is no such file. A file there that can't be
    /// read or understood is copied to `tasks.json.bak` and left as it is: the error is where the
    /// copy is (or the file itself, when even the copy failed), and nothing may be written over it.
    pub fn load() -> Result<Self, PathBuf> {
        let path = tasks_file();
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(TasksFile::default()),
            Err(e) => return Err(keep_unreadable(&path, &e.to_string())),
        };
        serde_json::from_slice(&bytes).map_err(|e| keep_unreadable(&path, &e.to_string()))
    }

    /// Writes `tasks.json` whole or not at all: a cut write (a crash, a full disk, the power)
    /// leaves the file as it was.
    pub fn save(&self) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        let path = tasks_file();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        replace_file(&path, &bytes, write_synced)
    }
}

/// Copies the unreadable tasks file at `path` to `tasks.json.bak`, and says where it is.
fn keep_unreadable(path: &Path, why: &str) -> PathBuf {
    let bak = beside(path, ".bak");
    // Not from tests: the app log is the user's own.
    let log = |line: String| {
        if !cfg!(test) {
            openexplorer_gdrive::log(&line);
        }
    };
    match std::fs::copy(path, &bak) {
        Ok(_) => {
            log(format!("tarefas agendadas: {} ilegível ({why}); cópia em {}, nada será gravado", path.display(), bak.display()));
            bak
        }
        Err(e) => {
            log(format!("tarefas agendadas: {} ilegível ({why}), e sem cópia ({e}); nada será gravado", path.display()));
            path.to_path_buf()
        }
    }
}

/// Writes `bytes` into a file of its own and makes sure they are on the disk.
fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Puts `bytes` at `path` through a file beside it (written by `write`), renamed over it once
/// all of them are there.
fn replace_file(path: &Path, bytes: &[u8], write: impl Fn(&Path, &[u8]) -> std::io::Result<()>) -> std::io::Result<()> {
    let tmp = beside(path, ".tmp");
    let done = write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

/// Wall times in the file read `2027-03-01T09:00:00` (chrono's own serde support isn't built in).
const WALL: &str = "%Y-%m-%dT%H:%M:%S";

mod wall {
    use chrono::NaiveDateTime;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &NaiveDateTime, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(&t.format(super::WALL))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<NaiveDateTime, D::Error> {
        let text = String::deserialize(d)?;
        NaiveDateTime::parse_from_str(&text, super::WALL).map_err(serde::de::Error::custom)
    }
}

mod wall_opt {
    use chrono::NaiveDateTime;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &Option<NaiveDateTime>, s: S) -> Result<S::Ok, S::Error> {
        match t {
            Some(t) => super::wall::serialize(t, s),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<NaiveDateTime>, D::Error> {
        match Option::<String>::deserialize(d)? {
            Some(text) => NaiveDateTime::parse_from_str(&text, super::WALL).map(Some).map_err(serde::de::Error::custom),
            None => Ok(None),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Schedule math

/// The first scheduled time strictly after `after`, or None when no run is left.
pub fn next_run(s: &Schedule, after: NaiveDateTime) -> Option<NaiveDateTime> {
    // Within a day, runs fall at the start's time plus multiples of `every` up to `span`.
    let (every, span) = match s.within_day {
        Some(w) if w.every_min > 0 => (i64::from(w.every_min), i64::from(w.for_min.min(24 * 60))),
        _ => (1, 0),
    };
    // A start whose last run falls before `after` can't give the answer: begin at the first day
    // whose window may still reach past it.
    let mut day = next_day(s, (after - TimeDelta::minutes(span)).date())?;
    let mut best: Option<NaiveDateTime> = None;
    loop {
        let first = day.and_time(s.start.time());
        if first > after {
            best = Some(best.map_or(first, |b| b.min(first)));
            break;
        }
        let k = (after - first).num_seconds() / (every * 60) + 1;
        if k * every <= span {
            let run = first + TimeDelta::minutes(k * every);
            best = Some(best.map_or(run, |b| b.min(run)));
        }
        match day.succ_opt().and_then(|d| next_day(s, d)) {
            Some(d) => day = d,
            None => break,
        }
    }
    best.filter(|t| s.end.is_none_or(|end| *t <= end))
}

/// The first scheduled time in (`from`, `to`]: a gap while the app was closed is recorded as one
/// skipped run, however many it held, so a task every minute closed for a month costs no more.
pub fn missed(s: &Schedule, from: NaiveDateTime, to: NaiveDateTime) -> Option<NaiveDateTime> {
    next_run(s, from).filter(|t| *t <= to)
}

/// The first day on or after `from` that the repeat starts on.
fn next_day(s: &Schedule, from: NaiveDate) -> Option<NaiveDate> {
    let start = s.start.date();
    let from = from.max(start);
    match s.repeat {
        Repeat::Once => (from == start).then_some(start),
        Repeat::Days { every } => {
            let every = u64::from(every.max(1));
            let gone = (from - start).num_days() as u64;
            start.checked_add_days(Days::new(gone.div_ceil(every) * every))
        }
        Repeat::Weeks { every, days } => {
            if !days.contains(&true) {
                return None;
            }
            let every = i64::from(every.max(1));
            let monday = |d: NaiveDate| d - Days::new(u64::from(d.weekday().num_days_from_monday()));
            let first_week = monday(start);
            let mut d = from;
            loop {
                let week = (monday(d) - first_week).num_days() / 7;
                let off = week % every;
                if off != 0 {
                    d = monday(d).checked_add_days(Days::new(7 * (every - off) as u64))?;
                    continue;
                }
                if days[d.weekday().num_days_from_monday() as usize] {
                    return Some(d);
                }
                d = d.succ_opt()?;
            }
        }
        Repeat::Months { months, day } => {
            let (mut y, mut m) = (from.year(), from.month());
            // Eight years always hold a February 29th.
            for _ in 0..12 * 9 {
                if months[m as usize - 1] {
                    let date = match day {
                        MonthDay::Nth(n) => NaiveDate::from_ymd_opt(y, m, u32::from(n)),
                        MonthDay::Last => {
                            let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
                            NaiveDate::from_ymd_opt(ny, nm, 1).and_then(|d| d.pred_opt())
                        }
                    };
                    if let Some(date) = date
                        && date >= from
                    {
                        return Some(date);
                    }
                }
                (y, m) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
            }
            None
        }
    }
}

/// The real instant of a local wall time. A time skipped by a clock change moves forward to the
/// first time that exists; a time that happens twice takes the earlier one.
pub fn instant(t: NaiveDateTime) -> Option<DateTime<Local>> {
    resolve(t, |t| Local.from_local_datetime(&t))
}

fn resolve<T>(t: NaiveDateTime, zone: impl Fn(NaiveDateTime) -> LocalResult<T>) -> Option<T> {
    // A gap is at most a few hours; give up after a day rather than loop.
    (0..=24 * 60).find_map(|m| zone(t + TimeDelta::minutes(m)).earliest())
}

/// The log file's path for a run on `today`, with `{DATE}` as `YYYY-MM-DD`.
pub fn log_path(template: &str, today: NaiveDate) -> PathBuf {
    PathBuf::from(template.replace("{DATE}", &today.format("%Y-%m-%d").to_string()))
}

/// The wall time of `unix` seconds, as the window's clock reads it.
fn wall_of(unix: i64) -> Option<NaiveDateTime> {
    DateTime::from_timestamp(unix, 0).map(|d| d.with_timezone(&Local).naive_local())
}

// ---------------------------------------------------------------------------------------------
// When to run

/// What the scheduler keeps while the app runs: when it last looked, the tasks waiting their
/// turn, and the run under way.
#[derive(Default)]
pub struct Scheduler {
    /// The wall time of the last look; None before the first, which looks for the runs missed
    /// while the app was closed.
    checked: Option<NaiveDateTime>,
    /// Tasks whose time came, or that Executar agora asked for, while a run went on: by id,
    /// oldest first.
    queue: Vec<String>,
    pub running: Option<Running>,
    /// Numbers the runs, so the end of one no longer under way is dropped.
    job: u64,
    /// The window's clock at the last look: the schedules are looked at once a second at most.
    looked: Option<f64>,
    /// Unix seconds `last_alive` was last written.
    alive_written: i64,
    /// Nothing runs and nothing is written: a scene's sample tasks are on screen, in place of the
    /// user's own.
    pub off: bool,
    /// The app was opened by the system at login (`--autostart`) and no job of the system's
    /// scheduler runs the tasks at login: the first look queues each enabled one, once.
    at_login: bool,
    /// Opened at login, the app left the tasks at login to the system's job at sign-in: they run
    /// here once should Task Scheduler refuse that job in this session (see [`Scheduler::answered`]).
    login_held: bool,
    /// Whether this copy of the app runs the tasks (see [`Scheduler::claim`]).
    lock: Lock,
    /// The system's scheduler was told what to start, as this copy began to run the tasks.
    reconciled: bool,
}

/// Whether this copy of the app runs the tasks. Two copies open at once would run each task
/// twice, and write over each other's `tasks.json`: the first copy holds a lock on `tasks.lock`
/// while it runs, and the system lets it go when the process ends, even after a crash.
#[derive(Default)]
enum Lock {
    /// Not asked yet.
    #[default]
    Untried,
    /// This copy runs the tasks, holding the file open; None when no lock could be made at all
    /// (a config folder that takes none), which mustn't stop the tasks.
    Held { _file: Option<std::fs::File> },
    /// Another copy holds it: asked again [`retry`] after `tried`, the window's clock then.
    /// `background` when that copy is a run with no window (see [`run_in_background`]), with the
    /// id of the task it runs ("" between two).
    Elsewhere { tried: f64, background: Option<String> },
}

/// How long a copy that found the lock taken waits to ask again, in seconds: a minute, and a
/// few seconds while a run with no window holds it, so its tab follows which task that run is
/// at, and takes over soon after it ends.
fn retry(background: bool) -> f64 {
    if background { 5.0 } else { 60.0 }
}

/// The file a run with no window keeps beside the lock at `lock` while it holds it: the lock
/// itself can't be read by another copy while held. It reads the run's process id, and on a
/// second line the task it runs.
fn marker(lock: &Path) -> PathBuf {
    lock.with_extension("running")
}

/// The file Parar writes beside the lock at `lock` to stop a run with no window: the id of the
/// task to stop (see [`run_due`]).
fn stop_file(lock: &Path) -> PathBuf {
    lock.with_extension("stop")
}

/// The file the run at sign-in writes beside the lock at `lock` when another copy holds it: a
/// request that the holder run the tasks at login. Whoever removes it runs them (see
/// [`take_request`]); its modified time is its age.
fn login_file(lock: &Path) -> PathBuf {
    lock.with_extension("login")
}

/// Takes the run at sign-in's request beside the lock at `lock`, in the copy that holds the lock:
/// whether this copy is to run the tasks at login now. Only a removal that succeeds takes it, so
/// one copy at most runs them; one older than [`LOGIN_WAIT`] (its run gave up, or was cut off)
/// is removed and ignored.
fn take_request(lock: &Path) -> bool {
    let path = login_file(lock);
    let Ok(meta) = std::fs::metadata(&path) else { return false };
    // By the real clock, whatever wall time the caller works at.
    let fresh = meta.modified().ok().and_then(|at| at.elapsed().ok()).is_none_or(|age| age < LOGIN_WAIT);
    std::fs::remove_file(&path).is_ok() && fresh
}

/// Takes the lock at `path`, or says another copy of the app holds it.
fn take_lock(path: &std::path::Path, clock: f64) -> Lock {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let file = match std::fs::File::options().create(true).truncate(false).write(true).open(path) {
        Ok(file) => file,
        Err(e) => {
            openexplorer_gdrive::log(&format!("tarefas agendadas: sem trava em {}: {e}", path.display()));
            return Lock::Held { _file: None };
        }
    };
    match file.try_lock() {
        Ok(()) => Lock::Held { _file: Some(file) },
        Err(std::fs::TryLockError::WouldBlock) => {
            let background = std::fs::read_to_string(marker(path)).ok().map(|text| text.lines().nth(1).unwrap_or_default().trim().to_string());
            Lock::Elsewhere { tried: clock, background }
        }
        Err(std::fs::TryLockError::Error(e)) => {
            openexplorer_gdrive::log(&format!("tarefas agendadas: sem trava em {}: {e}", path.display()));
            Lock::Held { _file: None }
        }
    }
}

/// A run under way.
pub struct Running {
    pub id: String,
    job: u64,
    cancel: Arc<AtomicBool>,
    /// Unix seconds.
    started: i64,
    pub progress: Progress,
    /// The run's record as it ends, sent once its log is written: what [`quit`] waits for.
    ended: Option<mpsc::Receiver<RunRecord>>,
}

impl Scheduler {
    /// The scheduler of a copy of the app opened by the system at login (`autostarted`, from
    /// `--autostart`), or by the user. One producer of a sign-in per copy: in a copy that
    /// `registers` the tasks with the system's scheduler, its job at sign-in runs the tasks at login
    /// (handing them to this copy when it holds the lock, see [`take_request`]), never the app
    /// opened at login.
    pub fn new(autostarted: bool, registers: bool) -> Scheduler {
        Scheduler { at_login: autostarted && !registers, login_held: autostarted && registers, ..Scheduler::default() }
    }

    /// The system's scheduler answered this copy's first ask, `refused` the job at sign-in or
    /// not: refused, the tasks at login this copy left to that job run here, once.
    fn answered(&mut self, tasks: &[Task], refused: bool) {
        if std::mem::take(&mut self.login_held) && refused {
            self.queue_login(tasks);
        }
    }

    /// Whether this copy of the app runs the tasks: it holds the lock at `path`, or takes it
    /// now. A copy that found it taken asks again later (see [`retry`]), so it takes over once
    /// the other copy closes.
    fn claim(&mut self, path: &std::path::Path, clock: f64) -> bool {
        match &self.lock {
            Lock::Held { .. } => return true,
            Lock::Elsewhere { tried, background } if clock < tried + retry(background.is_some()) => return false,
            _ => {}
        }
        self.lock = take_lock(path, clock);
        if self.runs_here() {
            // Left by a run with no window that ended without taking it away.
            let _ = std::fs::remove_file(marker(path));
        }
        self.runs_here()
    }

    /// Whether this copy of the app holds the lock, and so runs the tasks and writes their file.
    pub fn runs_here(&self) -> bool {
        matches!(self.lock, Lock::Held { .. })
    }

    /// Another open copy of the app runs the tasks; this one doesn't.
    pub fn elsewhere(&self) -> bool {
        matches!(self.lock, Lock::Elsewhere { .. })
    }

    /// The copy that runs the tasks is a run with no window, started by the system's scheduler.
    pub fn in_background(&self) -> bool {
        matches!(self.lock, Lock::Elsewhere { background: Some(_), .. })
    }

    /// The task a run with no window runs, when one holds the lock and says which.
    pub fn background_task(&self) -> Option<&str> {
        match &self.lock {
            Lock::Elsewhere { background: Some(id), .. } if !id.is_empty() => Some(id),
            _ => None,
        }
    }

    /// Who holds the lock, as the tab shows it: None when no other copy does.
    fn holder(&self) -> Option<Option<String>> {
        match &self.lock {
            Lock::Elsewhere { background, .. } => Some(background.clone()),
            _ => None,
        }
    }

    /// Another copy of the app shown running the tasks, for a scene.
    pub fn show_elsewhere(&mut self) {
        self.lock = Lock::Elsewhere { tried: f64::INFINITY, background: None };
    }

    /// A run with no window shown running task `id`, for a scene.
    pub fn show_background(&mut self, id: &str) {
        self.lock = Lock::Elsewhere { tried: f64::INFINITY, background: Some(id.into()) };
    }

    /// One look at the schedules at the wall time `now`, with `others_busy` while the Sync tab
    /// compares or runs. The first look, as the app starts, records a skipped run in each enabled
    /// task at set times whose time came while the app was closed (since `alive`, or since the
    /// task's last run when that is later) and starts none; in a copy the system opened at login,
    /// it queues each enabled task at login, once. Each later look queues each enabled task at
    /// set times whose time came since the last look, once, unless it is the one running.
    /// Returns whether a task's runs changed, and the task to start now: the first in the queue,
    /// when nothing else runs.
    pub fn look(&mut self, tasks: &mut [Task], alive: Option<NaiveDateTime>, now: NaiveDateTime, others_busy: bool) -> (bool, Option<String>) {
        let mut skipped = false;
        match self.checked {
            None => {
                skipped = skip_missed(tasks, alive, now);
                if std::mem::take(&mut self.at_login) {
                    self.queue_login(tasks);
                }
            }
            Some(checked) => self.queue_due(tasks, now, |_| checked),
        }
        // Never backwards: when the clock goes back an hour, the runs of that hour came already.
        // A clock set back further was corrected by hand: start again from it, or no task would
        // run until the clock reached the wrong time again.
        self.checked = Some(match self.checked {
            Some(c) if c > now && c - now <= chrono::Duration::hours(2) => c,
            _ => now,
        });
        let start = (self.running.is_none() && !others_busy && !self.queue.is_empty()).then(|| self.queue.remove(0));
        (skipped, start)
    }

    /// Queues each enabled task at login, once. Each sign-in has one producer (see
    /// [`Scheduler::new`]), so nothing here tells whether it ran already.
    fn queue_login(&mut self, tasks: &[Task]) {
        for task in tasks.iter().filter(|t| t.enabled && t.trigger == Trigger::Login) {
            if !self.queue.contains(&task.id) {
                self.queue.push(task.id.clone());
            }
        }
    }

    /// Queues each enabled task at set times with a run in (`from` of it, `now`], once, unless it
    /// is the one running.
    fn queue_due(&mut self, tasks: &[Task], now: NaiveDateTime, from: impl Fn(&Task) -> NaiveDateTime) {
        let running = self.running.as_ref().map(|r| r.id.as_str());
        for task in tasks.iter().filter(|t| at_times(t)) {
            let due = next_run(&task.schedule, from(task)).is_some_and(|t| t <= now);
            if due && running != Some(task.id.as_str()) && !self.queue.contains(&task.id) {
                self.queue.push(task.id.clone());
            }
        }
    }

    /// The first look of a run with no window, started by the system's scheduler at about the
    /// time of a run, at `wall`. A time that came more than [`LATE`] ago is recorded as skipped,
    /// as the app does as it opens; a later one is queued, unless the app or an earlier run saw
    /// it already (`alive`, the task's last run). With `login`, each enabled task at login is
    /// queued first. Says whether a task's runs changed.
    fn look_in_background(&mut self, tasks: &mut [Task], alive: Option<NaiveDateTime>, wall: DateTime<Local>, login: bool) -> bool {
        // In real time: across a clock change, two minutes are still two.
        let late = (wall - LATE).naive_local();
        let skipped = skip_missed(tasks, alive, late);
        let now = wall.naive_local();
        if login {
            self.queue_login(tasks);
        }
        self.queue_due(tasks, now, |t| since(t, alive).map_or(late, |s| s.max(late)));
        self.checked = Some(now);
        skipped
    }
}

/// How late the system's scheduler may start a run with no window for the run to still go.
const LATE: TimeDelta = TimeDelta::minutes(2);

/// How long the run at sign-in waits, while another copy holds the lock, for that copy to take its
/// request or let the lock go; and how long a request stays good.
const LOGIN_WAIT: Duration = Duration::from_secs(10 * 60);

fn at_times(t: &Task) -> bool {
    t.enabled && t.trigger == Trigger::At
}

/// Since when `task`'s runs were seen to: the later of the time the app (or a run with no window)
/// was last seen running, `alive`, and the task's last run.
fn since(task: &Task, alive: Option<NaiveDateTime>) -> Option<NaiveDateTime> {
    alive.max(task.history.last().and_then(|r| wall_of(r.started)))
}

/// Records a skipped run in each enabled task at set times with a time in ([`since`], `to`].
/// Says whether it recorded any.
fn skip_missed(tasks: &mut [Task], alive: Option<NaiveDateTime>, to: NaiveDateTime) -> bool {
    let mut skipped = false;
    for task in tasks.iter_mut().filter(|t| at_times(t)) {
        let Some(since) = since(task, alive) else { continue };
        if let Some(when) = missed(&task.schedule, since, to) {
            let started = instant(when).map_or_else(|| Local::now().timestamp(), |t| t.timestamp());
            task.record(RunRecord { started, result: RunResult::Skipped, ..RunRecord::default() });
            skipped = true;
        }
    }
    skipped
}

impl Scheduler {

    /// Task `id` no longer waits its turn: it was turned off, or Parar took it out.
    pub fn unqueue(&mut self, id: &str) {
        self.queue.retain(|q| q != id);
    }

    /// A run of task `id` shown under way at `percent`, for a scene.
    pub fn show_running(&mut self, id: &str, percent: u8) {
        let progress = Progress { percent, ..Progress::default() };
        self.running = Some(Running { id: id.into(), job: 0, cancel: Arc::default(), started: 0, progress, ended: None });
    }
}

/// How long until the schedules need a look again, in seconds: until the nearest run of an
/// enabled task at set times, but never more than a minute, so a wake from sleep or a changed
/// clock is seen soon. In a copy that `registers` the tasks with the system's scheduler, a minute
/// at most too while an enabled task at login exists: the run at sign-in's request is taken within
/// it (see [`take_request`]). None when nothing needs a look.
fn wait(tasks: &[Task], now: DateTime<Local>, registers: bool) -> Option<f64> {
    let login = registers && tasks.iter().any(|t| t.enabled && t.trigger == Trigger::Login);
    let Some(next) = tasks.iter().filter(|t| t.enabled && t.trigger == Trigger::At).filter_map(|t| next_run(&t.schedule, now.naive_local())).min() else {
        return login.then_some(60.0);
    };
    // In the hour the clock goes through twice, the earlier of a time's two instants may be
    // behind already: the later one is the one to wait for.
    let at = match Local.from_local_datetime(&next) {
        LocalResult::Ambiguous(first, second) => Some(if first > now { first } else { second }),
        _ => instant(next),
    };
    Some(wake_in(at.map(|at| (at - now).num_milliseconds() as f64 / 1000.0)))
}

/// How long to wait for a run `secs` away (None when its time can't be placed): a minute at
/// most, and a few seconds when it reads as past already, so the window isn't woken over and over.
fn wake_in(secs: Option<f64>) -> f64 {
    match secs {
        None => 60.0,
        Some(secs) if secs <= 0.0 => 5.0,
        Some(secs) => secs.clamp(0.2, 60.0),
    }
}

// ---------------------------------------------------------------------------------------------
// One run, off the window's thread

/// What a copy or a move compares with: the Sync tab's Atualizar (new and newer files go from
/// left to right, nothing is deleted), and with Substituir off not even the newer files go over
/// the ones there.
fn copy_options(replace: bool) -> SyncOptions {
    if replace {
        return SyncOptions { mode: SyncMode::Update, ..SyncOptions::default() };
    }
    let rules = SyncRules {
        left_only: LeftOnlyAction::CopyToRight,
        right_only: RightOnlyAction::DoNothing,
        left_newer: NewerAction::DoNothing,
        right_newer: NewerAction::DoNothing,
    };
    SyncOptions { mode: SyncMode::Custom, rules, ..SyncOptions::default() }
}

/// What a run of a task compares and does.
pub struct Plan {
    pairs: Vec<FolderPair>,
    options: SyncOptions,
    /// A move: what is copied is then deleted from the left.
    moving: bool,
}

/// What `task` runs: its two folders, or the pairs and options of its saved sync as they are in
/// `saved` now.
fn plan(task: &Task, saved: &[SavedSync]) -> Result<Plan, String> {
    match task.op {
        Op::Sync => {
            let sv = task.saved_sync.as_deref().and_then(|id| saved.iter().find(|sv| sv.id == id)).ok_or_else(|| t!("tasks.saved_sync_gone").to_string())?;
            Ok(Plan { pairs: sv.pairs.clone(), options: sv.options.clone(), moving: false })
        }
        Op::Copy | Op::Move => {
            let (Some(from), Some(to)) = (&task.source, &task.dest) else { return Err(t!("tasks_ui.choose_both_folders").into()) };
            let pairs = vec![FolderPair { id: 1, left: Some(from.clone()), right: Some(to.clone()) }];
            Ok(Plan { pairs, options: copy_options(task.replace), moving: task.op == Op::Move })
        }
    }
}

/// How far a run got: what it did so far, as its record will say.
#[derive(Clone, Copy, Debug, Default)]
pub struct Progress {
    pub percent: u8,
    pub copied: u64,
    pub skipped: u64,
    pub errors: u64,
    pub bytes: u64,
}

/// How a run ended: its record (without its times), a line for each row that failed, and
/// whether it changed anything.
pub struct Report {
    pub record: RunRecord,
    pub failures: Vec<String>,
    pub did: bool,
}

impl Report {
    fn failed(message: String) -> Report {
        Report { record: RunRecord { result: RunResult::Failed, message, ..RunRecord::default() }, failures: Vec::new(), did: false }
    }
}

/// The folder of a pair that read as having nothing at all while the comparison would delete
/// on the pair's other side: a folder gone or not mounted can read so, and a sync nobody watches
/// would then empty the other side to match.
fn read_empty<'a>(pairs: &'a [FolderPair], rows: &[CompareRow]) -> Option<&'a SyncLocation> {
    pairs.iter().enumerate().find_map(|(i, pair)| {
        let rows = || rows.iter().filter(move |r| r.pair_index == i);
        let deletes = |action: SyncAction| rows().any(|r| r.enabled && r.action == action);
        if deletes(SyncAction::DeleteRight) && !rows().any(|r| r.left.is_some()) {
            pair.left.as_ref()
        } else if deletes(SyncAction::DeleteLeft) && !rows().any(|r| r.right.is_some()) {
            pair.right.as_ref()
        } else {
            None
        }
    })
}

/// Whether `row`'s left file is a Google Docs, Sheets or Slides file (or another of Google's own
/// formats): a move copies it as an export and keeps the original (see `sync`'s `one_moving`).
fn google_format(row: &CompareRow) -> bool {
    row.left.as_ref().and_then(|m| m.drive_file.as_deref()).is_some_and(|f| f.mime.starts_with("application/vnd.google-apps."))
}

/// A run of a task: what it runs, and what it takes from the app, gathered on the window's
/// thread so that [`Job::work`] can go on another.
pub struct Job {
    plan: Result<Plan, String>,
    setup: Setup,
}

impl Job {
    /// On the window's thread.
    pub fn of(s: &State, task: &Task) -> Job {
        Job::with(task, &s.sync.saved, |pairs| Setup::of(s, pairs))
    }

    /// `task`'s run with the saved syncs `saved`, and `setup` making what its pairs need.
    fn with(task: &Task, saved: &[SavedSync], setup: impl FnOnce(&[FolderPair]) -> Setup) -> Job {
        let plan = plan(task, saved);
        let setup = setup(plan.as_ref().map_or(&[][..], |p| p.pairs.as_slice()));
        Job { plan, setup }
    }

    /// Opens the accounts, compares and runs, on the calling thread; `told` hears how far it got.
    /// Stopped through `cancel`, it ends failed, as "Stopped".
    pub fn work(self, cancel: &AtomicBool, emit: &dyn Fn(Msg), told: &dyn Fn(Progress)) -> Report {
        let Job { plan, mut setup } = self;
        let plan = match plan {
            Ok(plan) => plan,
            Err(e) => return Report::failed(e),
        };
        let stopped = || cancel.load(Ordering::Relaxed);
        let why = |e: String| if stopped() { t!("tasks.stopped").to_string() } else { e };
        if let Err(e) = setup.open(emit) {
            return Report::failed(why(e));
        }
        let rows = match sync::compare(&setup, &plan.pairs, &plan.options, cancel, &|_| {}) {
            Ok((rows, _)) => rows,
            Err(e) => return Report::failed(why(e)),
        };
        if let Some(side) = read_empty(&plan.pairs, &rows) {
            return Report::failed(tr!("tasks.read_as_empty", folder = side.display_label()));
        }
        let planned = |r: &CompareRow| r.enabled && r.action != SyncAction::None;
        let total = rows.iter().filter(|r| planned(r)).count().max(1);
        let mut so_far = Progress { skipped: rows.iter().filter(|r| !r.is_dir && !planned(r)).count() as u64, ..Progress::default() };
        let mut failures = Vec::new();
        // Files of Google's own formats a move copied and left where they were.
        let mut kept = 0u64;
        told(so_far);
        let end = sync::run(&setup, &plan.pairs, &rows, plan.moving, cancel, &mut |changes, done| {
            // The rows are numbered by their place (see `sync::compare`).
            for (id, status) in changes {
                let Some(row) = rows.get(id) else { continue };
                match status {
                    RowStatus::Done if !row.is_dir && matches!(row.action, SyncAction::CopyRight | SyncAction::CopyLeft) => {
                        so_far.copied += 1;
                        so_far.bytes += row.copied_bytes();
                        kept += u64::from(plan.moving && row.action == SyncAction::CopyRight && google_format(row));
                    }
                    RowStatus::Failed(e) => {
                        so_far.errors += 1;
                        failures.push(format!("{}: {e}", row.rel_path));
                    }
                    RowStatus::Skipped => so_far.skipped += 1,
                    _ => {}
                }
            }
            so_far.percent = (done * 100 / total).min(100) as u8;
            told(so_far);
        });
        let result = if end.cancelled {
            RunResult::Failed
        } else if end.failed == 0 {
            RunResult::Done
        } else if end.ok > end.failed {
            RunResult::Warnings
        } else {
            RunResult::Failed
        };
        let mut message = if end.cancelled { t!("tasks.stopped").to_string() } else { failures.first().cloned().unwrap_or_default() };
        if kept > 0 {
            let note = tn!("tasks.google_files_kept", kept, n = openexplorer_i18n::grouped(kept));
            message = if message.is_empty() { note } else { format!("{message} {note}") };
        }
        let Progress { copied, skipped, errors, bytes, .. } = so_far;
        Report { record: RunRecord { started: 0, secs: 0, result, copied, skipped, errors, bytes, message }, failures, did: end.ok > 0 }
    }
}

/// Writes the end of a run of task `name` to the app's log, and to the task's own log file when
/// it has one (`log`, see [`log_path`]): when it started and ended, what it did, and each row
/// that failed. It may be a folder of the network: not on the window's thread, but as the app quits.
fn write_log(name: &str, log: Option<&str>, report: &Report) {
    let r = &report.record;
    let said = if r.message.is_empty() { String::new() } else { format!(": {}", r.message) };
    openexplorer_gdrive::log(&format!("tarefa agendada \"{name}\": {:?}, {} copiados, {} pulados, {} erros, {} bytes, {} s{said}", r.result, r.copied, r.skipped, r.errors, r.bytes, r.secs));
    let Some(template) = log.filter(|l| !l.trim().is_empty()) else { return };
    let text = log_text(name, report);
    let path = log_path(template, Local::now().date_naive());
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let written = std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| f.write_all(text.as_bytes()));
    if let Err(e) = written {
        openexplorer_gdrive::log(&format!("registro da tarefa \"{name}\" não gravado em {}: {e}", path.display()));
    }
}

/// What a run of task `name` adds to its log file: when it started, when and how it ended, and
/// a line for each row that failed (or why it failed, when it failed before any row ran).
fn log_text(name: &str, report: &Report) -> String {
    let r = &report.record;
    let time = |unix: i64| wall_of(unix).map_or_else(String::new, |t| t.format("%Y-%m-%d %H:%M:%S").to_string());
    let result = match r.result {
        RunResult::Done => t!("tasks_ui.done"),
        RunResult::Warnings => t!("tasks_ui.done_with_warnings"),
        RunResult::Failed => t!("tasks_ui.failed"),
        RunResult::Skipped => t!("tasks_ui.skipped"),
    };
    let g = openexplorer_i18n::grouped;
    let mut text = tr!("tasks.log_started", time = time(r.started), name);
    text.push('\n');
    text += &tr!(
        "tasks.log_ended",
        time = time(r.started + i64::from(r.secs)),
        result,
        took = crate::tasks_ui::took(r.secs),
        copied = tn!("tasks_ui.copied_n", r.copied, n = g(r.copied)),
        skipped = tn!("tasks_ui.skipped_n", r.skipped, n = g(r.skipped)),
        errors = tn!("tasks_ui.errors_n", r.errors, n = g(r.errors)),
        size = crate::model::format_size(r.bytes),
    );
    text.push('\n');
    if report.failures.is_empty() && !r.message.is_empty() {
        text += &format!("    {}\n", r.message);
    }
    for line in &report.failures {
        text += &format!("    {line}\n");
    }
    text
}

// ---------------------------------------------------------------------------------------------
// The runner on the window's thread

/// What a run sends back to the window.
pub enum Answer {
    Progress { job: u64, progress: Progress },
    /// `did`: whether the run changed anything.
    Ended { job: u64, record: RunRecord, did: bool },
}

/// Whether a run goes on: a task's, or the Sync tab's comparison or run.
fn busy(s: &State) -> bool {
    s.tasks.sched.running.is_some() || s.sync.is_busy()
}

/// Does `job`, a run of task `name` that started at `started` (Unix seconds), on the calling
/// thread: its report with its times, written to the logs (see [`write_log`]).
fn run_job(job: Job, name: &str, log: Option<&str>, started: i64, cancel: &AtomicBool, emit: &dyn Fn(Msg), told: &dyn Fn(Progress)) -> Report {
    let clock = std::time::Instant::now();
    let mut report = crate::catch_panic(t!("tasks.run_a_scheduled_task"), || Ok(job.work(cancel, emit, told))).unwrap_or_else(Report::failed);
    report.record.started = started;
    report.record.secs = u32::try_from(clock.elapsed().as_secs()).unwrap_or(u32::MAX);
    write_log(name, log, &report);
    report
}

/// Starts a run of task `id`, off the window's thread.
fn start(s: &mut State, id: &str) {
    let Some(task) = s.tasks.file.tasks.iter().find(|t| t.id == id) else { return };
    let (name, log) = (task.name.clone(), task.log.clone());
    let job = Job::of(s, task);
    let sched = &mut s.tasks.sched;
    sched.job += 1;
    let (n, cancel, started) = (sched.job, Arc::new(AtomicBool::new(false)), Local::now().timestamp());
    let (ended, ends) = mpsc::channel();
    sched.running = Some(Running { id: id.to_string(), job: n, cancel: cancel.clone(), started, progress: Progress::default(), ended: Some(ends) });
    crate::background(s, move |emit| {
        let told = |progress: Progress| emit(Msg::Task(Answer::Progress { job: n, progress }));
        let report = run_job(job, &name, log.as_deref(), started, &cancel, emit, &told);
        // After the log: the app quitting waits for this, and then ends this thread too.
        let _ = ended.send(report.record.clone());
        emit(Msg::Task(Answer::Ended { job: n, record: report.record, did: report.did }));
    });
}

/// Executar agora: runs task `id` now, or once the run under way ends.
pub fn run_now(s: &mut State, id: &str) {
    if s.tasks.sched.off {
        return;
    }
    // Another open copy of the app runs the tasks: a run here could go at once with one there.
    if !s.tasks.sched.runs_here() {
        s.status = t!("tasks_ui.another_window_runs_the_tasks").into();
        return;
    }
    let Some(name) = s.tasks.file.tasks.iter().find(|t| t.id == id).map(|t| t.name.clone()) else { return };
    if s.tasks.sched.running.as_ref().is_some_and(|r| r.id == id) {
        return;
    }
    if busy(s) {
        let queue = &mut s.tasks.sched.queue;
        if !queue.iter().any(|q| q == id) {
            queue.push(id.to_string());
        }
        s.status = tr!("tasks_ui.runs_when_free", name);
        return;
    }
    start(s, id);
}

/// Parar: stops task `id`'s run under way, here or in a run with no window, or takes it out of
/// the queue.
pub fn stop(s: &mut State, id: &str) {
    let sched = &mut s.tasks.sched;
    if let Some(run) = sched.running.as_ref().filter(|r| r.id == id) {
        run.cancel.store(true, Ordering::Relaxed);
    } else if !sched.off && sched.background_task() == Some(id) {
        // That run reads the file as it goes (see `run_due`).
        let stop = stop_file(&lock_file());
        if let Err(e) = std::fs::write(&stop, id) {
            openexplorer_gdrive::log(&format!("tarefas agendadas: {} não gravado: {e}", stop.display()));
        }
    }
    sched.unqueue(id);
}

/// What a run sent; whether the window changed.
pub fn arrived(s: &mut State, answer: Answer) -> bool {
    match answer {
        Answer::Progress { job, progress } => {
            let Some(run) = s.tasks.sched.running.as_mut().filter(|r| r.job == job) else { return false };
            let changed = run.progress.percent != progress.percent;
            run.progress = progress;
            changed
        }
        Answer::Ended { job, record, did } => {
            // A run stopped as the app began to quit was recorded then.
            let Some(run) = s.tasks.sched.running.take_if(|r| r.job == job) else { return false };
            // The task may have been deleted meanwhile.
            if let Some(task) = s.tasks.file.tasks.iter_mut().find(|t| t.id == run.id) {
                task.record(record);
            }
            stamp(s, Local::now().timestamp());
            // The folders on screen may be the ones the run changed. A run that changed nothing
            // leaves them: a task every few minutes would read them again each time.
            for p in (0..2).filter(|_| did) {
                if !s.tabs[p].is_picker() {
                    crate::refresh(s, p);
                }
            }
            true
        }
    }
}

/// Writes `tasks.json` with `unix` as the time the app was last seen running.
fn stamp(s: &mut State, unix: i64) {
    s.tasks.file.last_alive = Some(unix);
    s.tasks.sched.alive_written = unix;
    s.tasks.save();
}

/// From the window's `poll`, `clock` its time: records the runs missed while the app was closed
/// (once, as it starts), starts the tasks whose time came, keeps `last_alive` within a minute,
/// and asks to be woken for the next run. Not headless nor in tests: they would run the user's
/// own tasks, and write over their file; nor in a scene opened in a window, which mustn't take
/// the lock from the app the user runs.
pub fn tick(s: &mut State, tx: &mut Tx, clock: f64) -> bool {
    if cfg!(test) || rune::is_headless() || crate::in_scene() {
        return false;
    }
    // Opened at login, the tasks at login wait for word of the job at sign-in (asked below, off
    // this thread): refused, they run here.
    if s.tasks.sched.login_held
        && let Some(refused) = crate::tasks_os::sign_in_refused()
    {
        let ui = &mut *s.tasks;
        ui.sched.answered(&ui.file.tasks, refused);
    }
    let Tick { mut changed, start: start_now, wake } = step(s, clock, Local::now(), &lock_file());
    // As this copy begins to run the tasks: the system's scheduler starts what they need with the
    // app closed. With no task at all it isn't asked, to spare a start two calls: a job left from
    // before (removed as the last task went) would only start a run that finds nothing to do.
    if s.tasks.sched.runs_here() && !std::mem::replace(&mut s.tasks.sched.reconciled, true) && !s.tasks.file.tasks.is_empty() {
        crate::tasks_os::reconcile(&s.tasks);
    }
    if let Some(id) = start_now {
        start(s, &id);
        changed = true;
    }
    if let Some(at) = wake {
        tx.wake_at(at);
    }
    changed
}

/// What a [`step`] found.
#[derive(Debug, PartialEq)]
struct Tick {
    /// The window changed.
    changed: bool,
    /// The task to start now.
    start: Option<String>,
    /// When to look again, on the window's clock.
    wake: Option<f64>,
}

/// [`tick`]'s work at the window's clock `clock` and the wall time `wall`, the lock of the copy
/// that runs the tasks at `lock`. In a copy of the app that doesn't hold it, nothing is looked at
/// nor written. The copy that holds it takes the run at sign-in's request at each look.
fn step(s: &mut State, clock: f64, wall: DateTime<Local>, lock: &std::path::Path) -> Tick {
    let sched = &mut s.tasks.sched;
    if sched.off {
        return Tick { changed: false, start: None, wake: None };
    }
    let (held, shown) = (sched.runs_here(), sched.holder());
    if !sched.claim(lock, clock) {
        // The copy that runs the tasks was open at login already: this one, should it take over
        // later, runs no task at login then, hours after it. (Where the system's job runs them,
        // it hands them to the holder, see [`take_request`].)
        (sched.at_login, sched.login_held) = (false, false);
        // Asked again soon; the tab's foot says why nothing runs, and which copy runs them.
        return Tick { changed: shown != sched.holder(), start: None, wake: Some(clock + retry(sched.in_background())) };
    }
    if !held {
        // This copy runs the tasks from now on: their file is as the copy before it left it
        // (another window, or a run with no window that ended just before this one first
        // looked), not as this one read it when it opened, and this one's list mustn't go over it.
        s.tasks.read_file();
        if s.tasks.sched.off {
            return Tick { changed: true, start: None, wake: None };
        }
    }
    let sched = &mut s.tasks.sched;
    if let Some(at) = sched.looked.filter(|at| sched.queue.is_empty() && clock < at + 1.0) {
        // A task saved to start within the minute isn't left for the wake asked before it.
        return Tick { changed: !held, start: None, wake: Some(at + 1.0) };
    }
    sched.looked = Some(clock);
    // The run at sign-in found this copy holding the lock: the tasks at login run here.
    if take_request(lock) {
        let ui = &mut *s.tasks;
        ui.sched.queue_login(&ui.file.tasks);
    }
    let alive = s.tasks.file.last_alive.and_then(wall_of);
    let others_busy = s.sync.is_busy();
    let (changed, start) = s.tasks.sched.look(&mut s.tasks.file.tasks, alive, wall.naive_local(), others_busy);
    let unix = wall.timestamp();
    // `last_alive` only serves the tasks at set times that are on: with none, no write a minute.
    let timed = s.tasks.file.tasks.iter().any(|t| t.enabled && t.trigger == Trigger::At);
    if changed || (timed && unix - s.tasks.sched.alive_written >= 60) {
        stamp(s, unix);
    }
    let wake = wait(&s.tasks.file.tasks, wall, crate::tasks_os::registers()).map(|secs| clock + secs);
    Tick { changed: changed || !held, start, wake }
}

/// How long the app, as it quits, waits for a run under way to stop.
const QUIT_WAIT: Duration = Duration::from_secs(10);

/// Stops `run` and waits up to `limit` for the record of its end; None when it didn't come.
/// A run stops between two files, so the one being copied is finished rather than cut off.
fn stop_and_wait(run: &Running, limit: Duration) -> Option<RunRecord> {
    run.cancel.store(true, Ordering::Relaxed);
    run.ended.as_ref()?.recv_timeout(limit).ok()
}

/// The app quits: a run under way stops, and the app waits for it a while ([`QUIT_WAIT`]); it is
/// recorded as it ended, or, when it didn't end in time, as stopped with what it did so far, for
/// its own end will never be heard. And the time is kept as the last the app was seen running.
/// Not in a copy that doesn't run the tasks: its file would go over the one the other copy keeps.
pub fn quit(s: &mut State) {
    if s.is_placeholder || s.tasks.sched.off || !s.tasks.sched.runs_here() || cfg!(test) || rune::is_headless() {
        return;
    }
    let mut stopped = None;
    if let Some(run) = s.tasks.sched.running.take() {
        let heard = stop_and_wait(&run, QUIT_WAIT);
        let record = heard.clone().unwrap_or_else(|| {
            let Progress { copied, skipped, errors, bytes, .. } = run.progress;
            let secs = u32::try_from(Local::now().timestamp() - run.started).unwrap_or(0);
            RunRecord { started: run.started, secs, result: RunResult::Failed, copied, skipped, errors, bytes, message: t!("tasks.stopped").into() }
        });
        if let Some(task) = s.tasks.file.tasks.iter_mut().find(|t| t.id == run.id) {
            task.record(record.clone());
            // A run that ended writes its own log.
            if heard.is_none() {
                stopped = Some((task.name.clone(), task.log.clone(), Report { record, failures: Vec::new(), did: false }));
            }
        }
    }
    let now = Local::now().timestamp();
    if !s.tasks.file.tasks.is_empty() {
        stamp(s, now);
    }
    // After the record is on disk: the log may be on a folder of the network that doesn't answer.
    if let Some((name, log, report)) = stopped {
        write_log(&name, log.as_deref(), &report);
    }
}

// ---------------------------------------------------------------------------------------------
// The runner with no window

/// What a run with no window loads from the app's files, once a task is to run.
struct Loaded {
    settings: crate::settings::Settings,
    servers: crate::servers::Servers,
    saved: Vec<SavedSync>,
}

impl Loaded {
    fn load() -> Loaded {
        crate::accounts::start();
        Loaded { settings: crate::settings::Settings::load(), servers: crate::servers::Servers::load(), saved: sync::load_saved_syncs() }
    }
}

/// `openexplorer --run-task due|login`, started by the system's scheduler with the app closed
/// (see `tasks_os`): runs the tasks whose time came, and with `login` each enabled task at login
/// first, one after another, as the app would, then ends. No window, tray nor updater. When the
/// app or another such run holds the tasks' lock, it does nothing: that copy runs them; at login,
/// it hands that copy the tasks at login through a request file, and runs them itself should the
/// lock come free first ([`LOGIN_WAIT`] at most). Returns the exit code.
pub fn run_in_background(login: bool) -> i32 {
    let mut loaded: Option<Loaded> = None;
    let mut work = |task: &Task, cancel: &AtomicBool, told: &dyn Fn(Progress)| {
        let l = loaded.get_or_insert_with(Loaded::load);
        let job = Job::with(task, &l.saved, |pairs| Setup::with(&l.settings, l.servers.pool.clone(), l.servers.list.clone(), pairs, |_| None));
        let report = run_job(job, &task.name, task.log.as_deref(), Local::now().timestamp(), cancel, &|_| {}, told);
        // While this run holds the lock: once it lets go, the app may take it and put the jobs
        // again, and on macOS that stops this run.
        crate::accounts::save_caches();
        report
    };
    let wait = if login { LOGIN_WAIT } else { Duration::ZERO };
    run_due(&lock_file(), login, wait, &mut Local::now, &mut work);
    0
}

/// What a run with no window does to run one task: the task, the flag that stops it, and what
/// hears how far it got.
type Work<'a> = dyn FnMut(&Task, &AtomicBool, &dyn Fn(Progress)) -> Report + 'a;

/// [`run_in_background`]'s work, the lock at `lock`, the wall time from `clock`, each run done by
/// `work`. At `login`, while another copy holds the lock, it writes a request beside it
/// ([`login_file`]) and waits up to `wait`: the holder takes the request and runs the tasks at
/// login (this run then ends), or the lock comes free and this run takes the request back and
/// runs them; given up, the request goes. Writes `tasks.json` only when a task's runs changed: as
/// each run ends, and at the end with the time of the last look as the last time seen running.
/// The app's Parar stops a run through [`stop_file`], read where the run tells how far it got (not
/// while it opens the accounts and compares). It takes a request at each look too.
fn run_due(lock: &Path, login: bool, wait: Duration, clock: &mut dyn FnMut() -> DateTime<Local>, work: &mut Work) {
    let request = login_file(lock);
    // Tried again every 1/120 of the wait: every five seconds for ten minutes. Given up after the
    // wait by either clock: the monotonic one may stand still while the computer sleeps.
    let (until, since) = (std::time::Instant::now() + wait, std::time::SystemTime::now());
    let mut asked = false;
    let (_held, login) = loop {
        if let held @ Lock::Held { .. } = take_lock(lock, 0.0) {
            // A request is always taken away: one left behind (a run cut off), or this run's own,
            // whose removal failing means the holder took it, and ran the tasks at login.
            let login = login && {
                let removed = std::fs::remove_file(&request).is_ok();
                !asked || removed
            };
            break (held, login);
        }
        if !login {
            return;
        }
        if asked && !request.exists() {
            // The holder took it: the tasks at login run there.
            return;
        }
        if std::time::Instant::now() >= until || since.elapsed().unwrap_or_default() >= wait {
            if asked {
                let _ = std::fs::remove_file(&request);
            }
            return;
        }
        if !asked {
            asked = std::fs::write(&request, std::process::id().to_string()).is_ok();
        }
        std::thread::sleep(wait / 120);
    };
    // For the app opened meanwhile: its tab says a task runs in the background.
    let (marker, stop) = (marker(lock), stop_file(lock));
    let _ = std::fs::write(&marker, std::process::id().to_string());
    // One that can't be read stays as it is, as in the app.
    let Ok(mut file) = TasksFile::load() else {
        let _ = std::fs::remove_file(&marker);
        return;
    };
    let alive = file.last_alive.and_then(wall_of);
    let mut sched = Scheduler::default();
    let mut seen = clock();
    let mut changed = sched.look_in_background(&mut file.tasks, alive, seen, login);
    loop {
        seen = clock();
        // The run at sign-in found this run holding the lock: the tasks at login run here.
        if take_request(lock) {
            sched.queue_login(&file.tasks);
        }
        let Some(id) = sched.look(&mut file.tasks, alive, seen.naive_local(), false).1 else { break };
        let Some(task) = file.tasks.iter().find(|t| t.id == id).cloned() else { continue };
        sched.running = Some(Running { id: id.clone(), job: 0, cancel: Arc::default(), started: 0, progress: Progress::default(), ended: None });
        // A stop asked of an earlier run, or left from before, isn't this run's. Then the app's
        // tab shows which task runs, and its Parar writes the stop file for it.
        let _ = std::fs::remove_file(&stop);
        let _ = std::fs::write(&marker, format!("{}\n{id}", std::process::id()));
        let cancel = AtomicBool::new(false);
        // A run tells a few times a second at most (see `sync`'s `TOLD_EVERY`).
        let told = |_: Progress| {
            if std::fs::read_to_string(&stop).is_ok_and(|asked| asked.trim() == id) {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let report = work(&task, &cancel, &told);
        let _ = std::fs::remove_file(&stop);
        // A look as the run ends, while it still counts as under way: as in the app, its own
        // times that came meanwhile are dropped, and the other tasks' wait their turn.
        seen = clock();
        sched.look(&mut file.tasks, alive, seen.naive_local(), true);
        sched.running = None;
        if let Some(task) = file.tasks.iter_mut().find(|t| t.id == id) {
            task.record(report.record);
        }
        // On disk as each run ends: a run cut off later (the user signs out) keeps the ones before.
        save(&file);
        changed = true;
    }
    if changed {
        file.last_alive = Some(seen.timestamp());
        save(&file);
    }
    let _ = std::fs::remove_file(&marker);
}

fn save(file: &TasksFile) {
    if let Err(e) = file.save() {
        openexplorer_gdrive::log(&format!("tarefas agendadas não gravadas em {}: {e}", tasks_file().display()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap()
    }

    fn sched(start: &str, repeat: Repeat) -> Schedule {
        Schedule { start: at(start), repeat, within_day: None, end: None }
    }

    /// Every run in (`after`, `until`], as `YYYY-MM-DD HH:MM`.
    fn runs(s: &Schedule, after: &str, until: &str) -> Vec<String> {
        let (mut t, until) = (at(after), at(until));
        let mut out = Vec::new();
        while let Some(next) = next_run(s, t).filter(|n| *n <= until) {
            out.push(next.format("%Y-%m-%d %H:%M").to_string());
            t = next;
        }
        out
    }

    #[test]
    fn once_runs_only_at_its_time() {
        let s = sched("2027-03-10 09:00", Repeat::Once);
        assert_eq!(next_run(&s, at("2027-03-01 00:00")), Some(at("2027-03-10 09:00")));
        assert_eq!(next_run(&s, at("2027-03-10 09:00")), None);
        assert_eq!(next_run(&s, at("2027-03-11 00:00")), None);
    }

    #[test]
    fn every_one_and_three_days() {
        let s = sched("2027-01-01 08:00", Repeat::Days { every: 1 });
        assert_eq!(runs(&s, "2026-12-31 00:00", "2027-01-03 23:59"), [
            "2027-01-01 08:00",
            "2027-01-02 08:00",
            "2027-01-03 08:00"
        ]);
        // Exactly on a run: the next one.
        assert_eq!(next_run(&s, at("2027-01-02 08:00")), Some(at("2027-01-03 08:00")));

        let s = sched("2027-01-01 08:00", Repeat::Days { every: 3 });
        assert_eq!(next_run(&s, at("2027-01-02 12:00")), Some(at("2027-01-04 08:00")));
        assert_eq!(runs(&s, "2027-01-01 08:00", "2027-01-12 00:00"), [
            "2027-01-04 08:00",
            "2027-01-07 08:00",
            "2027-01-10 08:00"
        ]);
    }

    #[test]
    fn every_two_weeks_on_monday_wednesday_friday() {
        let mut days = [false; 7];
        (days[0], days[2], days[4]) = (true, true, true);
        // 2027-03-01 is a Monday.
        let s = sched("2027-03-01 07:30", Repeat::Weeks { every: 2, days });
        assert_eq!(runs(&s, "2027-02-01 00:00", "2027-03-31 23:59"), [
            "2027-03-01 07:30",
            "2027-03-03 07:30",
            "2027-03-05 07:30",
            "2027-03-15 07:30",
            "2027-03-17 07:30",
            "2027-03-19 07:30",
            "2027-03-29 07:30",
            "2027-03-31 07:30"
        ]);
        // Starting on a Thursday, the weeks still count from the start's own week.
        let s = sched("2027-03-04 07:30", Repeat::Weeks { every: 2, days });
        assert_eq!(runs(&s, "2027-03-01 00:00", "2027-03-16 00:00"), ["2027-03-05 07:30", "2027-03-15 07:30"]);
    }

    #[test]
    fn day_31_skips_shorter_months() {
        let s = sched("2027-01-01 00:00", Repeat::Months { months: [true; 12], day: MonthDay::Nth(31) });
        assert_eq!(runs(&s, "2026-12-31 23:00", "2027-12-31 23:59"), [
            "2027-01-31 00:00",
            "2027-03-31 00:00",
            "2027-05-31 00:00",
            "2027-07-31 00:00",
            "2027-08-31 00:00",
            "2027-10-31 00:00",
            "2027-12-31 00:00"
        ]);
    }

    #[test]
    fn last_day_of_february() {
        let mut months = [false; 12];
        months[1] = true;
        let s = sched("2027-01-01 12:00", Repeat::Months { months, day: MonthDay::Last });
        assert_eq!(runs(&s, "2027-01-01 00:00", "2028-12-31 00:00"), ["2027-02-28 12:00", "2028-02-29 12:00"]);
        // February 29th only: the next comes four years on.
        let s = sched("2027-01-01 12:00", Repeat::Months { months, day: MonthDay::Nth(29) });
        assert_eq!(runs(&s, "2028-03-01 00:00", "2032-12-31 00:00"), ["2032-02-29 12:00"]);
    }

    #[test]
    fn every_hour_for_ten_hours() {
        let mut s = sched("2027-01-01 10:00", Repeat::Days { every: 1 });
        s.within_day = Some(WithinDay { every_min: 60, for_min: 600 });
        let day: Vec<String> = (10..=20).map(|h| format!("2027-01-01 {h}:00")).collect();
        assert_eq!(runs(&s, "2027-01-01 00:00", "2027-01-01 23:59"), day);
        assert_eq!(next_run(&s, at("2027-01-01 20:00")), Some(at("2027-01-02 10:00")));
        assert_eq!(next_run(&s, at("2027-01-01 13:00")), Some(at("2027-01-01 14:00")));
        assert_eq!(next_run(&s, at("2027-01-01 13:20")), Some(at("2027-01-01 14:00")));

        // A window crossing midnight carries into the next day.
        let mut s = sched("2027-01-01 23:00", Repeat::Days { every: 1 });
        s.within_day = Some(WithinDay { every_min: 60, for_min: 120 });
        assert_eq!(runs(&s, "2027-01-01 22:00", "2027-01-02 23:30"), [
            "2027-01-01 23:00",
            "2027-01-02 00:00",
            "2027-01-02 01:00",
            "2027-01-02 23:00"
        ]);
    }

    #[test]
    fn end_stops_the_runs() {
        let mut s = sched("2027-01-01 09:00", Repeat::Days { every: 1 });
        s.end = Some(at("2027-01-03 09:00"));
        assert_eq!(runs(&s, "2027-01-01 00:00", "2027-12-31 00:00"), [
            "2027-01-01 09:00",
            "2027-01-02 09:00",
            "2027-01-03 09:00"
        ]);
        s.end = Some(at("2027-01-03 08:59"));
        assert_eq!(next_run(&s, at("2027-01-02 09:00")), None);
    }

    #[test]
    fn missed_runs_count_once_per_gap() {
        let mut s = sched("2027-01-01 00:00", Repeat::Days { every: 1 });
        s.within_day = Some(WithinDay { every_min: 1, for_min: 24 * 60 });
        assert_eq!(missed(&s, at("2027-01-05 10:00"), at("2027-01-08 10:00")), Some(at("2027-01-05 10:01")));
        let s = sched("2027-01-01 09:00", Repeat::Days { every: 7 });
        assert_eq!(missed(&s, at("2027-01-02 00:00"), at("2027-01-05 00:00")), None);
    }

    #[test]
    fn clock_changes_resolve_forward_and_early() {
        // A zone whose 02:00-02:59 doesn't exist and whose 05:00-05:59 happens twice.
        let zone = |t: NaiveDateTime| match t.format("%H").to_string().as_str() {
            "02" => LocalResult::None,
            "05" => LocalResult::Ambiguous((t, 1), (t, 2)),
            _ => LocalResult::Single((t, 0)),
        };
        assert_eq!(resolve(at("2027-03-28 02:30"), zone), Some((at("2027-03-28 03:00"), 0)));
        assert_eq!(resolve(at("2027-10-31 05:30"), zone), Some((at("2027-10-31 05:30"), 1)));
        assert_eq!(resolve(at("2027-10-31 07:00"), zone), Some((at("2027-10-31 07:00"), 0)));
    }

    #[test]
    fn log_path_puts_the_date() {
        let day = NaiveDate::from_ymd_opt(2027, 4, 9).unwrap();
        assert_eq!(log_path("C:/logs/backup {DATE}.txt", day), PathBuf::from("C:/logs/backup 2027-04-09.txt"));
    }

    #[test]
    fn history_keeps_the_last_twenty() {
        let mut task = Task::default();
        for i in 0..25 {
            task.record(RunRecord { started: i, ..Default::default() });
        }
        assert_eq!(task.history.len(), 20);
        assert_eq!(task.history[0].started, 5);
    }

    #[test]
    fn tasks_file_round_trips() {
        let mut months = [false; 12];
        months[0] = true;
        let file = TasksFile {
            tasks: vec![Task {
                id: "t1".into(),
                name: "Backup".into(),
                enabled: true,
                op: Op::Copy,
                source: Some(SyncLocation::Local(PathBuf::from("C:/Photos"))),
                dest: Some(SyncLocation::Local(PathBuf::from("D:/Backup"))),
                saved_sync: None,
                replace: true,
                trigger: Trigger::At,
                schedule: Schedule {
                    start: at("2027-01-01 09:15"),
                    repeat: Repeat::Months { months, day: MonthDay::Last },
                    within_day: Some(WithinDay { every_min: 30, for_min: 120 }),
                    end: Some(at("2028-01-01 00:00")),
                },
                log: Some("C:/logs/{DATE}.txt".into()),
                history: vec![RunRecord {
                    started: 1_800_000_000,
                    secs: 12,
                    result: RunResult::Skipped,
                    message: "closed".into(),
                    ..Default::default()
                }],
            }],
            last_alive: Some(1_800_000_100),
        };
        let json = serde_json::to_string(&file).unwrap();
        assert!(json.contains("\"2027-01-01T09:15:00\""), "{json}");
        assert_eq!(serde_json::from_str::<TasksFile>(&json).unwrap(), file);
        // Missing fields fall back to defaults, so later fields don't lose older files.
        let old: TasksFile = serde_json::from_str(r#"{"tasks":[{"id":"t2","schedule":{"start":"2027-01-01T09:00:00"}}]}"#).unwrap();
        assert_eq!(old.tasks[0].schedule.start, at("2027-01-01 09:00"));
        assert_eq!(old.tasks[0].op, Op::Copy);
    }

    // When to run

    fn at_s(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").unwrap()
    }

    /// An enabled task every day at 09:00, from 2027-01-01.
    fn daily(id: &str) -> Task {
        let mut task = Task::new(id.into(), at("2027-01-01 09:00"));
        task.name = id.into();
        task
    }

    #[test]
    fn a_run_is_due_once() {
        let mut tasks = vec![daily("t1")];
        let mut sched = Scheduler::default();
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 08:59:30"), false), (false, None));
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 09:00:10"), false), (false, Some("t1".into())));
        // Looked at again in the same minute, it isn't due again.
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 09:00:40"), false), (false, None));
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 18:00:00"), false), (false, None));
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-06 09:00:01"), false), (false, Some("t1".into())));
        // Off, or at sign-in, it never is.
        tasks[0].enabled = false;
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-07 09:00:01"), false), (false, None));
        tasks[0].enabled = true;
        tasks[0].trigger = Trigger::Login;
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-08 09:00:01"), false), (false, None));
    }

    #[test]
    fn a_run_missed_while_closed_is_skipped_not_run() {
        let mut tasks = vec![daily("t1"), daily("t2")];
        tasks[1].schedule.start = at("2027-01-01 12:00");
        let mut sched = Scheduler::default();
        // Closed from 20:00 the day before to 10:00: 09:00 passed, 12:00 not yet.
        let (skipped, start) = sched.look(&mut tasks, Some(at("2027-01-04 20:00")), at("2027-01-05 10:00"), false);
        assert_eq!((skipped, start), (true, None));
        let run = tasks[0].history.last().unwrap();
        assert_eq!((run.result, run.started), (RunResult::Skipped, instant(at("2027-01-05 09:00")).unwrap().timestamp()));
        assert!(tasks[1].history.is_empty());
        // Nor is it run on the next look; the other one runs at its time.
        assert_eq!(sched.look(&mut tasks, Some(at("2027-01-04 20:00")), at_s("2027-01-05 10:00:30"), false), (false, None));
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 12:00:05"), false), (false, Some("t2".into())));
        assert_eq!(tasks[0].history.len(), 1);

        // A run that started after the app was last seen alive wasn't missed.
        let mut tasks = vec![daily("t1")];
        tasks[0].record(RunRecord { started: instant(at_s("2027-01-05 09:00:02")).unwrap().timestamp(), ..RunRecord::default() });
        let (skipped, _) = Scheduler::default().look(&mut tasks, Some(at_s("2027-01-05 08:59:50")), at("2027-01-05 10:00"), false);
        assert!(!skipped);
        assert_eq!(tasks[0].history.len(), 1);
    }

    #[test]
    fn a_task_due_while_another_runs_waits_its_turn() {
        let mut tasks = vec![daily("t1")];
        tasks[0].schedule.within_day = Some(WithinDay { every_min: 1, for_min: 60 });
        let mut sched = Scheduler::default();
        sched.look(&mut tasks, None, at_s("2027-01-05 08:59:30"), true);
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 09:00:10"), true), (false, None));
        assert_eq!(sched.queue, ["t1"]);
        // Due again while it waits: still once in the queue.
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 09:01:10"), true), (false, None));
        assert_eq!(sched.queue, ["t1"]);
        // Free: it runs, once.
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 09:01:20"), false), (false, Some("t1".into())));
        assert!(sched.queue.is_empty());
        // Due while it runs itself, it isn't queued behind its own run.
        sched.show_running("t1", 0);
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 09:02:10"), false), (false, None));
        assert!(sched.queue.is_empty());
    }

    /// Opened by the system at login (`--autostart`), each enabled task at login runs once, on
    /// the first look; opened by the user, never; nor in a copy whose job at sign-in runs them.
    #[test]
    fn tasks_at_login_run_once_after_autostart() {
        let (rest, autostart) = crate::take_autostart(vec!["--scene".into(), "x".into(), crate::AUTOSTART.into()]);
        assert_eq!((rest, autostart), (vec!["--scene".to_string(), "x".into()], true));
        assert!(!crate::take_autostart(vec!["--scene".into(), "x".into()]).1);

        let login = |id: &str, enabled: bool| Task { trigger: Trigger::Login, enabled, ..daily(id) };
        let mut tasks = vec![login("login", true), login("off", false), daily("t1")];
        let mut sched = Scheduler::new(true, false);
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 08:00:00"), false), (false, Some("login".into())));
        assert!(sched.queue.is_empty());
        for t in ["2027-01-05 08:00:05", "2027-01-05 08:30:00", "2027-01-05 08:59:00"] {
            assert_eq!(sched.look(&mut tasks, None, at_s(t), false), (false, None), "{t}");
        }
        // Busy as it starts, it waits its turn, still once.
        let mut sched = Scheduler::new(true, false);
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 08:00:00"), true), (false, None));
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 08:00:02"), false), (false, Some("login".into())));
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 08:00:04"), false), (false, None));

        for (autostarted, registers) in [(false, false), (true, true), (false, true)] {
            let mut sched = Scheduler::new(autostarted, registers);
            for t in ["2027-01-05 08:00:00", "2027-01-05 08:00:05", "2027-01-05 08:59:00"] {
                assert_eq!(sched.look(&mut tasks, None, at_s(t), false), (false, None), "{t}, opened at login {autostarted}, registers {registers}");
            }
        }
    }

    /// Opened at login in a copy that registers the tasks, the app leaves the tasks at login to
    /// the system's job; told Task Scheduler refused that job, it runs them, once. Told it took
    /// it, or opened by the user, it never does.
    #[test]
    fn tasks_at_login_run_in_the_app_when_their_job_was_refused() {
        let mut tasks = vec![at_login("login"), daily("t1")];
        let mut sched = Scheduler::new(true, true);
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 08:00:00"), false), (false, None));
        sched.answered(&tasks, true);
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 08:00:10"), false), (false, Some("login".into())), "the refused job's tasks didn't run");
        sched.answered(&tasks, true);
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 08:00:20"), false), (false, None), "they ran twice");

        for (autostarted, refused) in [(true, false), (false, true)] {
            let mut sched = Scheduler::new(autostarted, true);
            sched.look(&mut tasks, None, at_s("2027-01-05 08:00:00"), false);
            sched.answered(&tasks, refused);
            assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 08:00:10"), false), (false, None), "opened at login {autostarted}, refused {refused}");
        }
    }

    /// In a copy that registers the tasks, a task at login alone wakes the window each minute,
    /// so the run at sign-in's request is taken soon; elsewhere nothing needs a look.
    #[test]
    fn a_task_at_login_wakes_the_window_where_its_job_hands_it_over() {
        let now = instant(at_s("2027-01-05 08:00:00")).unwrap();
        let mut tasks = vec![at_login("login")];
        assert_eq!(wait(&tasks, now, true), Some(60.0), "the window never looks for the request");
        assert_eq!(wait(&tasks, now, false), None);
        tasks[0].enabled = false;
        assert_eq!(wait(&tasks, now, true), None);
        // A run at set times sooner sets the wake, as before.
        let mut soon = daily("t1");
        soon.schedule.start = at_s("2027-01-01 08:00:30");
        tasks.push(soon);
        assert_eq!(wait(&tasks, now, true), Some(30.0));
    }

    /// Two copies of the app open at once: the first holds the lock and runs the tasks; the
    /// second neither looks nor runs, until the first closes.
    #[test]
    fn a_second_copy_of_the_app_runs_no_task() {
        let root = scratch("lock");
        let lock = root.join("tasks.lock");
        let wall = |t: &str| instant(at_s(t)).unwrap();
        // Both copies read the file as they open.
        TasksFile { tasks: vec![daily("t1")], last_alive: None }.save().unwrap();
        let (mut first, mut second) = (crate::State::placeholder(), crate::State::placeholder());
        *first.tasks = crate::tasks_ui::TasksUi::load(false, false);
        *second.tasks = crate::tasks_ui::TasksUi::load(false, false);

        assert_eq!(step(&mut first, 0.0, wall("2027-01-05 08:59:30"), &lock).start, None);
        let early = step(&mut second, 0.0, wall("2027-01-05 08:59:30"), &lock);
        assert_eq!(step(&mut first, 40.0, wall("2027-01-05 09:00:10"), &lock).start, Some("t1".into()));
        let due = step(&mut second, 40.0, wall("2027-01-05 09:00:10"), &lock);
        assert_eq!(due.start, None, "the second copy ran the task too");
        // It never looked, and asks again a minute after it tried; its foot changed once.
        assert!(first.tasks.sched.runs_here() && second.tasks.sched.elsewhere() && second.tasks.sched.checked.is_none());
        assert_eq!((early, due), (Tick { changed: true, start: None, wake: Some(60.0) }, Tick { changed: false, start: None, wake: Some(100.0) }));

        // The first copy closes: a minute after it last asked, the second takes over.
        drop(first);
        let tick = step(&mut second, 61.0, wall("2027-01-05 09:01:00"), &lock);
        assert!(tick.changed && second.tasks.sched.runs_here());
        drop(second);
        let _ = std::fs::remove_file(tasks_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Opened at login while another copy already ran the tasks, a copy that takes over later
    /// runs no task at login then: login was hours before, by the wall clock, though the window's
    /// clock stood still while the computer slept.
    #[test]
    fn a_copy_that_takes_over_late_runs_no_task_at_login() {
        let root = scratch("lock-login");
        let lock = root.join("tasks.lock");
        let wall = |t: &str| instant(at_s(t)).unwrap();
        let login = Task { trigger: Trigger::Login, ..daily("login") };
        // Both copies read the file as they open, and the second again as it takes over.
        TasksFile { tasks: vec![login, daily("t1")], last_alive: None }.save().unwrap();
        let (mut first, mut second) = (crate::State::placeholder(), crate::State::placeholder());
        *first.tasks = crate::tasks_ui::TasksUi::load(false, false);
        *second.tasks = crate::tasks_ui::TasksUi::load(true, false);
        step(&mut first, 0.0, wall("2027-01-05 08:00:00"), &lock);
        assert!(tasks_file().exists());
        assert_eq!(step(&mut second, 0.0, wall("2027-01-05 08:00:00"), &lock).start, None);
        drop(first);
        let tick = step(&mut second, 61.0, wall("2027-01-05 11:00:00"), &lock);
        assert!(second.tasks.sched.runs_here());
        assert_eq!(tick.start, None, "the task at login ran hours after login");
        drop(second);

        // Nor, in a copy that registers the tasks, when it hears late that their job was refused.
        let (mut first, mut second) = (crate::State::placeholder(), crate::State::placeholder());
        *first.tasks = crate::tasks_ui::TasksUi::load(false, false);
        *second.tasks = crate::tasks_ui::TasksUi::load(true, true);
        step(&mut first, 0.0, wall("2027-01-05 08:00:00"), &lock);
        step(&mut second, 0.0, wall("2027-01-05 08:00:00"), &lock);
        drop(first);
        step(&mut second, 61.0, wall("2027-01-05 11:00:00"), &lock);
        let ui = &mut *second.tasks;
        ui.sched.answered(&ui.file.tasks, true);
        assert_eq!(step(&mut second, 63.0, wall("2027-01-05 11:00:02"), &lock).start, None, "the refused job's tasks ran hours after login");
        drop(second);
        let _ = std::fs::remove_file(tasks_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn ids(tasks: &[Task]) -> Vec<&str> {
        tasks.iter().map(|t| t.id.as_str()).collect()
    }

    /// A second copy of the app writes nothing: its list, read as it opened, would go over the
    /// one the first copy keeps. Once it takes over, it reads the file before it writes it.
    #[test]
    fn a_second_copy_writes_nothing_and_reads_the_file_when_it_takes_over() {
        let root = scratch("second");
        let (lock, file) = (root.join("tasks.lock"), tasks_file());
        let _ = std::fs::remove_file(&file);
        let wall = |t: &str| instant(at_s(t)).unwrap();
        TasksFile { tasks: vec![daily("t1")], last_alive: None }.save().unwrap();
        let (mut first, mut second) = (crate::State::placeholder(), crate::State::placeholder());
        *first.tasks = crate::tasks_ui::TasksUi::load(false, false);
        step(&mut first, 0.0, wall("2027-01-05 08:00:00"), &lock);
        step(&mut second, 0.0, wall("2027-01-05 08:00:00"), &lock);
        assert!(first.tasks.sched.runs_here() && second.tasks.sched.elsewhere());

        let written = std::fs::read(&file).unwrap();
        second.tasks.file.tasks = vec![daily("stale")];
        second.tasks.save();
        assert_eq!(std::fs::read(&file).unwrap(), written, "the second copy wrote its list");

        // The first copy adds a task and closes; the second takes over a minute later.
        first.tasks.file.tasks.push(daily("t2"));
        first.tasks.save();
        drop(first);
        step(&mut second, 61.0, wall("2027-01-05 08:01:00"), &lock);
        assert!(second.tasks.sched.runs_here());
        assert_eq!(ids(&second.tasks.file.tasks), ["t1", "t2"]);
        assert_eq!(ids(&TasksFile::load().unwrap().tasks), ["t1", "t2"], "the second copy wrote its old list over the file");
        drop(second);
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A `tasks.json` that doesn't parse is copied to `tasks.json.bak` and left as it is: nothing
    /// is written over it, not even the scheduler's minute, and nothing runs. No file at all is
    /// no task, and saving is on.
    #[test]
    fn an_unreadable_tasks_file_is_kept_and_never_written() {
        let root = scratch("unreadable");
        let (file, bak) = (tasks_file(), beside(&tasks_file(), ".bak"));
        let cut = b"{\"tasks\": [{\"id\": \"t1\", \"na";
        std::fs::write(&file, cut).unwrap();
        let _ = std::fs::remove_file(&bak);
        let mut s = crate::State::placeholder();
        *s.tasks = crate::tasks_ui::TasksUi::load(false, false);
        assert_eq!(s.tasks.unreadable.as_deref(), Some(bak.as_path()));
        assert_eq!(std::fs::read(&bak).unwrap(), cut);

        s.tasks.file.tasks = vec![daily("t1")];
        s.tasks.save();
        let tick = step(&mut s, 0.0, instant(at_s("2027-01-05 09:00:10")).unwrap(), &root.join("tasks.lock"));
        assert_eq!(tick.start, None);
        assert!(!s.tasks.sched.runs_here());
        assert_eq!(std::fs::read(&file).unwrap(), cut, "the unreadable file was written over");

        std::fs::remove_file(&file).unwrap();
        let ui = crate::tasks_ui::TasksUi::load(false, false);
        assert!(ui.unreadable.is_none() && !ui.sched.off && ui.file.tasks.is_empty());
        let _ = std::fs::remove_file(&bak);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The file is written beside and renamed into place: a write cut half way leaves the old
    /// file whole, and no part file behind.
    #[test]
    fn a_cut_write_leaves_the_tasks_file_whole() {
        let root = scratch("cut");
        let path = root.join("tasks.json");
        std::fs::write(&path, b"old and whole").unwrap();
        let cut = |p: &Path, bytes: &[u8]| {
            std::fs::write(p, &bytes[..bytes.len() / 2])?;
            Err(std::io::Error::other("the disk is full"))
        };
        assert!(replace_file(&path, b"new and longer", cut).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"old and whole");
        assert!(!beside(&path, ".tmp").exists());
        replace_file(&path, b"new", write_synced).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The clock set back an hour (summer time ends): the runs of that hour came already, and
    /// don't come twice.
    #[test]
    fn a_clock_set_back_runs_nothing_twice() {
        let mut tasks = vec![daily("t1")];
        let mut sched = Scheduler::default();
        sched.look(&mut tasks, None, at_s("2027-01-05 08:59:30"), false);
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 09:00:10"), false), (false, Some("t1".into())));
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 08:00:10"), false), (false, None));
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 09:00:10"), false), (false, None), "due twice");
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-06 09:00:05"), false), (false, Some("t1".into())));
        // A run that reads as past already wakes the window in a few seconds, not at once.
        assert_eq!((wake_in(Some(-1800.0)), wake_in(Some(0.05)), wake_in(Some(30.0)), wake_in(Some(3600.0)), wake_in(None)), (5.0, 0.2, 30.0, 60.0, 60.0));
    }

    /// A clock that was a day ahead and is put right runs the tasks again from the right time.
    #[test]
    fn a_clock_put_back_by_a_day_still_runs_the_tasks() {
        let mut tasks = vec![daily("t1")];
        let mut sched = Scheduler::default();
        sched.look(&mut tasks, None, at_s("2027-01-06 10:00:00"), false);
        sched.look(&mut tasks, None, at_s("2027-01-05 08:59:30"), false);
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 09:00:10"), false), (false, Some("t1".into())));
    }

    fn running(ended: Option<mpsc::Receiver<RunRecord>>) -> Running {
        Running { id: "t1".into(), job: 1, cancel: Arc::default(), started: 0, progress: Progress::default(), ended }
    }

    /// As the app quits, it waits for the run under way to stop between two files, and records
    /// what the run said; one that doesn't stop is waited for as long as the limit, no longer.
    #[test]
    fn quitting_waits_for_the_run_to_stop() {
        let (send, ends) = mpsc::channel();
        let run = running(Some(ends));
        let cancel = run.cancel.clone();
        let worker = std::thread::spawn(move || {
            while !cancel.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(10));
            }
            // The file under way takes two more seconds.
            std::thread::sleep(Duration::from_secs(2));
            let _ = send.send(RunRecord { result: RunResult::Failed, copied: 3, message: t!("tasks.stopped").into(), ..RunRecord::default() });
        });
        let clock = std::time::Instant::now();
        let heard = stop_and_wait(&run, QUIT_WAIT);
        let took = clock.elapsed();
        assert!(took >= Duration::from_secs(2) && took < QUIT_WAIT, "{took:?}");
        assert_eq!(heard.map(|r| (r.result, r.copied, r.message)), Some((RunResult::Failed, 3, t!("tasks.stopped").to_string())));
        worker.join().unwrap();

        let (_send, ends) = mpsc::channel();
        let run = running(Some(ends));
        let clock = std::time::Instant::now();
        assert_eq!(stop_and_wait(&run, Duration::from_secs(1)), None);
        let took = clock.elapsed();
        assert!(took >= Duration::from_secs(1) && took < Duration::from_secs(3), "{took:?}");
    }

    // One run

    /// A new folder in the temp folder.
    fn scratch(name: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("oe-task-{name}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Writes `body` to `path`, dated `ago` seconds back.
    fn put(path: &std::path::Path, body: &[u8], ago: u64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
        let when = std::time::SystemTime::now() - std::time::Duration::from_secs(ago);
        std::fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
    }

    /// The files and folders under `root`, by path from it.
    fn tree(root: &std::path::Path) -> Vec<String> {
        fn walk(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let path = e.unwrap().path();
                out.push(path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
                if path.is_dir() {
                    walk(root, &path, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(root, root, &mut out);
        out.sort();
        out
    }

    /// Runs `task` as the runner does, off a window's state that knows the saved syncs `saved`,
    /// on the calling thread. Deletions skip the Recycle Bin.
    fn run_task(task: &Task, saved: Vec<SavedSync>) -> Report {
        let mut s = crate::State::placeholder();
        s.settings.skip_recycle_bin = true;
        s.sync.saved = saved;
        let mut job = Job::of(&s, task);
        job.setup.skip_recycle_bin = true;
        job.setup.show_hidden = true;
        job.work(&AtomicBool::new(false), &|_| {}, &|_| {})
    }

    fn copy_task(op: Op, from: &std::path::Path, to: &std::path::Path, replace: bool) -> Task {
        Task { op, source: Some(SyncLocation::Local(from.into())), dest: Some(SyncLocation::Local(to.into())), replace, ..daily("copy") }
    }

    /// A copy copies what is new and newer, and deletes nothing on either side.
    #[test]
    fn a_copy_copies_and_never_deletes() {
        let root = scratch("copy");
        let (left, right) = (root.join("left"), root.join("right"));
        put(&left.join("a.txt"), b"a", 0);
        put(&left.join("sub/b.txt"), b"b", 0);
        put(&left.join("newer.txt"), b"new", 0);
        put(&right.join("newer.txt"), b"old", 86_400);
        put(&right.join("only-right.txt"), b"keep", 0);
        let report = run_task(&copy_task(Op::Copy, &left, &right, true), Vec::new());
        assert_eq!((report.record.result, report.record.copied, report.record.errors), (RunResult::Done, 3, 0), "{}", report.record.message);
        assert_eq!(tree(&right), ["a.txt", "newer.txt", "only-right.txt", "sub", "sub/b.txt"]);
        assert_eq!(std::fs::read(right.join("newer.txt")).unwrap(), b"new");
        assert_eq!(tree(&left), ["a.txt", "newer.txt", "sub", "sub/b.txt"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// With Substituir off, a file already at the destination stays as it is, even when the one
    /// at the source is newer: Substituir's own words, "Off, skips what's already at the
    /// destination". What isn't there yet is copied.
    #[test]
    fn a_copy_without_replace_keeps_what_is_there() {
        let root = scratch("keep");
        let (left, right) = (root.join("left"), root.join("right"));
        put(&left.join("newer.txt"), b"new", 0);
        put(&left.join("a.txt"), b"a", 0);
        put(&right.join("newer.txt"), b"old", 86_400);
        let report = run_task(&copy_task(Op::Copy, &left, &right, false), Vec::new());
        assert_eq!((report.record.result, report.record.copied, report.record.skipped), (RunResult::Done, 1, 1), "{}", report.record.message);
        assert_eq!(std::fs::read(right.join("newer.txt")).unwrap(), b"old");
        assert_eq!(std::fs::read(right.join("a.txt")).unwrap(), b"a");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A move leaves the source empty (its own folder stays) and the destination full.
    #[test]
    fn a_move_empties_the_source() {
        let root = scratch("move");
        let (left, right) = (root.join("left"), root.join("right"));
        put(&left.join("a.txt"), b"a", 0);
        put(&left.join("sub/deep/b.txt"), b"b", 0);
        std::fs::create_dir_all(&right).unwrap();
        let report = run_task(&copy_task(Op::Move, &left, &right, true), Vec::new());
        assert_eq!((report.record.result, report.record.copied, report.record.bytes), (RunResult::Done, 2, 2), "{}", report.record.message);
        assert!(left.is_dir());
        assert_eq!(tree(&left), Vec::<String>::new());
        assert_eq!(tree(&right), ["a.txt", "sub", "sub/deep", "sub/deep/b.txt"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A move never deletes a Google Docs, Sheets or Slides original: what reaches the other side
    /// is an export. Its row ends done, and the other files move. (Folders of the computer stand
    /// for Drive here: the row's Drive file is what says the format.)
    #[test]
    fn a_move_keeps_a_google_docs_original() {
        let root = scratch("google");
        let (left, right) = (root.join("left"), root.join("right"));
        put(&left.join("Plan.gdoc"), b"doc", 0);
        put(&left.join("a.txt"), b"a", 0);
        std::fs::create_dir_all(&right).unwrap();
        let pairs = vec![FolderPair { id: 1, left: Some(SyncLocation::Local(left.clone())), right: Some(SyncLocation::Local(right.clone())) }];
        let mut setup = Setup::of(&crate::State::placeholder(), &pairs);
        (setup.skip_recycle_bin, setup.show_hidden) = (true, true);
        let cancel = AtomicBool::new(false);
        let mut rows = sync::compare(&setup, &pairs, &copy_options(true), &cancel, &|_| {}).unwrap().0;
        let doc = rows.iter().position(|r| r.rel_path == "Plan.gdoc").unwrap();
        let meta = rows[doc].left.as_mut().unwrap();
        meta.drive_file = Some(Box::new(openexplorer_gdrive::DriveFile {
            id: "doc-id".into(),
            name: "Plan".into(),
            is_dir: false,
            size: None,
            modified: None,
            mime: "application/vnd.google-apps.document".into(),
            target: None,
            starred: false,
            md5: None,
            drive_id: None,
            owned_by_me: None,
        }));
        let end = sync::run(&setup, &pairs, &rows, true, &cancel, &mut |_, _| {});
        assert_eq!((end.ok, end.failed, end.move_failed), (2, 0, 0));
        assert!(end.rows.iter().any(|(id, status)| *id == rows[doc].id && *status == RowStatus::Done));
        assert_eq!(tree(&left), ["Plan.gdoc"], "the Google Docs original was deleted");
        assert_eq!(tree(&right), ["Plan.gdoc", "a.txt"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_sync_whose_saved_sync_is_gone_fails() {
        let task = Task { op: Op::Sync, saved_sync: Some("gone".into()), ..daily("sync") };
        let other = SavedSync { id: "other".into(), name: "Other".into(), pairs: Vec::new(), options: SyncOptions::default() };
        let report = run_task(&task, vec![other]);
        assert_eq!((report.record.result, report.record.message.as_str()), (RunResult::Failed, t!("tasks.saved_sync_gone")));
    }

    /// A mirror whose left side reads as empty would delete all of the right: it fails, and
    /// deletes nothing. A copy from that same empty folder does nothing, and is done.
    #[test]
    fn a_sync_from_an_empty_side_deletes_nothing() {
        let root = scratch("empty");
        let (left, right) = (root.join("left"), root.join("right"));
        std::fs::create_dir_all(&left).unwrap();
        put(&right.join("keep.txt"), b"keep", 0);
        put(&right.join("sub/also.txt"), b"also", 0);
        let pairs = vec![FolderPair { id: 1, left: Some(SyncLocation::Local(left.clone())), right: Some(SyncLocation::Local(right.clone())) }];
        let mirror = SavedSync { id: "m".into(), name: "Mirror".into(), pairs, options: SyncOptions { mode: SyncMode::Mirror, ..SyncOptions::default() } };
        let task = Task { op: Op::Sync, saved_sync: Some("m".into()), ..daily("sync") };
        let report = run_task(&task, vec![mirror]);
        let said = tr!("tasks.read_as_empty", folder = left.display());
        assert_eq!((report.record.result, report.record.message.as_str()), (RunResult::Failed, said.as_str()));
        assert_eq!(tree(&right), ["keep.txt", "sub", "sub/also.txt"]);

        let report = run_task(&copy_task(Op::Copy, &left, &right, true), Vec::new());
        assert_eq!((report.record.result, report.record.copied, report.record.errors), (RunResult::Done, 0, 0));
        assert_eq!(tree(&right), ["keep.txt", "sub", "sub/also.txt"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// While a task runs, the Sync tab doesn't compare, and says why.
    #[test]
    fn the_sync_tab_waits_for_a_task() {
        let root = scratch("busy");
        let mut s = crate::State::placeholder();
        s.sync.pairs = vec![FolderPair { id: 1, left: Some(SyncLocation::Local(root.join("a"))), right: Some(SyncLocation::Local(root.join("b"))) }];
        s.tasks.sched.show_running("t1", 0);
        sync::start_compare(&mut s);
        assert!(!s.sync.is_busy());
        assert_eq!(s.status, t!("sync.a_scheduled_task_is_running"));
        s.tasks.sched.running = None;
        sync::start_compare(&mut s);
        assert!(s.sync.is_busy());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The log file gets the start, the end with what the run did, and each row that failed.
    #[test]
    fn the_log_says_what_failed() {
        let started = instant(at("2027-01-05 09:00")).unwrap().timestamp();
        let record = RunRecord { started, secs: 75, result: RunResult::Warnings, copied: 3, errors: 1, bytes: 2048, message: "sub/x.txt: no".into(), ..RunRecord::default() };
        let text = log_text("Fotos", &Report { record, failures: vec!["sub/x.txt: no".into()], did: true });
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert!(lines[0].starts_with("2027-01-05 09:00:00 ") && lines[0].contains("Fotos"), "{text}");
        assert!(lines[1].starts_with("2027-01-05 09:01:15 ") && lines[1].contains(t!("tasks_ui.done_with_warnings")), "{text}");
        assert_eq!(lines[2], "    sub/x.txt: no");
        // Failed before any row ran: why, once.
        let text = log_text("Fotos", &Report::failed("gone".into()));
        assert_eq!(text.lines().last(), Some("    gone"));
    }

    // The runner with no window

    /// Runs [`run_due`] over `file` (written to the test's own tasks file, and read back after),
    /// from the wall time `from`; each look takes a second on the clock, and each run `took` of
    /// the task's minutes. Says the tasks run, in order.
    fn run_background(file: &mut TasksFile, login: bool, from: &str, took: impl Fn(&Task) -> i64) -> Vec<String> {
        let root = scratch("background");
        file.save().unwrap();
        let now = std::cell::Cell::new(at_s(from));
        let mut ran = Vec::new();
        let mut clock = || {
            let t = now.get();
            now.set(t + TimeDelta::seconds(1));
            instant(t).unwrap()
        };
        let mut work = |task: &Task, _: &AtomicBool, _: &dyn Fn(Progress)| {
            ran.push(task.id.clone());
            let started = instant(now.get()).unwrap().timestamp();
            now.set(now.get() + TimeDelta::minutes(took(task)));
            Report { record: RunRecord { started, ..RunRecord::default() }, failures: Vec::new(), did: true }
        };
        run_due(&root.join("tasks.lock"), login, Duration::ZERO, &mut clock, &mut work);
        *file = TasksFile::load().unwrap();
        let _ = std::fs::remove_file(tasks_file());
        let _ = std::fs::remove_dir_all(&root);
        ran
    }

    fn results(task: &Task) -> Vec<RunResult> {
        task.history.iter().map(|r| r.result).collect()
    }

    /// Started by the system's scheduler half a minute after a task's time, a run with no window
    /// runs it; five minutes after, it records the run as skipped and runs nothing, as the app
    /// does as it opens.
    #[test]
    fn a_run_with_no_window_runs_what_came_and_skips_what_is_late() {
        let alive = Some(instant(at("2027-01-04 20:00")).unwrap().timestamp());
        let mut file = TasksFile { tasks: vec![daily("t1")], last_alive: alive };
        assert_eq!(run_background(&mut file, false, "2027-01-05 09:00:30", |_| 0), ["t1"]);
        assert_eq!(results(&file.tasks[0]), [RunResult::Done]);
        // The last time seen running is the run's last look.
        assert_eq!(file.last_alive, Some(instant(at_s("2027-01-05 09:00:33")).unwrap().timestamp()));

        let mut file = TasksFile { tasks: vec![daily("t1")], last_alive: alive };
        assert_eq!(run_background(&mut file, false, "2027-01-05 09:05:00", |_| 0), Vec::<String>::new(), "it ran five minutes late");
        let run = file.tasks[0].history.last().unwrap();
        assert_eq!((run.result, run.started), (RunResult::Skipped, instant(at("2027-01-05 09:00")).unwrap().timestamp()));
    }

    /// Two tasks at the same time both run, one after the other; at sign-in, the tasks at login
    /// go first.
    #[test]
    fn a_run_with_no_window_runs_every_task_that_came() {
        let login = Task { trigger: Trigger::Login, ..daily("login") };
        let mut file = TasksFile { tasks: vec![daily("t1"), daily("t2"), login.clone()], last_alive: None };
        assert_eq!(run_background(&mut file, false, "2027-01-05 09:00:02", |_| 1), ["t1", "t2"]);
        let mut file = TasksFile { tasks: vec![daily("t1"), daily("t2"), login], last_alive: None };
        assert_eq!(run_background(&mut file, true, "2027-01-05 09:00:02", |_| 1), ["login", "t1", "t2"]);
    }

    /// A task whose time comes while another runs runs after it; the times of the one running
    /// that come while it runs are dropped, as in the app.
    #[test]
    fn a_task_due_during_a_run_with_no_window_runs_after_it() {
        let mut minutely = daily("t1");
        minutely.schedule.within_day = Some(WithinDay { every_min: 1, for_min: 60 });
        let later = Task { schedule: Schedule { start: at("2027-01-01 09:10"), ..daily("t2").schedule }, ..daily("t2") };
        let mut file = TasksFile { tasks: vec![minutely, later], last_alive: None };
        let took = |t: &Task| if t.id == "t1" { 30 } else { 0 };
        assert_eq!(run_background(&mut file, false, "2027-01-05 09:00:05", took), ["t1", "t2"]);
    }

    /// A run at 09:01 (for another task) right after the one at 09:00 doesn't run the 09:00 task
    /// again: what an earlier run, or the app, saw is not looked at twice.
    #[test]
    fn a_run_with_no_window_runs_no_task_twice() {
        let next = Task { schedule: Schedule { start: at("2027-01-01 09:01"), ..daily("t2").schedule }, ..daily("t2") };
        let mut file = TasksFile { tasks: vec![daily("t1"), next], last_alive: None };
        assert_eq!(run_background(&mut file, false, "2027-01-05 09:00:01", |_| 0), ["t1"]);
        assert_eq!(run_background(&mut file, false, "2027-01-05 09:01:00", |_| 0), ["t2"]);
        assert_eq!((results(&file.tasks[0]), results(&file.tasks[1])), (vec![RunResult::Done], vec![RunResult::Done]));
    }

    /// Each run is on disk as it ends: a run with no window cut off later (the user signs out)
    /// keeps the ones before.
    #[test]
    fn each_run_with_no_window_is_written_as_it_ends() {
        let root = scratch("each");
        TasksFile { tasks: vec![daily("t1"), daily("t2")], last_alive: None }.save().unwrap();
        let wall = instant(at_s("2027-01-05 09:00:05")).unwrap();
        let mut on_disk = Vec::new();
        run_due(&root.join("tasks.lock"), false, Duration::ZERO, &mut || wall, &mut |task, _, _| {
            let runs: usize = TasksFile::load().unwrap().tasks.iter().map(|t| t.history.len()).sum();
            on_disk.push((task.id.clone(), runs));
            Report { record: RunRecord::default(), failures: Vec::new(), did: true }
        });
        assert_eq!(on_disk, [("t1".to_string(), 0), ("t2".to_string(), 1)], "the first run wasn't on disk as the second ran");
        let _ = std::fs::remove_file(tasks_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// While the app (or another such run) holds the lock, a run with no window runs nothing and
    /// writes nothing.
    #[test]
    fn a_run_with_no_window_does_nothing_while_the_lock_is_held() {
        let root = scratch("held");
        let lock = root.join("tasks.lock");
        let app = take_lock(&lock, 0.0);
        assert!(matches!(app, Lock::Held { _file: Some(_) }));
        TasksFile { tasks: vec![daily("t1")], last_alive: None }.save().unwrap();
        let before = std::fs::read(tasks_file()).unwrap();
        let mut ran = false;
        run_due(&lock, true, Duration::ZERO, &mut || instant(at_s("2027-01-05 09:00:10")).unwrap(), &mut |_, _, _| {
            ran = true;
            Report::failed(String::new())
        });
        assert!(!ran, "it ran a task while the app held the lock");
        assert_eq!(std::fs::read(tasks_file()).unwrap(), before, "it wrote the tasks file");
        assert!(!marker(&lock).exists());
        assert!(!login_file(&lock).exists(), "a request was left");
        drop(app);
        let _ = std::fs::remove_file(tasks_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// While a run with no window holds the lock, between two tasks too, the Sync tab compares
    /// nothing: its run would work on the same folders.
    #[test]
    fn the_sync_tab_waits_for_a_run_with_no_window() {
        for task in ["sample-copy", ""] {
            let mut s = crate::State::placeholder();
            s.tasks.sched.show_background(task);
            crate::sync::start_compare(&mut s);
            assert_eq!(s.status, t!("sync.a_scheduled_task_is_running"), "{task:?}");
        }
    }

    /// The tab says whether the copy that holds the lock is another window or a run with no
    /// window; once the run ends, the app takes over and its marker goes, even one left behind.
    #[test]
    fn the_tab_tells_a_run_with_no_window_from_another_window() {
        let root = scratch("marker");
        let lock = root.join("tasks.lock");
        let wall = instant(at_s("2027-01-05 08:00:00")).unwrap();
        let mut s = crate::State::placeholder();
        let window = take_lock(&lock, 0.0);
        step(&mut s, 0.0, wall, &lock);
        assert!(s.tasks.sched.elsewhere() && !s.tasks.sched.in_background());
        drop(window);

        let run = take_lock(&lock, 0.0);
        std::fs::write(marker(&lock), b"1").unwrap();
        let tick = step(&mut s, 61.0, wall, &lock);
        assert!(tick.changed && s.tasks.sched.in_background(), "the tab didn't say a run with no window holds the lock");

        drop(run);
        step(&mut s, 122.0, wall, &lock);
        assert!(s.tasks.sched.runs_here() && !marker(&lock).exists());
        drop(s);
        let _ = std::fs::remove_file(tasks_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// With a `tasks.json` that can't be read, the list reads empty: the system's scheduler is
    /// never told so, which would remove every job.
    #[test]
    fn an_unreadable_tasks_file_changes_no_job() {
        let root = scratch("unreadable-jobs");
        let lock = root.join("tasks.lock");
        let (file, bak) = (tasks_file(), beside(&tasks_file(), ".bak"));
        TasksFile { tasks: vec![daily("t1")], last_alive: None }.save().unwrap();
        let mut ui = crate::tasks_ui::TasksUi::load(false, false);
        ui.sched.lock = take_lock(&lock, 0.0);
        assert_eq!(crate::tasks_os::wanted(&ui).map(|jobs| jobs.times.len()), Some(1));
        drop(ui);

        std::fs::write(&file, b"{\"tasks\": [{\"id\": \"t1\", \"na").unwrap();
        let mut ui = crate::tasks_ui::TasksUi::load(false, false);
        ui.sched.lock = take_lock(&lock, 0.0);
        assert!(ui.sched.runs_here() && ui.unreadable.is_some());
        assert_eq!(crate::tasks_os::wanted(&ui), None, "an unreadable tasks file would remove the jobs");
        drop(ui);
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(&bak);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn at_login(id: &str) -> Task {
        Task { trigger: Trigger::Login, ..daily(id) }
    }

    /// The app reads `tasks.json` as it first takes the lock: the record of a run with no window
    /// that ended before the app's first look is in the app's list, and the app's writes keep it.
    #[test]
    fn the_app_reads_what_a_run_with_no_window_wrote_before_its_first_look() {
        let root = scratch("first-look");
        let lock = root.join("tasks.lock");
        let wall = |t: &str| instant(at_s(t)).unwrap();
        TasksFile { tasks: vec![daily("t1")], last_alive: None }.save().unwrap();
        let mut s = crate::State::placeholder();
        *s.tasks = crate::tasks_ui::TasksUi::load(false, false);
        let started = wall("2027-01-05 09:00:05");
        run_due(&lock, false, Duration::ZERO, &mut || started, &mut |_, _, _| {
            Report { record: RunRecord { started: started.timestamp(), secs: 20, ..RunRecord::default() }, failures: Vec::new(), did: true }
        });
        assert_eq!(TasksFile::load().unwrap().tasks[0].history.len(), 1);

        let tick = step(&mut s, 0.0, wall("2027-01-05 09:00:30"), &lock);
        assert_eq!(tick.start, None);
        assert_eq!(s.tasks.file.tasks[0].history.len(), 1, "the app kept the list it read as it opened");
        s.tasks.save();
        assert_eq!(TasksFile::load().unwrap().tasks[0].history.len(), 1, "the app wrote its older list over the run's record");
        drop(s);
        let _ = std::fs::remove_file(tasks_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Saves `tasks` as this thread's tasks file and runs [`run_due`] over them at 08:00:00, the
    /// lock at `lock`; says the tasks run, in order.
    fn background_ran(lock: &Path, tasks: Vec<Task>, login: bool, wait: Duration) -> Vec<String> {
        TasksFile { tasks, last_alive: None }.save().unwrap();
        let wall = instant(at_s("2027-01-05 08:00:00")).unwrap();
        let mut ran = Vec::new();
        run_due(lock, login, wait, &mut || wall, &mut |task, _, _| {
            ran.push(task.id.clone());
            Report { record: RunRecord { started: wall.timestamp(), ..RunRecord::default() }, failures: Vec::new(), did: true }
        });
        let _ = std::fs::remove_file(tasks_file());
        ran
    }

    /// Waits up to five seconds for the run at sign-in's request beside the lock at `lock`.
    fn wait_for_request(lock: &Path) {
        let asked = std::time::Instant::now();
        while !login_file(lock).exists() && asked.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The app, opened at login, holds the lock as the run at sign-in comes: that run leaves a
    /// request, the app takes it at its next look and runs the tasks at login, and the run ends
    /// having run nothing. Once, in the app.
    #[test]
    fn the_run_at_sign_in_hands_the_tasks_at_login_to_the_app() {
        let root = scratch("hand-app");
        let lock = root.join("tasks.lock");
        let wall = |t: &str| instant(at_s(t)).unwrap();
        TasksFile { tasks: vec![at_login("login")], last_alive: None }.save().unwrap();
        let mut s = crate::State::placeholder();
        *s.tasks = crate::tasks_ui::TasksUi::load(true, true);
        assert_eq!(step(&mut s, 0.0, wall("2027-01-05 08:00:00"), &lock).start, None);
        assert!(s.tasks.sched.runs_here());

        // On a thread of its own, with a tasks file of its own.
        let runner = std::thread::spawn({
            let lock = lock.clone();
            move || background_ran(&lock, vec![at_login("login")], true, Duration::from_secs(5))
        });
        wait_for_request(&lock);
        let tick = step(&mut s, 2.0, wall("2027-01-05 08:00:02"), &lock);
        assert_eq!(tick.start.as_deref(), Some("login"), "the app didn't run the tasks at login");
        assert_eq!(runner.join().unwrap(), Vec::<String>::new(), "the run at sign-in ran them too");
        assert!(!login_file(&lock).exists(), "a request was left");
        drop(s);
        let _ = std::fs::remove_file(tasks_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The holder took the run at sign-in's request and let the lock go before that run looked
    /// again: the run takes the lock, finds its request gone, and runs no task at login.
    #[test]
    fn a_run_at_sign_in_whose_request_was_taken_runs_no_task_at_login() {
        let root = scratch("taken");
        let lock = root.join("tasks.lock");
        let held = take_lock(&lock, 0.0);
        let runner = std::thread::spawn({
            let lock = lock.clone();
            move || background_ran(&lock, vec![at_login("login")], true, Duration::from_secs(12))
        });
        wait_for_request(&lock);
        assert!(take_request(&lock));
        drop(held);
        assert_eq!(runner.join().unwrap(), Vec::<String>::new(), "the tasks at login ran in the holder and in the run at sign-in");
        assert!(!login_file(&lock).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A run of the times job holds the lock as the run at sign-in comes, and keeps it past that
    /// run's wait: it takes the request once its task under way ends, and runs the tasks at login
    /// after the tasks it had waiting. Once, there.
    #[test]
    fn the_run_at_sign_in_hands_the_tasks_at_login_to_a_run_with_no_window() {
        let root = scratch("hand-run");
        let lock = root.join("tasks.lock");
        TasksFile { tasks: vec![daily("t1"), daily("t2"), at_login("login")], last_alive: None }.save().unwrap();
        let wall = instant(at_s("2027-01-05 09:00:05")).unwrap();
        let wait = Duration::from_millis(1500);
        let (mut ran, mut runner) = (Vec::new(), None);
        run_due(&lock, false, Duration::ZERO, &mut || wall, &mut |task, _, _| {
            ran.push(task.id.clone());
            match task.id.as_str() {
                // The run at sign-in comes during the first task.
                "t1" => {
                    let theirs = lock.clone();
                    runner = Some(std::thread::spawn(move || background_ran(&theirs, vec![at_login("login")], true, wait)));
                    wait_for_request(&lock);
                }
                // Past the run at sign-in's wait.
                "t2" => std::thread::sleep(wait + Duration::from_millis(500)),
                _ => {}
            }
            Report { record: RunRecord { started: wall.timestamp(), ..RunRecord::default() }, failures: Vec::new(), did: true }
        });
        assert_eq!(ran, ["t1", "t2", "login"], "the tasks at login didn't run there once");
        assert_eq!(runner.unwrap().join().unwrap(), Vec::<String>::new(), "the run at sign-in ran them too");
        assert!(!login_file(&lock).exists(), "a request was left");
        let _ = std::fs::remove_file(tasks_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The run at sign-in took the lock at once and ran task `a`, then kept it with a long task;
    /// the app opened at login meanwhile takes over after it, and runs `a` no second time.
    #[test]
    fn the_app_that_takes_over_from_the_run_at_sign_in_runs_no_task_at_login_again() {
        let root = scratch("take-over");
        let lock = root.join("tasks.lock");
        let wall = |t: &str| instant(at_s(t)).unwrap();
        TasksFile { tasks: vec![at_login("a"), at_login("long")], last_alive: None }.save().unwrap();
        let mut s = crate::State::placeholder();
        *s.tasks = crate::tasks_ui::TasksUi::load(true, true);
        let mut ran = Vec::new();
        run_due(&lock, true, LOGIN_WAIT, &mut || wall("2027-01-05 08:00:00"), &mut |task, _, _| {
            ran.push(task.id.clone());
            if task.id == "long" {
                // The app opens five minutes into it, the run holding the lock.
                step(&mut s, 0.0, wall("2027-01-05 08:05:00"), &lock);
                assert!(s.tasks.sched.in_background());
            }
            Report { record: RunRecord { started: wall("2027-01-05 08:00:00").timestamp(), ..RunRecord::default() }, failures: Vec::new(), did: true }
        });
        assert_eq!(ran, ["a", "long"]);
        // The long task ended eleven minutes after sign-in.
        let tick = step(&mut s, 365.0, wall("2027-01-05 08:11:05"), &lock);
        assert!(s.tasks.sched.runs_here());
        assert_eq!(tick.start, None, "the app ran a task at login again");
        drop(s);
        let _ = std::fs::remove_file(tasks_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A request older than the run at sign-in's wait was left by a run cut off: the holder
    /// removes it and runs nothing.
    #[test]
    fn a_stale_request_runs_nothing() {
        let root = scratch("stale-request");
        let lock = root.join("tasks.lock");
        let wall = |t: &str| instant(at_s(t)).unwrap();
        TasksFile { tasks: vec![at_login("login")], last_alive: None }.save().unwrap();
        let mut s = crate::State::placeholder();
        *s.tasks = crate::tasks_ui::TasksUi::load(false, false);
        step(&mut s, 0.0, wall("2027-01-05 08:00:00"), &lock);
        put(&login_file(&lock), b"1", 11 * 60);
        assert_eq!(step(&mut s, 2.0, wall("2027-01-05 08:00:02"), &lock).start, None, "a stale request ran the tasks at login");
        assert!(!login_file(&lock).exists(), "the stale request was left");
        drop(s);
        let _ = std::fs::remove_file(tasks_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Nobody holds the lock: the run at sign-in runs the tasks at login itself, once, and takes
    /// away a request a run cut off before left behind.
    #[test]
    fn with_the_lock_free_the_run_at_sign_in_runs_the_tasks_at_login() {
        let root = scratch("free");
        let lock = root.join("tasks.lock");
        put(&login_file(&lock), b"1", 60);
        assert_eq!(background_ran(&lock, vec![at_login("login"), daily("t1")], true, LOGIN_WAIT), ["login"]);
        assert!(!login_file(&lock).exists(), "the request left behind stayed");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The run at sign-in waits for the lock another copy holds without taking its request, and
    /// runs the tasks at login once it is free; held past the wait, it gives up and runs nothing.
    /// Either way, its request goes.
    #[test]
    fn a_run_at_sign_in_waits_for_the_lock() {
        let root = scratch("wait");
        let lock = root.join("tasks.lock");
        TasksFile { tasks: vec![at_login("login")], last_alive: None }.save().unwrap();
        let wall = instant(at_s("2027-01-05 08:00:00")).unwrap();
        let run = |wait: Duration| {
            let mut ran = Vec::new();
            run_due(&lock, true, wait, &mut || wall, &mut |task, _, _| {
                ran.push(task.id.clone());
                Report { record: RunRecord { started: wall.timestamp(), ..RunRecord::default() }, failures: Vec::new(), did: true }
            });
            ran
        };
        let held = take_lock(&lock, 0.0);
        let clock = std::time::Instant::now();
        assert_eq!(run(Duration::from_millis(300)), Vec::<String>::new());
        assert!(clock.elapsed() >= Duration::from_millis(300), "it didn't wait: {:?}", clock.elapsed());
        assert!(!login_file(&lock).exists(), "the request was left as it gave up");
        let freed = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        assert_eq!(run(Duration::from_secs(10)), ["login"], "it gave up while the lock was held");
        assert!(!login_file(&lock).exists(), "the request was left");
        freed.join().unwrap();
        let _ = std::fs::remove_file(tasks_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Runs a copy of a file under `root` as a run with no window does, at the copy's time,
    /// `during` acting as the run begins (as Parar would then), on the stop file; the run's record.
    fn copy_in_background(root: &Path, during: impl Fn(&Path)) -> RunRecord {
        let (left, right, lock) = (root.join("left"), root.join("right"), root.join("tasks.lock"));
        put(&left.join("a.txt"), b"a", 0);
        std::fs::create_dir_all(&right).unwrap();
        TasksFile { tasks: vec![copy_task(Op::Copy, &left, &right, true)], last_alive: None }.save().unwrap();
        let s = crate::State::placeholder();
        let wall = instant(at_s("2027-01-05 09:00:05")).unwrap();
        run_due(&lock, false, Duration::ZERO, &mut || wall, &mut |task, cancel, told| {
            during(&stop_file(&lock));
            Job::with(task, &[], |pairs| Setup::of(&s, pairs)).work(cancel, &|_| {}, told)
        });
        let file = TasksFile::load().unwrap();
        let _ = std::fs::remove_file(tasks_file());
        file.tasks[0].history.last().cloned().unwrap()
    }

    /// Parar on a run with no window writes the task's id to the stop file: the run stops, is
    /// recorded as stopped, copies nothing, and takes the file away.
    #[test]
    fn a_stop_file_stops_the_run_with_no_window() {
        let root = scratch("stop");
        let record = copy_in_background(&root, |stop| std::fs::write(stop, "copy").unwrap());
        assert_eq!((record.result, record.message.as_str(), record.copied), (RunResult::Failed, t!("tasks.stopped"), 0));
        assert!(!root.join("right/a.txt").exists());
        assert!(!stop_file(&root.join("tasks.lock")).exists(), "the stop file was left");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Parar in the app, on the task a run with no window runs, writes its id to the stop file
    /// beside the lock; on a scene's sample tasks, nothing.
    #[test]
    fn parar_asks_a_run_with_no_window_to_stop() {
        let stop = stop_file(&lock_file());
        let _ = std::fs::remove_file(&stop);
        let mut s = crate::State::placeholder();
        s.tasks.sched.show_background("t1");
        assert_eq!(s.tasks.sched.background_task(), Some("t1"));
        super::stop(&mut s, "other");
        assert!(!stop.exists(), "Parar on another task asked the run to stop");
        super::stop(&mut s, "t1");
        assert_eq!(std::fs::read_to_string(&stop).unwrap(), "t1");
        std::fs::remove_file(&stop).unwrap();

        crate::tasks_ui::scene_background(&mut s);
        super::stop(&mut s, "sample-copy");
        assert!(!stop.exists(), "a scene wrote the stop file");
    }

    /// A stop file left from before, even for the same task, or one for another task, stops
    /// nothing.
    #[test]
    fn a_stale_stop_file_stops_nothing() {
        let root = scratch("stale-stop");
        std::fs::write(stop_file(&root.join("tasks.lock")), "copy").unwrap();
        let record = copy_in_background(&root, |_| {});
        assert_eq!((record.result, record.copied), (RunResult::Done, 1), "a stop file left from before stopped the run: {}", record.message);
        let _ = std::fs::remove_dir_all(&root);

        let root = scratch("other-stop");
        let record = copy_in_background(&root, |stop| std::fs::write(stop, "other").unwrap());
        assert_eq!((record.result, record.copied), (RunResult::Done, 1), "a stop for another task stopped the run: {}", record.message);
        let _ = std::fs::remove_dir_all(&root);
    }
}
