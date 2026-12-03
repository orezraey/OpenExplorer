//! The Agendar tab: the scheduled tasks in a table, and the editor of one task in a dialog with
//! its sections down the left (O que fazer, Agenda, Registro, Estado), drawn as Opções is. The
//! tasks are kept in `tasks.json` ([`TasksFile`]); the editor works on a copy of one, which Salvar
//! writes back. The switch of a row and Excluir write the file at once.

use std::path::PathBuf;

use chrono::{Datelike, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Timelike};
use openexplorer_i18n::{Key, key, t, tn, tr};
use rune::{Anim, Color, Cursor, El, Icon, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, DateField, DateFieldState, DateOrder, DateValue, Kit, MenuItem, NumberField, NumberFieldState, Placement,
    TimeField, TimeFieldState, TimeValue, Weekday, context_menu, popover,
};

use crate::icons;
use crate::model::{Location, format_size};
use crate::rules_ui;
use crate::sync::{self, SavedSync, SyncLocation};
use crate::tasks::{self, MonthDay, Op, Repeat, RunRecord, RunResult, Task, TasksFile, Trigger, WithinDay};
use crate::tips::{self, Tip};
use crate::ui::{self, OptChoice, Tone};
use crate::{Msg, State};

// Lucide icons (lucide-react 0.577.0) these screens use that `icons.rs` doesn't have.

/// calendar-clock: the tab.
pub(crate) static TAB_ICON: Icon = Icon {
    name: "oe-task-calendar-clock",
    view: 24.0,
    body: r##"<path d="M21 7.5V6a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h3.5M16 2v4M8 2v4M3 10h5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><circle cx="16" cy="16" r="6" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M16 14v2.2l1.6 1" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"##,
};
/// calendar: Agenda.
static CALENDAR: Icon = Icon {
    name: "oe-task-calendar",
    view: 24.0,
    body: r##"<rect width="18" height="18" x="3" y="4" rx="2" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M16 2v4M8 2v4M3 10h18" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"##,
};
/// file-text: Registro.
static FILE_TEXT: Icon = Icon {
    name: "oe-task-file-text",
    view: 24.0,
    body: r##"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M14 2v4a2 2 0 0 0 2 2h4M16 13H8M16 17H8" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"##,
};
/// activity: Estado.
static ACTIVITY: Icon = Icon {
    name: "oe-task-activity",
    view: 24.0,
    body: r##"<path d="M22 12h-4l-3 9L9 3l-3 9H2" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"##,
};
/// square: Parar.
static SQUARE: Icon = Icon {
    name: "oe-task-square",
    view: 24.0,
    body: r##"<rect width="18" height="18" x="3" y="3" rx="2" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"##,
};
/// play: Executar agora.
static PLAY: Icon = Icon {
    name: "oe-task-play",
    view: 24.0,
    body: r##"<path d="M6 3l14 9-14 9V3z" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"##,
};
/// arrow-right: Mover.
static ARROW_RIGHT: Icon = Icon {
    name: "oe-task-arrow-right",
    view: 24.0,
    body: r##"<path d="M5 12h14M12 5l7 7-7 7" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"##,
};

// ---------------------------------------------------------------------------------------------
// State

/// The editor's sections, down its left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    What,
    Schedule,
    Log,
    Status,
}

impl Section {
    fn label(self) -> &'static str {
        match self {
            Section::What => t!("tasks_ui.what_to_do"),
            Section::Schedule => t!("tasks_ui.schedule"),
            Section::Log => t!("tasks_ui.log"),
            Section::Status => t!("tasks_ui.status"),
        }
    }

    fn icon(self) -> &'static Icon {
        match self {
            Section::What => &icons::M_COPY,
            Section::Schedule => &CALENDAR,
            Section::Log => &FILE_TEXT,
            Section::Status => &ACTIVITY,
        }
    }
}

/// The folder Procurar pasta chooses for a task: where it reads, or where it writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Source,
    Dest,
}

/// Procurar pasta open for a task's folder.
pub struct Browse {
    pub end: End,
    /// Why Selecionar esta pasta didn't take the folder it was pressed for, while it's still the
    /// one chosen.
    pub error: Option<(Location, String)>,
}

/// The task being edited.
pub struct Editor {
    pub draft: Task,
    /// Not in the file yet: Salvar adds it.
    pub is_new: bool,
    pub section: Section,
    /// The dropdown open, by its key.
    pub menu: Option<&'static str>,
    /// Why Salvar didn't save.
    pub error: Option<&'static str>,
}

/// What the editor's fields hold. Kept while the editor is closed too: a field reaches its state
/// through a lens that must always find it.
#[derive(Default)]
pub struct Fields {
    pub name: TextEdit,
    pub start_date: DateFieldState,
    pub start_time: TimeFieldState,
    pub end_date: DateFieldState,
    pub end_time: TimeFieldState,
    /// Every how many days or weeks.
    pub every: NumberFieldState,
    /// The day of the month.
    pub day: NumberFieldState,
    pub log: TextEdit,
}

impl Fields {
    fn of(task: &Task) -> Fields {
        let s = &task.schedule;
        let end = s.end.unwrap_or_else(|| default_end(s.start));
        let every = match s.repeat {
            Repeat::Days { every } | Repeat::Weeks { every, .. } => every.max(1),
            _ => 1,
        };
        let day = match s.repeat {
            Repeat::Months { day: MonthDay::Nth(n), .. } => u32::from(n),
            _ => s.start.day(),
        };
        Fields {
            name: TextEdit::new(task.name.as_str()),
            start_date: DateFieldState::new(date_value(s.start.date())),
            start_time: TimeFieldState::new(time_value(s.start.time())),
            end_date: DateFieldState::new(date_value(end.date())),
            end_time: TimeFieldState::new(time_value(end.time())),
            every: NumberFieldState::new(Some(f64::from(every))),
            day: NumberFieldState::new(Some(f64::from(day))),
            log: TextEdit::new(task.log.as_deref().unwrap_or("")),
        }
    }
}

/// The Agendar tab's state.
#[derive(Default)]
pub struct TasksUi {
    pub file: TasksFile,
    /// The row chosen in the table, by the task's id.
    pub selected: Option<String>,
    pub editor: Option<Box<Editor>>,
    pub fields: Fields,
    /// The task Excluir asks about.
    pub deleting: Option<String>,
    /// A row's right-click menu: the task and where.
    pub menu: Option<(String, rune::PointerPress)>,
    pub browse: Option<Browse>,
    /// The editor's (i) tip.
    pub tip: Option<Tip>,
    /// What is due, what waits, and the run under way.
    pub sched: tasks::Scheduler,
    /// `tasks.json` couldn't be read: where its copy was kept. Nothing is written nor run then.
    pub unreadable: Option<PathBuf>,
}

impl TasksUi {
    /// The user's tasks; `autostarted` when the system opened the app at login (`--autostart`),
    /// `registers` when this copy has the tasks run with it closed (see `tasks::Scheduler::new`).
    pub fn load(autostarted: bool, registers: bool) -> TasksUi {
        let mut ui = TasksUi { sched: tasks::Scheduler::new(autostarted, registers), ..TasksUi::default() };
        ui.read_file();
        ui
    }

    /// Reads `tasks.json` again. One that can't be read turns the scheduler off (nothing runs,
    /// nothing is written over it) until it reads again.
    pub fn read_file(&mut self) {
        match TasksFile::load() {
            Ok(file) => (self.file, self.unreadable, self.sched.off) = (file, None, false),
            Err(kept) => (self.file, self.unreadable, self.sched.off) = (TasksFile::default(), Some(kept), true),
        }
    }

    /// Writes `tasks.json`: only in the copy of the app that runs the tasks (another one would
    /// write its older list over the one that copy keeps), never over a file that couldn't be
    /// read, nor while a scene's sample tasks are on screen in place of the user's.
    pub fn save(&self) {
        if self.sched.off || !self.sched.runs_here() {
            return;
        }
        match self.file.save() {
            // The system's scheduler starts what the tasks as written need with the app closed.
            Ok(()) => crate::tasks_os::reconcile(self),
            Err(e) => openexplorer_gdrive::log(&format!("tarefas agendadas não gravadas em {}: {e}", tasks::tasks_file().display())),
        }
    }

    /// Nothing on the tab changes the tasks: another copy of the app runs them, or their file
    /// couldn't be read.
    pub fn read_only(&self) -> bool {
        self.sched.elsewhere() || self.unreadable.is_some()
    }
}

// ---------------------------------------------------------------------------------------------
// Words: times, schedules, results

const WEEKDAYS: [Key; 7] = [
    key!("tasks_ui.mon"),
    key!("tasks_ui.tue"),
    key!("tasks_ui.wed"),
    key!("tasks_ui.thu"),
    key!("tasks_ui.fri"),
    key!("tasks_ui.sat"),
    key!("tasks_ui.sun"),
];

const MONTHS: [Key; 12] = [
    key!("tasks_ui.jan"),
    key!("tasks_ui.feb"),
    key!("tasks_ui.mar"),
    key!("tasks_ui.apr"),
    key!("tasks_ui.may"),
    key!("tasks_ui.jun"),
    key!("tasks_ui.jul"),
    key!("tasks_ui.aug"),
    key!("tasks_ui.sep"),
    key!("tasks_ui.oct"),
    key!("tasks_ui.nov"),
    key!("tasks_ui.dec"),
];

/// How often within a day, in minutes, as Repetir ao longo do dia offers it.
const EVERY: [(u32, Key); 10] = [
    (5, key!("tasks_ui.minutes_5")),
    (10, key!("tasks_ui.minutes_10")),
    (15, key!("tasks_ui.minutes_15")),
    (30, key!("tasks_ui.minutes_30")),
    (60, key!("tasks_ui.hours_1")),
    (120, key!("tasks_ui.hours_2")),
    (180, key!("tasks_ui.hours_3")),
    (240, key!("tasks_ui.hours_4")),
    (360, key!("tasks_ui.hours_6")),
    (720, key!("tasks_ui.hours_12")),
];

/// For how long within a day, in minutes.
const SPAN: [(u32, Key); 9] = [
    (60, key!("tasks_ui.hours_1")),
    (120, key!("tasks_ui.hours_2")),
    (180, key!("tasks_ui.hours_3")),
    (240, key!("tasks_ui.hours_4")),
    (360, key!("tasks_ui.hours_6")),
    (480, key!("tasks_ui.hours_8")),
    (600, key!("tasks_ui.hours_10")),
    (720, key!("tasks_ui.hours_12")),
    (1440, key!("tasks_ui.hours_24")),
];

fn now() -> NaiveDateTime {
    Local::now().naive_local()
}

fn hm(t: NaiveTime) -> String {
    t.format("%H:%M").to_string()
}

fn dmy(d: NaiveDate) -> String {
    d.format("%d/%m/%Y").to_string()
}

fn dm(d: NaiveDate) -> String {
    d.format("%d/%m").to_string()
}

fn weekday(d: NaiveDate) -> &'static str {
    openexplorer_i18n::text(WEEKDAYS[d.weekday().num_days_from_monday() as usize])
}

/// `words` with its first letter in capitals: a weekday at the start of a cell.
fn cap(words: &str) -> String {
    let mut chars = words.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// "Mon, Wed and Fri".
fn listed(words: &[&str]) -> String {
    match words {
        [] => String::new(),
        [one] => (*one).to_string(),
        [rest @ .., last] => tr!("tasks_ui.list_and", rest = rest.join(", "), last),
    }
}

/// A time near `today`, short: "Today, 16:00", "Fri, 04/12 19:30".
fn when_short(t: NaiveDateTime, today: NaiveDate) -> String {
    let time = hm(t.time());
    match (t.date() - today).num_days() {
        0 => tr!("tasks_ui.today_time", time),
        1 => tr!("tasks_ui.tomorrow_time", time),
        -1 => tr!("tasks_ui.yesterday_time", time),
        _ => tr!("tasks_ui.day_date_time", day = cap(weekday(t.date())), date = dm(t.date()), time),
    }
}

/// [`when_short`] inside a sentence: "Next: tomorrow, 01:00.", "Next: Fri, 04/12 19:30.", the
/// day as a sentence's middle writes it.
fn when_in_sentence(t: NaiveDateTime, today: NaiveDate) -> String {
    if (t.date() - today).num_days().abs() <= 1 {
        let words = when_short(t, today);
        let mut chars = words.chars();
        chars.next().map_or_else(String::new, |c| c.to_lowercase().chain(chars).collect())
    } else {
        tr!("tasks_ui.day_date_time", day = weekday(t.date()), date = dm(t.date()), time = hm(t.time()))
    }
}

/// A time near `today`, in full: "Tomorrow, 03/12/2026 at 01:00".
fn when_long(t: NaiveDateTime, today: NaiveDate) -> String {
    let day = match (t.date() - today).num_days() {
        0 => t!("tasks_ui.today").to_string(),
        1 => t!("tasks_ui.tomorrow").to_string(),
        -1 => t!("tasks_ui.yesterday").to_string(),
        _ => cap(weekday(t.date())),
    };
    tr!("tasks_ui.day_full_date_at", day, date = dmy(t.date()), time = hm(t.time()))
}

/// "4 min 12 s".
pub(crate) fn took(secs: u32) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        tr!("tasks_ui.hours_minutes", h, m)
    } else if m > 0 {
        tr!("tasks_ui.minutes_seconds", m, s)
    } else {
        tr!("tasks_ui.seconds", s)
    }
}

/// An interval of Repetir ao longo do dia, by its name in the list.
fn interval(minutes: u32) -> String {
    EVERY.iter().chain(SPAN.iter()).find(|(m, _)| *m == minutes).map_or_else(|| tr!("tasks_ui.minutes_n", n = minutes), |(_, k)| openexplorer_i18n::text(*k).to_string())
}

fn grouped(n: u64) -> String {
    openexplorer_i18n::grouped(n)
}

/// When a task runs, in a line: "Every week, Mon, Wed and Fri at 19:30".
pub fn summary(task: &Task) -> String {
    if task.trigger == Trigger::Login {
        return t!("tasks_ui.at_sign_in").into();
    }
    let s = &task.schedule;
    let time = hm(s.start.time());
    let mut said = match s.repeat {
        Repeat::Once => tr!("tasks_ui.once_date_at", date = dmy(s.start.date()), time),
        Repeat::Days { every } => tn!("tasks_ui.every_days_at", every.max(1), time),
        Repeat::Weeks { every, days } => {
            let names: Vec<&str> = (0..7).filter(|&i| days[i]).map(|i| openexplorer_i18n::text(WEEKDAYS[i])).collect();
            let days = if names.is_empty() { t!("tasks_ui.no_day").to_string() } else { listed(&names) };
            tn!("tasks_ui.every_weeks_on_at", every.max(1), days, time)
        }
        Repeat::Months { months, day } => {
            let names: Vec<&str> = (0..12).filter(|&i| months[i]).map(|i| openexplorer_i18n::text(MONTHS[i])).collect();
            let months = match names.len() {
                12 => t!("tasks_ui.every_month").to_string(),
                0 => t!("tasks_ui.no_month").to_string(),
                _ => listed(&names),
            };
            match day {
                MonthDay::Nth(n) => tr!("tasks_ui.day_of_at", day = n, months, time),
                MonthDay::Last => tr!("tasks_ui.last_day_of_at", months, time),
            }
        }
    };
    if let Some(w) = s.within_day.filter(|w| w.every_min > 0) {
        let until = hm((s.start + TimeDelta::minutes(i64::from(w.for_min))).time());
        said = tr!("tasks_ui.and_again_every_until", said, every = interval(w.every_min), until);
    }
    said
}

/// The task's next run, for the table: "Tomorrow, 01:00", or a dash.
fn next_short(task: &Task, at: NaiveDateTime) -> String {
    if !task.enabled {
        return "—".into();
    }
    if task.trigger == Trigger::Login {
        return t!("tasks_ui.at_sign_in").into();
    }
    tasks::next_run(&task.schedule, at).map_or_else(|| "—".into(), |t| when_short(t, at.date()))
}

/// The task's next run in full, for Estado.
fn next_long(task: &Task, at: NaiveDateTime) -> String {
    if !task.enabled {
        return t!("tasks_ui.not_while_off").into();
    }
    if task.trigger == Trigger::Login {
        return t!("tasks_ui.at_sign_in").into();
    }
    tasks::next_run(&task.schedule, at).map_or_else(|| t!("tasks_ui.no_run_left").into(), |t| when_long(t, at.date()))
}

/// When a run started, as the window's clock reads it.
fn started(r: &RunRecord) -> Option<NaiveDateTime> {
    chrono::DateTime::from_timestamp(r.started, 0).map(|d| d.with_timezone(&Local).naive_local())
}

/// A run's pill: its colour and its words.
fn result_look(r: &RunRecord, long: bool) -> (Tone, String) {
    match r.result {
        RunResult::Done if long && r.copied > 0 => (Tone::Blue, tn!("tasks_ui.done_files", r.copied, n = grouped(r.copied))),
        RunResult::Done => (Tone::Blue, t!("tasks_ui.done").into()),
        RunResult::Warnings => (Tone::Orange, t!("tasks_ui.done_with_warnings").into()),
        RunResult::Failed => (Tone::Red, t!("tasks_ui.failed").into()),
        RunResult::Skipped => (Tone::Grey, t!("tasks_ui.skipped").into()),
    }
}

/// What a run did, in a few words: how long and how many files, or why it didn't run.
fn run_detail(r: &RunRecord) -> String {
    if !r.message.is_empty() && matches!(r.result, RunResult::Failed | RunResult::Skipped) {
        return r.message.clone();
    }
    match r.result {
        RunResult::Skipped => t!("tasks_ui.the_app_was_closed").into(),
        RunResult::Failed => took(r.secs),
        RunResult::Done | RunResult::Warnings => tr!("tasks_ui.took_files", took = took(r.secs), files = tn!("tasks_ui.files", r.copied, n = grouped(r.copied))),
    }
}

/// The saved sync a task runs, if it's still there.
fn saved_sync<'a>(saved: &'a [SavedSync], task: &Task) -> Option<&'a SavedSync> {
    let id = task.saved_sync.as_deref()?;
    saved.iter().find(|sv| sv.id == id)
}

/// Where a task reads and writes, in a line.
fn route(s: &State, task: &Task) -> String {
    match task.op {
        Op::Sync => match saved_sync(&s.sync.saved, task) {
            Some(sv) => tr!("tasks_ui.saved_sync_name_mode", name = sv.name, mode = sv.options.mode.label()),
            None => t!("tasks_ui.no_saved_sync_chosen").into(),
        },
        Op::Copy | Op::Move => {
            let side = |l: &Option<SyncLocation>| l.as_ref().map_or_else(|| "—".to_string(), SyncLocation::display_label);
            format!("{} → {}", side(&task.source), side(&task.dest))
        }
    }
}

fn op_label(op: Op) -> &'static str {
    match op {
        Op::Copy => t!("common.copy"),
        Op::Move => t!("common.move"),
        Op::Sync => t!("ui.sync"),
    }
}

fn op_icon(op: Op) -> &'static Icon {
    match op {
        Op::Copy => &icons::M_COPY,
        Op::Move => &ARROW_RIGHT,
        Op::Sync => &icons::TAB_SYNC,
    }
}

/// What O que fazer says under its title: what the task does, as far as it's set.
fn describe(saved: &[SavedSync], task: &Task) -> String {
    match (task.op, &task.source, &task.dest) {
        (Op::Sync, _, _) => match saved_sync(saved, task) {
            Some(sv) => tr!("tasks_ui.runs_the_saved_sync", name = sv.name),
            None => t!("tasks_ui.choose_what_the_task_does").into(),
        },
        (Op::Copy, Some(from), Some(to)) => tr!("tasks_ui.copies_from_to", from = from.short_label(), to = to.short_label()),
        (Op::Move, Some(from), Some(to)) => tr!("tasks_ui.moves_from_to", from = from.short_label(), to = to.short_label()),
        _ => t!("tasks_ui.choose_what_the_task_does").into(),
    }
}

// ---------------------------------------------------------------------------------------------
// The tab

/// The Agendar tab: its title and actions, the table of tasks, and a line at the foot.
pub fn tasks_view(s: &State, k: &Kit, backdrop: bool, layer: &mut Vec<El>) -> El {
    let surface = if backdrop { k.alpha(k.c.bg_base, if k.dark { 0.55 } else { 0.72 }) } else { k.c.bg_base };
    let count = s.tasks.file.tasks.len();
    let mut title = row().gap(8.0).center_y().child(
        text(t!("tasks_ui.scheduled_tasks"))
            .font(TextStyle { size: 18.0, weight: 600.0, line_height: 24.0, ..k.ty.body_medium })
            .color(k.c.text_base),
    );
    if count > 0 {
        // A round grey count, as the toolbar's tabs carry theirs.
        title = title.child(
            row()
                .key("tasks-count")
                .h(20.0)
                .min_w(20.0)
                .px(6.0)
                .center()
                .radius(10.0)
                .fill(k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.065 }))
                .child(text(count.to_string()).font(k.ty.caption()).color(k.c.text_muted)),
        );
    }
    let chosen = s.tasks.selected.clone().filter(|id| s.tasks.file.tasks.iter().any(|t| t.id == *id));
    let read_only = s.tasks.read_only();
    let run = Button::new(t!("tasks_ui.run_now"))
        .icon(&PLAY)
        .variant(ButtonVariant::Neutral)
        .disabled(chosen.is_none() || read_only)
        .on_press(move |s: &mut State| {
            if let Some(id) = &chosen {
                ask_run(s, id);
            }
        })
        .build(k)
        .key("tasks-run");
    let new = Button::new(t!("tasks_ui.new_task")).icon(&icons::PLUS).variant(ButtonVariant::Submit).disabled(read_only).on_press(open_new).build(k).key("tasks-new");
    let header = row().key("tasks-header").w_full().h(32.0).gap(8.0).center_y().child(title).child(el().grow(1.0)).child(run).child(new);
    let mut top = col().w_full().gap(8.0).child(header);
    if let Some(kept) = &s.tasks.unreadable {
        let said = tr!("tasks_ui.file_unreadable", path = kept.display());
        top = top.child(text(said).key("tasks-unreadable").font(k.ty.text_small).color(k.c.danger.fg).wrap().w_full().min_w(0.0));
    }

    // A second copy of the app open runs nothing: the first one does, or a run with no window.
    let runs = if s.tasks.sched.in_background() {
        t!("tasks_ui.a_task_is_running_in_the_background")
    } else if s.tasks.sched.elsewhere() {
        t!("tasks_ui.another_window_runs_the_tasks")
    } else if crate::tasks_os::refused() {
        if cfg!(windows) { t!("tasks_ui.windows_refused_the_tasks") } else { t!("tasks_ui.the_system_refused_the_tasks") }
    } else if crate::tasks_os::registers() {
        t!("tasks_ui.tasks_run_even_with_open_explorer_closed")
    } else {
        t!("tasks_ui.tasks_run_while_open")
    };
    let foot = row()
        .key("tasks-foot")
        .w_full()
        .h(40.0)
        .px(20.0)
        .gap(8.0)
        .center_y()
        .fill(surface)
        .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak)
        .child(icon(&icons::CLOCK, 14.0).color(k.c.icon_muted))
        .child(text(runs).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().shrink().min_w(0.0))
        .child(el().grow(1.0).min_w(16.0))
        .child(text(t!("tasks_ui.double_click_hint")).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().shrink().min_w(0.0));

    col()
        .key("tasks-view")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(surface)
        .child(col().w_full().grow(1.0).min_h(0.0).px(20.0).pt(16.0).pb(10.0).gap(12.0).child(top).child(table(s, k)))
        .child(foot)
        .child(task_context(s, k, layer))
}

/// The table's columns: Ativa, Nome, Operação, Origem → destino, Agenda, Próxima, Última execução.
/// The fixed ones keep their width; Nome, the route and Agenda share the rest.
fn cell(column: usize) -> El {
    let c = row().h_full().px(12.0).gap(8.0).center_y().min_w(0.0);
    match column {
        0 => c.w(56.0),
        2 => c.w(124.0),
        5 => c.w(140.0),
        6 => c.w(172.0),
        3 => c.w(0.0).grow(3.0),
        _ => c.w(0.0).grow(2.0),
    }
}

const HEADS: [Key; 7] = [
    key!("tasks_ui.on"),
    key!("common.name"),
    key!("tasks_ui.operation"),
    key!("tasks_ui.from_to"),
    key!("tasks_ui.schedule"),
    key!("tasks_ui.next"),
    key!("tasks_ui.last_run"),
];

fn table(s: &State, k: &Kit) -> El {
    let line = k.c.border_weak;
    // Short of the scroll bar's gutter, as the rows under it are.
    let mut header = row().key("tasks-table-header").w_full().h(28.0).pr(crate::scrollbars::GUTTER).border_sides([1.0, 0.0, 1.0, 0.0], line);
    for (i, head) in HEADS.iter().enumerate() {
        let label = openexplorer_i18n::text(*head);
        let mut c = cell(i).key(format!("tasks-col-{i}")).role("columnheader").label(label).child(text(label).font(k.ty.caption()).color(k.c.text_muted).truncate().shrink().min_w(0.0));
        if i > 0 {
            c = c.border_sides([0.0, 0.0, 0.0, 1.0], line);
        }
        header = header.child(c);
    }
    let table = col().key("tasks-table").w_full().grow(1.0).min_h(0.0).child(header);
    if s.tasks.file.tasks.is_empty() {
        return table.child(
            col()
                .key("tasks-empty")
                .w_full()
                .grow(1.0)
                .center()
                .gap(8.0)
                .child(icon(&TAB_ICON, 28.0).color(k.c.text_faint))
                .child(text(t!("tasks_ui.no_tasks_yet")).font(k.ty.text_small).color(k.c.text_muted))
                .child(text(t!("tasks_ui.no_tasks_hint")).font(k.ty.text_xsmall).color(k.c.text_faint)),
        );
    }
    let at = now();
    let rows: Vec<El> = s.tasks.file.tasks.iter().map(|task| task_row(s, k, task, at)).collect();
    let list = col().key("tasks-scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(col().w_full().children(rows));
    table.child(crate::scrollbars::v_bar(k, "tasks-scroll", list).w_full().grow(1.0).min_h(0.0))
}

fn task_row(s: &State, k: &Kit, task: &Task, at: NaiveDateTime) -> El {
    let id = task.id.clone();
    let chosen = s.tasks.selected.as_deref() == Some(id.as_str());
    let ink = if task.enabled { k.c.text_base } else { k.c.text_muted };
    let small = |words: String, ink: Color| text(words.clone()).font(k.ty.text_small).color(ink).truncate().help_when_truncated(words).shrink().min_w(0.0);

    let toggle = {
        let id = id.clone();
        move |s: &mut State| toggle_enabled(s, &id)
    };
    let mut switch = ui::opt_switch(k, format!("task-on-{id}"), &task.name, task.enabled, toggle);
    if s.tasks.read_only() {
        // Dimmed as Compartilhar's switch is; pressed, it does nothing (see `toggle_enabled`).
        switch = switch.disabled(true).opacity(0.5);
    }
    let running = s.tasks.sched.running.as_ref().filter(|r| r.id == id);
    let last = if let Some(run) = running {
        pill(k, format!("task-last-{id}"), Tone::Blue, tr!("tasks_ui.running_percent", percent = run.progress.percent), 148.0)
    } else if s.tasks.sched.background_task() == Some(id.as_str()) {
        // A run with no window says which task it runs, not how far it got.
        pill(k, format!("task-last-{id}"), Tone::Blue, t!("tasks_ui.running").into(), 148.0)
    } else if !task.enabled {
        pill(k, format!("task-last-{id}"), Tone::Grey, t!("tasks_ui.off").into(), 148.0)
    } else if let Some(r) = task.history.last() {
        let (tone, words) = result_look(r, true);
        pill(k, format!("task-last-{id}"), tone, words, 148.0)
    } else {
        el()
    };
    let (press, open, menu, keys) = (id.clone(), id.clone(), id.clone(), id.clone());
    row()
        .key(format!("task-{id}"))
        .role("row")
        .label(task.name.clone())
        .checked(chosen)
        .focusable(true)
        .focus_ring(2.0, -1.0, k.c.border_focus)
        .w_full()
        .h(37.0)
        .center_y()
        .fill(if chosen { k.alpha(k.c.text_accent, if k.dark { 0.20 } else { 0.11 }) } else { Color::TRANSPARENT })
        .hover(k.c.hover)
        .border_sides([0.0, 0.0, 1.0, 0.0], k.alpha(k.c.text_base, 0.06))
        .on_press(move |s: &mut State| s.tasks.selected = Some(press.clone()))
        .on_double_press(move |s: &mut State| open_edit(s, &open))
        .on_secondary_press(move |s: &mut State, at: rune::PointerPress, _: &mut Tx| {
            s.tasks.selected = Some(menu.clone());
            s.tasks.menu = Some((menu.clone(), at));
        })
        .on_key(move |s: &mut State, ev: &KeyEvent, _: &mut Tx| match ev.key {
            rune::Key::Enter => {
                open_edit(s, &keys);
                true
            }
            rune::Key::Delete => {
                ask_delete(s, &keys);
                true
            }
            _ => false,
        })
        .child(cell(0).child(switch))
        .child(cell(1).child(text(task.name.clone()).font(k.ty.text_small_medium).color(ink).truncate().help_when_truncated(task.name.clone()).shrink().min_w(0.0)))
        .child(cell(2).child(icon(op_icon(task.op), 15.0).color(k.c.icon_muted)).child(small(op_label(task.op).into(), ink)))
        .child(cell(3).child(small(route(s, task), ink)))
        .child(cell(4).child(small(summary(task), ink)))
        .child(cell(5).child(small(next_short(task, at), ink)))
        .child(cell(6).child(last))
}

/// A status pill: a capsule of its tone, its words in the tone's ink, as wide as `w`.
fn pill(k: &Kit, key: String, tone: Tone, words: String, w: f32) -> El {
    let (_, fill, ink) = ui::tone(k, tone);
    row()
        .key(key)
        .w(w)
        .h(20.0)
        .px(8.0)
        .center()
        .radius(10.0)
        .fill(fill)
        .child(text(words.clone()).font(TextStyle { weight: 500.0, ..k.ty.caption() }).color(ink).truncate().help_when_truncated(words).shrink().min_w(0.0))
}

/// A row's right-click menu: Editar, Executar agora (Parar while it runs), Duplicar, Excluir.
fn task_context(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let anchor = el().key("task-menu-anchor").size(0.0, 0.0);
    let Some((id, at)) = s.tasks.menu.clone() else { return anchor };
    let item = |label: &str, glyph: &'static Icon, f: fn(&mut State, &str)| {
        let id = id.clone();
        MenuItem::new(label).icon(glyph).on_select_tx(move |s: &mut State, _: &mut Tx| {
            s.tasks.menu = None;
            f(s, &id);
        })
    };
    // Parar stays for a run with no window, the rest read only: it asks that run to stop.
    let background = s.tasks.sched.background_task() == Some(id.as_str());
    let running = background || s.tasks.sched.running.as_ref().is_some_and(|r| r.id == id);
    let run = if running { item(t!("tasks_ui.stop"), &SQUARE, ask_stop) } else { item(t!("tasks_ui.run_now"), &PLAY, ask_run) };
    let read_only = s.tasks.read_only();
    ui::spaced(context_menu("task-menu", anchor, Some(at)))
        .min_width(200.0)
        .item(item(t!("tasks_ui.edit"), &icons::M_RENAME, open_edit).disabled(read_only))
        .item(run.disabled(read_only && !background))
        .item(item(t!("tasks_ui.duplicate"), &icons::M_COPY, duplicate).disabled(read_only))
        .separator()
        .item(item(t!("common.delete"), &icons::M_DELETE, ask_delete).disabled(read_only))
        .on_close(|s: &mut State| s.tasks.menu = None)
        .build(&ui::menu_kit(k), layer)
}

// ---------------------------------------------------------------------------------------------
// What the tab does

/// A new task's id, unlike any in `file`.
fn new_id(file: &TasksFile) -> String {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let mut id = format!("task-{ms}");
    let mut n = 1;
    while file.tasks.iter().any(|t| t.id == id) {
        n += 1;
        id = format!("task-{ms}-{n}");
    }
    id
}

/// Turns task `id` on or off; whether it was there.
fn flip(file: &mut TasksFile, id: &str) -> bool {
    let Some(task) = file.tasks.iter_mut().find(|t| t.id == id) else { return false };
    task.enabled = !task.enabled;
    true
}

fn toggle_enabled(s: &mut State, id: &str) {
    s.tasks.selected = Some(id.to_string());
    if !s.tasks.read_only() && flip(&mut s.tasks.file, id) {
        // Turned off while it waited its turn: it doesn't run when the turn comes.
        if s.tasks.file.tasks.iter().any(|t| t.id == id && !t.enabled) {
            s.tasks.sched.unqueue(id);
        }
        s.tasks.save();
    }
}

/// A copy of task `id` after it, named as a copy, with no runs; its id.
fn copy_task(file: &mut TasksFile, id: &str) -> Option<String> {
    let at = file.tasks.iter().position(|t| t.id == id)?;
    let mut task = file.tasks[at].clone();
    task.id = new_id(file);
    task.name = tr!("tasks_ui.copy_of_name", name = task.name);
    task.history.clear();
    let new = task.id.clone();
    file.tasks.insert(at + 1, task);
    Some(new)
}

fn duplicate(s: &mut State, id: &str) {
    if s.tasks.read_only() {
        return;
    }
    if let Some(new) = copy_task(&mut s.tasks.file, id) {
        s.tasks.selected = Some(new);
        s.tasks.save();
    }
}

/// Excluir, or the Delete key: asks about task `id`.
fn ask_delete(s: &mut State, id: &str) {
    if !s.tasks.read_only() {
        s.tasks.deleting = Some(id.to_string());
    }
}

/// Excluir confirmed: the task goes, and the file is written.
fn delete_confirmed(s: &mut State) {
    let Some(id) = s.tasks.deleting.take() else { return };
    if s.tasks.read_only() {
        return;
    }
    let before = s.tasks.file.tasks.len();
    s.tasks.file.tasks.retain(|t| t.id != id);
    if s.tasks.selected.as_deref() == Some(id.as_str()) {
        s.tasks.selected = None;
    }
    if s.tasks.file.tasks.len() != before {
        s.tasks.save();
    }
}

/// Executar agora: asks the runner, through the inbox, as its answers will come.
fn ask_run(s: &mut State, id: &str) {
    let _ = s.outbox.send(Msg::RunTask { id: id.to_string() });
}

/// Parar: asks the runner to stop task `id`'s run (see [`tasks::stop`]).
fn ask_stop(s: &mut State, id: &str) {
    let _ = s.outbox.send(Msg::StopTask { id: id.to_string() });
}

/// F5 and Atualizar on the tab: the file as it is on disk (one that couldn't be read is read
/// again), unless a task is being edited or a scene's sample tasks are on screen.
pub fn reload(s: &mut State) {
    if s.tasks.editor.is_none() && !crate::in_scene() && (!s.tasks.sched.off || s.tasks.unreadable.is_some()) {
        s.tasks.read_file();
    }
}

// ---------------------------------------------------------------------------------------------
// The editor: opening, the changes of its fields, Salvar

pub fn open_new(s: &mut State) {
    if s.tasks.read_only() {
        return;
    }
    let at = now() + TimeDelta::hours(1);
    let start = at.date().and_time(NaiveTime::from_hms_opt(at.hour(), 0, 0).unwrap_or_default());
    let task = Task::new(new_id(&s.tasks.file), start);
    open_editor(s, task, true, Section::What);
}

pub fn open_edit(s: &mut State, id: &str) {
    if s.tasks.read_only() {
        return;
    }
    let Some(task) = s.tasks.file.tasks.iter().find(|t| t.id == id).cloned() else { return };
    s.tasks.selected = Some(task.id.clone());
    open_editor(s, task, false, Section::What);
}

fn open_editor(s: &mut State, task: Task, is_new: bool, section: Section) {
    s.tasks.fields = Fields::of(&task);
    s.tasks.editor = Some(Box::new(Editor { draft: task, is_new, section, menu: None, error: None }));
    s.tasks.menu = None;
    s.tasks.tip = None;
}

/// Cancelar, Esc, a press outside: the draft goes, and Procurar pasta with it.
fn cancel(s: &mut State) {
    s.tasks.editor = None;
    s.tasks.tip = None;
    if s.tasks.browse.is_some() {
        s.close_picker();
    }
}

/// What a task needs before it's saved: the section to show and why, when it lacks something.
fn check(task: &Task, saved: &[SavedSync]) -> Result<(), (Section, &'static str)> {
    if task.name.trim().is_empty() {
        return Err((Section::What, t!("tasks_ui.give_the_task_a_name")));
    }
    match task.op {
        Op::Sync if saved_sync(saved, task).is_none() => return Err((Section::What, t!("tasks_ui.choose_a_saved_sync"))),
        Op::Copy | Op::Move if task.source.is_none() || task.dest.is_none() => return Err((Section::What, t!("tasks_ui.choose_both_folders"))),
        _ => {}
    }
    // A week with no day on, a year with no month that has the day, an end before the first
    // start: saved, it would never run, and nothing would say why.
    if task.trigger == Trigger::At && tasks::next_run(&task.schedule, task.schedule.start - TimeDelta::minutes(1)).is_none() {
        return Err((Section::Schedule, t!("tasks_ui.this_schedule_never_runs")));
    }
    if task.log.as_deref().is_some_and(|l| l.trim().is_empty()) {
        return Err((Section::Log, t!("tasks_ui.type_where_to_save_the_log")));
    }
    // A name alone would land wherever the app was started from: at login, a system folder.
    if task.log.as_deref().is_some_and(|l| !std::path::Path::new(l.trim()).is_absolute()) {
        return Err((Section::Log, t!("tasks_ui.type_the_logs_full_path")));
    }
    Ok(())
}

/// Puts `task` in the file: in its place, keeping the runs the file has of it, or at the end.
fn commit(file: &mut TasksFile, mut task: Task) {
    match file.tasks.iter_mut().find(|t| t.id == task.id) {
        Some(old) => {
            task.history = std::mem::take(&mut old.history);
            *old = task;
        }
        None => file.tasks.push(task),
    }
}

fn save(s: &mut State) {
    if s.tasks.read_only() {
        return;
    }
    let Some(ed) = &mut s.tasks.editor else { return };
    ed.draft.name = s.tasks.fields.name.text.trim().to_string();
    if ed.draft.log.is_some() {
        ed.draft.log = Some(s.tasks.fields.log.text.trim().to_string());
    }
    if let Err((section, why)) = check(&ed.draft, &s.sync.saved) {
        ed.section = section;
        ed.error = Some(why);
        ed.menu = None;
        return;
    }
    let task = ed.draft.clone();
    if !task.enabled {
        s.tasks.sched.unqueue(&task.id);
    }
    s.tasks.selected = Some(task.id.clone());
    commit(&mut s.tasks.file, task);
    s.tasks.save();
    cancel(s);
}

/// Changes the draft, if the editor is open; a change clears why Salvar refused.
fn edit(s: &mut State, f: impl FnOnce(&mut Task)) {
    if let Some(ed) = &mut s.tasks.editor {
        f(&mut ed.draft);
        ed.error = None;
    }
}

fn set_section(s: &mut State, section: Section) {
    if let Some(ed) = &mut s.tasks.editor {
        ed.section = section;
        ed.menu = None;
    }
    s.tasks.tip = None;
}

fn toggle_menu(s: &mut State, key: &'static str) {
    if let Some(ed) = &mut s.tasks.editor {
        ed.menu = if ed.menu == Some(key) { None } else { Some(key) };
    }
}

fn close_menu(s: &mut State) {
    if let Some(ed) = &mut s.tasks.editor {
        ed.menu = None;
    }
}

fn date_value(d: NaiveDate) -> Option<DateValue> {
    DateValue::new(d.year(), d.month() as u8, d.day() as u8)
}

fn time_value(t: NaiveTime) -> Option<TimeValue> {
    TimeValue::hm(t.hour() as u8, t.minute() as u8)
}

fn naive_date(v: DateValue) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(v.year(), u32::from(v.month()), u32::from(v.day()))
}

fn naive_time(v: TimeValue) -> Option<NaiveTime> {
    NaiveTime::from_hms_opt(u32::from(v.hour()), u32::from(v.minute()), 0)
}

/// Where Data de fim starts when it's turned on: a month after the start, at the day's end.
fn default_end(start: NaiveDateTime) -> NaiveDateTime {
    (start.date() + TimeDelta::days(30)).and_time(NaiveTime::from_hms_opt(23, 59, 0).unwrap_or_default())
}

fn set_start_date(s: &mut State, v: Option<DateValue>) {
    let Some(d) = v.and_then(naive_date) else { return };
    edit(s, |t| t.schedule.start = d.and_time(t.schedule.start.time()));
}

fn set_start_time(s: &mut State, v: Option<TimeValue>) {
    let Some(time) = v.and_then(naive_time) else { return };
    edit(s, |t| t.schedule.start = t.schedule.start.date().and_time(time));
}

fn set_end_date(s: &mut State, v: Option<DateValue>) {
    let Some(d) = v.and_then(naive_date) else { return };
    edit(s, |t| {
        if let Some(end) = &mut t.schedule.end {
            *end = d.and_time(end.time());
        }
    });
}

fn set_end_time(s: &mut State, v: Option<TimeValue>) {
    let Some(time) = v.and_then(naive_time) else { return };
    edit(s, |t| {
        if let Some(end) = &mut t.schedule.end {
            *end = end.date().and_time(time);
        }
    });
}

fn set_every(s: &mut State, v: Option<f64>) {
    let Some(n) = v else { return };
    let n = n.round().clamp(1.0, 999.0) as u32;
    edit(s, |t| match &mut t.schedule.repeat {
        Repeat::Days { every } | Repeat::Weeks { every, .. } => *every = n,
        _ => {}
    });
}

fn set_month_day(s: &mut State, v: Option<f64>) {
    let Some(n) = v else { return };
    let n = n.round().clamp(1.0, 31.0) as u8;
    edit(s, |t| {
        if let Repeat::Months { day, .. } = &mut t.schedule.repeat {
            *day = MonthDay::Nth(n);
        }
    });
}

/// Repetir chose `kind`: 0 once, 1 days, 2 weeks, 3 months. The new repeat starts from the
/// start's own day.
fn set_repeat(s: &mut State, kind: u8) {
    edit(s, |t| {
        let start = t.schedule.start.date();
        t.schedule.repeat = match kind {
            0 => Repeat::Once,
            1 => Repeat::Days { every: 1 },
            2 => {
                let mut days = [false; 7];
                days[start.weekday().num_days_from_monday() as usize] = true;
                Repeat::Weeks { every: 1, days }
            }
            _ => Repeat::Months { months: [true; 12], day: MonthDay::Nth(start.day() as u8) },
        };
        if t.schedule.repeat == Repeat::Once {
            t.schedule.end = None;
        }
    });
    let day = s.tasks.editor.as_ref().map_or(1, |ed| ed.draft.schedule.start.day());
    s.tasks.fields.every.set_value(Some(1.0));
    s.tasks.fields.day.set_value(Some(f64::from(day)));
}

fn toggle_weekday(s: &mut State, i: usize) {
    edit(s, |t| {
        if let Repeat::Weeks { days, .. } = &mut t.schedule.repeat {
            days[i] = !days[i];
        }
    });
}

fn toggle_month(s: &mut State, i: usize) {
    edit(s, |t| {
        if let Repeat::Months { months, .. } = &mut t.schedule.repeat {
            months[i] = !months[i];
        }
    });
}

fn set_last_day(s: &mut State, last: bool) {
    let n = s.tasks.fields.day.value().map_or(1, |v| v.round().clamp(1.0, 31.0) as u8);
    edit(s, |t| {
        if let Repeat::Months { day, .. } = &mut t.schedule.repeat {
            *day = if last { MonthDay::Last } else { MonthDay::Nth(n) };
        }
    });
}

fn toggle_within(s: &mut State) {
    edit(s, |t| {
        t.schedule.within_day = match t.schedule.within_day {
            Some(_) => None,
            None => Some(WithinDay { every_min: 60, for_min: 600 }),
        };
    });
}

fn toggle_end(s: &mut State) {
    let mut end = None;
    edit(s, |t| {
        t.schedule.end = match t.schedule.end {
            Some(_) => None,
            None => Some(default_end(t.schedule.start)),
        };
        end = t.schedule.end;
    });
    if let Some(end) = end {
        s.tasks.fields.end_date.set_value(date_value(end.date()));
        s.tasks.fields.end_time.set_value(time_value(end.time()));
    }
}

fn toggle_log(s: &mut State) {
    let on = s.tasks.editor.as_ref().is_some_and(|ed| ed.draft.log.is_some());
    if !on && s.tasks.fields.log.text.trim().is_empty() {
        let path = openexplorer_gdrive::config_dir().join("Logs").join("Tasks-{DATE}.txt");
        s.tasks.fields.log = TextEdit::new(path.display().to_string().as_str());
    }
    let path = s.tasks.fields.log.text.clone();
    edit(s, |t| t.log = if on { None } else { Some(path) });
}

/// Where the editor keeps its tip.
fn task_tip(s: &mut State) -> Option<&mut Option<Tip>> {
    Some(&mut s.tasks.tip)
}

// ---------------------------------------------------------------------------------------------
// The editor's dialog

/// The editor and Excluir's question, over the window, when open.
pub fn dialogs(s: &State, k: &Kit, window_h: Option<f32>, layer: &mut Vec<El>) {
    if let Some(ed) = &s.tasks.editor {
        editor_dialog(s, k, ed, window_h, layer);
    }
    if let Some(id) = &s.tasks.deleting {
        let name = s.tasks.file.tasks.iter().find(|t| t.id == *id).map_or("", |t| t.name.as_str());
        let close = |s: &mut State| s.tasks.deleting = None;
        // Nothing takes a task back: Enter cancels.
        let cancel = Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(close).build(k).cursor(Cursor::Pointer).key("cancel").default_button();
        let go = ui::danger_button(k, "confirm", t!("common.delete"), delete_confirmed);
        let title = tr!("tasks_ui.delete_the_task_name", name);
        ui::small_dialog(k, "task-delete", &title, t!("tasks_ui.delete_note"), &icons::M_DELETE, k.c.danger.fg, Vec::new(), el(), vec![cancel, go], 380.0, close, layer);
    }
}

/// The editor's height: 640 points, or less in a short window.
fn editor_height(window_h: Option<f32>) -> f32 {
    window_h.map_or(640.0, |h| (h - 2.0 * 16.0).clamp(240.0, 640.0))
}

fn editor_dialog(s: &State, k: &Kit, ed: &Editor, window_h: Option<f32>, layer: &mut Vec<El>) {
    let f = &s.tasks.fields;
    let mut menus: Vec<El> = Vec::new();
    let name = f.name.text.trim();
    let title = if name.is_empty() { t!("tasks_ui.new_task").to_string() } else { name.to_string() };

    let item = |section: Section| {
        let on = ed.section == section;
        ui::opt_nav_item(k, format!("task-sec-{section:?}"), section.label(), Some(section.icon()), on)
            .role("tab")
            .label(section.label())
            .checked(on)
            .focusable(true)
            .focus_ring(2.0, 1.0, k.c.border_focus)
            .on_press_tx(move |s: &mut State, tx: &mut Tx| {
                tx.instant();
                set_section(s, section);
            })
    };
    let nav = col()
        .key("task-sidebar")
        .w(220.0)
        .h_full()
        .px(6.0)
        .pt(16.0)
        .pb(8.0)
        .gap(2.0)
        .fill(ui::opt_nav_fill(k))
        .border_sides([0.0, 1.0, 0.0, 0.0], ui::opt_line(k))
        .child(row().w_full().px(10.0).pb(10.0).child(text(title.clone()).font(k.ty.text_small_medium).color(k.c.text_base).truncate().help_when_truncated(title.clone()).shrink().min_w(0.0)))
        .child(item(Section::What))
        .child(item(Section::Schedule))
        .child(item(Section::Log))
        .child(row().w_full().px(10.0).py(8.0).child(el().w_full().h(1.0).fill(ui::opt_line(k))))
        .child(item(Section::Status));

    let page = match ed.section {
        Section::What => what_page(s, k, ed, &mut menus),
        Section::Schedule => schedule_page(s, k, ed, &mut menus),
        Section::Log => log_page(s, k, ed, &mut menus),
        Section::Status => status_page(s, k, ed),
    };
    let scroll = col().key("task-page-scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(col().w_full().px(28.0).pt(28.0).pb(28.0).child(page));
    let main = crate::scrollbars::v_bar(k, "task-page-scroll", scroll).w_full().grow(1.0).min_h(0.0);

    let mut lead = row().gap(12.0).center_y().min_w(0.0);
    if ed.section == Section::Status {
        let id = ed.draft.id.clone();
        lead = lead.child(
            Button::new(t!("tasks_ui.run_now"))
                .icon(&PLAY)
                .variant(ButtonVariant::Neutral)
                .disabled(ed.is_new || s.tasks.read_only())
                .on_press(move |s: &mut State| ask_run(s, &id))
                .build(k)
                .key("task-run"),
        );
    }
    if let Some(why) = ed.error {
        lead = lead.child(text(why).font(k.ty.text_small).color(k.c.danger.fg).truncate().help_when_truncated(why).shrink().min_w(0.0));
    }
    let foot = row()
        .key("task-foot")
        .w_full()
        .h(50.0)
        .px(16.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak)
        .child(row().grow(1.0).w(0.0).min_w(0.0).child(lead))
        .child(Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(cancel).build(k).cursor(Cursor::Pointer).key("task-cancel"))
        .child(Button::new(t!("common.save")).variant(ButtonVariant::Submit).disabled(s.tasks.read_only()).on_press(save).build(k).cursor(Cursor::Pointer).key("task-save").default_button());
    let right = ui::opt_page_fill(k, col().key("task-right").grow(1.0).w(0.0).h_full().min_w(0.0).child(main).child(foot));

    let mut body = row().key("task-split").w_full().h(editor_height(window_h)).child(nav).child(right);
    // With a menu open, a press elsewhere in the dialog closes it and does nothing more.
    if ed.menu.is_some() {
        body = body.child(rune_kit::scrim("task-menu-scrim", close_menu));
    }
    ui::bare_modal(
        k,
        "task-editor",
        &title,
        880.0,
        body,
        |s: &mut State| match &mut s.tasks.editor {
            Some(ed) if ed.menu.is_some() => ed.menu = None,
            _ => cancel(s),
        },
        layer,
    );
    layer.extend(menus);
}

/// A dropdown of the editor, one open at a time by its key.
fn dropdown(k: &Kit, ed: &Editor, key: &'static str, title: &str, width: f32, choices: Vec<OptChoice>, menus: &mut Vec<El>) -> El {
    ui::Dropdown::new(key, title, ed.menu == Some(key), choices, move |s| toggle_menu(s, key), close_menu).width(width).build(k, menus)
}

/// A small word between two fields: "at", "for".
fn between(k: &Kit, words: &str) -> El {
    text(words.to_string()).font(k.ty.text_small).color(k.c.text_muted)
}

/// A row of a card under a switch row, holding what the switch turned on.
fn under(key: &'static str, child: El) -> El {
    row().key(key).w_full().px(16.0).pb(13.0).gap(8.0).center_y().child(child)
}

// O que fazer

fn what_page(s: &State, k: &Kit, ed: &Editor, menus: &mut Vec<El>) -> El {
    let d = &ed.draft;
    let f = &s.tasks.fields;
    let named = !(ed.error == Some(t!("tasks_ui.give_the_task_a_name")) && f.name.text.trim().is_empty());
    let name = rules_ui::field_box(k, t!("common.name"), t!("tasks_ui.name_placeholder"), None, !named, &f.name, |s: &mut State| &mut s.tasks.fields.name, None);
    let ops = [Op::Copy, Op::Move, Op::Sync]
        .into_iter()
        .map(|op| OptChoice::new(format!("task-op-{op:?}"), op_label(op), d.op == op, move |s: &mut State, _: &mut Tx| edit(s, |t| t.op = op)))
        .collect();
    let op = dropdown(k, ed, "task-op", t!("tasks_ui.operation"), 150.0, ops, menus);
    let card = ui::opt_card(k, "task-what-card")
        .child(ui::acct_line(k, "task-name", t!("common.name"), name))
        .child(ui::opt_divider(k))
        .child(ui::acct_line(k, "task-op-line", t!("tasks_ui.operation"), op))
        .child(ui::opt_divider(k))
        .child(ui::opt_switch_row(k, "task-enabled", t!("tasks_ui.enabled"), t!("tasks_ui.enabled_desc"), None, d.enabled, |s: &mut State| edit(s, |t| t.enabled = !t.enabled)));

    let mut page = ui::opt_page_about(k, "task-page-what", Section::What.label(), &describe(&s.sync.saved, d)).child(card);
    if d.op == Op::Sync {
        let mut list = ui::opt_card(k, "task-syncs");
        if s.sync.saved.is_empty() {
            list = list.child(row().w_full().px(16.0).py(13.0).child(text(t!("tasks_ui.no_saved_syncs_yet")).font(k.ty.text_small).color(k.c.text_muted).wrap().w_full().min_w(0.0)));
        }
        for (i, sv) in s.sync.saved.iter().enumerate() {
            if i > 0 {
                list = list.child(ui::opt_divider(k));
            }
            let on = d.saved_sync.as_deref() == Some(sv.id.as_str());
            let id = sv.id.clone();
            list = list.child(
                row()
                    .key(format!("task-sync-{}", sv.id))
                    .role("option")
                    .label(sv.name.clone())
                    .checked(on)
                    .focusable(true)
                    .focus_ring(2.0, -1.0, k.c.border_focus)
                    .w_full()
                    .px(16.0)
                    .py(10.0)
                    .gap(12.0)
                    .center_y()
                    .hover(k.alpha(k.c.text_base, 0.025))
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State| {
                        let id = id.clone();
                        edit(s, |t| t.saved_sync = Some(id));
                    })
                    .child(icon(&icons::TAB_SYNC, 15.0).color(k.c.icon_muted))
                    .child(ui::opt_words(k, ui::opt_row_title(k, &sv.name), sv.options.mode.label()))
                    .child(icon(k.glyph.check_small, 15.0).color(k.c.text_accent).opacity(if on { 1.0 } else { 0.0 })),
            );
        }
        page = page.child(ui::opt_group(k, Some(t!("tasks_ui.saved_sync")), list, None));
    } else {
        let card = ui::opt_card(k, "task-folders")
            .child(ui::acct_line(k, "task-source", t!("tasks_ui.source"), loc_box(s, k, ed, End::Source, menus)))
            .child(ui::opt_divider(k))
            .child(ui::acct_line(k, "task-dest", t!("tasks_ui.destination"), loc_box(s, k, ed, End::Dest, menus)))
            .child(ui::opt_divider(k))
            .child(ui::opt_switch_row(k, "task-replace", t!("tasks_ui.replace_existing"), t!("tasks_ui.replace_existing_desc"), None, d.replace, |s: &mut State| edit(s, |t| t.replace = !t.replace)));
        page = page.child(ui::opt_group(k, Some(t!("common.folders")), card, Some(t!("tasks_ui.with_sync_note"))));
    }
    page
}

/// The icon of a place: Windows' for a disk or one of the user's folders, the service's for an
/// account or a server, as the Sync tab shows its sides.
fn loc_icon(s: &State, k: &Kit, loc: Option<&SyncLocation>) -> El {
    match loc {
        Some(SyncLocation::Local(path)) => {
            let node = crate::tree::node_of(s, &Location::Local(path.clone()));
            ui::shell_icon(s, node.as_ref().and_then(|n| n.icon.as_ref()), node.as_ref().map_or(&icons::FOLDER, |n| n.fallback), 15.0)
        }
        Some(SyncLocation::Drive { .. }) => icon(&icons::PROVIDER_GDRIVE, 15.0),
        Some(SyncLocation::Server { server_id, .. }) => {
            let server = s.servers.list.iter().find(|sv| sv.id == *server_id);
            icon(server.map_or(&icons::GLOBE, |sv| crate::servers::Provider::of_server(sv).icon()), 15.0)
        }
        None => icon(&icons::FOLDER, 15.0).color(k.c.icon_muted),
    }
}

/// A task's folder: a box with the place, which opens where to browse from, as the Sync tab's
/// Procurar does.
fn loc_box(s: &State, k: &Kit, ed: &Editor, end: End, menus: &mut Vec<El>) -> El {
    let (anchor, loc): (&'static str, Option<&SyncLocation>) = match end {
        End::Source => ("task-browse-source", ed.draft.source.as_ref()),
        End::Dest => ("task-browse-dest", ed.draft.dest.as_ref()),
    };
    let missing = loc.is_none() && ed.error == Some(t!("tasks_ui.choose_both_folders"));
    let label = loc.map_or_else(|| t!("tasks_ui.choose_a_folder").to_string(), SyncLocation::display_label);
    if ed.menu == Some(anchor) {
        let entry = |key: String, label: &str, glyph: El, go: Box<dyn Fn(&mut State)>| {
            row()
                .key(key)
                .role("menuitem")
                .label(label.to_string())
                .w_full()
                .h(30.0)
                .px(10.0)
                .gap(8.0)
                .center_y()
                .radius(7.0)
                .hover(k.alpha(k.c.text_base, 0.05))
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State| go(s))
                .child(glyph)
                .child(text(label.to_string()).font(k.ty.text_small).color(k.c.text_base).truncate().help_when_truncated(label.to_string()).min_w(0.0).shrink())
        };
        let mut menu = col().key(format!("{anchor}-menu")).min_w(260.0).max_w(420.0).padding(4.0).gap(2.0);
        for (i, (label, key, fallback, at)) in sync::browse_starts(s).into_iter().enumerate() {
            menu = menu.child(entry(format!("{anchor}-start-{i}"), &label, ui::shell_icon(s, key.as_ref(), fallback, 16.0), Box::new(move |s: &mut State| open_browse(s, end, at.clone()))));
        }
        menu = menu
            .child(el().w_full().h(1.0).my(3.0).fill(k.alpha(k.c.text_base, 0.08)))
            .child(entry(format!("{anchor}-left"), t!("sync_ui.use_left_pane"), icon(&icons::OPEN_LEFT_PANE, 16.0).color(k.c.icon_muted), Box::new(move |s: &mut State| use_pane(s, end, 0))))
            .child(entry(format!("{anchor}-right"), t!("sync_ui.use_right_pane"), icon(&icons::OPEN_RIGHT_PANE, 16.0).color(k.c.icon_muted), Box::new(move |s: &mut State| use_pane(s, end, 1))));
        menus.push(popover::anchored(k, ui::popup_surface(k, menu), anchor, Placement::BottomEnd, 4.0));
    }
    let (fill, border) = rules_ui::field_colors(k, missing);
    row()
        .key(anchor)
        .role("button")
        .label(label.clone())
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .w_full()
        .h(30.0)
        .pl(10.0)
        .pr(4.0)
        .gap(8.0)
        .center_y()
        .radius(k.radius.sm)
        .fill(fill)
        .border(1.0, border)
        .instant_changes()
        .transition_motion(Anim::INSTANT, Anim::INSTANT)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| toggle_menu(s, anchor))
        .child(loc_icon(s, k, loc))
        .child(text(label.clone()).font(k.ty.text_small).color(if loc.is_some() { k.c.text_base } else { k.c.text_faint }).truncate().help_when_truncated(label).grow(1.0).w(0.0).min_w(0.0))
        .child(row().size(24.0, 24.0).center().child(icon(&icons::M_SHOW_IN_FOLDER, 15.0).color(k.c.icon_muted)))
}

fn set_end(s: &mut State, end: End, loc: SyncLocation) {
    edit(s, |t| match end {
        End::Source => t.source = Some(loc),
        End::Dest => t.dest = Some(loc),
    });
}

/// Usar a pasta do painel esquerdo / direito.
fn use_pane(s: &mut State, end: End, pane: usize) {
    close_menu(s);
    if s.tabs[pane].is_picker() {
        s.status = t!("sync.that_pane_doesnt_have_an").into();
        return;
    }
    match SyncLocation::from_location(&s.panes[pane].loc) {
        Some(loc) => set_end(s, end, loc),
        None => s.status = t!("tasks_ui.this_place_cant_be_used").into(),
    }
}

/// Opens Procurar pasta at `loc` for one of the task's folders.
fn open_browse(s: &mut State, end: End, loc: Location) {
    close_menu(s);
    // The window is the task's now, not a pair's of Sincronizar.
    s.sync.browse = None;
    s.tasks.browse = Some(Browse { end, error: None });
    s.open_picker(loc);
}

/// Selecionar esta pasta for a task: the folder chosen becomes its source or destination, and
/// the window closes; a place that can't be one says so.
fn browse_confirm(s: &mut State) {
    let Some(b) = &s.tasks.browse else { return };
    let end = b.end;
    let at = sync::browse_chosen(s);
    match SyncLocation::from_location(&at).filter(|l| l.reachable(s)) {
        Some(loc) if s.tasks.editor.is_some() => {
            set_end(s, end, loc);
            s.close_picker();
        }
        _ => {
            if let Some(b) = &mut s.tasks.browse {
                b.error = Some((at, t!("tasks_ui.this_place_cant_be_used").into()));
            }
            s.notify_picker();
        }
    }
}

/// The title of Procurar pasta's window while it chooses a task's folder.
pub fn picker_title(s: &State) -> &'static str {
    match s.tasks.browse.as_ref().map(|b| b.end) {
        Some(End::Dest) => t!("tasks_ui.select_the_destination_folder"),
        _ => t!("tasks_ui.select_the_source_folder"),
    }
}

/// Procurar pasta's window while it chooses a task's folder: the Sync tab's window (a pane of the
/// explorer, its menus and dialogs), with the task's folder under it.
pub fn picker_window_view(s: &State, cx: &mut rune::Cx<State>) -> El {
    let Some(b) = s.tasks.browse.as_ref().filter(|_| !s.is_placeholder) else { return el() };
    let hover = ui::hover_motion(s);
    let k = ui::window_kit(s, cx, hover);
    cx.caption_color(k.c.text_base);
    let title = row().gap(8.0).center_y().child(icon(&TAB_ICON, 15.0).color(k.c.text_accent)).child(text(picker_title(s)).font(k.ty.text_small).color(k.c.text_base));
    let titlebar = rune_kit::WindowTitlebar::from_insets(cx.chrome_insets()).key("picker-titlebar").leading_padding(12.0).fill(k.c.page).leading(title).build(&k);

    let mut layer = Vec::new();
    let menu = ui::context(s, &k, true, &mut layer);
    let tree_menu = ui::tree_context(s, &k, true, &mut layer);
    let address_menu = ui::address_context(s, &k, true, &mut layer);
    let address_field_menu = ui::address_field_context(s, &k, true, &mut layer);
    if s.dialog_in_picker {
        let window_h = cx.layout_with("picker-window", |r| r[3]);
        ui::dialog(s, &k, window_h, false, &mut layer);
    }
    let pane = ui::pane(s, &k, crate::layout::PICKER_PANE, false, &mut layer);
    ui::notice_toast(s, &k, &mut layer);

    let chosen = sync::browse_chosen(s);
    let place = SyncLocation::from_location(&chosen).filter(|l| l.reachable(s));
    let label = place.as_ref().map_or_else(|| crate::address::text(&chosen), SyncLocation::display_label);
    let error = b.error.as_ref().filter(|(at, _)| *at == chosen).map(|(_, why)| why.clone());
    let failed = error.is_some();
    let note = error.or_else(|| place.is_none().then(|| t!("tasks_ui.this_place_cant_be_used").to_string()));
    let mut what = col().key("picker-chosen").grow(1.0).min_w(0.0).gap(2.0).child(
        row()
            .gap(8.0)
            .center_y()
            .min_w(0.0)
            .child(text(t!("sync_ui.folder")).font(k.ty.text_small).color(k.c.text_muted))
            .child(loc_icon(s, &k, place.as_ref()))
            .child(text(label.clone()).font(k.ty.text_small_medium).color(k.c.text_base).truncate().help_when_truncated(label).min_w(0.0).shrink()),
    );
    if let Some(note) = note {
        what = what.child(text(note.clone()).font(k.ty.caption()).color(if failed { k.c.danger.fg } else { k.c.text_muted }).truncate().help_when_truncated(note).min_w(0.0));
    }
    let footer = row()
        .key("picker-footer")
        .w_full()
        .px(14.0)
        .py(10.0)
        .gap(8.0)
        .center_y()
        .child(what)
        .child(Button::new(t!("sync_ui.select_this_folder")).variant(ButtonVariant::Submit).disabled(place.is_none()).on_press(browse_confirm).build(&k).key("picker-select"))
        .child(Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(|s: &mut State| s.close_picker()).build(&k).key("picker-cancel"));

    let root = col()
        .key("picker-window")
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(titlebar)
        .child(row().key("picker-body").w_full().grow(1.0).min_h(0.0).px(8.0).pt(2.0).child(pane))
        .child(footer)
        .child(menu)
        .child(tree_menu)
        .child(address_menu)
        .child(address_field_menu)
        .hover_motion_within(hover, hover);
    ui::window_root(root, layer, k.c.page)
}

// Agenda

/// A day or month that turns on and off: blue with white words when on.
fn chip(k: &Kit, key: String, label: &'static str, on: bool, w: f32, press: impl Fn(&mut State) + 'static) -> El {
    let (fill, border) = if on {
        (k.c.text_accent, k.c.text_accent)
    } else {
        (if k.dark { k.alpha(k.c.text_base, 0.06) } else { k.c.bg_base }, k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.12 }))
    };
    row()
        .key(key)
        .role("checkbox")
        .label(label)
        .checked(on)
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .w(w)
        .h(26.0)
        .center()
        .radius(7.0)
        .fill(fill)
        .border(1.0, border)
        .instant_changes()
        .transition_motion(Anim::INSTANT, Anim::INSTANT)
        .hover_fill(if on { k.alpha(k.c.text_accent, 0.88) } else { k.alpha(k.c.text_base, if k.dark { 0.09 } else { 0.05 }) })
        .cursor(Cursor::Pointer)
        .on_press(press)
        .child(text(label).font(if on { k.ty.text_xsmall_medium } else { k.ty.text_xsmall }).color(if on { Color::WHITE } else { k.c.text_base }))
}

fn date_field(state: &DateFieldState, key: &'static str, label: &str, lens: fn(&mut State) -> &mut DateFieldState, change: fn(&mut State, Option<DateValue>), k: &Kit, menus: &mut Vec<El>) -> El {
    let today = date_value(now().date());
    let mut field = DateField::new(state).key(key).label(label).date_order(DateOrder::Dmy).first_day_of_week(Weekday::Monday).allow_empty(false).width(Some(140.0)).on_edit(lens).on_change(change);
    if let Some(today) = today {
        field = field.today(today);
    }
    field.build(k, menus)
}

fn time_field(state: &TimeFieldState, key: &'static str, label: &str, lens: fn(&mut State) -> &mut TimeFieldState, change: fn(&mut State, Option<TimeValue>), k: &Kit) -> El {
    TimeField::new(state).key(key).label(label).hour_12(false).allow_empty(false).width(Some(84.0)).on_edit(lens).on_change(change).build(k)
}

fn schedule_page(s: &State, k: &Kit, ed: &Editor, menus: &mut Vec<El>) -> El {
    let d = &ed.draft;
    let f = &s.tasks.fields;
    let sched = &d.schedule;
    let at = now();

    let mut about = vec![tr!("tasks_ui.sentence", words = summary(d))];
    if let Some(end) = sched.end.filter(|_| d.trigger == Trigger::At) {
        about.push(tr!("tasks_ui.ends_on", date = dmy(end.date())));
    }
    if d.enabled && d.trigger == Trigger::At {
        about.push(match tasks::next_run(sched, at) {
            Some(t) => tr!("tasks_ui.next_when", when = when_in_sentence(t, at.date())),
            None => t!("tasks_ui.no_run_left_sentence").into(),
        });
    }

    let triggers = [(Trigger::At, t!("tasks_ui.at_a_time")), (Trigger::Login, t!("tasks_ui.at_sign_in"))]
        .into_iter()
        .map(|(tr, name)| OptChoice::new(format!("task-trigger-{tr:?}"), name, d.trigger == tr, move |s: &mut State, _: &mut Tx| edit(s, |t| t.trigger = tr)))
        .collect();
    let start = dropdown(k, ed, "task-trigger", t!("tasks_ui.start"), 190.0, triggers, menus);
    let mut card = ui::opt_card(k, "task-when").child(ui::acct_line(k, "task-start", t!("tasks_ui.start"), start));
    if d.trigger == Trigger::Login {
        card = card.child(ui::opt_divider(k)).child(row().w_full().px(16.0).py(12.0).child(text(if crate::tasks_os::registers() && crate::tasks_os::sign_in_refused() != Some(true) { t!("tasks_ui.at_sign_in_desc") } else { t!("tasks_ui.runs_once_each_time_open") }).font(k.ty.text_xsmall).color(k.c.text_muted).wrap().w_full().min_w(0.0)));
        return ui::opt_page_about(k, "task-page-schedule", Section::Schedule.label(), &about.join(" ")).child(ui::opt_group(k, Some(t!("tasks_ui.when")), card, None));
    }

    let kind = match sched.repeat {
        Repeat::Once => 0,
        Repeat::Days { .. } => 1,
        Repeat::Weeks { .. } => 2,
        Repeat::Months { .. } => 3,
    };
    let repeats = [t!("tasks_ui.once"), t!("tasks_ui.daily"), t!("tasks_ui.weekly"), t!("tasks_ui.monthly")]
        .into_iter()
        .zip(0u8..)
        .map(|(name, i)| OptChoice::new(format!("task-repeat-{i}"), name, kind == i, move |s: &mut State, _: &mut Tx| set_repeat(s, i)))
        .collect();
    let repeat = dropdown(k, ed, "task-repeat", t!("tasks_ui.repeat"), 190.0, repeats, menus);
    let when = row()
        .gap(8.0)
        .center_y()
        .child(date_field(&f.start_date, "task-start-date", t!("tasks_ui.starts_on"), |s| &mut s.tasks.fields.start_date, set_start_date, k, menus))
        .child(between(k, t!("tasks_ui.at")))
        .child(time_field(&f.start_time, "task-start-time", t!("tasks_ui.time"), |s| &mut s.tasks.fields.start_time, set_start_time, k));
    card = card
        .child(ui::opt_divider(k))
        .child(ui::acct_line(k, "task-repeat-line", t!("tasks_ui.repeat"), repeat))
        .child(ui::opt_divider(k))
        .child(ui::acct_line(k, "task-starts", if kind == 0 { t!("tasks_ui.on_date") } else { t!("tasks_ui.starts_on") }, when));

    let every_field = |unit: String| {
        let field = NumberField::new(&f.every)
            .label(t!("tasks_ui.every"))
            .integer()
            .range(1.0..=999.0)
            .step(1.0)
            .allow_empty(false)
            .stepper(true)
            .width(Some(104.0))
            .on_edit(|s: &mut State| &mut s.tasks.fields.every)
            .on_change(set_every)
            .build(k)
            .key("task-every");
        row().gap(8.0).center_y().child(field).child(between(k, &unit))
    };
    match sched.repeat {
        Repeat::Days { every } => {
            card = card.child(ui::opt_divider(k)).child(ui::acct_line(k, "task-every-line", t!("tasks_ui.every"), every_field(tn!("tasks_ui.days_unit", every.max(1)))));
        }
        Repeat::Weeks { every, days } => {
            let mut chips = row().gap(6.0).center_y();
            for (i, key) in WEEKDAYS.iter().enumerate() {
                chips = chips.child(chip(k, format!("task-day-{i}"), openexplorer_i18n::text(*key), days[i], 40.0, move |s: &mut State| toggle_weekday(s, i)));
            }
            card = card
                .child(ui::opt_divider(k))
                .child(ui::acct_line(k, "task-every-line", t!("tasks_ui.every"), every_field(tn!("tasks_ui.weeks_unit", every.max(1)))))
                .child(ui::opt_divider(k))
                .child(ui::acct_line(k, "task-days", t!("tasks_ui.on_days"), chips));
        }
        Repeat::Months { months, day } => {
            let mut grid = col().gap(6.0);
            for half in 0..2 {
                let mut line = row().gap(6.0);
                for i in half * 6..half * 6 + 6 {
                    line = line.child(chip(k, format!("task-month-{i}"), openexplorer_i18n::text(MONTHS[i]), months[i], 48.0, move |s: &mut State| toggle_month(s, i)));
                }
                grid = grid.child(line);
            }
            let last = day == MonthDay::Last;
            let kinds = vec![
                OptChoice::new("task-day-nth".into(), t!("tasks_ui.day_of_the_month"), !last, |s: &mut State, _: &mut Tx| set_last_day(s, false)),
                OptChoice::new("task-day-last".into(), t!("tasks_ui.last_day"), last, |s: &mut State, _: &mut Tx| set_last_day(s, true)),
            ];
            let mut on_day = row().gap(8.0).center_y().child(dropdown(k, ed, "task-day-kind", t!("tasks_ui.on_day"), 160.0, kinds, menus));
            if !last {
                on_day = on_day.child(
                    NumberField::new(&f.day)
                        .label(t!("tasks_ui.on_day"))
                        .integer()
                        .range(1.0..=31.0)
                        .step(1.0)
                        .allow_empty(false)
                        .stepper(true)
                        .width(Some(96.0))
                        .on_edit(|s: &mut State| &mut s.tasks.fields.day)
                        .on_change(set_month_day)
                        .build(k)
                        .key("task-day"),
                );
            }
            card = card
                .child(ui::opt_divider(k))
                .child(ui::acct_line(k, "task-months", t!("tasks_ui.in_months"), grid))
                .child(ui::opt_divider(k))
                .child(ui::acct_line(k, "task-on-day", t!("tasks_ui.on_day"), on_day));
        }
        Repeat::Once => {}
    }

    // Mais opções: each switch shows its fields under it, in the same card.
    let within = sched.within_day;
    let mut more = ui::opt_card(k, "task-more").child(ui::opt_switch_row(k, "task-within", t!("tasks_ui.repeat_during_the_day"), t!("tasks_ui.repeat_during_the_day_desc"), None, within.is_some(), toggle_within));
    if let Some(w) = within {
        let every = EVERY
            .iter()
            .map(|&(m, name)| OptChoice::new(format!("task-within-every-{m}"), openexplorer_i18n::text(name), w.every_min == m, move |s: &mut State, _: &mut Tx| edit(s, |t| t.schedule.within_day = t.schedule.within_day.map(|w| WithinDay { every_min: m, ..w }))))
            .collect();
        let span = SPAN
            .iter()
            .map(|&(m, name)| OptChoice::new(format!("task-within-for-{m}"), openexplorer_i18n::text(name), w.for_min == m, move |s: &mut State, _: &mut Tx| edit(s, |t| t.schedule.within_day = t.schedule.within_day.map(|w| WithinDay { for_min: m, ..w }))))
            .collect();
        more = more.child(under(
            "task-within-fields",
            row()
                .gap(8.0)
                .center_y()
                .child(between(k, t!("tasks_ui.every")))
                .child(dropdown(k, ed, "task-within-every", t!("tasks_ui.every"), 130.0, every, menus))
                .child(between(k, t!("tasks_ui.for")))
                .child(dropdown(k, ed, "task-within-for", t!("tasks_ui.for"), 130.0, span, menus)),
        ));
    }
    if kind != 0 {
        more = more.child(ui::opt_divider(k)).child(ui::opt_switch_row(k, "task-end", t!("tasks_ui.end_date"), t!("tasks_ui.end_date_desc"), None, sched.end.is_some(), toggle_end));
        if sched.end.is_some() {
            more = more.child(under(
                "task-end-fields",
                row()
                    .gap(8.0)
                    .center_y()
                    .child(date_field(&f.end_date, "task-end-date", t!("tasks_ui.end_date"), |s| &mut s.tasks.fields.end_date, set_end_date, k, menus))
                    .child(between(k, t!("tasks_ui.at")))
                    .child(time_field(&f.end_time, "task-end-time", t!("tasks_ui.end_time"), |s| &mut s.tasks.fields.end_time, set_end_time, k)),
            ));
        }
    }

    ui::opt_page_about(k, "task-page-schedule", Section::Schedule.label(), &about.join(" "))
        .child(ui::opt_group(k, Some(t!("tasks_ui.when")), card, None))
        .child(ui::opt_group(k, Some(t!("tasks_ui.more_options")), more, None))
}

// Registro

fn log_page(s: &State, k: &Kit, ed: &Editor, menus: &mut Vec<El>) -> El {
    let on = ed.draft.log.is_some();
    let mut card = ui::opt_card(k, "task-log-card").child(ui::opt_switch_row(k, "task-log-on", t!("tasks_ui.save_a_log_file"), "", None, on, toggle_log));
    if on {
        let invalid = ed.error == Some(t!("tasks_ui.type_where_to_save_the_log"));
        let path = rules_ui::field_box(k, t!("tasks_ui.file"), t!("tasks_ui.log_placeholder"), None, invalid, &s.tasks.fields.log, |s: &mut State| &mut s.tasks.fields.log, None);
        let example = format!("Tasks-{}.txt", now().date().format("%Y-%m-%d"));
        let body = tips::Body::new(t!("tasks_ui.one_file_a_day")).about(tr!("tasks_ui.one_file_a_day_about", date = "{DATE}", example));
        let tip = tips::tip(k, s.tasks.tip.as_ref(), task_tip, "task-log-date", body, menus);
        card = card.child(ui::opt_divider(k)).child(ui::acct_line(k, "task-log-file", t!("tasks_ui.file"), row().w_full().gap(8.0).center_y().child(row().grow(1.0).w(0.0).min_w(0.0).child(path)).child(tip)));
    }
    ui::opt_page_about(k, "task-page-log", Section::Log.label(), t!("tasks_ui.log_about")).child(card)
}

// Estado

fn status_page(s: &State, k: &Kit, ed: &Editor) -> El {
    let d = &ed.draft;
    // The runs as the file has them now: one may have ended since the editor opened.
    let history = s.tasks.file.tasks.iter().find(|t| t.id == d.id).map_or(&d.history, |t| &t.history);
    let at = now();
    let line = |key: &'static str, label: &str, value: El| {
        row()
            .key(key)
            .w_full()
            .px(16.0)
            .py(11.0)
            .gap(12.0)
            .center_y()
            .child(text(label.to_string()).font(k.ty.text_small).color(k.c.text_muted).w(150.0).shrink().min_w(0.0))
            .child(row().grow(1.0).w(0.0).min_w(0.0).gap(8.0).center_y().child(value))
    };
    let words = |said: String| text(said.clone()).font(k.ty.text_small).color(k.c.text_base).truncate().help_when_truncated(said).grow(1.0).w(0.0).min_w(0.0);
    let mut card = ui::opt_card(k, "task-state").child(line("task-state-next", t!("tasks_ui.next_run"), words(next_long(d, at))));
    match history.last() {
        Some(last) => {
            let when = started(last).map_or_else(String::new, |t| when_short(t, at.date()));
            let (tone, said) = result_look(last, false);
            let chip = |key: &'static str, t: Tone, said: String| ui::count_chip(k, key, ui::tone_dot(k, t), said);
            let did = row()
                .gap(6.0)
                .center_y()
                .child(chip("task-did-copied", Tone::Blue, tn!("tasks_ui.copied_n", last.copied, n = grouped(last.copied))))
                .child(chip("task-did-skipped", Tone::Grey, tn!("tasks_ui.skipped_n", last.skipped, n = grouped(last.skipped))))
                .child(chip("task-did-errors", Tone::Red, tn!("tasks_ui.errors_n", last.errors, n = grouped(last.errors))))
                .child(ui::count_chip(k, "task-did-bytes", el(), format_size(last.bytes)));
            card = card
                .child(ui::opt_divider(k))
                .child(line("task-state-last", t!("tasks_ui.last_run"), row().grow(1.0).w(0.0).min_w(0.0).gap(8.0).center_y().child(words(tr!("tasks_ui.when_took", when, took = took(last.secs)))).child(pill(k, "task-state-pill".into(), tone, said, 100.0))))
                .child(ui::opt_divider(k))
                .child(line("task-state-did", t!("tasks_ui.what_it_did"), did));
        }
        None => {
            card = card.child(ui::opt_divider(k)).child(line("task-state-last", t!("tasks_ui.last_run"), words(t!("tasks_ui.not_run_yet").into())));
        }
    }

    let mut runs = ui::opt_card(k, "task-runs");
    if history.is_empty() {
        runs = runs.child(row().w_full().px(16.0).py(13.0).child(text(t!("tasks_ui.no_runs_yet")).font(k.ty.text_small).color(k.c.text_muted)));
    }
    for (i, r) in history.iter().rev().enumerate() {
        if i > 0 {
            runs = runs.child(ui::opt_divider(k));
        }
        let when = started(r).map_or_else(String::new, |t| format!("{} · {}", dm(t.date()), hm(t.time())));
        let (tone, said) = result_look(r, false);
        let detail = run_detail(r);
        runs = runs.child(
            row()
                .key(format!("task-run-{i}"))
                .w_full()
                .px(16.0)
                .py(11.0)
                .gap(12.0)
                .center_y()
                .child(text(when).font(k.ty.text_small).color(k.c.text_base).w(110.0).shrink().min_w(0.0))
                .child(text(detail.clone()).font(k.ty.text_small).color(k.c.text_muted).truncate().help_when_truncated(detail).grow(1.0).w(0.0).min_w(0.0))
                .child(pill(k, format!("task-run-pill-{i}"), tone, said, 100.0)),
        );
    }
    ui::opt_page(k, "task-page-status", Section::Status.label()).child(card).child(ui::opt_group(k, Some(t!("tasks_ui.latest_runs")), runs, None))
}

// ---------------------------------------------------------------------------------------------
// Scenes: sample tasks, never the user's own

/// Three sample tasks, one of each operation (the copy's last run done, the move's failed, the
/// sync's skipped), and a sample saved sync for the third.
fn samples(s: &mut State) {
    let at = |text: &str| NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap_or_default();
    let ago = |days: i64, h: u32, m: u32| (now().date() - TimeDelta::days(days)).and_time(NaiveTime::from_hms_opt(h, m, 0).unwrap_or_default()).and_local_timezone(Local).single().map_or(0, |d| d.timestamp());
    let run = |started: i64, secs: u32, result: RunResult, copied: u64, message: &str| RunRecord { started, secs, result, copied, skipped: copied / 30, errors: 0, bytes: copied * 1_900_000, message: message.into() };
    s.sync.saved = vec![SavedSync { id: "sample-sync".into(), name: "Project ↔ Dropbox".into(), pairs: Vec::new(), options: sync::SyncOptions::default() }];
    let mut days = [false; 7];
    (days[0], days[2], days[4]) = (true, true, true);
    let photos = Task {
        id: "sample-copy".into(),
        name: "Photos backup".into(),
        enabled: true,
        op: Op::Copy,
        source: Some(SyncLocation::Local(r"C:\Users\you\Pictures".into())),
        dest: Some(SyncLocation::Drive { email: "you@example.com".into(), shared_drive_id: None, shared_drive_name: None, path: vec![("b".into(), "Backup".into()), ("p".into(), "Photos".into())] }),
        replace: true,
        schedule: tasks::Schedule { start: at("2026-11-01 01:00"), repeat: Repeat::Days { every: 1 }, within_day: None, end: None },
        log: Some(r"C:\Users\you\AppData\Roaming\OpenExplorer\Logs\Tasks-{DATE}.txt".into()),
        history: vec![
            run(ago(3, 1, 0), 0, RunResult::Skipped, 0, ""),
            run(ago(2, 1, 0), 9, RunResult::Failed, 0, "Google Drive didn't answer (no internet?)"),
            run(ago(1, 1, 0), 131, RunResult::Done, 311, ""),
            run(ago(0, 1, 0), 252, RunResult::Done, 1204, ""),
        ],
        ..Task::default()
    };
    let scans = Task {
        id: "sample-move".into(),
        name: "Move scans".into(),
        enabled: true,
        op: Op::Move,
        source: Some(SyncLocation::Local(r"D:\Scanner".into())),
        dest: Some(SyncLocation::Server { server_id: "sample-sftp".into(), server_name: "Office SFTP".into(), path: vec!["scans".into()] }),
        schedule: tasks::Schedule { start: at("2026-11-02 08:30"), repeat: Repeat::Weeks { every: 1, days: [true, false, false, false, false, false, false] }, within_day: None, end: None },
        history: vec![run(ago(2, 8, 30), 4, RunResult::Failed, 0, "The server refused the login")],
        ..Task::default()
    };
    let mirror = Task {
        id: "sample-sync".into(),
        name: "Project mirror".into(),
        enabled: true,
        op: Op::Sync,
        saved_sync: Some("sample-sync".into()),
        schedule: tasks::Schedule { start: at("2026-11-02 19:30"), repeat: Repeat::Weeks { every: 1, days }, within_day: None, end: None },
        history: vec![run(ago(1, 19, 30), 0, RunResult::Skipped, 0, "")],
        ..Task::default()
    };
    *s.tasks = TasksUi { file: TasksFile { tasks: vec![photos, scans, mirror], last_alive: None }, selected: Some("sample-copy".into()), ..TasksUi::default() };
    s.tasks.sched.off = true;
    s.main_tab = crate::MainTab::Tasks;
}

/// The tab with no task.
pub fn scene_empty(s: &mut State) {
    *s.tasks = TasksUi::default();
    s.tasks.sched.off = true;
    s.main_tab = crate::MainTab::Tasks;
}

/// The tab with the sample tasks.
pub fn scene_list(s: &mut State) {
    samples(s);
}

/// The editor open on sample task `id` at `section`.
pub fn scene_editor(s: &mut State, id: &str, section: Section) {
    samples(s);
    let Some(task) = s.tasks.file.tasks.iter().find(|t| t.id == id).cloned() else { return };
    open_editor(s, task, false, section);
}

/// The editor on a monthly sample with both of Mais opções on: the month chips, the day, the
/// interval during the day and the end date.
pub fn scene_monthly(s: &mut State) {
    samples(s);
    let Some(mut task) = s.tasks.file.tasks.first().cloned() else { return };
    let start = task.schedule.start;
    let mut months = [true; 12];
    (months[1], months[6]) = (false, false);
    task.schedule.repeat = Repeat::Months { months, day: MonthDay::Nth(1) };
    task.schedule.within_day = Some(WithinDay { every_min: 60, for_min: 600 });
    task.schedule.end = (start.date() + TimeDelta::days(60)).and_hms_opt(23, 59, 0);
    open_editor(s, task, false, Section::Schedule);
}

/// The editor's Iniciar menu open, over Agenda.
pub fn scene_start_menu(s: &mut State) {
    scene_editor(s, "sample-sync", Section::Schedule);
    if let Some(ed) = s.tasks.editor.as_mut() {
        ed.menu = Some("task-trigger");
    }
}

/// A task's right-click menu.
pub fn scene_row_menu(s: &mut State) {
    samples(s);
    s.tasks.menu = Some(("sample-copy".into(), rune::PointerPress { x: 260.0, y: 190.0 }));
}

/// The sample copy running, at 42%, with its right-click menu open (Parar in it).
pub fn scene_running(s: &mut State) {
    samples(s);
    s.tasks.sched.show_running("sample-copy", 42);
    s.tasks.menu = Some(("sample-copy".into(), rune::PointerPress { x: 260.0, y: 190.0 }));
}

/// The sample copy running, at 42%: the toolbar's Agendar tab says one runs.
pub fn scene_running_tab(s: &mut State) {
    samples(s);
    s.tasks.sched.show_running("sample-copy", 42);
}

/// A second copy of the app open: its foot says the other one runs the tasks.
pub fn scene_elsewhere(s: &mut State) {
    samples(s);
    s.tasks.sched.show_elsewhere();
}

/// A run with no window runs the sample copy: the foot says so, its row runs, and its
/// right-click menu offers Parar, the rest read only.
pub fn scene_background(s: &mut State) {
    samples(s);
    s.tasks.sched.show_background("sample-copy");
    s.tasks.menu = Some(("sample-copy".into(), rune::PointerPress { x: 260.0, y: 190.0 }));
}

/// A copy that registers its jobs: the foot says the tasks run even with the app closed.
pub fn scene_closed(s: &mut State) {
    samples(s);
    crate::tasks_os::show_registered();
}

/// Task Scheduler refused the tasks in this session: the foot says they run only while the app
/// is open.
pub fn scene_refused(s: &mut State) {
    samples(s);
    crate::tasks_os::show_registered();
    crate::tasks_os::show_refused();
}

/// The editor's Agenda on a sample task at sign-in: in a copy that registers its jobs, it runs
/// at each sign-in; elsewhere, each time the app opens at sign-in.
pub fn scene_sign_in(s: &mut State, registers: bool) {
    samples(s);
    if registers {
        crate::tasks_os::show_registered();
    }
    let Some(task) = s.tasks.file.tasks.iter().find(|t| t.id == "sample-sync").cloned() else { return };
    open_editor(s, Task { trigger: Trigger::Login, ..task }, false, Section::Schedule);
}

/// `tasks.json` couldn't be read: the tab is empty, says where the copy was kept, and changes
/// nothing.
pub fn scene_unreadable(s: &mut State) {
    *s.tasks = TasksUi { unreadable: Some(openexplorer_gdrive::config_dir().join("tasks.json.bak")), ..TasksUi::default() };
    s.tasks.sched.off = true;
    s.main_tab = crate::MainTab::Tasks;
}

/// Excluir's question about the first sample task.
pub fn scene_delete(s: &mut State) {
    samples(s);
    s.tasks.deleting = Some("sample-copy".into());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap()
    }

    fn task(repeat: Repeat) -> Task {
        let mut t = Task::new("t1".into(), at("2026-12-02 19:30"));
        t.name = "Fotos".into();
        t.schedule.repeat = repeat;
        t
    }

    // Tests read Portuguese.
    #[test]
    fn schedules_read_as_one_line() {
        let mut days = [false; 7];
        (days[0], days[2], days[4]) = (true, true, true);
        assert_eq!(summary(&task(Repeat::Weeks { every: 1, days })), "Toda semana, seg, qua e sex às 19:30");
        assert_eq!(summary(&task(Repeat::Weeks { every: 2, days })), "A cada 2 semanas, seg, qua e sex às 19:30");
        assert_eq!(summary(&task(Repeat::Days { every: 1 })), "Todo dia às 19:30");
        assert_eq!(summary(&task(Repeat::Once)), "Uma vez, 02/12/2026 às 19:30");
        assert_eq!(summary(&task(Repeat::Months { months: [true; 12], day: MonthDay::Nth(1) })), "Dia 1 de cada mês às 19:30");
        let mut months = [false; 12];
        (months[0], months[6]) = (true, true);
        assert_eq!(summary(&task(Repeat::Months { months, day: MonthDay::Last })), "Último dia de jan e jul às 19:30");
        let mut within = task(Repeat::Days { every: 1 });
        within.schedule.start = at("2026-12-02 08:00");
        within.schedule.within_day = Some(WithinDay { every_min: 120, for_min: 600 });
        assert_eq!(summary(&within), "Todo dia às 08:00, e de novo a cada 2 horas até 18:00");
        assert_eq!(summary(&Task { trigger: Trigger::Login, ..task(Repeat::Once) }), "Ao entrar no sistema");
    }

    #[test]
    fn times_near_today_read_by_their_day() {
        let today = at("2026-12-02 10:00").date();
        assert_eq!(when_short(at("2026-12-02 16:00"), today), "Hoje, 16:00");
        assert_eq!(when_short(at("2026-12-03 01:00"), today), "Amanhã, 01:00");
        assert_eq!(when_short(at("2026-12-04 19:30"), today), "Sex, 04/12 19:30");
        assert_eq!(when_in_sentence(at("2026-12-03 01:00"), today), "amanhã, 01:00");
        assert_eq!(when_in_sentence(at("2026-12-04 19:30"), today), "sex, 04/12 19:30");
        assert_eq!(when_long(at("2026-12-03 01:00"), today), "Amanhã, 03/12/2026 às 01:00");
        assert_eq!(took(252), "4 min 12 s");
    }

    #[test]
    fn save_asks_for_what_the_task_lacks() {
        let saved = [SavedSync { id: "s1".into(), name: "Projeto".into(), pairs: Vec::new(), options: sync::SyncOptions::default() }];
        let mut t = task(Repeat::Days { every: 1 });
        assert_eq!(check(&t, &saved).map_err(|e| e.0), Err(Section::What));
        t.source = Some(SyncLocation::Local("C:/Fotos".into()));
        t.dest = Some(SyncLocation::Local("D:/Backup".into()));
        assert_eq!(check(&t, &saved), Ok(()));
        t.name = "  ".into();
        assert_eq!(check(&t, &saved).map_err(|e| e.0), Err(Section::What));
        t.name = "Fotos".into();
        t.log = Some(String::new());
        assert_eq!(check(&t, &saved).map_err(|e| e.0), Err(Section::Log));
        t.log = None;
        t.op = Op::Sync;
        assert_eq!(check(&t, &saved).map_err(|e| e.0), Err(Section::What));
        t.saved_sync = Some("s1".into());
        assert_eq!(check(&t, &saved), Ok(()));
    }

    /// Salvar refuses a schedule that would never run, and a log with no folder, which would
    /// land wherever the app was started from.
    #[test]
    fn save_refuses_a_schedule_that_never_runs_and_a_log_without_a_folder() {
        let saved: [SavedSync; 0] = [];
        let mut t = task(Repeat::Weeks { every: 1, days: [false; 7] });
        (t.source, t.dest) = (Some(SyncLocation::Local("C:/Fotos".into())), Some(SyncLocation::Local("D:/Backup".into())));
        assert_eq!(check(&t, &saved).map_err(|e| e.0), Err(Section::Schedule), "no weekday on");
        t.schedule.repeat = Repeat::Months { months: [false; 12], day: MonthDay::Nth(1) };
        assert_eq!(check(&t, &saved).map_err(|e| e.0), Err(Section::Schedule), "no month on");
        t.schedule.repeat = Repeat::Days { every: 1 };
        t.schedule.end = Some(at("2026-12-01 00:00"));
        assert_eq!(check(&t, &saved).map_err(|e| e.0), Err(Section::Schedule), "ends before it starts");
        t.schedule.end = None;
        assert_eq!(check(&Task { trigger: Trigger::Login, ..t.clone() }, &saved), Ok(()));
        t.log = Some("Tasks-{DATE}.txt".into());
        assert_eq!(check(&t, &saved).map_err(|e| e.0), Err(Section::Log), "no folder");
        t.log = Some(std::env::temp_dir().join("Tasks-{DATE}.txt").display().to_string());
        assert_eq!(check(&t, &saved), Ok(()));
    }

    /// A task switched off while it waits its turn doesn't run when the turn comes.
    #[test]
    fn a_task_switched_off_while_it_waits_doesnt_run() {
        let mut s = State::placeholder();
        s.tasks.file.tasks = vec![task(Repeat::Days { every: 1 })];
        let now = at("2026-12-02 19:29");
        s.tasks.sched.look(&mut s.tasks.file.tasks, None, now, true);
        // Due while the Sync tab runs: it waits.
        assert_eq!(s.tasks.sched.look(&mut s.tasks.file.tasks, None, at("2026-12-02 19:31"), true).1, None);
        toggle_enabled(&mut s, "t1");
        assert_eq!(s.tasks.sched.look(&mut s.tasks.file.tasks, None, at("2026-12-02 19:32"), false).1, None);
    }

    /// A scene opened in a window shows sample tasks: its switches, Duplicar, Excluir and Salvar
    /// change them on screen, and never write the user's `tasks.json`.
    #[test]
    fn a_scene_never_writes_the_tasks_file() {
        let file = tasks::tasks_file();
        let _ = std::fs::remove_file(&file);
        let mut s = crate::State::placeholder();
        scene_list(&mut s);
        toggle_enabled(&mut s, "sample-copy");
        duplicate(&mut s, "sample-move");
        s.tasks.deleting = Some("sample-move".into());
        delete_confirmed(&mut s);
        open_edit(&mut s, "sample-sync");
        save(&mut s);
        assert!(s.tasks.editor.is_none());
        assert_eq!((s.tasks.file.tasks.len(), s.tasks.file.tasks[0].enabled), (3, false));
        assert!(!file.exists(), "{} was written", file.display());
    }

    #[test]
    fn saving_keeps_the_runs_and_a_copy_has_none() {
        let mut file = TasksFile::default();
        let mut t = task(Repeat::Days { every: 1 });
        commit(&mut file, t.clone());
        file.tasks[0].record(RunRecord { started: 1, ..Default::default() });
        t.name = "Fotos novas".into();
        commit(&mut file, t);
        assert_eq!((file.tasks.len(), file.tasks[0].name.as_str(), file.tasks[0].history.len()), (1, "Fotos novas", 1));

        assert!(flip(&mut file, "t1"));
        assert!(!file.tasks[0].enabled);
        assert!(!flip(&mut file, "nope"));

        let new = copy_task(&mut file, "t1").unwrap();
        assert_eq!(file.tasks.len(), 2);
        assert_ne!(new, "t1");
        assert_eq!((file.tasks[1].id.as_str(), file.tasks[1].history.len()), (new.as_str(), 0));
    }
}
