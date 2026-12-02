//! Scheduled tasks: a copy, a move or a saved sync that runs at set times while the app is open
//! (or hidden in the tray). This file holds the tasks as stored in `tasks.json` and the pure
//! schedule math; times are the user's local wall time, as `NaiveDateTime`, so the math and its
//! tests don't depend on the machine's zone. A run whose time passed while the app was closed is
//! not run late: it is recorded as skipped.
//!
//! It also runs them: [`Scheduler::look`] says what is due, [`Job`] does one run (a comparison
//! and a run of the Sync tab's engine, off the window's thread), and [`tick`] ties both to the
//! window's `poll`. One run goes at a time across the app, the Sync tab's included.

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
    /// Once, after the system started the app at login.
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

/// The lock the copy of the app that runs the tasks holds.
fn lock_file() -> PathBuf {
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
    match std::fs::copy(path, &bak) {
        Ok(_) => {
            openexplorer_gdrive::log(&format!("tarefas agendadas: {} ilegível ({why}); cópia em {}, nada será gravado", path.display(), bak.display()));
            bak
        }
        Err(e) => {
            openexplorer_gdrive::log(&format!("tarefas agendadas: {} ilegível ({why}), e sem cópia ({e}); nada será gravado", path.display()));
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
    /// The app was opened by the system at login (`--autostart`): the first look queues each
    /// enabled task at login, once.
    at_login: bool,
    /// Whether this copy of the app runs the tasks (see [`Scheduler::claim`]).
    lock: Lock,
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
    /// Another copy holds it: asked again a minute after `tried`, the window's clock then.
    Elsewhere { tried: f64 },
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
        Err(std::fs::TryLockError::WouldBlock) => Lock::Elsewhere { tried: clock },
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
    /// The scheduler of a copy of the app opened by the system at login (`at_login`, from
    /// `--autostart`), or by the user.
    pub fn new(at_login: bool) -> Scheduler {
        Scheduler { at_login, ..Scheduler::default() }
    }

    /// Whether this copy of the app runs the tasks: it holds the lock at `path`, or takes it
    /// now. A copy that found it taken asks again a minute later, so it takes over once the other
    /// copy closes.
    fn claim(&mut self, path: &std::path::Path, clock: f64) -> bool {
        match self.lock {
            Lock::Held { .. } => return true,
            Lock::Elsewhere { tried } if clock < tried + 60.0 => return false,
            _ => {}
        }
        self.lock = take_lock(path, clock);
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

    /// Another copy of the app shown running the tasks, for a scene.
    pub fn show_elsewhere(&mut self) {
        self.lock = Lock::Elsewhere { tried: f64::INFINITY };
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
        let at_times = |t: &Task| t.enabled && t.trigger == Trigger::At;
        let mut skipped = false;
        match self.checked {
            None => {
                for task in tasks.iter_mut().filter(|t| at_times(t)) {
                    let last = task.history.last().and_then(|r| wall_of(r.started));
                    let Some(since) = alive.max(last) else { continue };
                    if let Some(when) = missed(&task.schedule, since, now) {
                        let started = instant(when).map_or_else(|| Local::now().timestamp(), |t| t.timestamp());
                        task.record(RunRecord { started, result: RunResult::Skipped, ..RunRecord::default() });
                        skipped = true;
                    }
                }
                if std::mem::take(&mut self.at_login) {
                    for task in tasks.iter().filter(|t| t.enabled && t.trigger == Trigger::Login) {
                        if !self.queue.contains(&task.id) {
                            self.queue.push(task.id.clone());
                        }
                    }
                }
            }
            Some(checked) => {
                let running = self.running.as_ref().map(|r| r.id.as_str());
                for task in tasks.iter().filter(|t| at_times(t)) {
                    let due = next_run(&task.schedule, checked).is_some_and(|t| t <= now);
                    if due && running != Some(task.id.as_str()) && !self.queue.contains(&task.id) {
                        self.queue.push(task.id.clone());
                    }
                }
            }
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
/// clock is seen soon. None when no such task has a run left.
fn wait(tasks: &[Task], now: DateTime<Local>) -> Option<f64> {
    let next = tasks.iter().filter(|t| t.enabled && t.trigger == Trigger::At).filter_map(|t| next_run(&t.schedule, now.naive_local())).min()?;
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
        let plan = plan(task, &s.sync.saved);
        let setup = Setup::of(s, plan.as_ref().map_or(&[][..], |p| p.pairs.as_slice()));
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
        let clock = std::time::Instant::now();
        let told = |progress: Progress| emit(Msg::Task(Answer::Progress { job: n, progress }));
        let mut report = crate::catch_panic(t!("tasks.run_a_scheduled_task"), || Ok(job.work(&cancel, emit, &told))).unwrap_or_else(Report::failed);
        report.record.started = started;
        report.record.secs = u32::try_from(clock.elapsed().as_secs()).unwrap_or(u32::MAX);
        write_log(&name, log.as_deref(), &report);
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

/// Parar: stops task `id`'s run under way, or takes it out of the queue.
pub fn stop(s: &mut State, id: &str) {
    let sched = &mut s.tasks.sched;
    if let Some(run) = sched.running.as_ref().filter(|r| r.id == id) {
        run.cancel.store(true, Ordering::Relaxed);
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
    let Tick { mut changed, start: start_now, wake } = step(s, clock, Local::now(), &lock_file());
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
/// nor written.
fn step(s: &mut State, clock: f64, wall: DateTime<Local>, lock: &std::path::Path) -> Tick {
    let sched = &mut s.tasks.sched;
    if sched.off {
        return Tick { changed: false, start: None, wake: None };
    }
    let elsewhere = sched.elsewhere();
    if !sched.claim(lock, clock) {
        // The copy that runs the tasks was open at login already: this one, should it take
        // over later, runs no task at login then, hours after it.
        sched.at_login = false;
        // Asked again in a minute; the tab's foot says why nothing runs.
        return Tick { changed: !elsewhere, start: None, wake: Some(clock + 60.0) };
    }
    if elsewhere {
        // Taken over from the copy that ran the tasks: their file is as that copy left it, not
        // as this one read it when it opened, and this one's list mustn't go over it.
        s.tasks.read_file();
        if s.tasks.sched.off {
            return Tick { changed: true, start: None, wake: None };
        }
    }
    let sched = &mut s.tasks.sched;
    if let Some(at) = sched.looked.filter(|at| sched.queue.is_empty() && clock < at + 1.0) {
        // A task saved to start within the minute isn't left for the wake asked before it.
        return Tick { changed: elsewhere, start: None, wake: Some(at + 1.0) };
    }
    sched.looked = Some(clock);
    let alive = s.tasks.file.last_alive.and_then(wall_of);
    let others_busy = s.sync.is_busy();
    let (changed, start) = s.tasks.sched.look(&mut s.tasks.file.tasks, alive, wall.naive_local(), others_busy);
    let unix = wall.timestamp();
    // `last_alive` only serves the tasks at set times that are on: with none, no write a minute.
    let timed = s.tasks.file.tasks.iter().any(|t| t.enabled && t.trigger == Trigger::At);
    if changed || (timed && unix - s.tasks.sched.alive_written >= 60) {
        stamp(s, unix);
    }
    let wake = wait(&s.tasks.file.tasks, wall).map(|secs| clock + secs);
    Tick { changed: changed || elsewhere, start, wake }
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
    /// the first look; opened by the user, never.
    #[test]
    fn tasks_at_login_run_once_after_autostart() {
        let (rest, autostart) = crate::take_autostart(vec!["--scene".into(), "x".into(), crate::AUTOSTART.into()]);
        assert_eq!((rest, autostart), (vec!["--scene".to_string(), "x".into()], true));
        assert!(!crate::take_autostart(vec!["--scene".into(), "x".into()]).1);

        let login = |id: &str, enabled: bool| Task { trigger: Trigger::Login, enabled, ..daily(id) };
        let mut tasks = vec![login("login", true), login("off", false), daily("t1")];
        let mut sched = Scheduler::new(true);
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 08:00:00"), false), (false, Some("login".into())));
        assert!(sched.queue.is_empty());
        for t in ["2027-01-05 08:00:05", "2027-01-05 08:30:00", "2027-01-05 08:59:00"] {
            assert_eq!(sched.look(&mut tasks, None, at_s(t), false), (false, None), "{t}");
        }
        // Busy as it starts, it waits its turn, still once.
        let mut sched = Scheduler::new(true);
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 08:00:00"), true), (false, None));
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 08:00:02"), false), (false, Some("login".into())));
        assert_eq!(sched.look(&mut tasks, None, at_s("2027-01-05 08:00:04"), false), (false, None));

        let mut sched = Scheduler::new(false);
        for t in ["2027-01-05 08:00:00", "2027-01-05 08:00:05", "2027-01-05 08:59:00"] {
            assert_eq!(sched.look(&mut tasks, None, at_s(t), false), (false, None), "{t}");
        }
    }

    /// Two copies of the app open at once: the first holds the lock and runs the tasks; the
    /// second neither looks nor runs, until the first closes.
    #[test]
    fn a_second_copy_of_the_app_runs_no_task() {
        let root = scratch("lock");
        let lock = root.join("tasks.lock");
        let wall = |t: &str| instant(at_s(t)).unwrap();
        let (mut first, mut second) = (crate::State::placeholder(), crate::State::placeholder());
        first.tasks.file.tasks = vec![daily("t1")];
        second.tasks.file.tasks = vec![daily("t1")];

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
    /// runs no task at login then: login was hours before.
    #[test]
    fn a_copy_that_takes_over_late_runs_no_task_at_login() {
        let root = scratch("lock-login");
        let lock = root.join("tasks.lock");
        let wall = |t: &str| instant(at_s(t)).unwrap();
        let login = Task { trigger: Trigger::Login, ..daily("login") };
        let (mut first, mut second) = (crate::State::placeholder(), crate::State::placeholder());
        second.tasks.sched = Scheduler::new(true);
        // A task at set times too, so the first copy writes the file the second reads as it
        // takes over.
        first.tasks.file.tasks = vec![login.clone(), daily("t1")];
        second.tasks.file.tasks = vec![login, daily("t1")];
        step(&mut first, 0.0, wall("2027-01-05 08:00:00"), &lock);
        assert!(tasks_file().exists());
        assert_eq!(step(&mut second, 0.0, wall("2027-01-05 08:00:00"), &lock).start, None);
        drop(first);
        let tick = step(&mut second, 61.0, wall("2027-01-05 11:00:00"), &lock);
        assert!(second.tasks.sched.runs_here());
        assert_eq!(tick.start, None, "the task at login ran hours after login");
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
        let (mut first, mut second) = (crate::State::placeholder(), crate::State::placeholder());
        first.tasks.file.tasks = vec![daily("t1")];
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
        *s.tasks = crate::tasks_ui::TasksUi::load(false);
        assert_eq!(s.tasks.unreadable.as_deref(), Some(bak.as_path()));
        assert_eq!(std::fs::read(&bak).unwrap(), cut);

        s.tasks.file.tasks = vec![daily("t1")];
        s.tasks.save();
        let tick = step(&mut s, 0.0, instant(at_s("2027-01-05 09:00:10")).unwrap(), &root.join("tasks.lock"));
        assert_eq!(tick.start, None);
        assert!(!s.tasks.sched.runs_here());
        assert_eq!(std::fs::read(&file).unwrap(), cut, "the unreadable file was written over");

        std::fs::remove_file(&file).unwrap();
        let ui = crate::tasks_ui::TasksUi::load(false);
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
}
