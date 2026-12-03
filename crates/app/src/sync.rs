//! Folder synchronization: configure 2 or more folder pairs (local or cloud/server),
//! choose a sync preset or custom rules, filter by name/date/size/subfolders, compare
//! differences with optional MD5 hash verification, and execute the sync plan.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{Datelike, NaiveDate, TimeZone, Utc};
use md5::{Digest, Md5};
use openexplorer_gdrive::{Drive, DriveFile};
use openexplorer_i18n::{t, tn, tr};
use openexplorer_remote::{Pool, Server};
use rune::TextEdit;
use serde::{Deserialize, Serialize};

use crate::model::{Location, Space};
use crate::servers;
use crate::{AccountRef, Msg, State, background, catch_panic};

/// Tolerance when comparing modification timestamps across filesystems / cloud providers.
pub(crate) const TIME_TOLERANCE: Duration = Duration::from_secs(2);

/// Maximum directory recursion depth to guard against symlink cycles.
pub(crate) const MAX_DEPTH: usize = 64;

// ---------------------------------------------------------------------------------------------
// Sync modes, rules, and filters

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncMode {
    #[default]
    Mirror,
    MirrorUpdate,
    Update,
    Bidirectional,
    Custom,
}

impl SyncMode {
    pub const ALL: [SyncMode; 5] = [
        SyncMode::Mirror,
        SyncMode::MirrorUpdate,
        SyncMode::Update,
        SyncMode::Bidirectional,
        SyncMode::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SyncMode::Mirror => t!("sync.mirror"),
            SyncMode::MirrorUpdate => t!("sync.mirror_update"),
            SyncMode::Update => t!("sync.update"),
            SyncMode::Bidirectional => t!("sync.bidirectional"),
            SyncMode::Custom => t!("sync.custom"),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            SyncMode::Mirror => t!("sync.replicate_left_side_to_right"),
            SyncMode::MirrorUpdate => t!("sync.replicate_left_side_to_right_without_overwriting"),
            SyncMode::Update => t!("sync.copy_new_and_newer_files"),
            SyncMode::Bidirectional => t!("sync.keep_both_sides_synchronized_with"),
            SyncMode::Custom => t!("sync.manually_choose_the_action_for"),
        }
    }

    pub fn preset_rules(self) -> Option<SyncRules> {
        Some(match self {
            SyncMode::Mirror => SyncRules {
                left_only: LeftOnlyAction::CopyToRight,
                right_only: RightOnlyAction::DeleteRight,
                left_newer: NewerAction::CopyToRight,
                right_newer: NewerAction::CopyToRight,
            },
            SyncMode::MirrorUpdate => SyncRules {
                left_only: LeftOnlyAction::CopyToRight,
                right_only: RightOnlyAction::DeleteRight,
                left_newer: NewerAction::CopyToRight,
                right_newer: NewerAction::DoNothing,
            },
            SyncMode::Update => SyncRules {
                left_only: LeftOnlyAction::CopyToRight,
                right_only: RightOnlyAction::DoNothing,
                left_newer: NewerAction::CopyToRight,
                right_newer: NewerAction::DoNothing,
            },
            SyncMode::Bidirectional => SyncRules {
                left_only: LeftOnlyAction::CopyToRight,
                right_only: RightOnlyAction::CopyToLeft,
                left_newer: NewerAction::CopyToRight,
                right_newer: NewerAction::CopyToLeft,
            },
            SyncMode::Custom => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LeftOnlyAction {
    #[default]
    CopyToRight,
    DeleteLeft,
    DoNothing,
}

impl LeftOnlyAction {
    pub const ALL: [LeftOnlyAction; 3] = [LeftOnlyAction::CopyToRight, LeftOnlyAction::DoNothing, LeftOnlyAction::DeleteLeft];

    pub fn label(self) -> &'static str {
        match self {
            LeftOnlyAction::CopyToRight => t!("sync.copy_to_right"),
            LeftOnlyAction::DeleteLeft => t!("sync.delete_from_left"),
            LeftOnlyAction::DoNothing => t!("sync.do_nothing"),
        }
    }

    pub fn to_sync_action(self) -> SyncAction {
        match self {
            LeftOnlyAction::CopyToRight => SyncAction::CopyRight,
            LeftOnlyAction::DeleteLeft => SyncAction::DeleteLeft,
            LeftOnlyAction::DoNothing => SyncAction::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RightOnlyAction {
    CopyToLeft,
    #[default]
    DeleteRight,
    DoNothing,
}

impl RightOnlyAction {
    pub const ALL: [RightOnlyAction; 3] = [RightOnlyAction::CopyToLeft, RightOnlyAction::DoNothing, RightOnlyAction::DeleteRight];

    pub fn label(self) -> &'static str {
        match self {
            RightOnlyAction::CopyToLeft => t!("sync.copy_to_left"),
            RightOnlyAction::DeleteRight => t!("sync.delete_from_right"),
            RightOnlyAction::DoNothing => t!("sync.do_nothing"),
        }
    }

    pub fn to_sync_action(self) -> SyncAction {
        match self {
            RightOnlyAction::CopyToLeft => SyncAction::CopyLeft,
            RightOnlyAction::DeleteRight => SyncAction::DeleteRight,
            RightOnlyAction::DoNothing => SyncAction::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NewerAction {
    #[default]
    CopyToRight,
    CopyToLeft,
    DoNothing,
}

impl NewerAction {
    pub const ALL: [NewerAction; 3] = [NewerAction::CopyToRight, NewerAction::DoNothing, NewerAction::CopyToLeft];
    /// The same choices in the order they are offered for a file newer on the right side.
    pub const FOR_RIGHT: [NewerAction; 3] = [NewerAction::DoNothing, NewerAction::CopyToRight, NewerAction::CopyToLeft];

    pub fn label(self) -> &'static str {
        match self {
            NewerAction::CopyToRight => t!("sync.copy_to_right"),
            NewerAction::CopyToLeft => t!("sync.copy_to_left"),
            NewerAction::DoNothing => t!("sync.do_nothing"),
        }
    }

    pub fn to_sync_action(self) -> SyncAction {
        match self {
            NewerAction::CopyToRight => SyncAction::CopyRight,
            NewerAction::CopyToLeft => SyncAction::CopyLeft,
            NewerAction::DoNothing => SyncAction::None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRules {
    pub left_only: LeftOnlyAction,
    pub right_only: RightOnlyAction,
    pub left_newer: NewerAction,
    pub right_newer: NewerAction,
}

impl Default for SyncRules {
    fn default() -> Self {
        SyncMode::Mirror.preset_rules().unwrap()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DateFilterMode {
    #[default]
    Period,
    Date,
}

impl DateFilterMode {
    pub const ALL: [DateFilterMode; 2] = [DateFilterMode::Period, DateFilterMode::Date];

    pub fn label(self) -> &'static str {
        match self {
            DateFilterMode::Period => t!("sync.period"),
            DateFilterMode::Date => t!("common.date"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DateUnit {
    Hours,
    #[default]
    Days,
    Weeks,
    Months,
    Years,
}

impl DateUnit {
    pub const ALL: [DateUnit; 5] = [DateUnit::Hours, DateUnit::Days, DateUnit::Weeks, DateUnit::Months, DateUnit::Years];

    pub fn label(self) -> &'static str {
        match self {
            DateUnit::Hours => t!("sync.hour_s"),
            DateUnit::Days => t!("sync.day_s"),
            DateUnit::Weeks => t!("sync.week_s"),
            DateUnit::Months => t!("sync.month_s"),
            DateUnit::Years => t!("sync.year_s"),
        }
    }

    pub fn to_duration(self, amount: u64) -> Duration {
        let secs = match self {
            DateUnit::Hours => amount.saturating_mul(3_600),
            DateUnit::Days => amount.saturating_mul(86_400),
            DateUnit::Weeks => amount.saturating_mul(7 * 86_400),
            DateUnit::Months => amount.saturating_mul(30 * 86_400),
            DateUnit::Years => amount.saturating_mul(365 * 86_400),
        };
        Duration::from_secs(secs)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SizeUnit {
    Bytes,
    KB,
    #[default]
    MB,
    GB,
    TB,
}

impl SizeUnit {
    pub const ALL: [SizeUnit; 5] = [SizeUnit::Bytes, SizeUnit::KB, SizeUnit::MB, SizeUnit::GB, SizeUnit::TB];

    pub fn label(self) -> &'static str {
        match self {
            SizeUnit::Bytes => "B",
            SizeUnit::KB => "KB",
            SizeUnit::MB => "MB",
            SizeUnit::GB => "GB",
            SizeUnit::TB => "TB",
        }
    }

    pub fn to_bytes(self, amount: u64) -> u64 {
        let mult: u64 = match self {
            SizeUnit::Bytes => 1,
            SizeUnit::KB => 1024,
            SizeUnit::MB => 1024 * 1024,
            SizeUnit::GB => 1024 * 1024 * 1024,
            SizeUnit::TB => 1024 * 1024 * 1024 * 1024,
        };
        amount.saturating_mul(mult)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DateRule {
    pub enabled: bool,
    pub mode: DateFilterMode,
    pub amount: u64,
    pub unit: DateUnit,
    /// ISO date string (`YYYY-MM-DD`) when `mode == DateFilterMode::Date`.
    pub date: String,
}

impl Default for DateRule {
    fn default() -> Self {
        let today = Utc::now().date_naive();
        Self {
            enabled: false,
            mode: DateFilterMode::Period,
            amount: 7,
            unit: DateUnit::Days,
            date: format!("{:04}-{:02}-{:02}", today.year(), today.month(), today.day()),
        }
    }
}

impl DateRule {
    /// Resolves the cutoff `SystemTime` relative to `now`.
    pub fn cutoff(&self, now: SystemTime) -> Option<SystemTime> {
        match self.mode {
            DateFilterMode::Period => now.checked_sub(self.unit.to_duration(self.amount)),
            DateFilterMode::Date => {
                let d = NaiveDate::parse_from_str(self.date.trim(), "%Y-%m-%d").ok()?;
                let dt = Utc.from_utc_datetime(&d.and_hms_opt(0, 0, 0)?);
                let secs = dt.timestamp();
                if secs >= 0 {
                    Some(UNIX_EPOCH + Duration::from_secs(secs as u64))
                } else {
                    None
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeRule {
    pub enabled: bool,
    pub amount: u64,
    pub unit: SizeUnit,
}

impl SizeRule {
    pub fn bytes(&self) -> u64 {
        self.unit.to_bytes(self.amount)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncFilter {
    /// One glob pattern per line to exclude.
    pub exclude_patterns: String,
    /// One glob pattern per line to include (when non-empty, only matching files are included).
    pub include_patterns: String,
    /// Exclude files older than period/date.
    pub exclude_older: DateRule,
    /// Exclude files newer than period/date.
    pub exclude_newer: DateRule,
    /// Exclude files smaller than size.
    pub exclude_smaller: SizeRule,
    /// Exclude files larger than size.
    pub exclude_larger: SizeRule,
    /// Do not synchronize subfolders, only the root folder.
    pub root_only: bool,
    /// Do not read and compare folders that are already excluded by filter.
    pub skip_filtered_dirs: bool,
}

impl Default for SyncFilter {
    fn default() -> Self {
        Self {
            exclude_patterns: String::new(),
            include_patterns: String::new(),
            exclude_older: DateRule::default(),
            exclude_newer: DateRule::default(),
            exclude_smaller: SizeRule { enabled: false, amount: 100, unit: SizeUnit::MB },
            exclude_larger: SizeRule { enabled: false, amount: 500, unit: SizeUnit::MB },
            root_only: false,
            skip_filtered_dirs: false,
        }
    }
}

impl SyncFilter {
    /// Counts how many filter clauses are active, for badge display on the `Filtro...` button.
    pub fn active_count(&self) -> usize {
        let mut n = 0;
        if parse_patterns(&self.exclude_patterns).next().is_some() {
            n += 1;
        }
        if parse_patterns(&self.include_patterns).next().is_some() {
            n += 1;
        }
        if self.exclude_older.enabled {
            n += 1;
        }
        if self.exclude_newer.enabled {
            n += 1;
        }
        if self.exclude_smaller.enabled {
            n += 1;
        }
        if self.exclude_larger.enabled {
            n += 1;
        }
        if self.root_only {
            n += 1;
        }
        if self.skip_filtered_dirs {
            n += 1;
        }
        n
    }

    /// Returns true if a directory at relative path `rel_path` (slash-separated, no leading `/`)
    /// is excluded by `exclude_patterns`.
    pub fn is_dir_excluded(&self, rel_path: &str) -> bool {
        let rel = rel_path.trim_matches('/');
        if rel.is_empty() {
            return false;
        }
        for pat in parse_patterns(&self.exclude_patterns) {
            if pattern_matches_dir(pat, rel) {
                return true;
            }
        }
        false
    }

    /// Returns true if a file with relative path `rel_path`, `size`, and `modified` passes all filters.
    #[cfg(test)]
    pub fn allows_file(&self, rel_path: &str, size: Option<u64>, modified: Option<SystemTime>, now: SystemTime) -> bool {
        self.allows_name(rel_path) && self.allows_date(modified, now) && self.allows_size(size)
    }

    /// Whether the names to leave out and to take let a file at `rel_path` through.
    pub fn allows_name(&self, rel_path: &str) -> bool {
        let rel = rel_path.trim_matches('/');

        // 1. Exclude patterns
        for pat in parse_patterns(&self.exclude_patterns) {
            if pattern_matches_file(pat, rel) {
                return false;
            }
        }

        // 2. Include patterns (if any are provided, file must match at least one)
        let mut include = parse_patterns(&self.include_patterns).peekable();
        if include.peek().is_some() {
            let matched = include.any(|pat| pattern_matches_file(pat, rel));
            if !matched {
                return false;
            }
        }
        true
    }

    /// Whether the dates to leave out let a file modified at `modified` through.
    pub fn allows_date(&self, modified: Option<SystemTime>, now: SystemTime) -> bool {
        if self.exclude_older.enabled
            && let (Some(m), Some(cutoff)) = (modified, self.exclude_older.cutoff(now))
            && m < cutoff
        {
            return false;
        }
        if self.exclude_newer.enabled
            && let (Some(m), Some(cutoff)) = (modified, self.exclude_newer.cutoff(now))
            && m > cutoff
        {
            return false;
        }
        true
    }

    /// Whether the sizes to leave out let a file of `size` bytes through.
    pub fn allows_size(&self, size: Option<u64>) -> bool {
        if self.exclude_smaller.enabled
            && let Some(sz) = size
            && sz < self.exclude_smaller.bytes()
        {
            return false;
        }
        if self.exclude_larger.enabled
            && let Some(sz) = size
            && sz > self.exclude_larger.bytes()
        {
            return false;
        }

        true
    }
}

fn parse_patterns(raw: &str) -> impl Iterator<Item = &str> {
    raw.lines().map(str::trim).filter(|l| !l.is_empty())
}

/// Glob matcher (`*` matches any sequence of chars, `?` matches one char), case-insensitive.
fn glob_match(pattern: &str, text: &str) -> bool {
    // Plain ASCII, as most names and nearly all patterns are, is matched in place: a filter is
    // asked about every file of both sides, and the copies below were most of what it cost.
    if pattern.is_ascii() && text.is_ascii() {
        return glob(pattern.as_bytes(), text.as_bytes(), b'?', b'*', u8::eq_ignore_ascii_case);
    }
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    glob(&p, &t, '?', '*', char::eq)
}

/// [`glob_match`] over letters `same` tells alike: `one` stands for any one, `any` for any run.
fn glob<T: Copy + PartialEq>(p: &[T], t: &[T], one: T, any: T, same: impl Fn(&T, &T) -> bool) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == one || same(&p[pi], &t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == any {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == any {
        pi += 1;
    }
    pi == p.len()
}

/// A pattern with `/` between its folders, however it was typed.
fn slashes(raw_pat: &str) -> std::borrow::Cow<'_, str> {
    if raw_pat.contains('\\') { raw_pat.replace('\\', "/").into() } else { raw_pat.into() }
}

fn pattern_matches_dir(raw_pat: &str, rel_dir: &str) -> bool {
    let pat = slashes(raw_pat);
    let anchored = pat.starts_with('/');
    let pat_clean = pat.trim_matches('/');
    if pat_clean.is_empty() {
        return false;
    }
    if anchored {
        return glob_match(pat_clean, rel_dir);
    }
    if pat_clean.contains('/') {
        // Match full relative path or any suffix path
        if glob_match(pat_clean, rel_dir) {
            return true;
        }
        // Check if pattern matches a trailing segment sequence
        for (idx, ch) in rel_dir.char_indices() {
            if ch == '/' && glob_match(pat_clean, &rel_dir[idx + 1..]) {
                return true;
            }
        }
        false
    } else {
        // Bare folder name pattern like `node_modules` or `temp*` matches any path component
        rel_dir.split('/').any(|seg| glob_match(pat_clean, seg))
    }
}

fn pattern_matches_file(raw_pat: &str, rel_file: &str) -> bool {
    let pat = slashes(raw_pat);
    let dir_only = pat.ends_with('/');
    let anchored = pat.starts_with('/');
    let pat_clean = pat.trim_matches('/');
    if pat_clean.is_empty() {
        return false;
    }

    // If pattern ends with `/`, it targets a directory and everything inside it.
    if dir_only {
        if let Some((parent, _)) = rel_file.rsplit_once('/') {
            return pattern_matches_dir(&pat, parent);
        }
        return false;
    }

    if anchored {
        return glob_match(pat_clean, rel_file);
    }

    if pat_clean.contains('/') {
        if glob_match(pat_clean, rel_file) {
            return true;
        }
        for (idx, ch) in rel_file.char_indices() {
            if ch == '/' && glob_match(pat_clean, &rel_file[idx + 1..]) {
                return true;
            }
        }
        false
    } else {
        // Filename pattern like `*.ini` or `thumbs.db`
        let file_name = rel_file.rsplit('/').next().unwrap_or(rel_file);
        if glob_match(pat_clean, file_name) {
            return true;
        }
        // Also match if any parent directory matches bare folder name (e.g. `node_modules` or `.git`)
        if let Some((parent, _)) = rel_file.rsplit_once('/') {
            return parent.split('/').any(|seg| glob_match(pat_clean, seg));
        }
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncOptions {
    pub mode: SyncMode,
    pub rules: SyncRules,
    pub filter: SyncFilter,
    pub compare_hash: bool,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            mode: SyncMode::Mirror,
            rules: SyncRules::default(),
            filter: SyncFilter::default(),
            compare_hash: false,
        }
    }
}

impl SyncOptions {
    pub fn effective_rules(&self) -> SyncRules {
        self.mode.preset_rules().unwrap_or(self.rules)
    }
}

// ---------------------------------------------------------------------------------------------
// Serializable locations & folder pairs

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncLocation {
    Local(PathBuf),
    Drive {
        email: String,
        shared_drive_id: Option<String>,
        shared_drive_name: Option<String>,
        /// (id, name) segments from root down.
        path: Vec<(String, String)>,
    },
    Server {
        server_id: String,
        server_name: String,
        path: Vec<String>,
    },
}

/// The folder `path` is, whatever way it was written: links and `..` followed, and on Windows the
/// letters as the disk has them. Of a folder that isn't there yet, the part that is there is
/// read so and the rest is as written.
fn real_path(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(real) = std::fs::canonicalize(at) {
            return rest.iter().rev().fold(real, |path, name| path.join(name));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                at = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

impl SyncLocation {
    /// Whether the two are the same folder, or one is inside the other. A pair of such sides
    /// reads its own tree twice under two paths: a mirror would copy `sub/file` into
    /// `sub/sub/file` and then delete `sub/file`, moving what it was to keep. It asks the disk
    /// for folders of the computer, so not from the window's thread.
    ///
    /// What it can't see: a server saved twice, or one folder reached by a server and by a
    /// path of the computer.
    fn overlaps(&self, other: &SyncLocation) -> bool {
        fn starts<T: PartialEq>(a: &[T], b: &[T]) -> bool {
            let n = a.len().min(b.len());
            a[..n] == b[..n]
        }
        match (self, other) {
            (SyncLocation::Local(a), SyncLocation::Local(b)) => {
                let (a, b) = (real_path(a), real_path(b));
                a.starts_with(&b) || b.starts_with(&a)
            }
            (SyncLocation::Drive { email: a, shared_drive_id: in_a, path: path_a, .. }, SyncLocation::Drive { email: b, shared_drive_id: in_b, path: path_b, .. }) => {
                let ids = |path: &[(String, String)]| path.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
                a == b && in_a == in_b && starts(&ids(path_a), &ids(path_b))
            }
            (SyncLocation::Server { server_id: a, path: path_a, .. }, SyncLocation::Server { server_id: b, path: path_b, .. }) => a == b && starts(path_a, path_b),
            _ => false,
        }
    }

    pub fn from_location(loc: &Location) -> Option<Self> {
        match loc {
            Location::Local(p) => Some(SyncLocation::Local(p.clone())),
            Location::Drive { email, space, path } => match space {
                Space::MyDrive => Some(SyncLocation::Drive {
                    email: email.clone(),
                    shared_drive_id: None,
                    shared_drive_name: None,
                    path: path.clone(),
                }),
                Space::Shared { id, name } => Some(SyncLocation::Drive {
                    email: email.clone(),
                    shared_drive_id: Some(id.clone()),
                    shared_drive_name: Some(name.clone()),
                    path: path.clone(),
                }),
                _ => None,
            },
            Location::Server { server, path, find: None } => Some(SyncLocation::Server {
                server_id: server.id.clone(),
                server_name: server.name.clone(),
                path: path.clone(),
            }),
            _ => None,
        }
    }

    /// Whether its account or server is still there.
    pub fn reachable(&self, s: &State) -> bool {
        match self {
            SyncLocation::Local(_) => true,
            SyncLocation::Drive { email, .. } => s.accounts.iter().any(|a| a.email == *email),
            SyncLocation::Server { server_id, .. } => s.servers.list.iter().any(|sv| sv.id == *server_id),
        }
    }

    pub fn display_label(&self) -> String {
        match self {
            SyncLocation::Local(p) => p.display().to_string(),
            SyncLocation::Drive { email, shared_drive_name, path, .. } => {
                let root = shared_drive_name.as_deref().unwrap_or(t!("common.my_drive"));
                if path.is_empty() {
                    format!("Google Drive ({email}) / {root}")
                } else {
                    let segs: Vec<&str> = path.iter().map(|(_, n)| n.as_str()).collect();
                    format!("Google Drive ({email}) / {root}/{}", segs.join("/"))
                }
            }
            SyncLocation::Server { server_name, path, .. } => {
                if path.is_empty() {
                    format!("{server_name} /")
                } else {
                    format!("{server_name} /{}", path.join("/"))
                }
            }
        }
    }

    pub fn short_label(&self) -> String {
        match self {
            SyncLocation::Local(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| p.display().to_string()),
            SyncLocation::Drive { shared_drive_name, path, .. } => path
                .last()
                .map(|(_, n)| n.clone())
                .unwrap_or_else(|| shared_drive_name.clone().unwrap_or_else(|| t!("common.my_drive").into())),
            SyncLocation::Server { server_name, path, .. } => path.last().cloned().unwrap_or_else(|| server_name.clone()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderPair {
    pub id: u64,
    pub left: Option<SyncLocation>,
    pub right: Option<SyncLocation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedSync {
    pub id: String,
    pub name: String,
    pub pairs: Vec<FolderPair>,
    pub options: SyncOptions,
}

fn syncs_file() -> PathBuf {
    openexplorer_gdrive::config_dir().join("syncs.json")
}

/// The syncs saved; in tests, none, and none written: those of whoever runs them stay.
pub fn load_saved_syncs() -> Vec<SavedSync> {
    if cfg!(test) {
        return Vec::new();
    }
    std::fs::read(syncs_file())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_syncs_to_disk(list: &[SavedSync]) {
    if cfg!(test) {
        return;
    }
    let Ok(bytes) = serde_json::to_vec_pretty(list) else { return };
    let _ = std::fs::create_dir_all(openexplorer_gdrive::config_dir());
    let _ = std::fs::write(syncs_file(), bytes);
}

// ---------------------------------------------------------------------------------------------
// Comparison result items & filters

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncAction {
    CopyRight,
    CopyLeft,
    DeleteRight,
    DeleteLeft,
    #[default]
    None,
}

impl CompareRow {
    /// The bytes its copy carries: the size of the file copied, none for a folder or for
    /// anything else.
    pub fn copied_bytes(&self) -> u64 {
        let from = match self.action {
            SyncAction::CopyRight => &self.left,
            SyncAction::CopyLeft => &self.right,
            _ => return 0,
        };
        if self.is_dir { 0 } else { from.as_ref().and_then(|m| m.size).unwrap_or(0) }
    }
}

impl SyncAction {
    pub fn label(self) -> &'static str {
        match self {
            SyncAction::CopyRight => t!("sync.copy_right"),
            SyncAction::CopyLeft => t!("sync.copy_left"),
            SyncAction::DeleteRight => t!("sync.delete_right"),
            SyncAction::DeleteLeft => t!("sync.delete_left"),
            SyncAction::None => t!("sync.same"),
        }
    }

    pub fn long_label(self) -> &'static str {
        match self {
            SyncAction::CopyRight => t!("sync.copy_to_right"),
            SyncAction::CopyLeft => t!("sync.copy_to_left"),
            SyncAction::DeleteRight => t!("sync.delete_from_right"),
            SyncAction::DeleteLeft => t!("sync.delete_from_left"),
            SyncAction::None => t!("sync.no_action"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RowStatus {
    /// Has an action that waits its turn: before Iniciar, and through the run until it is done.
    #[default]
    Pending,
    Running,
    Done,
    /// Its action was switched off in the table.
    Skipped,
    Failed(String),
    /// Nothing to do: the same on both sides, or the rules say to leave it.
    Idle,
    /// Left out by the filter (a name, a date, a size): shown, never synchronized.
    Filtered,
}

impl RowStatus {
    pub fn label(&self) -> String {
        match self {
            RowStatus::Pending => t!("sync.queued").into(),
            RowStatus::Running => t!("sync.syncing").into(),
            RowStatus::Done => t!("common.done").into(),
            RowStatus::Skipped => t!("common.skipped").into(),
            RowStatus::Failed(e) => tr!("sync.error_error", error = e),
            RowStatus::Idle => String::new(),
            RowStatus::Filtered => t!("sync.filtered").into(),
        }
    }

    /// What a row starts as: in the queue with something to do, idle with nothing.
    pub fn of(action: SyncAction) -> RowStatus {
        if action == SyncAction::None { RowStatus::Idle } else { RowStatus::Pending }
    }
}

#[derive(Clone, Debug)]
pub struct SideMeta {
    pub id: String,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub md5: Option<String>,
    /// Boxed: most rows are of files on the computer, and it would more than double each one.
    pub drive_file: Option<Box<DriveFile>>,
}

#[derive(Clone, Debug)]
pub struct CompareRow {
    pub id: usize,
    pub pair_index: usize,
    pub rel_path: String,
    pub is_dir: bool,
    pub left: Option<SideMeta>,
    pub right: Option<SideMeta>,
    pub action: SyncAction,
    /// User can click to disable/skip an individual planned action before starting.
    pub enabled: bool,
    pub status: RowStatus,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActionFilter {
    #[default]
    All,
    CopyRight,
    CopyLeft,
    DeleteRight,
    DeleteLeft,
    NoAction,
}

impl ActionFilter {
    pub const ALL: [ActionFilter; 6] = [
        ActionFilter::All,
        ActionFilter::CopyRight,
        ActionFilter::CopyLeft,
        ActionFilter::DeleteRight,
        ActionFilter::DeleteLeft,
        ActionFilter::NoAction,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ActionFilter::All => t!("sync.all_actions"),
            ActionFilter::CopyRight => t!("sync.copy_to_right"),
            ActionFilter::CopyLeft => t!("sync.copy_to_left"),
            ActionFilter::DeleteRight => t!("sync.delete_from_right"),
            ActionFilter::DeleteLeft => t!("sync.delete_from_left"),
            ActionFilter::NoAction => t!("sync.no_action"),
        }
    }

    pub fn from_label(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.label() == s)
    }

    pub fn matches(self, action: SyncAction) -> bool {
        match self {
            ActionFilter::All => true,
            ActionFilter::CopyRight => action == SyncAction::CopyRight,
            ActionFilter::CopyLeft => action == SyncAction::CopyLeft,
            ActionFilter::DeleteRight => action == SyncAction::DeleteRight,
            ActionFilter::DeleteLeft => action == SyncAction::DeleteLeft,
            ActionFilter::NoAction => action == SyncAction::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusFilter {
    #[default]
    All,
    Pending,
    Done,
    Failed,
    Skipped,
    Filtered,
}

impl StatusFilter {
    pub const ALL: [StatusFilter; 6] = [
        StatusFilter::All,
        StatusFilter::Pending,
        StatusFilter::Done,
        StatusFilter::Failed,
        StatusFilter::Skipped,
        StatusFilter::Filtered,
    ];

    pub fn label(self) -> &'static str {
        match self {
            StatusFilter::All => t!("sync.all_states"),
            StatusFilter::Pending => t!("sync.queued"),
            StatusFilter::Done => t!("common.done"),
            StatusFilter::Failed => t!("common.error"),
            StatusFilter::Skipped => t!("common.skipped"),
            StatusFilter::Filtered => t!("sync.filtered"),
        }
    }

    pub fn from_label(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.label() == s)
    }

    pub fn matches(self, status: &RowStatus) -> bool {
        match self {
            StatusFilter::All => true,
            StatusFilter::Pending => matches!(status, RowStatus::Pending | RowStatus::Running),
            StatusFilter::Done => matches!(status, RowStatus::Done),
            StatusFilter::Failed => matches!(status, RowStatus::Failed(_)),
            StatusFilter::Skipped => matches!(status, RowStatus::Skipped),
            StatusFilter::Filtered => matches!(status, RowStatus::Filtered),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// UI / Dialog state

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionsDropdown {
    LeftOnly,
    RightOnly,
    LeftNewer,
    RightNewer,
}

pub struct OptionsDialog {
    pub draft: SyncOptions,
    pub open_dropdown: Option<OptionsDropdown>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterDropdown {
    OlderMode,
    OlderUnit,
    NewerMode,
    NewerUnit,
    SmallerUnit,
    LargerUnit,
}

pub struct FilterDialog {
    /// Kept so Cancelar returns to OptionsDialog and OK updates OptionsDialog's draft.
    pub parent_options: SyncOptions,
    pub exclude_edit: TextEdit,
    pub include_edit: TextEdit,
    pub older_enabled: bool,
    pub older_mode: DateFilterMode,
    pub older_val: TextEdit,
    pub older_unit: DateUnit,
    pub newer_enabled: bool,
    pub newer_mode: DateFilterMode,
    pub newer_val: TextEdit,
    pub newer_unit: DateUnit,
    pub smaller_enabled: bool,
    pub smaller_val: TextEdit,
    pub smaller_unit: SizeUnit,
    pub larger_enabled: bool,
    pub larger_val: TextEdit,
    pub larger_unit: SizeUnit,
    pub root_only: bool,
    pub skip_filtered_dirs: bool,
    pub open_dropdown: Option<FilterDropdown>,
}

impl FilterDialog {
    pub fn from_options(parent_options: SyncOptions) -> Self {
        let f = &parent_options.filter;
        let older_str = match f.exclude_older.mode {
            DateFilterMode::Period => f.exclude_older.amount.to_string(),
            DateFilterMode::Date => f.exclude_older.date.clone(),
        };
        let newer_str = match f.exclude_newer.mode {
            DateFilterMode::Period => f.exclude_newer.amount.to_string(),
            DateFilterMode::Date => f.exclude_newer.date.clone(),
        };
        Self {
            exclude_edit: TextEdit::new(&f.exclude_patterns),
            include_edit: TextEdit::new(&f.include_patterns),
            older_enabled: f.exclude_older.enabled,
            older_mode: f.exclude_older.mode,
            older_val: TextEdit::new(&older_str),
            older_unit: f.exclude_older.unit,
            newer_enabled: f.exclude_newer.enabled,
            newer_mode: f.exclude_newer.mode,
            newer_val: TextEdit::new(&newer_str),
            newer_unit: f.exclude_newer.unit,
            smaller_enabled: f.exclude_smaller.enabled,
            smaller_val: TextEdit::new(f.exclude_smaller.amount.to_string()),
            smaller_unit: f.exclude_smaller.unit,
            larger_enabled: f.exclude_larger.enabled,
            larger_val: TextEdit::new(f.exclude_larger.amount.to_string()),
            larger_unit: f.exclude_larger.unit,
            root_only: f.root_only,
            skip_filtered_dirs: f.skip_filtered_dirs,
            open_dropdown: None,
            parent_options,
        }
    }

    pub fn into_filter(self) -> (SyncOptions, SyncFilter) {
        let mut older = self.parent_options.filter.exclude_older.clone();
        older.enabled = self.older_enabled;
        older.mode = self.older_mode;
        older.unit = self.older_unit;
        match self.older_mode {
            DateFilterMode::Period => {
                if let Ok(v) = self.older_val.text.trim().parse::<u64>() {
                    older.amount = v;
                }
            }
            DateFilterMode::Date => older.date = self.older_val.text.trim().to_string(),
        }

        let mut newer = self.parent_options.filter.exclude_newer.clone();
        newer.enabled = self.newer_enabled;
        newer.mode = self.newer_mode;
        newer.unit = self.newer_unit;
        match self.newer_mode {
            DateFilterMode::Period => {
                if let Ok(v) = self.newer_val.text.trim().parse::<u64>() {
                    newer.amount = v;
                }
            }
            DateFilterMode::Date => newer.date = self.newer_val.text.trim().to_string(),
        }

        let smaller = SizeRule {
            enabled: self.smaller_enabled,
            amount: self.smaller_val.text.trim().parse::<u64>().unwrap_or(self.parent_options.filter.exclude_smaller.amount),
            unit: self.smaller_unit,
        };
        let larger = SizeRule {
            enabled: self.larger_enabled,
            amount: self.larger_val.text.trim().parse::<u64>().unwrap_or(self.parent_options.filter.exclude_larger.amount),
            unit: self.larger_unit,
        };

        let filter = SyncFilter {
            exclude_patterns: self.exclude_edit.text.clone(),
            include_patterns: self.include_edit.text.clone(),
            exclude_older: older,
            exclude_newer: newer,
            exclude_smaller: smaller,
            exclude_larger: larger,
            root_only: self.root_only,
            skip_filtered_dirs: self.skip_filtered_dirs,
        };
        (self.parent_options, filter)
    }
}

/// Procurar pasta: which side of which pair its window chooses the folder of (the window shows
/// pane [`crate::layout::PICKER_PANE`]).
pub struct BrowseDialog {
    pub pair_id: u64,
    pub side: Side,
    /// Why Selecionar esta pasta didn't choose the folder it was pressed for (shown while that
    /// one is still the folder chosen).
    pub error: Option<(Location, String)>,
}

pub struct SaveDialog {
    pub name_edit: TextEdit,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncPhase {
    Idle,
    Comparing,
    Running,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarMenu {
    ActionFilter,
    StatusFilter,
    SavedList,
    BrowseQuick(u64, Side),
}

pub struct SyncState {
    pub active_saved_id: Option<String>,
    pub active_name: String,
    pub pairs: Vec<FolderPair>,
    pub next_pair_id: u64,
    pub options: SyncOptions,
    pub saved: Vec<SavedSync>,
    pub rows: Vec<CompareRow>,
    pub filtered_out_count: usize,
    /// Set when the last comparison hit [`MAX_DEPTH`] and skipped deeper subfolders.
    pub(crate) hit_max_depth: bool,
    pub phase: SyncPhase,
    pub progress_text: String,
    pub done_count: usize,
    pub total_count: usize,
    pub auto_scroll: bool,
    pub action_filter: ActionFilter,
    pub status_filter: StatusFilter,
    pub search: TextEdit,
    pub open_menu: Option<ToolbarMenu>,
    pub cancel: Option<Arc<AtomicBool>>,
    pub job_seq: u64,
    /// Procurar pasta, while open.
    pub browse: Option<Box<BrowseDialog>>,
    /// What's typed in a pair's folder field (a path pasted, say), by pair and side, until it
    /// becomes that side; a field with none shows the side's place.
    pub side_edits: HashMap<(u64, Side), TextEdit>,
    /// The folder field the keyboard is in.
    pub editing: Option<(u64, Side)>,
    /// The bytes the copies done so far in a run carried.
    pub bytes_done: u64,
    /// Bumped whenever `rows` are replaced.
    rows_gen: u64,
    /// Bumped whenever a row's status changes.
    status_gen: u64,
    /// What the table shows of `rows`, kept until what it was made from changes.
    shown: RefCell<Option<(ShownKey, Rc<Shown>)>>,
    /// What `rows` add up to, kept as they change: the foot of the table shows it on every frame.
    counts: Counts,
    /// A column of the table being dragged by its header: the place it is at, and the place
    /// it would land at now.
    pub col_drag: Option<(usize, usize)>,
    /// The rows' paths as a search reads them, made at the first search of a comparison.
    paths: RefCell<Option<Rc<Paths>>>,
    /// Each row's action and status as one byte (see [`tag`]), which is all a filter asks of a
    /// row: a megabyte to go through for a million rows, where the rows themselves are 250.
    /// Rows change only through [`SyncState::set_rows`], `toggle` and `set_status`, which keep it.
    tags: Vec<u8>,
}

const TAG_ACTIONS: [SyncAction; 5] = [SyncAction::CopyRight, SyncAction::CopyLeft, SyncAction::DeleteRight, SyncAction::DeleteLeft, SyncAction::None];

/// How many kinds of status a row has.
const STATUSES: usize = 7;

fn tag_statuses() -> [RowStatus; STATUSES] {
    [RowStatus::Pending, RowStatus::Running, RowStatus::Done, RowStatus::Skipped, RowStatus::Failed(String::new()), RowStatus::Idle, RowStatus::Filtered]
}

/// A row's action and status as one byte: their places in [`TAG_ACTIONS`] and [`tag_statuses`].
fn tag(action: SyncAction, status: &RowStatus) -> u8 {
    let action = TAG_ACTIONS.iter().position(|a| *a == action).unwrap_or(0);
    let status = match status {
        RowStatus::Pending => 0,
        RowStatus::Running => 1,
        RowStatus::Done => 2,
        RowStatus::Skipped => 3,
        RowStatus::Failed(_) => 4,
        RowStatus::Idle => 5,
        RowStatus::Filtered => 6,
    };
    (action * STATUSES + status) as u8
}

/// Which tags the filters let through.
fn passing(action: ActionFilter, status: StatusFilter) -> [bool; 5 * STATUSES] {
    let statuses = tag_statuses();
    std::array::from_fn(|tag| action.matches(TAG_ACTIONS[tag / STATUSES]) && status.matches(&statuses[tag % STATUSES]))
}

/// The rows the table shows, after its filters and search. A comparison has tens of thousands
/// of rows, so this is worked out when they or the filters change, not on every frame.
pub struct Shown {
    /// Indexes into [`SyncState::rows`], in order.
    pub rows: Rc<[u32]>,
}

/// How many rows there are of each action, leaving out the actions switched off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub copy_right: usize,
    pub copy_left: usize,
    pub delete: usize,
    pub same: usize,
    /// The bytes the copies carry, either way.
    pub copy_bytes: u64,
}

impl Counts {
    /// The actions Iniciar would run.
    pub fn planned(&self) -> usize {
        self.copy_right + self.copy_left + self.delete
    }

    fn of(&mut self, action: SyncAction) -> &mut usize {
        match action {
            SyncAction::CopyRight => &mut self.copy_right,
            SyncAction::CopyLeft => &mut self.copy_left,
            SyncAction::DeleteRight | SyncAction::DeleteLeft => &mut self.delete,
            SyncAction::None => &mut self.same,
        }
    }
}

/// `text` in lowercase, letter by letter: what a search is typed as and looked for in.
fn lower(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    lower_into(&mut out, text);
    // No NUL in what is looked for: [`Paths`] ends each path with one.
    out.retain(|c| c != '\0');
    out
}

fn lower_into(out: &mut String, text: &str) {
    if text.is_ascii() {
        let from = out.len();
        out.push_str(text);
        out[from..].make_ascii_lowercase();
    } else {
        out.extend(text.chars().flat_map(char::to_lowercase));
    }
}

/// Every row's path in lowercase, one after the other with a NUL after each. A search reads
/// this one run of text, in a few parts at once, where making each path lowercase again on
/// every key typed took 40 ms of a million rows.
struct Paths {
    text: String,
    /// Where each row's path ends in `text`, at its NUL.
    ends: Vec<usize>,
}

impl Paths {
    fn of(rows: &[CompareRow]) -> Paths {
        let lowered = |rows: &[CompareRow]| {
            let mut text = String::with_capacity(rows.iter().map(|r| r.rel_path.len() + 1).sum());
            let mut ends = Vec::with_capacity(rows.len());
            for r in rows {
                lower_into(&mut text, &r.rel_path);
                ends.push(text.len());
                text.push('\0');
            }
            (text, ends)
        };
        let parts = if rows.len() < 50_000 { 1 } else { std::thread::available_parallelism().map_or(4, |c| c.get()).min(8) };
        if parts == 1 {
            let (text, ends) = lowered(rows);
            return Paths { text, ends };
        }
        // Many rows are made lowercase in parts at once, then put end to end: the first letter
        // of a search waits for this.
        let made: Vec<(String, Vec<usize>)> = std::thread::scope(|sc| {
            let work: Vec<_> = rows.chunks(rows.len().div_ceil(parts)).map(|part| sc.spawn(move || lowered(part))).collect();
            work.into_iter().map(|w| w.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect()
        });
        let mut text = String::with_capacity(made.iter().map(|(text, _)| text.len()).sum());
        let mut ends = Vec::with_capacity(rows.len());
        for (part, part_ends) in made {
            let from = text.len();
            text.push_str(&part);
            ends.extend(part_ends.into_iter().map(|end| from + end));
        }
        Paths { text, ends }
    }

    /// The rows of `part` whose path holds `query` (in lowercase, with no NUL) and that `fits`
    /// lets through, in order.
    fn holding(&self, query: &str, part: std::ops::Range<usize>, fits: impl Fn(usize) -> bool) -> Vec<u32> {
        let mut out = Vec::new();
        if part.is_empty() {
            return out;
        }
        let first = if part.start == 0 { 0 } else { self.ends[part.start - 1] + 1 };
        // A path's NUL keeps a match from running over two rows.
        let (mut row, mut seen) = (part.start, first);
        for (at, _) in self.text[first..self.ends[part.end - 1]].match_indices(query) {
            let at = first + at;
            // Another match in a row already taken.
            if at < seen {
                continue;
            }
            while self.ends[row] < at {
                row += 1;
            }
            if fits(row) {
                out.push(row as u32);
            }
            seen = self.ends[row] + 1;
        }
        out
    }
}

/// `pick` over `0..n` in a few parts at once when there is much to go through, its answers
/// put together in order: which rows a filter shows, of a million, in a few milliseconds.
fn in_parts(n: usize, pick: impl Fn(std::ops::Range<usize>) -> Vec<u32> + Sync) -> Vec<u32> {
    let parts = if n < 50_000 { 1 } else { std::thread::available_parallelism().map_or(4, |c| c.get()).min(8) };
    if parts == 1 {
        return pick(0..n);
    }
    let each = n.div_ceil(parts);
    std::thread::scope(|sc| {
        let pick = &pick;
        let work: Vec<_> = (0..parts).map(|p| sc.spawn(move || pick((p * each).min(n)..((p + 1) * each).min(n)))).collect();
        work.into_iter().flat_map(|w| w.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect()
    })
}

#[derive(PartialEq)]
struct ShownKey {
    rows_gen: u64,
    /// Only while a status filter is on: nothing else shown depends on a row's status.
    status_gen: u64,
    action: ActionFilter,
    status: StatusFilter,
    query: String,
}

impl SyncState {
    /// Replaces the comparison's rows.
    pub fn set_rows(&mut self, rows: Vec<CompareRow>) {
        self.counts = Counts::default();
        // What the filter left out is no part of the comparison: it has its own total.
        for r in rows.iter().filter(|r| (r.enabled || r.action == SyncAction::None) && r.status != RowStatus::Filtered) {
            *self.counts.of(r.action) += 1;
            self.counts.copy_bytes += r.copied_bytes();
        }
        self.done_count = 0;
        self.total_count = 0;
        self.bytes_done = 0;
        self.tags = rows.iter().map(|r| tag(r.action, &r.status)).collect();
        self.rows = rows;
        self.rows_gen += 1;
        *self.paths.borrow_mut() = None;
    }

    /// Gives row `id` a new status; false when there's no such row.
    pub fn set_status(&mut self, id: usize, status: RowStatus) -> bool {
        let Some(row) = self.rows.get_mut(id).filter(|r| r.id == id) else { return false };
        self.tags[id] = tag(row.action, &status);
        if status == RowStatus::Done && row.status != RowStatus::Done {
            self.bytes_done += row.copied_bytes();
        }
        row.status = status;
        self.status_gen += 1;
        true
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }

    fn paths(&self) -> Rc<Paths> {
        self.paths.borrow_mut().get_or_insert_with(|| Rc::new(Paths::of(&self.rows))).clone()
    }

    /// Switches the action of row `id` off, or on again. Nothing for a row with none.
    pub fn toggle(&mut self, id: usize) {
        let Some(row) = self.rows.get_mut(id).filter(|r| r.id == id && r.action != SyncAction::None) else { return };
        // A row the last run counted (done, failed, or a folder it kept, still switched on) is
        // no longer done once switched off or on again: the foot's progress leaves it.
        let counted = matches!(row.status, RowStatus::Done | RowStatus::Failed(_)) || (row.status == RowStatus::Skipped && row.enabled);
        if counted {
            self.done_count = self.done_count.saturating_sub(1);
        }
        if row.status == RowStatus::Done {
            self.bytes_done = self.bytes_done.saturating_sub(row.copied_bytes());
        }
        row.enabled = !row.enabled;
        row.status = if row.enabled { RowStatus::Pending } else { RowStatus::Skipped };
        let (on, action, bytes) = (row.enabled, row.action, row.copied_bytes());
        self.tags[id] = tag(action, &row.status);
        let n = self.counts.of(action);
        *n = if on { *n + 1 } else { n.saturating_sub(1) };
        self.counts.copy_bytes = if on { self.counts.copy_bytes + bytes } else { self.counts.copy_bytes.saturating_sub(bytes) };
        self.status_gen += 1;
    }

    pub fn clear_rows(&mut self) {
        self.set_rows(Vec::new());
    }


    /// What the table shows now.
    pub fn shown(&self) -> Rc<Shown> {
        let key = ShownKey {
            rows_gen: self.rows_gen,
            status_gen: if self.status_filter == StatusFilter::All { 0 } else { self.status_gen },
            action: self.action_filter,
            status: self.status_filter,
            query: lower(self.search.text.trim()),
        };
        let mut kept = self.shown.borrow_mut();
        if let Some((k, shown)) = &*kept
            && *k == key
        {
            return shown.clone();
        }
        let (tags, passes) = (&self.tags, passing(key.action, key.status));
        let fits = |i: usize| passes[tags[i] as usize];
        let rows: Vec<u32> = if key.query.is_empty() {
            // The paths made for a search are as much text again as the rows hold: not kept
            // once the search is cleared.
            *self.paths.borrow_mut() = None;
            in_parts(tags.len(), |part| part.filter(|&i| fits(i)).map(|i| i as u32).collect())
        } else {
            let paths = self.paths();
            let paths: &Paths = &paths;
            in_parts(tags.len(), |part| paths.holding(&key.query, part, fits))
        };
        let shown = Rc::new(Shown { rows: rows.into() });
        *kept = Some((key, shown.clone()));
        shown
    }

    pub fn load() -> Self {
        let saved = load_saved_syncs();
        Self {
            active_saved_id: None,
            active_name: String::new(),
            pairs: vec![FolderPair { id: 1, left: None, right: None }],
            next_pair_id: 2,
            options: SyncOptions::default(),
            saved,
            rows: Vec::new(),
            filtered_out_count: 0,
            hit_max_depth: false,
            phase: SyncPhase::Idle,
            progress_text: String::new(),
            done_count: 0,
            total_count: 0,
            auto_scroll: true,
            action_filter: ActionFilter::All,
            status_filter: StatusFilter::All,
            search: TextEdit::new(""),
            open_menu: None,
            cancel: None,
            job_seq: 0,
            browse: None,
            side_edits: HashMap::new(),
            editing: None,
            bytes_done: 0,
            rows_gen: 0,
            status_gen: 0,
            shown: RefCell::new(None),
            counts: Counts::default(),
            col_drag: None,
            paths: RefCell::new(None),
            tags: Vec::new(),
        }
    }

    pub fn is_busy(&self) -> bool {
        self.phase != SyncPhase::Idle
    }

    pub fn has_valid_pair(&self) -> bool {
        self.pairs.iter().any(|p| p.left.is_some() && p.right.is_some())
    }

    pub fn planned_action_count(&self) -> usize {
        self.counts.planned()
    }
}

// ---------------------------------------------------------------------------------------------
// Background messages

pub enum Answer {
    CompareProgress {
        job: u64,
        text: String,
    },
    CompareFinished {
        job: u64,
        result: Result<(Vec<CompareRow>, usize, bool), String>,
    },
    RowStatus {
        job: u64,
        row_id: usize,
        status: RowStatus,
        done: usize,
        total: usize,
    },
    /// What a run changed since it last said: several files go at a time, and thousands of
    /// small ones a second would each wake the window.
    RowStatuses {
        job: u64,
        changes: Vec<(usize, RowStatus)>,
        done: usize,
        total: usize,
    },
    SyncFinished {
        job: u64,
        ok: usize,
        failed: usize,
        cancelled: bool,
        /// Files a server dated itself, for want of a way to keep theirs.
        undated: usize,
        /// Folders left where they were, for something was still in them.
        kept: usize,
    },
}

pub fn arrived(s: &mut State, ans: Answer) -> bool {
    match ans {
        Answer::CompareProgress { job, text } => {
            if s.sync.job_seq == job && s.sync.phase == SyncPhase::Comparing {
                s.sync.progress_text = text;
                return true;
            }
            false
        }
        Answer::CompareFinished { job, result } => {
            if s.sync.job_seq != job {
                return false;
            }
            s.sync.phase = SyncPhase::Idle;
            s.sync.cancel = None;
            match result {
                Ok((rows, filtered_out, hit_max_depth)) => {
                    let planned = rows.iter().filter(|r| r.enabled && r.action != SyncAction::None).count();
                    let total = rows.len();
                    s.sync.set_rows(rows);
                    s.sync.filtered_out_count = filtered_out;
                    s.sync.hit_max_depth = hit_max_depth;
                    s.sync.progress_text = tr!("sync.comparison_complete", items = tn!("common.items", total), actions = tn!("sync.action_count", planned));
                    s.status = s.sync.progress_text.clone();
                }
                Err(e) => {
                    s.sync.progress_text = e.clone();
                    crate::fail(s, e);
                }
            }
            true
        }
        Answer::RowStatus { job, row_id, status, done, total } => {
            if s.sync.job_seq != job {
                return false;
            }
            s.sync.set_status(row_id, status);
            s.sync.done_count = done;
            s.sync.total_count = total;
            s.sync.progress_text = tr!("sync.syncing_done_of_total", done, total);
            true
        }
        Answer::RowStatuses { job, changes, done, total } => {
            if s.sync.job_seq != job {
                return false;
            }
            for (row_id, status) in changes {
                s.sync.set_status(row_id, status);
            }
            s.sync.done_count = done;
            s.sync.total_count = total;
            s.sync.progress_text = tr!("sync.syncing_done_of_total", done, total);
            true
        }
        Answer::SyncFinished { job, ok, failed, cancelled, undated, kept } => {
            if s.sync.job_seq != job {
                return false;
            }
            s.sync.phase = SyncPhase::Idle;
            s.sync.cancel = None;
            let msg = if cancelled {
                tr!("sync.sync_cancelled", completed = tn!("sync.completed_count", ok), errors = tn!("sync.error_count", failed))
            } else if failed > 0 {
                tr!("sync.sync_finished_with_errors", completed = tn!("sync.completed_count", ok), failed = tn!("sync.failed_count", failed))
            } else {
                tn!("sync.sync_complete", ok)
            };
            // A server with no way to keep a file's date gave these the date they arrived:
            // said, because the next comparison will find them newer on that side.
            let msg = if undated > 0 {
                tn!("sync.files_undated", undated, msg)
            } else {
                msg
            };
            // A folder to delete that still held something stayed, with what it held.
            let msg = if kept > 0 {
                tn!("sync.folders_kept", kept, msg)
            } else {
                msg
            };
            s.sync.progress_text = msg.clone();
            if failed > 0 {
                crate::fail(s, msg);
            } else {
                s.status = msg;
            }
            // Reload Explorer panes in case synced folders are currently visible.
            for p in 0..2 {
                if !s.tabs[p].is_picker() {
                    crate::refresh(s, p);
                }
            }
            true
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Actions triggered from UI

pub fn new_sync(s: &mut State) {
    if s.sync.is_busy() {
        return;
    }
    s.sync.active_saved_id = None;
    s.sync.active_name.clear();
    s.sync.pairs = vec![FolderPair { id: 1, left: None, right: None }];
    s.sync.side_edits.clear();
    s.sync.next_pair_id = 2;
    s.sync.options = SyncOptions::default();
    s.sync.clear_rows();
    s.sync.filtered_out_count = 0;
    s.sync.progress_text.clear();
    s.sync.open_menu = None;
}

/// Opens the `Sincronizar` tab pre-configured to sync the folder currently open in the left pane
/// with the folder currently open in the right pane.
pub fn open_from_panes(s: &mut State) {
    if !s.sync.is_busy() {
        let left = (!s.tabs[0].is_picker())
            .then(|| SyncLocation::from_location(&s.panes[0].loc))
            .flatten();
        let right = (!s.tabs[1].is_picker())
            .then(|| SyncLocation::from_location(&s.panes[1].loc))
            .flatten();
        s.sync.active_saved_id = None;
        s.sync.active_name.clear();
        s.sync.pairs = vec![FolderPair { id: 1, left, right }];
        s.sync.side_edits.clear();
        s.sync.next_pair_id = 2;
        s.sync.clear_rows();
        s.sync.filtered_out_count = 0;
        s.sync.progress_text.clear();
        s.sync.open_menu = None;
    }
    crate::set_main_tab(s, crate::MainTab::Sync);
}

pub fn add_pair(s: &mut State) {
    if s.sync.is_busy() {
        return;
    }
    let id = s.sync.next_pair_id;
    s.sync.next_pair_id += 1;
    s.sync.pairs.push(FolderPair { id, left: None, right: None });
    s.sync.clear_rows();
}

pub fn remove_pair(s: &mut State, id: u64) {
    if s.sync.is_busy() || s.sync.pairs.len() <= 1 {
        return;
    }
    s.sync.pairs.retain(|p| p.id != id);
    s.sync.side_edits.retain(|(pair, _), _| *pair != id);
    s.sync.clear_rows();
}

pub fn swap_pair(s: &mut State, id: u64) {
    if s.sync.is_busy() {
        return;
    }
    if let Some(pair) = s.sync.pairs.iter_mut().find(|p| p.id == id) {
        std::mem::swap(&mut pair.left, &mut pair.right);
        s.sync.side_edits.retain(|(pair, _), _| *pair != id);
        s.sync.clear_rows();
    }
}

/// The place a side of a pair shows in its folder field.
pub fn side_text(loc: Option<&SyncLocation>) -> String {
    loc.map(SyncLocation::display_label).unwrap_or_default()
}

/// The text of a pair's folder field, kept from the first key typed (or path pasted) in it.
pub fn side_edit(s: &mut State, pair_id: u64, side: Side) -> &mut TextEdit {
    let shown = side_text(pair_side(s, pair_id, side));
    s.sync.side_edits.entry((pair_id, side)).or_insert_with(|| TextEdit::new(&shown))
}

fn pair_side(s: &State, pair_id: u64, side: Side) -> Option<&SyncLocation> {
    let pair = s.sync.pairs.iter().find(|p| p.id == pair_id)?;
    match side {
        Side::Left => pair.left.as_ref(),
        Side::Right => pair.right.as_ref(),
    }
}

/// The keyboard came to or left a pair's folder field; leaving it takes what was typed.
pub fn side_focus(s: &mut State, pair_id: u64, side: Side, on: bool) {
    if on {
        s.sync.editing = Some((pair_id, side));
        return;
    }
    if s.sync.editing == Some((pair_id, side)) {
        s.sync.editing = None;
    }
    side_typed(s, pair_id, side);
}

/// What was typed in a pair's folder field becomes that side: a folder of the computer, by its
/// path (pasted from Explorer, say, quotes and all), or nothing when the field is emptied.
/// A path that isn't a folder stays in the field, marked, and says why; places in the clouds
/// are chosen with Procurar.
pub fn side_typed(s: &mut State, pair_id: u64, side: Side) {
    let Some(edit) = s.sync.side_edits.get(&(pair_id, side)) else { return };
    let typed = edit.text.trim().to_string();
    if s.sync.is_busy() || typed == side_text(pair_side(s, pair_id, side)) {
        s.sync.side_edits.remove(&(pair_id, side));
        return;
    }
    if typed.is_empty() {
        s.sync.side_edits.remove(&(pair_id, side));
        if let Some(pair) = s.sync.pairs.iter_mut().find(|p| p.id == pair_id) {
            match side {
                Side::Left => pair.left = None,
                Side::Right => pair.right = None,
            }
        }
        s.sync.clear_rows();
        return;
    }
    let accounts: Vec<String> = s.accounts.iter().map(|a| a.email.clone()).collect();
    match crate::address::parse(&typed, &Location::Computer, &accounts) {
        // A full path only: a name alone would be read from wherever the app was started.
        Ok(crate::address::Target::Local(path)) if path.is_absolute() && path.is_dir() => set_pair_location(s, pair_id, side, SyncLocation::Local(path)),
        // A full path that isn't there; anything else (an address of a site, a name alone)
        // isn't a path of the computer at all.
        Ok(crate::address::Target::Local(path)) if path.is_absolute() && !typed.contains("://") => {
            s.status = tr!("sync.folder_not_found_dir", dir = path.display());
        }
        _ => {
            s.status = t!("sync.type_the_path_of_a_folder").into();
        }
    }
}

/// Whether a pair's folder field holds a path typed that isn't a folder.
pub fn side_invalid(s: &State, pair_id: u64, side: Side) -> bool {
    s.sync.editing != Some((pair_id, side)) && s.sync.side_edits.get(&(pair_id, side)).is_some_and(|e| e.text.trim() != side_text(pair_side(s, pair_id, side)))
}

pub fn set_pair_location(s: &mut State, pair_id: u64, side: Side, loc: SyncLocation) {
    s.sync.side_edits.remove(&(pair_id, side));
    if let Some(pair) = s.sync.pairs.iter_mut().find(|p| p.id == pair_id) {
        match side {
            Side::Left => pair.left = Some(loc),
            Side::Right => pair.right = Some(loc),
        }
        s.sync.clear_rows();
    }
    s.sync.open_menu = None;
}

pub fn use_pane_folder(s: &mut State, pair_id: u64, side: Side, pane: usize) {
    if s.tabs[pane].is_picker() {
        s.status = t!("sync.that_pane_doesnt_have_an").into();
        s.sync.open_menu = None;
        return;
    }
    if let Some(loc) = SyncLocation::from_location(&s.panes[pane].loc) {
        set_pair_location(s, pair_id, side, loc);
    } else {
        s.status = t!("sync.this_view_cant_be_synchronized").into();
        s.sync.open_menu = None;
    }
}

pub fn open_options(s: &mut State) {
    if s.sync.is_busy() {
        return;
    }
    s.sync.open_menu = None;
    s.dialog = Some(crate::actions::Dialog::SyncOptions(Box::new(OptionsDialog {
        draft: s.sync.options.clone(),
        open_dropdown: None,
    })));
}

pub fn open_filter(s: &mut State) {
    let parent_options = match &s.dialog {
        Some(crate::actions::Dialog::SyncOptions(opt)) => opt.draft.clone(),
        _ => s.sync.options.clone(),
    };
    s.dialog = Some(crate::actions::Dialog::SyncFilter(Box::new(FilterDialog::from_options(parent_options))));
}

pub fn open_save(s: &mut State) {
    s.sync.open_menu = None;
    let initial = if s.sync.active_name.is_empty() {
        match s.sync.pairs.first() {
            Some(FolderPair { left: Some(l), right: Some(r), .. }) => format!("{} ⇄ {}", l.short_label(), r.short_label()),
            _ => t!("sync.my_sync").into(),
        }
    } else {
        s.sync.active_name.clone()
    };
    s.dialog = Some(crate::actions::Dialog::SyncSave(Box::new(SaveDialog {
        name_edit: TextEdit::new(&initial),
        error: None,
    })));
}

pub fn commit_save(s: &mut State) {
    let name = match &mut s.dialog {
        Some(crate::actions::Dialog::SyncSave(d)) => {
            let trimmed = d.name_edit.text.trim().to_string();
            if trimmed.is_empty() {
                d.error = Some(t!("sync.enter_a_name_for_the").into());
                return;
            }
            trimmed
        }
        _ => return,
    };
    let id = s.sync.active_saved_id.clone().unwrap_or_else(|| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        format!("sync-{now}")
    });
    let item = SavedSync {
        id: id.clone(),
        name: name.clone(),
        pairs: s.sync.pairs.clone(),
        options: s.sync.options.clone(),
    };
    if let Some(existing) = s.sync.saved.iter_mut().find(|x| x.id == id) {
        *existing = item;
    } else {
        s.sync.saved.push(item);
    }
    save_syncs_to_disk(&s.sync.saved);
    s.sync.active_saved_id = Some(id);
    s.sync.active_name = name.clone();
    s.dialog = None;
    s.status = tr!("sync.sync_name_saved", name);
}

pub fn load_saved(s: &mut State, id: &str) {
    if s.sync.is_busy() {
        return;
    }
    let Some(saved) = s.sync.saved.iter().find(|x| x.id == id).cloned() else { return };
    s.sync.active_saved_id = Some(saved.id);
    s.sync.active_name = saved.name;
    s.sync.pairs = if saved.pairs.is_empty() {
        vec![FolderPair { id: 1, left: None, right: None }]
    } else {
        saved.pairs
    };
    s.sync.next_pair_id = s.sync.pairs.iter().map(|p| p.id).max().unwrap_or(0) + 1;
    s.sync.options = saved.options;
    s.sync.side_edits.clear();
    s.sync.clear_rows();
    s.sync.filtered_out_count = 0;
    s.sync.progress_text.clear();
    s.sync.open_menu = None;
}

pub fn delete_saved(s: &mut State, id: &str) {
    s.sync.saved.retain(|x| x.id != id);
    if s.sync.active_saved_id.as_deref() == Some(id) {
        s.sync.active_saved_id = None;
        s.sync.active_name.clear();
    }
    save_syncs_to_disk(&s.sync.saved);
}

pub fn cancel_current(s: &mut State) {
    if let Some(flag) = &s.sync.cancel {
        flag.store(true, Ordering::Relaxed);
        s.sync.progress_text = t!("sync.cancelling").into();
    }
}

pub fn toggle_row(s: &mut State, row_id: usize) {
    if s.sync.is_busy() {
        return;
    }
    s.sync.toggle(row_id);
}

// ---------------------------------------------------------------------------------------------
// Folder browser: Procurar pasta

/// Opens Procurar pasta for one side of a pair: a window of its own with a pane of the explorer
/// ([`crate::layout::PICKER_PANE`]) at `loc`, Este Computador or an account's or a server's
/// top, picked from the menu of Procurar.
pub fn open_browse_at(s: &mut State, pair_id: u64, side: Side, loc: Location) {
    s.sync.open_menu = None;
    s.sync.browse = Some(Box::new(BrowseDialog { pair_id, side, error: None }));
    s.open_picker(loc);
}

/// The places Procurar's menu starts from, as Air Explorer's: Este Computador, then each
/// Google Drive account and each account or server added, as "name - service", each with its
/// icon (the system's, where it has one, else the app's) and its top.
pub fn browse_starts(s: &State) -> Vec<(String, Option<crate::sysicons::IconKey>, &'static rune::Icon, Location)> {
    let named = |name: &str, service: &str| {
        if name.trim().is_empty() || name.eq_ignore_ascii_case(service) { service.to_string() } else { format!("{name} - {service}") }
    };
    // Windows' own icon for Este Computador, as Explorer's.
    let mut out = vec![(t!("common.this_pc").to_string(), Some(crate::sysicons::IconKey::Computer), &crate::icons::COMPUTER as &'static rune::Icon, Location::Computer)];
    for a in &s.accounts {
        let name = if a.name.trim().is_empty() { &a.email } else { &a.name };
        out.push((named(name, "Google Drive"), None, &crate::icons::PROVIDER_GDRIVE, Location::drive(&a.email, Space::MyDrive)));
    }
    for sv in &s.servers.list {
        let provider = servers::Provider::of_server(sv);
        out.push((named(&sv.name, provider.label()), None, provider.icon(), servers::folder(sv, Vec::new())));
    }
    out
}

/// Closes Procurar pasta, the pair as it was.
pub fn browse_close(s: &mut State) {
    s.close_picker();
}

/// The folder Selecionar esta pasta chooses: the one folder selected in Procurar pasta's list,
/// else the folder it shows.
pub fn browse_chosen(s: &State) -> Location {
    let pane = &s.panes[crate::layout::PICKER_PANE];
    let one = match pane.selected.len() {
        1 => pane.selected.iter().next().and_then(|id| pane.entry(id)).filter(|e| e.is_dir),
        _ => None,
    };
    match one {
        Some(e) => crate::folder_in(&pane.loc, e),
        None => pane.loc.clone(),
    }
}

/// Selecionar esta pasta: the folder chosen becomes that side of the pair, and the window
/// closes. A place that can't be a side (Este Computador, Drive's lists), or a comparison or
/// synchronization running, says so instead.
pub fn browse_confirm(s: &mut State) {
    let Some(b) = &s.sync.browse else { return };
    let (pair_id, side) = (b.pair_id, b.side);
    let chosen = SyncLocation::from_location(&browse_chosen(s)).filter(|l| l.reachable(s));
    let why = if s.sync.is_busy() {
        Some(t!("sync.wait_to_change_the_folder"))
    } else if !s.sync.pairs.iter().any(|p| p.id == pair_id) {
        Some(t!("sync.that_folder_pair_no_longer_exists"))
    } else if chosen.is_none() {
        Some(t!("common.this_place_cant_be_synchronized"))
    } else {
        None
    };
    match (why, chosen) {
        (None, Some(loc)) => {
            set_pair_location(s, pair_id, side, loc);
            s.close_picker();
        }
        (why, _) => {
            let at = browse_chosen(s);
            if let Some(b) = &mut s.sync.browse {
                b.error = why.map(|why| (at, why.to_string()));
            }
            s.notify_picker();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Comparison engine

pub(crate) struct ScannedItem {
    pub(crate) is_dir: bool,
    /// A link to a folder: a symbolic link or a junction on the computer, a symbolic link on a
    /// server, a shortcut on Google Drive. It is a row, and what it points to is not read: that
    /// is somewhere else, and a deletion that went through the link would take it from there.
    pub(crate) link: bool,
    pub(crate) meta: SideMeta,
}

/// What one side of a pair holds, by path from its root.
pub(crate) type Scanned = BTreeMap<String, ScannedItem>;

/// Whether a side takes two names that differ only in case for one item: the disks of Windows
/// and macOS, OneDrive, Dropbox and Telegram. Google Drive, MEGA, B2 and the servers tell them
/// apart, as far as can be known without asking them.
fn ignores_case(loc: &SyncLocation, servers_list: &[Server]) -> bool {
    use openexplorer_remote::Protocol;
    match loc {
        SyncLocation::Local(_) => cfg!(any(windows, target_os = "macos")),
        SyncLocation::Drive { .. } => false,
        SyncLocation::Server { server_id, .. } => servers_list
            .iter()
            .find(|sv| sv.id == *server_id)
            .is_some_and(|sv| matches!(sv.protocol, Protocol::OneDrive | Protocol::Dropbox | Protocol::Telegram)),
    }
}

/// Whether the comparison pairs names that differ only in case, given whether the left and the
/// right side ignore case: only where `rules` can write to or delete from a side that does.
/// There a copy of `Docs/a.txt` lands on `docs/a.txt`, and a deletion of `docs/a.txt` then
/// takes it. Elsewhere names pair as written: a side that tells case apart gets a name renamed
/// only in case on the other side, as that side has it now. A row can only be switched off
/// after the comparison, never given another action, so the rules are all a run can do.
/// Returns what [`compare_maps`] takes: the two sides as they are, or neither ignoring case.
fn case_folds((left_ignores, right_ignores): (bool, bool), rules: &SyncRules) -> (bool, bool) {
    let right_written = rules.left_only == LeftOnlyAction::CopyToRight
        || rules.right_only == RightOnlyAction::DeleteRight
        || rules.left_newer == NewerAction::CopyToRight
        || rules.right_newer == NewerAction::CopyToRight;
    let left_written = rules.left_only == LeftOnlyAction::DeleteLeft
        || rules.right_only == RightOnlyAction::CopyToLeft
        || rules.left_newer == NewerAction::CopyToLeft
        || rules.right_newer == NewerAction::CopyToLeft;
    if (left_ignores && left_written) || (right_ignores && right_written) { (left_ignores, right_ignores) } else { (false, false) }
}

/// An item of a side, in the order [`compare_maps`] pairs them: its key (its path, or the path
/// in lowercase where case is ignored), its own path when that differs from the key, and itself.
type Keyed = (String, Option<String>, ScannedItem);

/// The items of `side` by their key, in its order (see [`Keyed`]). Items whose paths differ only
/// in case keep the order they had.
fn keyed(side: Scanned, fold: bool) -> Box<dyn Iterator<Item = Keyed>> {
    // A path with no capital (nor any letter past ASCII) is its own key. Each byte is looked at,
    // without stopping at the first capital, which runs three times as fast.
    let plain = |path: &str| !path.bytes().fold(false, |other, b| other | b.is_ascii_uppercase() | !b.is_ascii());
    // A side all of such paths is in its order already, as it is read.
    if !fold || side.keys().all(|path| plain(path)) {
        return Box::new(side.into_iter().map(|(path, item)| (path, None, item)));
    }
    let mut items: Vec<Keyed> = side
        .into_iter()
        .map(|(path, item)| {
            if plain(&path) {
                return (path, None, item);
            }
            let mut key = String::with_capacity(path.len());
            lower_into(&mut key, &path);
            let own = (key != path).then_some(path);
            (key, own, item)
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0));
    Box::new(items.into_iter())
}

/// What a comparison answers for a pair whose sides overlap (see [`SyncLocation::overlaps`]).
fn overlap_refused(left: &SyncLocation, right: &SyncLocation) -> String {
    tr!("sync.the_two_folders_of_a", left = left.display_label(), right = right.display_label())
}

pub fn start_compare(s: &mut State) {
    if s.sync.is_busy() || task_running(s) {
        return;
    }
    // A path typed in a folder field and not taken yet (with Enter, or by leaving the field)
    // is the folder compared.
    let typed: Vec<(u64, Side)> = s.sync.side_edits.keys().copied().collect();
    for (pair, side) in typed {
        side_typed(s, pair, side);
    }
    // One that isn't a folder stays in its field, which says so, to be fixed first.
    if !s.sync.side_edits.is_empty() {
        return;
    }
    if !s.sync.pairs.iter().any(|p| p.left.is_some() && p.right.is_some()) {
        crate::fail(s, t!("sync.select_at_least_one_folder").into());
        return;
    }

    s.sync.job_seq += 1;
    let job = s.sync.job_seq;
    let cancel = Arc::new(AtomicBool::new(false));
    s.sync.cancel = Some(cancel.clone());
    s.sync.phase = SyncPhase::Comparing;
    s.sync.clear_rows();
    s.sync.filtered_out_count = 0;
    s.sync.hit_max_depth = false;
    s.sync.progress_text = t!("sync.reading_folders").into();
    s.sync.open_menu = None;

    let options = s.sync.options.clone();
    let pairs = s.sync.pairs.clone();
    let mut setup = Setup::of(s, &pairs);

    background(s, move |emit| {
        let result = catch_panic(t!("sync.compare_folders"), || {
            setup.open(emit)?;
            let (rows, hit_max_depth) = compare(&setup, &pairs, &options, &cancel, &|text| emit(Msg::Sync(Answer::CompareProgress { job, text })))?;
            // What the filter left out is each row it made a filtered one.
            let filtered_out = rows.iter().filter(|r| r.status == RowStatus::Filtered).count();
            Ok((rows, filtered_out, hit_max_depth))
        });
        emit(Msg::Sync(Answer::CompareFinished { job, result }));
    });
}

/// Whether a scheduled task runs, here or in a run with no window, which says so: one comparison
/// or run goes at a time.
fn task_running(s: &mut State) -> bool {
    let running = s.tasks.sched.running.is_some() || s.tasks.sched.in_background();
    if running {
        s.status = t!("sync.a_scheduled_task_is_running").into();
    }
    running
}

/// What a comparison and a run take from the app, gathered on the window's thread (see
/// [`Setup::of`]) so that either can then go on any other: the one the Sync tab starts, or a
/// scheduled task's.
pub struct Setup {
    pub show_hidden: bool,
    pub skip_recycle_bin: bool,
    pub segmented: bool,
    pub at_once: AtOnce,
    pub pool: Arc<Pool>,
    pub servers: Vec<Server>,
    /// The Drive accounts the pairs use, as taken, until [`Setup::open`] opens them.
    accounts: HashMap<String, AccountRef>,
    /// The Drive accounts opened, by e-mail.
    drives: HashMap<String, Arc<Drive>>,
}

impl Setup {
    /// What `pairs` (those with both sides set) need from the app, and Opções' settings. On the
    /// window's thread; [`Setup::open`] then opens the Drive accounts off it.
    pub fn of(s: &State, pairs: &[FolderPair]) -> Setup {
        Setup::with(&s.settings, s.servers.pool.clone(), s.servers.list.clone(), pairs, |email| s.drives.get(email).cloned())
    }

    /// The same from values, for a run with no window (`tasks::run_in_background`): `kept` gives
    /// the Drive already open for an account, if any.
    pub fn with(settings: &crate::settings::Settings, pool: Arc<Pool>, servers: Vec<Server>, pairs: &[FolderPair], kept: impl Fn(&str) -> Option<Arc<Drive>>) -> Setup {
        let mut accounts = HashMap::new();
        for pair in pairs.iter().filter(|p| p.left.is_some() && p.right.is_some()) {
            for loc in [&pair.left, &pair.right].into_iter().flatten() {
                if let SyncLocation::Drive { email, .. } = loc {
                    accounts.entry(email.clone()).or_insert_with(|| AccountRef { email: email.clone(), kept: kept(email) });
                }
            }
        }
        Setup {
            show_hidden: settings.show_hidden,
            skip_recycle_bin: settings.skip_recycle_bin,
            segmented: settings.segmented_downloads,
            at_once: AtOnce { uploads: settings.uploads.into(), downloads: settings.downloads.into(), disk: DISK_AT_ONCE, bin: BIN_AT_ONCE },
            pool,
            servers,
            accounts,
            drives: HashMap::new(),
        }
    }

    /// Opens the Drive accounts the pairs use, those not opened yet: off the window's thread,
    /// before [`compare`] or [`run`]. The first that can't be opened is the error.
    pub fn open(&mut self, emit: &dyn Fn(Msg)) -> Result<(), String> {
        for (email, account) in std::mem::take(&mut self.accounts) {
            let drive = account.open(emit)?;
            self.drives.insert(email, drive);
        }
        Ok(())
    }
}

/// Compares each of `pairs` with both sides set, on the calling thread: reads the two sides and
/// says what the rules of `options` do with each item. The rows are numbered in order from 0.
/// `say` hears how far it got. A side whose folder isn't there, or whose account or server is
/// gone, is an error, as is a cancel: a comparison stopped half way says nothing true about what
/// is missing. With the rows, whether a side reached [`MAX_DEPTH`] and wasn't read deeper.
pub fn compare(setup: &Setup, pairs: &[FolderPair], options: &SyncOptions, cancel: &AtomicBool, say: &dyn Fn(String)) -> Result<(Vec<CompareRow>, bool), String> {
    catch_panic(t!("sync.compare_folders"), || {
        let valid_pairs: Vec<(usize, &SyncLocation, &SyncLocation)> =
            pairs.iter().enumerate().filter_map(|(i, p)| Some((i, p.left.as_ref()?, p.right.as_ref()?))).collect();
        if valid_pairs.is_empty() {
            return Err(t!("sync.select_at_least_one_folder").into());
        }
        let now = SystemTime::now();
        let mut all_rows = Vec::new();
        let hit_max_depth = AtomicBool::new(false);

        // Before any pair is read: asked here, off the window's thread, for it asks the disk.
        if let Some((_, left_loc, right_loc)) = valid_pairs.iter().find(|(_, left_loc, right_loc)| left_loc.overlaps(right_loc)) {
            return Err(overlap_refused(left_loc, right_loc));
        }

        for (pair_index, left_loc, right_loc) in valid_pairs {
            if cancel.load(Ordering::Relaxed) {
                return Err(t!("sync.comparison_cancelled").into());
            }
            say(t!("sync.reading_folders").into());
            let reading = |seen: usize| say(tn!("sync.reading_folders_count", seen));
            let (left_map, right_map) =
                scan_both_inner(left_loc, right_loc, &options.filter, setup.show_hidden, &setup.pool, &setup.servers, &setup.drives, cancel, &hit_max_depth, &reading)?;
            if cancel.load(Ordering::Relaxed) {
                return Err(t!("sync.comparison_cancelled").into());
            }

            say(t!("sync.comparing_differences").into());
            let checking = |done: usize, total: usize| say(tr!("sync.comparing_content_done_of_total", done, total));
            let folds = case_folds((ignores_case(left_loc, &setup.servers), ignores_case(right_loc, &setup.servers)), &options.effective_rules());
            let (mut rows, _) = compare_maps(pair_index, left_loc, right_loc, left_map, right_map, folds, options, now, cancel, &checking);
            if cancel.load(Ordering::Relaxed) {
                return Err(t!("sync.comparison_cancelled").into());
            }
            all_rows.append(&mut rows);
        }

        for (idx, row) in all_rows.iter_mut().enumerate() {
            row.id = idx;
        }
        Ok((all_rows, hit_max_depth.load(Ordering::Relaxed)))
    })
}

/// Scans `root` with an optional `max_depth` (`1` = direct children only, `None` =
/// [`MAX_DEPTH`]) so callers that only need shallow trees don't walk deeper folders. Returns the
/// scanned map and whether [`MAX_DEPTH`] was hit (deeper subfolders were skipped).
#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_location_limited(
    root: &SyncLocation,
    filter: &SyncFilter,
    show_hidden: bool,
    max_depth: Option<usize>,
    pool: &Pool,
    servers_list: &[Server],
    drives: &HashMap<String, Arc<Drive>>,
    cancel: &AtomicBool,
    seen: &AtomicUsize,
) -> Result<(Scanned, bool), String> {
    let hit = AtomicBool::new(false);
    let scanned = scan_location_inner(root, filter, show_hidden, max_depth, pool, servers_list, drives, cancel, seen, &hit)?;
    Ok((scanned, hit.load(Ordering::Relaxed)))
}

#[allow(clippy::too_many_arguments)]
fn scan_location_inner(
    root: &SyncLocation,
    filter: &SyncFilter,
    show_hidden: bool,
    max_depth: Option<usize>,
    pool: &Pool,
    servers_list: &[Server],
    drives: &HashMap<String, Arc<Drive>>,
    cancel: &AtomicBool,
    seen: &AtomicUsize,
    hit_max_depth: &AtomicBool,
) -> Result<Scanned, String> {
    let depth_limit = max_depth.map_or(MAX_DEPTH, |d| d.saturating_sub(1).min(MAX_DEPTH));
    let mut out = BTreeMap::new();
    match root {
        SyncLocation::Local(dir) => {
            if !dir.is_dir() {
                return Err(tr!("sync.folder_not_found_dir", dir = dir.display()));
            }
            return scan_local(dir, filter, show_hidden, depth_limit, cancel, seen, hit_max_depth);
        }
        SyncLocation::Drive { email, shared_drive_id, path, .. } => {
            let drive = drives
                .get(email)
                .ok_or_else(|| tr!("sync.account_not_connected_email", email))?;
            let folder_id = path
                .last()
                .map(|(id, _)| id.as_str())
                .or(shared_drive_id.as_deref())
                .unwrap_or("root");
            let found = scan_drive(drive, folder_id, shared_drive_id.as_deref(), filter, depth_limit, cancel, seen, hit_max_depth)?;
            // A folder deleted or in the trash lists as empty, and a mirror from it would
            // delete everything on the other side: asked of the folder itself, only then, so
            // the usual comparison pays nothing for it.
            if found.is_empty() && !path.is_empty() && !cancel.load(Ordering::Relaxed) && !drive.status(folder_id).is_ok_and(|st| !st.trashed) {
                return Err(tr!("sync.folder_not_found_dir", dir = root.display_label()));
            }
            return Ok(found);
        }
        SyncLocation::Server { server_id, path, .. } => {
            let server = servers_list
                .iter()
                .find(|sv| sv.id == *server_id)
                .ok_or_else(|| t!("sync.server_not_found").to_string())?;
            let base = server.path(path);
            servers::with(pool, server, |conn| {
                scan_server_dir_limited(conn, &base, "", 0, depth_limit, filter, show_hidden, cancel, seen, hit_max_depth, &mut out)?;
                // Some services list a folder that isn't there as empty (those that only know
                // the paths of files, like B2): asked of the folder itself, as on Drive above.
                // Only a clear "not there" is an error; a service that can't say leaves it be.
                if out.is_empty() && !path.is_empty() && !cancel.load(Ordering::Relaxed) && matches!(conn.stat(&base), Ok(None)) {
                    return Err(tr!("sync.folder_not_found_dir", dir = root.display_label()));
                }
                Ok(())
            })?;
        }
    }
    Ok(out)
}

/// Reads the two sides of a pair at the same time, each on its own thread, unless both are the
/// same server: that one is asked for one folder at a time. `tell` hears how many items were
/// seen so far, a few times a second.
#[allow(clippy::too_many_arguments)]
fn scan_both_inner(
    left: &SyncLocation,
    right: &SyncLocation,
    filter: &SyncFilter,
    show_hidden: bool,
    pool: &Pool,
    servers_list: &[Server],
    drives: &HashMap<String, Arc<Drive>>,
    cancel: &AtomicBool,
    hit_max_depth: &AtomicBool,
    tell: &dyn Fn(usize),
) -> Result<(Scanned, Scanned), String> {
    let seen = AtomicUsize::new(0);
    let scan = |loc: &SyncLocation| scan_location_inner(loc, filter, show_hidden, None, pool, servers_list, drives, cancel, &seen, hit_max_depth);
    let reading = || tell(seen.load(Ordering::Relaxed));
    let failed = || Err::<Scanned, String>(t!("sync.internal_error_reading_the_folder").into());
    let one_server = matches!((left, right), (SyncLocation::Server { server_id: a, .. }, SyncLocation::Server { server_id: b, .. }) if a == b);
    let (l, r) = std::thread::scope(|sc| {
        if one_server {
            let both = sc.spawn(|| (scan(left), scan(right)));
            wait_telling(|| both.is_finished(), reading);
            both.join().unwrap_or_else(|_| (failed(), failed()))
        } else {
            let (l, r) = (sc.spawn(|| scan(left)), sc.spawn(|| scan(right)));
            wait_telling(|| l.is_finished() && r.is_finished(), reading);
            (l.join().unwrap_or_else(|_| failed()), r.join().unwrap_or_else(|_| failed()))
        }
    });
    Ok((l?, r?))
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn scan_both(
    left: &SyncLocation,
    right: &SyncLocation,
    filter: &SyncFilter,
    show_hidden: bool,
    pool: &Pool,
    servers_list: &[Server],
    drives: &HashMap<String, Arc<Drive>>,
    cancel: &AtomicBool,
    tell: &dyn Fn(usize),
) -> Result<(Scanned, Scanned), String> {
    let hit = AtomicBool::new(false);
    scan_both_inner(left, right, filter, show_hidden, pool, servers_list, drives, cancel, &hit, tell)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn scan_location(
    root: &SyncLocation,
    filter: &SyncFilter,
    show_hidden: bool,
    pool: &Pool,
    servers_list: &[Server],
    drives: &HashMap<String, Arc<Drive>>,
    cancel: &AtomicBool,
    seen: &AtomicUsize,
) -> Result<Scanned, String> {
    scan_location_limited(root, filter, show_hidden, None, pool, servers_list, drives, cancel, seen).map(|(s, _)| s)
}

/// Waits until `done` says so, calling `tell` a few times a second meanwhile.
fn wait_telling(done: impl Fn() -> bool, tell: impl Fn()) {
    let mut told = std::time::Instant::now();
    while !done() {
        std::thread::sleep(Duration::from_millis(5));
        if told.elapsed() >= Duration::from_millis(150) {
            tell();
            told = std::time::Instant::now();
        }
    }
}

fn join_rel(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

/// A folder still to be read: where it is (a path, a Drive id), its path from the root of its
/// side, and how deep it sits.
struct Folder<A> {
    at: A,
    rel: String,
    depth: usize,
}

/// What [`walk`] still has to read.
struct Walking<A> {
    queue: Vec<Folder<A>>,
    /// Folders being read now: with none, and an empty queue, the tree is read.
    reading: usize,
    error: Option<String>,
}

/// Reads a tree of folders, `readers` of them at a time: `read` lists one folder, giving the
/// items it holds and the folders inside to read next. Listing a folder is mostly waiting (for
/// the disk, a share on the network, Google), so several at once take a fraction of the time
/// one by one does. The first error ends the reading and is the answer: a side that wasn't all
/// read can't say what is missing from it.
#[cfg(test)]
fn walk<A: Send>(
    root: A,
    readers: usize,
    cancel: &AtomicBool,
    read: impl Fn(&Folder<A>, &mut Vec<(String, ScannedItem)>, &mut Vec<Folder<A>>) -> Result<(), String> + Sync,
) -> Result<Scanned, String> {
    let hit = AtomicBool::new(false);
    walk_limited(root, readers, MAX_DEPTH, cancel, &hit, read)
}

fn walk_limited<A: Send>(
    root: A,
    readers: usize,
    depth_limit: usize,
    cancel: &AtomicBool,
    hit_max_depth: &AtomicBool,
    read: impl Fn(&Folder<A>, &mut Vec<(String, ScannedItem)>, &mut Vec<Folder<A>>) -> Result<(), String> + Sync,
) -> Result<Scanned, String> {
    let state = Mutex::new(Walking { queue: vec![Folder { at: root, rel: String::new(), depth: 0 }], reading: 0, error: None });
    let woken = Condvar::new();
    let work = || {
        let mut items = Vec::new();
        loop {
            let folder = {
                let mut w = state.lock().unwrap();
                loop {
                    if let Some(next) = w.queue.pop() {
                        w.reading += 1;
                        break next;
                    }
                    if w.reading == 0 {
                        return items;
                    }
                    w = woken.wait(w).unwrap();
                }
            };
            let mut inside = Vec::new();
            // A panic must still count the folder as read, or the other readers wait for ever.
            let done = if cancel.load(Ordering::Relaxed) { Ok(()) } else { catch_panic(t!("sync.read_the_folder"), || read(&folder, &mut items, &mut inside)) };
            let mut w = state.lock().unwrap();
            w.reading -= 1;
            match done {
                Ok(()) if w.error.is_none() && !cancel.load(Ordering::Relaxed) => {
                    for f in inside {
                        if f.depth <= depth_limit {
                            w.queue.push(f);
                        } else if f.depth > MAX_DEPTH {
                            hit_max_depth.store(true, Ordering::Relaxed);
                        }
                    }
                }
                Ok(()) => w.queue.clear(),
                Err(e) => {
                    w.error.get_or_insert(e);
                    w.queue.clear();
                }
            }
            drop(w);
            woken.notify_all();
        }
    };
    let found: Vec<_> = std::thread::scope(|sc| {
        let readers: Vec<_> = (0..readers.max(1)).map(|_| sc.spawn(work)).collect();
        readers.into_iter().flat_map(|r| r.join().unwrap_or_default()).collect()
    });
    match state.into_inner().unwrap().error {
        Some(e) => Err(e),
        None => Ok(found.into_iter().collect()),
    }
}

/// Whether the folder at `rel` is a row of the comparison, and whether what it holds is read.
fn folder_part(filter: &SyncFilter, rel: &str) -> (bool, bool) {
    if filter.root_only {
        return (false, false);
    }
    let excluded = filter.is_dir_excluded(rel);
    (!excluded, !(excluded && filter.skip_filtered_dirs))
}

/// How many folders of the computer (or of a share on the network) are read at a time.
fn local_readers() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).min(8)
}

/// How many Drive folders are listed at a time, as when items are dragged out of the app.
const DRIVE_READERS: usize = 6;

fn scan_local(
    root: &Path,
    filter: &SyncFilter,
    show_hidden: bool,
    depth_limit: usize,
    cancel: &AtomicBool,
    seen: &AtomicUsize,
    hit_max_depth: &AtomicBool,
) -> Result<Scanned, String> {
    walk_limited(root.to_path_buf(), local_readers(), depth_limit, cancel, hit_max_depth, |folder, items, inside| {
        let mut entries = Vec::new();
        crate::model::read_local_each(&folder.at, show_hidden, |e, link| entries.push((e, link))).map_err(|e| e.to_string())?;
        seen.fetch_add(entries.len(), Ordering::Relaxed);
        for (e, link) in entries {
            let rel = join_rel(&folder.rel, &e.name);
            let meta = SideMeta { id: e.id, size: e.size, modified: e.modified, md5: None, drive_file: None };
            if link {
                // Always a row where folders are rows, whatever the filter says of its name:
                // it is what tells the comparison to leave that path alone on both sides.
                if !filter.root_only {
                    items.push((rel, ScannedItem { is_dir: true, link: true, meta: SideMeta { size: None, ..meta } }));
                }
            } else if e.is_dir {
                let (listed, read) = folder_part(filter, &rel);
                if read {
                    inside.push(Folder { at: folder.at.join(&e.name), rel: rel.clone(), depth: folder.depth + 1 });
                }
                if listed {
                    items.push((rel, ScannedItem { is_dir: true, link: false, meta }));
                }
            } else {
                items.push((rel, ScannedItem { is_dir: false, link: false, meta }));
            }
        }
        Ok(())
    })
}

/// Whether a Drive item is a shortcut to a folder: it lists as a folder, with the folder it
/// opens as its target.
fn drive_link(is_dir: bool, target: Option<&str>) -> bool {
    is_dir && target.is_some()
}

#[allow(clippy::too_many_arguments)]
fn scan_drive(
    drive: &Drive,
    root_id: &str,
    shared_drive: Option<&str>,
    filter: &SyncFilter,
    depth_limit: usize,
    cancel: &AtomicBool,
    seen: &AtomicUsize,
    hit_max_depth: &AtomicBool,
) -> Result<Scanned, String> {
    walk_limited(root_id.to_string(), DRIVE_READERS, depth_limit, cancel, hit_max_depth, |folder, items, inside| {
        let mut files = Vec::new();
        drive.list(&folder.at, shared_drive, |page, _| {
            seen.fetch_add(page.len(), Ordering::Relaxed);
            files.extend(page);
            !cancel.load(Ordering::Relaxed)
        })?;
        for f in files {
            let rel = join_rel(&folder.rel, &f.name);
            if drive_link(f.is_dir, f.target.as_deref()) {
                // A shortcut to a folder: a row by its own id, never the id of the folder it
                // points to, which a deletion would then send to the trash with all it holds.
                if !filter.root_only {
                    let meta = SideMeta { id: f.id.clone(), size: None, modified: f.modified, md5: None, drive_file: Some(Box::new(f)) };
                    items.push((rel, ScannedItem { is_dir: true, link: true, meta }));
                }
            } else if f.is_dir {
                let (listed, read) = folder_part(filter, &rel);
                if read {
                    inside.push(Folder { at: f.id.clone(), rel: rel.clone(), depth: folder.depth + 1 });
                }
                if listed {
                    let meta = SideMeta { id: f.id.clone(), size: None, modified: f.modified, md5: None, drive_file: Some(Box::new(f)) };
                    items.push((rel, ScannedItem { is_dir: true, link: false, meta }));
                }
            } else {
                let meta = SideMeta { id: f.id.clone(), size: f.size, modified: f.modified, md5: f.md5.clone(), drive_file: Some(Box::new(f)) };
                items.push((rel, ScannedItem { is_dir: false, link: false, meta }));
            }
        }
        Ok(())
    })
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn scan_server_dir(
    conn: &mut dyn openexplorer_remote::Conn,
    remote_dir: &str,
    prefix: &str,
    depth: usize,
    filter: &SyncFilter,
    show_hidden: bool,
    cancel: &AtomicBool,
    seen: &AtomicUsize,
    out: &mut BTreeMap<String, ScannedItem>,
) -> Result<(), String> {
    let hit = AtomicBool::new(false);
    scan_server_dir_limited(conn, remote_dir, prefix, depth, MAX_DEPTH, filter, show_hidden, cancel, seen, &hit, out)
}

#[allow(clippy::too_many_arguments)]
fn scan_server_dir_limited(
    conn: &mut dyn openexplorer_remote::Conn,
    remote_dir: &str,
    prefix: &str,
    depth: usize,
    depth_limit: usize,
    filter: &SyncFilter,
    show_hidden: bool,
    cancel: &AtomicBool,
    seen: &AtomicUsize,
    hit_max_depth: &AtomicBool,
    out: &mut BTreeMap<String, ScannedItem>,
) -> Result<(), String> {
    if depth > depth_limit || cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    let items = conn.list(remote_dir)?;
    seen.fetch_add(items.len(), Ordering::Relaxed);
    // A server that lists many folders in one request reads the ones in here ahead.
    if !filter.root_only && depth < depth_limit && items.iter().any(|it| it.is_dir) {
        conn.read_ahead(remote_dir);
    }
    for item in items {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        if !show_hidden && item.name.starts_with('.') {
            continue;
        }
        let rel = join_rel(prefix, &item.name);
        let child_remote = servers::child(remote_dir, &item.name);
        if item.is_dir {
            if filter.root_only {
                continue;
            }
            // A link to a folder lists as the folder it points to. It is a row, whatever the
            // filter says of its name, and is not gone through: as the app's other walks, which
            // one back up would send round for ever, and for what is there to stay there.
            if item.link {
                out.insert(rel, ScannedItem { is_dir: true, link: true, meta: SideMeta { id: child_remote, size: None, modified: item.modified, md5: None, drive_file: None } });
                continue;
            }
            if filter.skip_filtered_dirs && filter.is_dir_excluded(&rel) {
                continue;
            }
            if !filter.is_dir_excluded(&rel) {
                out.insert(
                    rel.clone(),
                    ScannedItem {
                        is_dir: true,
                        link: false,
                        meta: SideMeta { id: child_remote.clone(), size: None, modified: item.modified, md5: None, drive_file: None },
                    },
                );
            }
            if depth < depth_limit {
                scan_server_dir_limited(conn, &child_remote, &rel, depth + 1, depth_limit, filter, show_hidden, cancel, seen, hit_max_depth, out)?;
            } else if depth >= MAX_DEPTH {
                hit_max_depth.store(true, Ordering::Relaxed);
            }
        } else {
            out.insert(
                rel,
                ScannedItem {
                    is_dir: false,
                    link: false,
                    meta: SideMeta { id: child_remote, size: item.size, modified: item.modified, md5: None, drive_file: None },
                },
            );
        }
    }
    Ok(())
}

/// How much of a file is read at a time to compare its content.
const CONTENT_CHUNK: usize = 1 << 20;

/// Reads until `buf` is full or the file ends.
fn fill(file: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match file.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

fn compute_local_md5(path: &Path, buf: &mut [u8], cancel: &AtomicBool) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Md5::new();
    loop {
        let n = fill(&mut file, buf).ok()?;
        if n == 0 {
            break;
        }
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Some(digest.iter().map(|b| format!("{b:02x}")).collect())
}

fn resolve_md5(loc: &SyncLocation, rel_path: &str, meta: &SideMeta, buf: &mut [u8], cancel: &AtomicBool) -> Option<String> {
    if let Some(h) = &meta.md5 {
        return Some(h.to_ascii_lowercase());
    }
    if let SyncLocation::Local(root) = loc {
        return compute_local_md5(&local_join_rel(root, rel_path), buf, cancel);
    }
    None
}

/// Whether two files on the computer hold the same bytes. They are read side by side and the
/// reading stops at the first difference, so no hash is worked out.
fn same_bytes(a: &Path, b: &Path, bufs: &mut (Vec<u8>, Vec<u8>), cancel: &AtomicBool) -> std::io::Result<bool> {
    let (mut a, mut b) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    loop {
        let (n, m) = (fill(&mut a, &mut bufs.0)?, fill(&mut b, &mut bufs.1)?);
        if n != m || bufs.0[..n] != bufs.1[..m] || cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

/// Whether the file at `rel_path` holds the same content on both sides, as far as that can be
/// known: a side with no MD5 and not on the computer (a server) can't say.
fn same_content(
    left_loc: &SyncLocation,
    right_loc: &SyncLocation,
    rel_path: &str,
    l: &SideMeta,
    r: &SideMeta,
    bufs: &mut (Vec<u8>, Vec<u8>),
    cancel: &AtomicBool,
) -> bool {
    if let (SyncLocation::Local(a), SyncLocation::Local(b)) = (left_loc, right_loc) {
        return same_bytes(&local_join_rel(a, rel_path), &local_join_rel(b, rel_path), bufs, cancel).unwrap_or(false);
    }
    let left = resolve_md5(left_loc, rel_path, l, &mut bufs.0, cancel);
    left.is_some() && left == resolve_md5(right_loc, rel_path, r, &mut bufs.0, cancel)
}

/// Which of `rows[which[i]]` hold the same content on both sides, checked on several threads
/// at once: reading the files is nearly all of what a comparison by content costs. `progress`
/// hears how many are done, of how many.
fn same_content_rows(
    rows: &[CompareRow],
    which: &[usize],
    left_loc: &SyncLocation,
    right_loc: &SyncLocation,
    cancel: &AtomicBool,
    progress: &dyn Fn(usize, usize),
) -> Vec<bool> {
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let check = || {
        let mut bufs = (vec![0u8; CONTENT_CHUNK], vec![0u8; CONTENT_CHUNK]);
        let mut same = Vec::new();
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= which.len() || cancel.load(Ordering::Relaxed) {
                return same;
            }
            let row = &rows[which[i]];
            if let (Some(l), Some(r)) = (&row.left, &row.right)
                && same_content(left_loc, right_loc, &row.rel_path, l, r, &mut bufs, cancel)
            {
                same.push(i);
            }
            done.fetch_add(1, Ordering::Relaxed);
        }
    };
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8).min(which.len());
    let mut out = vec![false; which.len()];
    std::thread::scope(|sc| {
        let workers: Vec<_> = (0..threads).map(|_| sc.spawn(check)).collect();
        wait_telling(|| workers.iter().all(|w| w.is_finished()), || progress(done.load(Ordering::Relaxed), which.len()));
        for i in workers.into_iter().flat_map(|w| w.join().unwrap_or_default()) {
            out[i] = true;
        }
    });
    out
}

/// The file `to` replaces on the computer, under the name it has there: where letter case isn't
/// told apart the source's spelling may differ, and a replacement written beside it and renamed
/// over it would take that spelling, where writing into it kept the file's own. A link is left
/// as named: its target's name is another file's.
fn keep_name(to: PathBuf) -> PathBuf {
    if !std::fs::symlink_metadata(&to).is_ok_and(|m| m.is_file()) {
        return to;
    }
    match std::fs::canonicalize(&to).ok().and_then(|real| real.file_name().map(|n| n.to_owned())) {
        Some(name) => to.with_file_name(name),
        None => to,
    }
}

/// Writes a file of the computer through `fill`, dated `modified`. Into a part file that takes
/// the name once whole, as a copy on the disk does, with the replaced file's permissions (an
/// executable stays one). A link is written through: the rename would put a file in its place.
fn write_local(to: &Path, modified: Option<SystemTime>, fill: impl FnOnce(&mut std::fs::File) -> Result<(), String>) -> Result<(), String> {
    let link = std::fs::symlink_metadata(to).is_ok_and(|m| m.file_type().is_symlink());
    let part = if link { to.to_path_buf() } else { crate::ops::part_path(to) };
    let got = (|| {
        let mut f = std::fs::File::create(&part).map_err(|e| e.to_string())?;
        if !link && let Ok(old) = std::fs::metadata(to) {
            let _ = f.set_permissions(old.permissions());
        }
        fill(&mut f)?;
        if let Some(modified) = modified {
            let _ = f.set_modified(modified);
        }
        drop(f);
        if link { Ok(()) } else { std::fs::rename(&part, to).map_err(|e| e.to_string()) }
    })();
    if got.is_err() && !link {
        let _ = std::fs::remove_file(&part);
    }
    got
}

fn local_join_rel(root: &Path, rel_path: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    for seg in rel_path.split('/') {
        if !seg.is_empty() {
            p.push(seg);
        }
    }
    p
}

#[allow(clippy::too_many_arguments)]
fn compare_maps(
    pair_index: usize,
    left_loc: &SyncLocation,
    right_loc: &SyncLocation,
    left: BTreeMap<String, ScannedItem>,
    right: BTreeMap<String, ScannedItem>,
    // Whether the left side and the right side ignore case (see [`ignores_case`]).
    (left_folds, right_folds): (bool, bool),
    options: &SyncOptions,
    now: SystemTime,
    cancel: &AtomicBool,
    progress: &dyn Fn(usize, usize),
) -> (Vec<CompareRow>, usize) {
    use std::cmp::Ordering::{Greater, Less};
    let rules = options.effective_rules();
    let mut rows = Vec::with_capacity(left.len().max(right.len()));
    let mut filtered_out = 0usize;
    // The rows of files with the same size on both sides, still to be told apart by content.
    let mut by_content = Vec::new();
    // The paths (keys) that are a link to a folder on either side. Nothing at one or under it
    // is copied or deleted on any side: the side with the link read nothing there, so what the
    // other side holds would pass for missing from it, and a mirror would delete it.
    let mut links: std::collections::HashSet<String> = std::collections::HashSet::new();
    let under_a_link = |links: &std::collections::HashSet<String>, path: &str| path.match_indices('/').any(|(at, _)| links.contains(&path[..at]));

    // Where a side ignores case, `Docs/a.txt` on one side and `docs/a.txt` on the other are one
    // file: taken for two, a mirror copies one onto the other and then deletes it. So the sides
    // pair by the path in lowercase, and a row goes by one path, which every action on both
    // sides is made of: the spelling of the side that tells case apart, which only that one
    // finds, or the right's when both ignore it. A side that ignores case finds it either way.
    let fold = left_folds || right_folds;
    let spell_left = right_folds && !left_folds;
    // A folder of both sides spelled otherwise on one, by its key: what is in it on one side
    // alone goes in it as the row spells it. Copied to a side that tells case apart as the
    // other side spells it, it would make a second folder next to it, for good.
    let mut respelled: HashMap<String, String> = HashMap::new();

    // Both sides come sorted by key: one pass takes the next key of either, or of both.
    let (mut left, mut right) = (keyed(left, fold).peekable(), keyed(right, fold).peekable());
    loop {
        let side = match (left.peek(), right.peek()) {
            (None, None) => break,
            (Some(_), None) => Less,
            (None, Some(_)) => Greater,
            (Some((l, ..)), Some((r, ..))) => l.cmp(r),
        };
        let (l_opt, r_opt) = (if side == Greater { None } else { left.next() }, if side == Less { None } else { right.next() });
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Some(key) = l_opt.as_ref().or(r_opt.as_ref()).map(|(key, ..)| key) else { break };

        // Two items of one side by one key (`a.txt` and `A.txt`, from a side that tells case
        // apart) are one on a side that doesn't: whichever were copied there would take the
        // other's place. A file spelled exactly as the other side's pairs with it, as it did
        // before case was ignored; the others are left alone as a link is. Folders are all left
        // alone, with all that is under them: what is in each would pair by one key too.
        let (l_opt, r_opt) = if fold && (left.peek().is_some_and(|(k, ..)| k == key) || right.peek().is_some_and(|(k, ..)| k == key)) {
            let key = key.clone();
            let mut twins: Vec<(bool, Keyed)> = l_opt.into_iter().map(|x| (true, x)).chain(r_opt.map(|x| (false, x))).collect();
            while let Some(x) = left.next_if(|(k, ..)| *k == key) {
                twins.push((true, x));
            }
            while let Some(x) = right.next_if(|(k, ..)| *k == key) {
                twins.push((false, x));
            }
            fn path((_, (key, own, _)): &(bool, Keyed)) -> &str {
                own.as_deref().unwrap_or(key)
            }
            let folders = twins.iter().any(|(_, (_, _, item))| item.is_dir) || under_a_link(&links, &key);
            let exact = (!folders)
                .then(|| twins.iter().enumerate().filter(|(_, t)| t.0).find_map(|(i, l)| twins.iter().position(|r| !r.0 && path(r) == path(l)).map(|j| (i, j))))
                .flatten();
            // Out of the list, the later first.
            let pair = exact.map(|(i, j)| {
                let (a, b) = if i > j { (twins.remove(i), twins.remove(j)) } else { (twins.remove(j), twins.remove(i)) };
                if a.0 { (a.1, b.1) } else { (b.1, a.1) }
            });
            for (on_left, (k, own, item)) in twins {
                let meta = Some(item.meta);
                let (left, right) = if on_left { (meta, None) } else { (None, meta) };
                let rel_path = own.unwrap_or(k);
                rows.push(CompareRow { id: 0, pair_index, rel_path, is_dir: item.is_dir, left, right, action: SyncAction::None, enabled: false, status: RowStatus::Filtered });
                filtered_out += 1;
            }
            match pair {
                Some((l, r)) => (Some(l), Some(r)),
                None => {
                    if folders {
                        links.insert(key);
                    }
                    continue;
                }
            }
        } else {
            (l_opt, r_opt)
        };

        let (key, (l_own, l_opt), (r_own, r_opt)) = match (l_opt, r_opt) {
            (Some((key, l_own, l)), Some((_, r_own, r))) => (key, (l_own, Some(l)), (r_own, Some(r))),
            (Some((key, l_own, l)), None) => (key, (l_own, Some(l)), (None, None)),
            (None, Some((key, r_own, r))) => (key, (None, None), (r_own, Some(r))),
            (None, None) => break,
        };
        let is_dir = l_opt.as_ref().map(|x| x.is_dir).or_else(|| r_opt.as_ref().map(|x| x.is_dir)).unwrap_or(false);
        // The path the row goes by, and the key it is paired by when that is another.
        let (rel_path, key) = if !fold {
            (key, None)
        } else {
            // The spelling the row takes (`None`: its key), and the other side's when both have it.
            let (own, other) = match (l_opt.is_some(), r_opt.is_some()) {
                (true, true) if spell_left => (l_own, Some(r_own)),
                (true, true) => (r_own, Some(l_own)),
                (true, false) => (l_own, None),
                _ => (r_own, None),
            };
            // On one side alone, in its folder as the row of that folder is spelled.
            let moved = match other {
                None => key.rsplit_once('/').and_then(|(parent, _)| respelled.get(parent)).map(|parent| {
                    let own = own.as_deref().unwrap_or(&key);
                    format!("{parent}/{}", own.rsplit_once('/').map_or(own, |(_, name)| name))
                }),
                Some(_) => None,
            };
            let moved_differs = moved.as_deref().is_some_and(|path| path != own.as_deref().unwrap_or(&key));
            let rel_path = moved.or(own);
            let spelled = rel_path.as_deref().unwrap_or(&key);
            if is_dir && (moved_differs || other.as_ref().is_some_and(|other| other.as_deref().unwrap_or(&key) != spelled)) {
                respelled.insert(key.clone(), spelled.to_string());
            }
            match rel_path {
                Some(rel_path) => (rel_path, Some(key)),
                None => (key, None),
            }
        };

        // What the filter leaves out is still a row, for the table to show as filtered: with
        // no action, so nothing copies or deletes it, and a folder it is in is not deleted
        // while it is there (see [`delete_item`]).
        let filtered = |rel_path: String, l_opt: Option<ScannedItem>, r_opt: Option<ScannedItem>| CompareRow {
            id: 0,
            pair_index,
            rel_path,
            is_dir,
            left: l_opt.map(|x| x.meta),
            right: r_opt.map(|x| x.meta),
            action: SyncAction::None,
            enabled: false,
            status: RowStatus::Filtered,
        };

        // A path comes after the folders above it, so a link above this one is noted already.
        // A link on one side is enough, whatever the other has by that name: a file there
        // would else be copied onto the link.
        let link = l_opt.as_ref().is_some_and(|x| x.link) || r_opt.as_ref().is_some_and(|x| x.link);
        let key = key.as_deref().unwrap_or(&rel_path);
        if link || (!links.is_empty() && under_a_link(&links, key)) {
            if link {
                links.insert(key.to_string());
            }
            filtered_out += 1;
            rows.push(filtered(rel_path, l_opt, r_opt));
            continue;
        }

        if is_dir {
            if options.filter.is_dir_excluded(&rel_path) {
                filtered_out += 1;
                rows.push(filtered(rel_path, l_opt, r_opt));
                continue;
            }
            let action = match (&l_opt, &r_opt) {
                (Some(_), None) => rules.left_only.to_sync_action(),
                (None, Some(_)) => rules.right_only.to_sync_action(),
                (Some(_), Some(_)) => SyncAction::None,
                (None, None) => SyncAction::None,
            };
            rows.push(CompareRow {
                id: 0,
                pair_index,
                rel_path,
                is_dir: true,
                left: l_opt.map(|x| x.meta),
                right: r_opt.map(|x| x.meta),
                action,
                enabled: action != SyncAction::None,
                status: RowStatus::of(action),
            });
            continue;
        }

        // The filter. A file on one side alone passes by its name, date and size. One on both
        // sides is a row with something to do if either passes; what may then be copied is
        // settled once the action is known.
        let filter = &options.filter;
        let passes = |x: &ScannedItem| filter.allows_date(x.meta.modified, now) && filter.allows_size(x.meta.size);
        let allowed = filter.allows_name(&rel_path)
            && match (&l_opt, &r_opt) {
                (Some(l), None) => passes(l),
                (None, Some(r)) => passes(r),
                (Some(l), Some(r)) => passes(l) || passes(r),
                (None, None) => false,
            };
        if !allowed {
            filtered_out += 1;
            rows.push(filtered(rel_path, l_opt, r_opt));
            continue;
        }

        let action = match (&l_opt, &r_opt) {
            (Some(_), None) => rules.left_only.to_sync_action(),
            (None, Some(_)) => rules.right_only.to_sync_action(),
            (Some(l), Some(r)) => decide_by_time(&l.meta, &r.meta, &rules),
            (None, None) => SyncAction::None,
        };
        // A copy over a file that is there takes one the filter lets through and replaces
        // one it lets through. By size, neither may be left out: the one copied is what the
        // filter said not to copy, and the one replaced is lost, as much as if it were
        // deleted. By date, the one copied decides: an old copy replaced by a file changed
        // since is what a filter of dates is for.
        if let (Some(l), Some(r)) = (&l_opt, &r_opt) {
            let copied = match action {
                SyncAction::CopyRight => Some((l, r)),
                SyncAction::CopyLeft => Some((r, l)),
                _ => None,
            };
            if copied.is_some_and(|(from, to)| !(filter.allows_date(from.meta.modified, now) && filter.allows_size(from.meta.size) && filter.allows_size(to.meta.size))) {
                filtered_out += 1;
                rows.push(filtered(rel_path, l_opt, r_opt));
                continue;
            }
            if options.compare_hash && l.meta.size == r.meta.size {
                by_content.push(rows.len());
            }
        }

        rows.push(CompareRow {
            id: 0,
            pair_index,
            rel_path,
            is_dir: false,
            left: l_opt.map(|x| x.meta),
            right: r_opt.map(|x| x.meta),
            action,
            enabled: action != SyncAction::None,
            status: RowStatus::of(action),
        });
    }

    // Optional comparison by content: two files that hold the same are equal, whatever their
    // dates say.
    if !by_content.is_empty() {
        let same = same_content_rows(&rows, &by_content, left_loc, right_loc, cancel, progress);
        for (&row, _) in by_content.iter().zip(same).filter(|(_, same)| *same) {
            rows[row].action = SyncAction::None;
            rows[row].enabled = false;
            rows[row].status = RowStatus::Idle;
        }
    }

    // The left side first, as Air Explorer lists them: what it holds (what goes to the right,
    // in a mirror), then what only the right holds (what goes from the right). Each part keeps
    // the order of its paths, so a folder still comes before what is in it; the run orders its
    // own work (see `run_plan`).
    let (mut rows, right_only): (Vec<CompareRow>, Vec<CompareRow>) = rows.into_iter().partition(|r| r.left.is_some());
    rows.extend(right_only);
    (rows, filtered_out)
}

/// What to do with a file both sides have, from its dates and sizes.
fn decide_by_time(l: &SideMeta, r: &SideMeta, rules: &SyncRules) -> SyncAction {
    match (l.modified, r.modified) {
        (Some(lm), Some(rm)) => {
            if lm > rm + TIME_TOLERANCE {
                rules.left_newer.to_sync_action()
            } else if rm > lm + TIME_TOLERANCE {
                rules.right_newer.to_sync_action()
            } else if l.size != r.size {
                // Same timestamp within tolerance, different size: prefer left_newer rule.
                rules.left_newer.to_sync_action()
            } else {
                SyncAction::None
            }
        }
        _ => {
            if l.size != r.size {
                rules.left_newer.to_sync_action()
            } else {
                SyncAction::None
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Execution engine

pub fn start_sync(s: &mut State) {
    if s.sync.is_busy() || task_running(s) {
        return;
    }
    let planned: Vec<CompareRow> = s.sync.rows.iter().filter(|r| to_run(r)).cloned().collect();
    if planned.is_empty() {
        s.status = t!("sync.no_pending_actions_to_run").into();
        return;
    }

    s.sync.job_seq += 1;
    let job = s.sync.job_seq;
    let cancel = Arc::new(AtomicBool::new(false));
    s.sync.cancel = Some(cancel.clone());
    s.sync.phase = SyncPhase::Running;
    s.sync.done_count = 0;
    s.sync.bytes_done = 0;
    s.sync.total_count = planned.len();
    s.sync.progress_text = tr!("sync.syncing_0_of_planned_count", planned_count = planned.len());
    s.sync.open_menu = None;

    let pairs = s.sync.pairs.clone();
    let mut setup = Setup::of(s, &pairs);
    let known = Known::from_comparison(&s.sync.rows, &pairs);

    background(s, move |emit| {
        if let Err(e) = setup.open(emit) {
            for r in &planned {
                emit(Msg::Sync(Answer::RowStatus {
                    job,
                    row_id: r.id,
                    status: RowStatus::Failed(e.clone()),
                    done: 0,
                    total: planned.len(),
                }));
            }
            emit(Msg::Sync(Answer::SyncFinished { job, ok: 0, failed: planned.len(), cancelled: false, undated: 0, kept: 0 }));
            return;
        }
        let total = planned.len();
        let end = run_known(&setup, &pairs, &known, planned, false, &cancel, &mut |changes, done| emit(Msg::Sync(Answer::RowStatuses { job, changes, done, total })));
        let RunEnd { ok, failed, cancelled, undated, kept, .. } = end;
        emit(Msg::Sync(Answer::SyncFinished { job, ok, failed, cancelled, undated, kept }));
    });
}

/// Whether a row of a comparison is to run: switched on, with something to do, and not done
/// already.
fn to_run(r: &CompareRow) -> bool {
    r.enabled && r.action != SyncAction::None && !matches!(r.status, RowStatus::Done)
}

/// How a run ended.
#[derive(Debug, Default)]
pub struct RunEnd {
    /// Each row that ran, by its id, and how it ended: [`RowStatus::Done`],
    /// [`RowStatus::Failed`], or [`RowStatus::Skipped`] for a folder to delete that stayed, for
    /// something was still in it. A row a cancel stopped before it started isn't here.
    #[cfg_attr(not(test), expect(dead_code, reason = "read by the tests; a scheduled task counts from what `told` hears, as the run goes"))]
    pub rows: Vec<(usize, RowStatus)>,
    pub ok: usize,
    pub failed: usize,
    pub cancelled: bool,
    /// Files a server dated itself, for want of a way to keep theirs.
    pub undated: usize,
    /// Folders to delete that stayed, for something was still in them.
    pub kept: usize,
    /// Files a move copied whose original couldn't then be deleted: failed rows too.
    #[cfg_attr(not(test), expect(dead_code, reason = "read by the tests; a scheduled task counts from what `told` hears, as the run goes"))]
    pub move_failed: usize,
}

/// Runs the rows of `rows` (a whole comparison of `pairs`, as [`compare`] gave it) that are
/// switched on, have something to do and aren't done yet, on the calling thread, in the order
/// and as many at a time as the Sync tab's Start does. `told` hears which rows changed status
/// (a few at a time) and how many are done. Stops early when `cancel` is set.
///
/// With `moving`, it is a move: each file copied to the right is deleted from the left once all
/// of its copy is there (never one whose copy failed or was cancelled), and then each folder of
/// the left those files were in goes if nothing is left in it, the deepest first. The left
/// side's own folder always stays.
pub fn run(setup: &Setup, pairs: &[FolderPair], rows: &[CompareRow], moving: bool, cancel: &AtomicBool, told: &mut dyn FnMut(Vec<(usize, RowStatus)>, usize)) -> RunEnd {
    let known = Known::from_comparison(rows, pairs);
    let planned = rows.iter().filter(|r| to_run(r)).cloned().collect();
    run_known(setup, pairs, &known, planned, moving, cancel, told)
}

/// [`run`] of the rows `planned`, with the folders the comparison saw in `known`.
fn run_known(setup: &Setup, pairs: &[FolderPair], known: &Known, planned: Vec<CompareRow>, moving: bool, cancel: &AtomicBool, told: &mut dyn FnMut(Vec<(usize, RowStatus)>, usize)) -> RunEnd {
    let run = Run {
        pairs,
        skip_recycle_bin: setup.skip_recycle_bin,
        segmented: setup.segmented,
        pool: &setup.pool,
        servers: &setup.servers,
        drives: &setup.drives,
        cancel,
        known,
        at_once: setup.at_once,
    };
    // The files a move takes from the left: their row, pair and path.
    let moves: Vec<(usize, usize, String)> = match moving {
        true => planned.iter().filter(|r| r.action == SyncAction::CopyRight && !r.is_dir).map(|r| (r.id, r.pair_index, r.rel_path.clone())).collect(),
        false => Vec::new(),
    };
    let mut rows = Vec::new();
    let (ok, failed, cancelled) = run_plan_moving(&run, planned, moving, &mut |changes, done| {
        rows.extend(changes.iter().filter(|(_, status)| *status != RowStatus::Running).cloned());
        told(changes, done);
    });
    if !moves.is_empty() {
        let moved: std::collections::HashSet<usize> = rows.iter().filter(|(_, status)| *status == RowStatus::Done).map(|(id, _)| *id).collect();
        remove_emptied(&run, moves.into_iter().filter(|(id, _, _)| moved.contains(id)).map(|(_, pair, rel)| (pair, rel)));
    }
    RunEnd {
        rows,
        ok,
        failed,
        cancelled,
        undated: known.undated.load(Ordering::Relaxed),
        kept: known.kept.load(Ordering::Relaxed),
        move_failed: known.move_failed.load(Ordering::Relaxed),
    }
}

/// After a move: each folder of the left the files `moved` (by pair and path) were in, and
/// those above it, goes if nothing is left in it, the deepest first ([`delete_item`] leaves a
/// folder that holds something). Not the left side's own folder. One that won't go stays, and
/// says nothing: no file is lost by it.
fn remove_emptied(run: &Run, moved: impl Iterator<Item = (usize, String)>) {
    let mut folders = std::collections::BTreeSet::new();
    for (pair, rel) in moved {
        let mut at = rel.as_str();
        while let Some((parent, _)) = at.rsplit_once('/') {
            if !folders.insert((pair, parent.to_string())) {
                break;
            }
            at = parent;
        }
    }
    let mut folders: Vec<(usize, String)> = folders.into_iter().collect();
    folders.sort_by_key(|(_, rel)| std::cmp::Reverse(rel.matches('/').count()));
    for (pair, rel) in folders {
        let Some(left) = run.pairs.get(pair).and_then(|p| p.left.as_ref()) else { continue };
        // On Drive a folder goes by its id, which the comparison read; one it didn't see stays.
        let meta = match drive_side(left) {
            Some((side, _)) => match run.known.drive.lock().unwrap().get(&(side, rel.clone())) {
                Some(id) => Some(SideMeta { id: id.clone(), size: None, modified: None, md5: None, drive_file: None }),
                None => continue,
            },
            None => None,
        };
        let _ = catch_panic(t!("sync.sync_item"), || delete_item(left, &rel, true, meta.as_ref(), run.skip_recycle_bin, run.pool, run.servers, run.drives));
    }
}

/// How many files a run copies at the same time, by where they go.
#[derive(Clone, Copy, Debug)]
pub struct AtOnce {
    /// To a cloud or a server: Opções' uploads at once.
    pub uploads: usize,
    /// From a cloud or a server to the computer: Opções' downloads at once.
    pub downloads: usize,
    /// From a folder of the computer to another.
    pub disk: usize,
    /// Files sent to the Recycle Bin in one request.
    pub bin: usize,
}

/// Files copied at once between two folders of the computer: many small files go several
/// times faster than one by one, and past this the disk is what holds them back.
const DISK_AT_ONCE: usize = 4;

/// What a run works with, besides its rows.
struct Run<'a> {
    pairs: &'a [FolderPair],
    skip_recycle_bin: bool,
    segmented: bool,
    pool: &'a Pool,
    servers: &'a [Server],
    drives: &'a HashMap<String, Arc<Drive>>,
    cancel: &'a AtomicBool,
    known: &'a Known,
    at_once: AtOnce,
}

impl Run<'_> {
    /// The two sides of the pair `row` is of.
    fn sides(&self, row: &CompareRow) -> Result<(&SyncLocation, &SyncLocation), String> {
        let pair = self.pairs.get(row.pair_index).ok_or_else(|| t!("sync.invalid_folder_pair").to_string())?;
        match (&pair.left, &pair.right) {
            (Some(left), Some(right)) => Ok((left, right)),
            _ => Err(t!("sync.incomplete_folder_pair").into()),
        }
    }

    /// Does what `row` says. `false` is a folder to delete left where it is, for something
    /// is still in it.
    fn one(&self, row: &CompareRow) -> Result<bool, String> {
        catch_panic(t!("sync.sync_item"), || {
            let (left, right) = self.sides(row)?;
            execute_row(row, left, right, self.skip_recycle_bin, self.segmented, self.pool, self.servers, self.drives, self.cancel, self.known)
        })
    }

    /// Does what `row` says, and of a move (`moving`, a file copied to the right) deletes the
    /// original too, only once all of the copy is there: a copy that failed or was cancelled
    /// leaves it. An original that won't go fails the row, said apart from a failed copy.
    /// A Google Docs, Sheets or Slides file (any of Google's own formats) always stays: what
    /// went is an export to another format, not the file itself.
    fn one_moving(&self, row: &CompareRow, moving: bool) -> Result<bool, String> {
        let done = self.one(row)?;
        let google = row.left.as_ref().and_then(|m| m.drive_file.as_deref()).is_some_and(|f| f.mime.starts_with("application/vnd.google-apps."));
        if !(moving && row.action == SyncAction::CopyRight && !row.is_dir) || google {
            return Ok(done);
        }
        catch_panic(t!("sync.sync_item"), || {
            let (left, _) = self.sides(row)?;
            delete_item(left, &row.rel_path, false, row.left.as_ref(), self.skip_recycle_bin, self.pool, self.servers, self.drives)
        })
        .map_err(|error| {
            self.known.move_failed.fetch_add(1, Ordering::Relaxed);
            tr!("sync.copied_but_the_original_error", error)
        })
    }

    /// How many of `rows`, all copies of files going `way`, run at once: Opções' count for
    /// that way, and for a server one connection fewer than it allows, so the panes can still
    /// list while a run goes on.
    fn workers(&self, way: Way, rows: &[&CompareRow]) -> usize {
        let wanted = match way {
            Way::Disk => self.at_once.disk,
            Way::Up => self.at_once.uploads,
            Way::Down => self.at_once.downloads,
        };
        let mut most = wanted.max(1);
        for row in rows {
            let Ok((left, right)) = self.sides(row) else { continue };
            for side in [left, right] {
                if let SyncLocation::Server { server_id, .. } = side
                    && let Some(server) = self.servers.iter().find(|sv| sv.id == *server_id)
                {
                    most = most.min(server.limit().saturating_sub(1).max(1));
                }
            }
        }
        most.min(rows.len()).max(1)
    }
}

/// How many files go to the Recycle Bin in one request. One request for several files costs
/// less than half of one each; past ten or so more makes no difference, and a request can't
/// be stopped half way, so it is kept short enough for Cancelar to answer soon.
const BIN_AT_ONCE: usize = 25;
/// How many of those requests go at the same time. Two take two thirds of the time of one;
/// four take as long as one.
const BIN_REQUESTS: usize = 2;

impl Run<'_> {
    /// The folder of the computer `row`'s file is deleted from, when what is deleted there
    /// goes to the Recycle Bin: not with the Recycle Bin skipped in Opções, nor on a shared
    /// folder or a network drive, which have none.
    fn bin_of(&self, row: &CompareRow) -> Option<&Path> {
        let (left, right) = self.sides(row).ok()?;
        let side = match row.action {
            SyncAction::DeleteRight => right,
            SyncAction::DeleteLeft => left,
            _ => return None,
        };
        match side {
            SyncLocation::Local(base) if !self.skip_recycle_bin && !crate::network::is_remote(base) => Some(base),
            _ => None,
        }
    }

    /// Sends the files of `rows` to the Recycle Bin in one request, and says how each ended.
    /// A file that is gone already is done. When the request fails, nothing says which file
    /// it was or how far it went, so each file is then deleted by itself and answers for itself.
    fn recycle(&self, rows: &[&CompareRow]) -> Vec<Result<bool, String>> {
        let there: Vec<PathBuf> = rows.iter().filter_map(|row| Some(local_join_rel(self.bin_of(row)?, &row.rel_path))).filter(|path| path.exists()).collect();
        let together = catch_panic(t!("sync.move_to_the_recycle_bin"), || match there.is_empty() {
            true => Ok(()),
            false => trash::delete_all(&there).map_err(|e| e.to_string()),
        });
        match together {
            Ok(()) => rows.iter().map(|_| Ok(true)).collect(),
            Err(_) => rows.iter().map(|row| self.one(row)).collect(),
        }
    }
}

/// Which way a file is copied, which says how many go at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    /// Between two folders of the computer.
    Disk,
    /// To a cloud or a server (from the computer, or from another cloud or server).
    Up,
    /// From a cloud or a server to the computer.
    Down,
}

impl Way {
    fn of(from: &SyncLocation, to: &SyncLocation) -> Way {
        match (from, to) {
            (SyncLocation::Local(_), SyncLocation::Local(_)) => Way::Disk,
            (_, SyncLocation::Local(_)) => Way::Down,
            _ => Way::Up,
        }
    }
}

/// How often a run tells the window what changed: often enough to follow, seldom enough that
/// thousands of small files a second don't each wake it.
const TOLD_EVERY: Duration = Duration::from_millis(40);

/// Runs `planned`, telling `told` which rows changed status (a few at a time) and how many are
/// done. Returns how many went well, how many failed, and whether it was cancelled.
///
/// The order is what keeps it safe: folders are made first (the shallowest first), then files
/// are copied, then files are deleted, then folders (the deepest first). The copies of files
/// go several at a time, each way by its own count, and so do the files sent to the Recycle
/// Bin, several in a request.
///
/// A folder to delete goes only if nothing is left in it once its rows have run; one that
/// stays ends as skipped, and is counted in `run.known.kept`, not as done nor as failed.
#[cfg(test)]
fn run_plan(run: &Run, planned: Vec<CompareRow>, told: &mut dyn FnMut(Vec<(usize, RowStatus)>, usize)) -> (usize, usize, bool) {
    run_plan_moving(run, planned, false, told)
}

/// [`run_plan`], and with `moving` each file copied to the right is then deleted from the
/// left (see [`Run::one_moving`]).
fn run_plan_moving(run: &Run, planned: Vec<CompareRow>, moving: bool, told: &mut dyn FnMut(Vec<(usize, RowStatus)>, usize)) -> (usize, usize, bool) {
    let depth = |r: &CompareRow| r.rel_path.matches('/').count();
    let copies = |r: &CompareRow| matches!(r.action, SyncAction::CopyRight | SyncAction::CopyLeft);
    let mut make: Vec<&CompareRow> = planned.iter().filter(|r| copies(r) && r.is_dir).collect();
    let copy: Vec<&CompareRow> = planned.iter().filter(|r| copies(r) && !r.is_dir).collect();
    // Files deleted from a folder of the computer that has a Recycle Bin go to it together;
    // whether a side has one is asked once, not of each file.
    let mut has_bin: HashMap<(usize, bool), bool> = HashMap::new();
    let (binned, delete): (Vec<&CompareRow>, Vec<&CompareRow>) = planned
        .iter()
        .filter(|r| !copies(r) && !r.is_dir && r.action != SyncAction::None)
        .partition(|r| *has_bin.entry((r.pair_index, r.action == SyncAction::DeleteRight)).or_insert_with(|| run.bin_of(r).is_some()));
    let mut unmake: Vec<&CompareRow> = planned.iter().filter(|r| !copies(r) && r.is_dir && r.action != SyncAction::None).collect();
    make.sort_by_key(|r| depth(r));
    unmake.sort_by_key(|r| std::cmp::Reverse(depth(r)));

    // Each way of copying is a group of its own, so each keeps to its count.
    let way = |r: &CompareRow| match (run.sides(r), r.action) {
        (Ok((left, right)), SyncAction::CopyRight) => Way::of(left, right),
        (Ok((left, right)), _) => Way::of(right, left),
        // No pair to go by: it fails when it runs, whichever group it is in.
        (Err(_), _) => Way::Disk,
    };
    // A job is the rows done in one go: one row, or the files of one request to the Recycle Bin.
    fn each(rows: Vec<&CompareRow>) -> Vec<Vec<&CompareRow>> {
        rows.into_iter().map(|r| vec![r]).collect()
    }
    let mut groups: Vec<(usize, Vec<Vec<&CompareRow>>)> = vec![(1, each(make))];
    for of in [Way::Disk, Way::Up, Way::Down] {
        let rows: Vec<&CompareRow> = copy.iter().copied().filter(|r| way(r) == of).collect();
        groups.push((run.workers(of, &rows), each(rows)));
    }
    let requests: Vec<Vec<&CompareRow>> = binned.chunks(run.at_once.bin.max(1)).map(|files| files.to_vec()).collect();
    groups.extend([(run.at_once.disk.clamp(1, BIN_REQUESTS), requests), (1, each(delete)), (1, each(unmake))]);

    let (mut ok, mut failed, mut done) = (0usize, 0usize, 0usize);
    for (workers, rows) in groups {
        if rows.is_empty() {
            continue;
        }
        if run.cancel.load(Ordering::Relaxed) {
            return (ok, failed, true);
        }
        let next = AtomicUsize::new(0);
        let (send, changes) = std::sync::mpsc::channel::<(usize, RowStatus)>();
        std::thread::scope(|sc| {
            for _ in 0..workers {
                let (send, next, rows) = (send.clone(), &next, &rows);
                sc.spawn(move || {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= rows.len() || run.cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        let job = &rows[i];
                        for row in job {
                            let _ = send.send((row.id, RowStatus::Running));
                        }
                        let ended = match job[..] {
                            [row] => vec![run.one_moving(row, moving)],
                            _ => run.recycle(job),
                        };
                        for (row, ended) in job.iter().zip(ended) {
                            let status = match ended {
                                Ok(true) => RowStatus::Done,
                                Ok(false) => RowStatus::Skipped,
                                Err(e) => RowStatus::Failed(e),
                            };
                            let _ = send.send((row.id, status));
                        }
                    }
                });
            }
            drop(send);
            // The window hears of the changes a few at a time, and at once of one that has
            // nothing after it for a while (a big file starting).
            let mut waiting = Vec::new();
            let mut last = std::time::Instant::now();
            loop {
                let change = changes.recv_timeout(TOLD_EVERY);
                let ended = matches!(change, Err(std::sync::mpsc::RecvTimeoutError::Disconnected));
                if let Ok((id, status)) = change {
                    match &status {
                        RowStatus::Done => (ok, done) = (ok + 1, done + 1),
                        RowStatus::Failed(_) => (failed, done) = (failed + 1, done + 1),
                        RowStatus::Skipped => {
                            done += 1;
                            run.known.kept.fetch_add(1, Ordering::Relaxed);
                        }
                        _ => {}
                    }
                    waiting.push((id, status));
                }
                if !waiting.is_empty() && (ended || last.elapsed() >= TOLD_EVERY) {
                    told(std::mem::take(&mut waiting), done);
                    last = std::time::Instant::now();
                }
                if ended {
                    break;
                }
            }
        });
    }
    (ok, failed, run.cancel.load(Ordering::Relaxed))
}

#[allow(clippy::too_many_arguments)]
fn execute_row(
    row: &CompareRow,
    left: &SyncLocation,
    right: &SyncLocation,
    skip_recycle_bin: bool,
    segmented: bool,
    pool: &Pool,
    servers_list: &[Server],
    drives: &HashMap<String, Arc<Drive>>,
    cancel: &AtomicBool,
    known: &Known,
) -> Result<bool, String> {
    match row.action {
        SyncAction::CopyRight => copy_item(
            left,
            right,
            &row.rel_path,
            row.is_dir,
            row.left.as_ref(),
            row.right.as_ref(),
            segmented,
            pool,
            servers_list,
            drives,
            cancel,
            known,
        )
        .map(|()| true),
        SyncAction::CopyLeft => copy_item(
            right,
            left,
            &row.rel_path,
            row.is_dir,
            row.right.as_ref(),
            row.left.as_ref(),
            segmented,
            pool,
            servers_list,
            drives,
            cancel,
            known,
        )
        .map(|()| true),
        SyncAction::DeleteRight => delete_item(right, &row.rel_path, row.is_dir, row.right.as_ref(), skip_recycle_bin, pool, servers_list, drives),
        SyncAction::DeleteLeft => delete_item(left, &row.rel_path, row.is_dir, row.left.as_ref(), skip_recycle_bin, pool, servers_list, drives),
        SyncAction::None => Ok(true),
    }
}

#[allow(clippy::too_many_arguments)]
fn copy_item(
    src_root: &SyncLocation,
    dst_root: &SyncLocation,
    rel_path: &str,
    is_dir: bool,
    src_meta: Option<&SideMeta>,
    dst_meta: Option<&SideMeta>,
    segmented: bool,
    pool: &Pool,
    servers_list: &[Server],
    drives: &HashMap<String, Arc<Drive>>,
    cancel: &AtomicBool,
    known: &Known,
) -> Result<(), String> {
    if is_dir {
        return ensure_dir(dst_root, rel_path, pool, servers_list, drives, known);
    }

    // Fast path: Local -> Local
    if let (SyncLocation::Local(src_base), SyncLocation::Local(dst_base)) = (src_root, dst_root) {
        let from = local_join_rel(src_base, rel_path);
        let to = local_join_rel(dst_base, rel_path);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let failed = |e| tr!("sync.failed_to_copy_rel_path", rel_path, error = e);
        // A big file, or one that replaces another, through a part file: a run cut short leaves
        // the old file whole, never a short one the next comparison could take for done (a
        // scheduled task runs unseen). A small new one is over in a moment, and written into, as
        // the rename would cost as much as its copy. A link is written through, as before,
        // whatever the size: the rename would put a file in its place.
        let link = std::fs::symlink_metadata(&to).is_ok_and(|m| m.file_type().is_symlink());
        if !link && (dst_meta.is_some() || std::fs::metadata(&from).is_ok_and(|m| m.len() >= crate::ops::PART_FROM)) {
            // Cancelar stops it between chunks, as it does the app's own copies.
            let prog = crate::ops::Progress::new(None);
            if cancel.load(Ordering::Relaxed) {
                prog.cancel();
            }
            let done = AtomicBool::new(false);
            std::thread::scope(|s| {
                s.spawn(|| {
                    while !done.load(Ordering::Relaxed) {
                        if cancel.load(Ordering::Relaxed) {
                            prog.cancel();
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                });
                let copied = crate::ops::copy_file_to(&from, &keep_name(to), true, &prog);
                done.store(true, Ordering::Relaxed);
                copied
            })
            .map_err(failed)?;
        } else {
            std::fs::copy(&from, &to).map_err(failed)?;
            // Windows copies a file with its date; elsewhere the copy is dated now, and would
            // read as newer than what it was copied from.
            #[cfg(not(windows))]
            crate::ops::keep_date(&to, std::fs::metadata(&from).and_then(|m| m.modified()).ok());
        }
        return Ok(());
    }

    // Fast path: Local -> Server
    if let (SyncLocation::Local(src_base), SyncLocation::Server { server_id, path, .. }) = (src_root, dst_root) {
        let from = local_join_rel(src_base, rel_path);
        let server = servers_list
            .iter()
            .find(|sv| sv.id == *server_id)
            .ok_or_else(|| t!("sync.server_not_found").to_string())?;
        let dst_remote = remote_join_rel(server, path, rel_path);
        return servers::with(pool, server, |conn| {
            ensure_remote_parents(conn, server, &server.path(path), rel_path, known);
            // The date the file has now, not the one the comparison read: it may have changed.
            let modified = std::fs::metadata(&from).and_then(|m| m.modified()).map_err(|e| tr!("sync.couldnt_read_from_error", from = from.display(), error = e))?;
            let dated = conn.upload_file_dated(&dst_remote, &from, modified, &mut |_| !cancel.load(Ordering::Relaxed))?;
            known.sent(dated);
            Ok(())
        });
    }

    // Fast path: Server -> Local
    if let (SyncLocation::Server { server_id, path, .. }, SyncLocation::Local(dst_base)) = (src_root, dst_root) {
        let to = keep_name(local_join_rel(dst_base, rel_path));
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let server = servers_list
            .iter()
            .find(|sv| sv.id == *server_id)
            .ok_or_else(|| t!("sync.server_not_found").to_string())?;
        let src_remote = remote_join_rel(server, path, rel_path);
        return servers::with(pool, server, |conn| {
            // The date the server lists, which is what the next comparison sets it against.
            let modified = src_meta.and_then(|m| m.modified);
            write_local(&to, modified, |f| conn.download(&src_remote, f, &mut |_| !cancel.load(Ordering::Relaxed)))
        });
    }

    // Fast path: Local -> Drive
    if let (SyncLocation::Local(src_base), SyncLocation::Drive { email, .. }) = (src_root, dst_root) {
        let from = local_join_rel(src_base, rel_path);
        let drive = drives
            .get(email)
            .ok_or_else(|| tr!("sync.account_not_connected_email", email))?;
        if let Some(existing) = dst_meta {
            drive.upload_version(&existing.id, &from, &mut |_| !cancel.load(Ordering::Relaxed))?;
        } else {
            let (folder, name) = rel_path.rsplit_once('/').unwrap_or(("", rel_path));
            let parent_id = known.drive_folder(drive, dst_root, folder)?;
            drive.upload(&from, &parent_id, name, &mut |_| !cancel.load(Ordering::Relaxed))?;
        }
        return Ok(());
    }

    // Fast path: Drive -> Local
    if let (SyncLocation::Drive { email, .. }, SyncLocation::Local(dst_base)) = (src_root, dst_root) {
        let to = local_join_rel(dst_base, rel_path);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let drive = drives
            .get(email)
            .ok_or_else(|| tr!("sync.account_not_connected_email", email))?;
        let df = src_meta
            .and_then(|m| m.drive_file.as_deref())
            .ok_or_else(|| t!("sync.missing_drive_file_metadata").to_string())?;
        drive.download(df, &to, segmented, &mut |_| !cancel.load(Ordering::Relaxed))?;
        return Ok(());
    }

    // General relay through a temporary file (Cloud/Server <-> Cloud/Server)
    let tmp_dir = std::env::temp_dir().join("openexplorer-sync");
    std::fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
    // Several files go at a time: each takes a name of its own, which the clock alone can't
    // promise.
    static RELAYED: AtomicUsize = AtomicUsize::new(0);
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let tmp_file = tmp_dir.join(format!("relay-{}-{stamp}-{}.tmp", std::process::id(), RELAYED.fetch_add(1, Ordering::Relaxed)));
    let _cleanup = TempGuard(tmp_file.clone());

    // Download source -> tmp_file
    match src_root {
        SyncLocation::Drive { email, .. } => {
            let drive = drives
                .get(email)
                .ok_or_else(|| tr!("sync.account_not_connected_email", email))?;
            let df = src_meta
                .and_then(|m| m.drive_file.as_deref())
                .ok_or_else(|| t!("sync.missing_drive_file_metadata").to_string())?;
            drive.download(df, &tmp_file, segmented, &mut |_| !cancel.load(Ordering::Relaxed))?;
        }
        SyncLocation::Server { server_id, path, .. } => {
            let server = servers_list
                .iter()
                .find(|sv| sv.id == *server_id)
                .ok_or_else(|| t!("sync.server_not_found").to_string())?;
            let src_remote = remote_join_rel(server, path, rel_path);
            servers::with(pool, server, |conn| {
                let mut f = std::fs::File::create(&tmp_file).map_err(|e| e.to_string())?;
                conn.download(&src_remote, &mut f, &mut |_| !cancel.load(Ordering::Relaxed))?;
                // What is sent on reads its date off this file.
                if let Some(modified) = src_meta.and_then(|m| m.modified) {
                    let _ = f.set_modified(modified);
                }
                Ok(())
            })?;
        }
        SyncLocation::Local(_) => unreachable!(),
    }

    // Upload tmp_file -> destination
    match dst_root {
        SyncLocation::Drive { email, .. } => {
            let drive = drives
                .get(email)
                .ok_or_else(|| tr!("sync.account_not_connected_email", email))?;
            if let Some(existing) = dst_meta {
                drive.upload_version(&existing.id, &tmp_file, &mut |_| !cancel.load(Ordering::Relaxed))?;
            } else {
                let (folder, name) = rel_path.rsplit_once('/').unwrap_or(("", rel_path));
                let parent_id = known.drive_folder(drive, dst_root, folder)?;
                drive.upload(&tmp_file, &parent_id, name, &mut |_| !cancel.load(Ordering::Relaxed))?;
            }
        }
        SyncLocation::Server { server_id, path, .. } => {
            let server = servers_list
                .iter()
                .find(|sv| sv.id == *server_id)
                .ok_or_else(|| t!("sync.server_not_found").to_string())?;
            let dst_remote = remote_join_rel(server, path, rel_path);
            servers::with(pool, server, |conn| {
                ensure_remote_parents(conn, server, &server.path(path), rel_path, known);
                // The source's date: the temporary file has it (see above), unless the source
                // gave none.
                match src_meta.and_then(|m| m.modified) {
                    Some(modified) => known.sent(conn.upload_file_dated(&dst_remote, &tmp_file, modified, &mut |_| !cancel.load(Ordering::Relaxed))?),
                    None => conn.upload_file(&dst_remote, &tmp_file, &mut |_| !cancel.load(Ordering::Relaxed))?,
                }
                Ok(())
            })?;
        }
        SyncLocation::Local(_) => unreachable!(),
    }
    Ok(())
}

/// Deletes a file, or a folder that holds nothing, and says whether it did. A folder with
/// something still in it stays, and the answer is `false`: what it holds is what this run
/// didn't delete (a row switched off, an item the filter leaves out, a folder that was never
/// read, a hidden item not shown, a file that came after the comparison, one whose own deletion
/// failed), and deleting the folder would take that too. So it is asked of the folder itself,
/// when its turn comes, not of the rows.
#[allow(clippy::too_many_arguments)]
fn delete_item(
    root: &SyncLocation,
    rel_path: &str,
    is_dir: bool,
    meta: Option<&SideMeta>,
    skip_recycle_bin: bool,
    pool: &Pool,
    servers_list: &[Server],
    drives: &HashMap<String, Arc<Drive>>,
) -> Result<bool, String> {
    match root {
        SyncLocation::Local(base) => {
            let target = local_join_rel(base, rel_path);
            if !target.exists() {
                return Ok(true);
            }
            // A link to a folder goes alone, as it did: what it points to stays.
            let whole = is_dir && !std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink());
            if whole && std::fs::read_dir(&target).map_err(|e| e.to_string())?.next().is_some() {
                return Ok(false);
            }
            let gone = if !skip_recycle_bin && !crate::network::is_remote(&target) {
                trash::delete(&target).map_err(|e| e.to_string())
            } else if whole {
                // Not `remove_dir_all`: should something arrive after the look above, this fails.
                std::fs::remove_dir(&target).map_err(|e| e.to_string())
            } else if is_dir {
                std::fs::remove_dir_all(&target).map_err(|e| e.to_string())
            } else {
                std::fs::remove_file(&target).map_err(|e| e.to_string())
            };
            gone.map(|()| true)
        }
        SyncLocation::Drive { email, shared_drive_id, .. } => {
            let drive = drives
                .get(email)
                .ok_or_else(|| tr!("sync.account_not_connected_email", email))?;
            let id = meta
                .map(|m| m.id.as_str())
                .ok_or_else(|| t!("sync.missing_drive_file_id").to_string())?;
            if is_dir {
                // What is in the bin isn't listed, so the files this run deleted don't count.
                let mut holds = false;
                drive.list(id, shared_drive_id.as_deref(), |page, _| {
                    holds |= !page.is_empty();
                    !holds
                })?;
                if holds {
                    return Ok(false);
                }
            }
            drive.trash(id)?;
            Ok(true)
        }
        SyncLocation::Server { server_id, path, .. } => {
            let server = servers_list
                .iter()
                .find(|sv| sv.id == *server_id)
                .ok_or_else(|| t!("sync.server_not_found").to_string())?;
            let remote = remote_join_rel(server, path, rel_path);
            servers::with(pool, server, |conn| {
                // A link to a folder goes alone, as it did.
                if !is_dir || conn.is_link(&remote)? {
                    return conn.remove(&remote, is_dir).map(|()| true);
                }
                // The listing says whether the folder stays. `remove_dir` then takes no folder
                // with something in it, except on WebDAV, whose DELETE takes all a folder
                // holds: there the listing is the only check.
                match conn.list(&remote) {
                    Ok(items) if !items.is_empty() => Ok(false),
                    Ok(_) => conn.remove_dir(&remote).map(|()| true),
                    // Gone already, as a folder of B2 goes with its last file: done.
                    Err(e) => match conn.stat(&remote) {
                        Ok(None) => Ok(true),
                        _ => Err(e),
                    },
                }
            })
        }
    }
}

/// The folders a run knows are there, on Drive and on servers, so a file doesn't ask for its
/// folders again: before, each file sent to Drive listed every folder above it to find the
/// next one's id, and each file sent to a server tried to make every folder above it.
#[derive(Default)]
struct Known {
    /// A Drive folder's id, by the side it's in (see [`drive_side`]) and its path from there.
    drive: Mutex<HashMap<(String, String), String>>,
    /// The folders of a server, by the server's id and their path on it.
    server: Mutex<std::collections::HashSet<(String, String)>>,
    /// Held while a folder not known yet is found or made.
    making: Mutex<()>,
    /// Files sent to a server that couldn't keep their date (FTP without MFMT, plain WebDAV):
    /// the next comparison will read them as newer than what they were copied from.
    undated: AtomicUsize,
    /// Folders to delete that stayed, for something was still in them (see [`delete_item`]).
    kept: AtomicUsize,
    /// Files a move copied whose original couldn't then be deleted.
    move_failed: AtomicUsize,
}

/// The account and folder a Drive side starts at, to tell one side's folders from another's,
/// and that folder's id.
fn drive_side(loc: &SyncLocation) -> Option<(String, &str)> {
    let SyncLocation::Drive { email, shared_drive_id, path, .. } = loc else { return None };
    let root = path.last().map(|(id, _)| id.as_str()).or(shared_drive_id.as_deref()).unwrap_or("root");
    Some((format!("{email}\n{root}"), root))
}

impl Known {
    /// Notes a file sent to a server and whether the server kept its date, where that is
    /// known: only a file known to have lost its date is counted.
    fn sent(&self, dated: Option<bool>) {
        if dated == Some(false) {
            self.undated.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The folders the comparison saw: each one's row holds its Drive id or its server path.
    fn from_comparison(rows: &[CompareRow], pairs: &[FolderPair]) -> Known {
        let known = Known::default();
        let (mut drive, mut server) = (known.drive.lock().unwrap(), known.server.lock().unwrap());
        for row in rows.iter().filter(|r| r.is_dir) {
            let Some(pair) = pairs.get(row.pair_index) else { continue };
            for (loc, meta) in [(&pair.left, &row.left), (&pair.right, &row.right)] {
                match (loc, meta) {
                    // Not a shortcut: its id is no folder's, and nothing is sent through it.
                    (Some(loc @ SyncLocation::Drive { .. }), Some(meta)) if !meta.drive_file.as_ref().is_some_and(|f| drive_link(f.is_dir, f.target.as_deref())) => {
                        if let Some((side, _)) = drive_side(loc) {
                            drive.insert((side, row.rel_path.clone()), meta.id.clone());
                        }
                    }
                    (Some(SyncLocation::Server { server_id, .. }), Some(meta)) => {
                        server.insert((server_id.clone(), meta.id.clone()));
                    }
                    _ => {}
                }
            }
        }
        drop((drive, server));
        known
    }

    /// The id of the folder at `rel_dir` (`""` for the root) of the side `side`, whose root
    /// folder is `root`: `find` gives the id of the folder named so in the parent of that id,
    /// making it if need be, and is asked once for each folder not known yet.
    fn folder(&self, side: &str, root: &str, rel_dir: &str, find: &mut dyn FnMut(&str, &str) -> Result<String, String>) -> Result<String, String> {
        if rel_dir.is_empty() {
            return Ok(root.to_string());
        }
        if let Some(id) = self.drive.lock().unwrap().get(&(side.to_string(), rel_dir.to_string())) {
            return Ok(id.clone());
        }
        // One at a time from here: files go several at once, and two that miss the same folder
        // would both make it (Google Drive keeps two folders of one name). The second finds
        // what the first made.
        let _one = self.making.lock().unwrap_or_else(|e| e.into_inner());
        self.folder_unknown(side, root, rel_dir, find)
    }

    /// [`Known::folder`] with `making` held.
    fn folder_unknown(&self, side: &str, root: &str, rel_dir: &str, find: &mut dyn FnMut(&str, &str) -> Result<String, String>) -> Result<String, String> {
        if rel_dir.is_empty() {
            return Ok(root.to_string());
        }
        let key = (side.to_string(), rel_dir.to_string());
        if let Some(id) = self.drive.lock().unwrap().get(&key) {
            return Ok(id.clone());
        }
        let (parent, name) = rel_dir.rsplit_once('/').unwrap_or(("", rel_dir));
        let parent = self.folder_unknown(side, root, parent, find)?;
        let id = find(&parent, name)?;
        self.drive.lock().unwrap().insert(key, id.clone());
        Ok(id)
    }

    /// [`Known::folder`] on Google Drive, for the folder at `rel_dir` of the side `root`.
    fn drive_folder(&self, drive: &Drive, root: &SyncLocation, rel_dir: &str) -> Result<String, String> {
        let (SyncLocation::Drive { shared_drive_id, .. }, Some((side, root_id))) = (root, drive_side(root)) else {
            return Err(t!("sync.invalid_folder_pair").into());
        };
        self.folder(&side, root_id, rel_dir.trim_matches('/'), &mut |parent, name| find_or_create_drive_folder(drive, parent, shared_drive_id.as_deref(), name))
    }

    /// Has `make` make each folder of `rel_dir` under `base` on the server `server`, those not
    /// known to be there, from the top down.
    fn server_folders(&self, server: &str, base: &str, rel_dir: &str, make: &mut dyn FnMut(&str)) {
        if self.has_server_folders(server, base, rel_dir) {
            return;
        }
        // One at a time, and a folder is known only once it is made: another file going at the
        // same time would otherwise be sent into a folder that isn't there yet.
        let _one = self.making.lock().unwrap_or_else(|e| e.into_inner());
        let mut cur = base.to_string();
        for seg in rel_dir.split('/').filter(|s| !s.is_empty()) {
            cur = servers::child(&cur, seg);
            let key = (server.to_string(), cur.clone());
            if !self.server.lock().unwrap().contains(&key) {
                make(&cur);
                self.server.lock().unwrap().insert(key);
            }
        }
    }

    /// Whether every folder of `rel_dir` under `base` is known to be there on the server.
    fn has_server_folders(&self, server: &str, base: &str, rel_dir: &str) -> bool {
        let known = self.server.lock().unwrap();
        let mut cur = base.to_string();
        rel_dir.split('/').filter(|s| !s.is_empty()).all(|seg| {
            cur = servers::child(&cur, seg);
            known.contains(&(server.to_string(), cur.clone()))
        })
    }
}

fn ensure_dir(
    root: &SyncLocation,
    rel_path: &str,
    pool: &Pool,
    servers_list: &[Server],
    drives: &HashMap<String, Arc<Drive>>,
    known: &Known,
) -> Result<(), String> {
    match root {
        SyncLocation::Local(base) => {
            std::fs::create_dir_all(local_join_rel(base, rel_path)).map_err(|e| e.to_string())
        }
        SyncLocation::Drive { email, .. } => {
            let drive = drives
                .get(email)
                .ok_or_else(|| tr!("sync.account_not_connected_email", email))?;
            known.drive_folder(drive, root, rel_path).map(|_| ())
        }
        SyncLocation::Server { server_id, path, .. } => {
            let server = servers_list
                .iter()
                .find(|sv| sv.id == *server_id)
                .ok_or_else(|| t!("sync.server_not_found").to_string())?;
            let base = server.path(path);
            if known.has_server_folders(&server.id, &base, rel_path) {
                return Ok(());
            }
            servers::with(pool, server, |conn| {
                // A folder that is already there fails to be made, and that is fine.
                known.server_folders(&server.id, &base, rel_path, &mut |path| drop(conn.mkdir(path)));
                Ok(())
            })
        }
    }
}

/// Makes the folders above the file at `rel_path`, those not known to be there.
fn ensure_remote_parents(conn: &mut dyn openexplorer_remote::Conn, server: &Server, base: &str, rel_path: &str, known: &Known) {
    if let Some((folder, _)) = rel_path.rsplit_once('/') {
        known.server_folders(&server.id, base, folder, &mut |path| drop(conn.mkdir(path)));
    }
}

fn remote_join_rel(server: &Server, base_path: &[String], rel_path: &str) -> String {
    let mut segs = base_path.to_vec();
    segs.extend(rel_path.split('/').filter(|s| !s.is_empty()).map(str::to_string));
    server.path(&segs)
}

/// The folder named `name` in `parent_id`, made when there is none. Drive is asked for that
/// name alone, not for everything the folder holds.
fn find_or_create_drive_folder(drive: &Drive, parent_id: &str, shared_drive: Option<&str>, name: &str) -> Result<String, String> {
    match drive.child_named(parent_id, shared_drive, name)? {
        Some(f) if f.is_dir && f.name == name => Ok(f.target.unwrap_or(f.id)),
        _ => Ok(drive.create_folder(name, parent_id)?.id),
    }
}

struct TempGuard(PathBuf);
impl Drop for TempGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// ---------------------------------------------------------------------------------------------
// Unit tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_and_pattern_matching() {
        let f = SyncFilter {
            exclude_patterns: "*.ini\n*/thumbs.db\n/subfolder/*.txt\nnode_modules".into(),
            ..Default::default()
        };
        let now = SystemTime::now();

        assert!(!f.allows_file("desktop.ini", Some(10), Some(now), now));
        assert!(!f.allows_file("a/b/config.INI", Some(10), Some(now), now));
        assert!(!f.allows_file("photos/thumbs.db", Some(10), Some(now), now));
        assert!(f.allows_file("thumbs.db", Some(10), Some(now), now)); // `*/thumbs.db` requires a parent segment
        assert!(!f.allows_file("subfolder/notes.txt", Some(10), Some(now), now));
        assert!(f.allows_file("other/subfolder/notes.txt", Some(10), Some(now), now)); // anchored `/subfolder/*.txt`
        assert!(!f.allows_file("app/node_modules/pkg/index.js", Some(10), Some(now), now));
        assert!(f.is_dir_excluded("app/node_modules"));
        assert!(f.allows_file("readme.md", Some(100), Some(now), now));
    }

    /// Plain ASCII is matched in place; it must say what the copy made lowercase says, and names
    /// with accents still match whatever their case.
    #[test]
    fn a_pattern_matches_the_same_in_place() {
        let lowered = |p: &str, t: &str| {
            let (p, t): (Vec<char>, Vec<char>) = (p.to_lowercase().chars().collect(), t.to_lowercase().chars().collect());
            glob(&p, &t, '?', '*', char::eq)
        };
        let patterns = ["", "*", "?", "*.INI", "a*b*c", "*a", "a*", "??.txt", "Thumbs.db", "*.*", "a?c*", "**", "*?*", "node_modules", "A*B"];
        let names = ["", "a", "ab", "abc", "ABC", "desktop.ini", "Desktop.INI", "aXbXc", "aa.txt", "thumbs.DB", "a.b.c", "node_modules", "*", "a*b", "ab?"];
        for p in patterns {
            for n in names {
                assert_eq!(glob_match(p, n), lowered(p, n), "{p:?} on {n:?}");
            }
        }
        assert!(glob_match("*.ini", "Desktop.INI") && !glob_match("*.ini", "desktop.in"));
        assert!(glob_match("relatório*", "RELATÓRIO final.docx") && glob_match("*ção.TXT", "Edição.txt"));
        assert!(!glob_match("relatório*", "relatorio final.docx"));
        assert!(pattern_matches_dir(r"fotos\2024", "Fotos/2024") && pattern_matches_file(r"\cache\*.log", "cache/a.log"));
    }

    #[test]
    fn include_only_filter() {
        let f = SyncFilter { include_patterns: "*.rs\n*.toml".into(), ..Default::default() };
        let now = SystemTime::now();

        assert!(f.allows_file("src/main.rs", Some(10), Some(now), now));
        assert!(f.allows_file("Cargo.toml", Some(10), Some(now), now));
        assert!(!f.allows_file("notes.txt", Some(10), Some(now), now));
    }

    #[test]
    fn size_and_date_filters() {
        let now = SystemTime::now();
        let f = SyncFilter {
            exclude_smaller: SizeRule { enabled: true, amount: 10, unit: SizeUnit::KB },
            exclude_larger: SizeRule { enabled: true, amount: 1, unit: SizeUnit::MB },
            exclude_older: DateRule { enabled: true, mode: DateFilterMode::Period, amount: 7, unit: DateUnit::Days, date: String::new() },
            exclude_newer: DateRule { enabled: true, mode: DateFilterMode::Period, amount: 1, unit: DateUnit::Hours, date: String::new() },
            ..Default::default()
        };

        let two_days_ago = now - Duration::from_secs(2 * 86_400);
        let ten_days_ago = now - Duration::from_secs(10 * 86_400);
        let five_mins_ago = now - Duration::from_secs(300);

        assert!(f.allows_file("ok.bin", Some(50 * 1024), Some(two_days_ago), now));
        assert!(!f.allows_file("tiny.bin", Some(100), Some(two_days_ago), now));
        assert!(!f.allows_file("huge.bin", Some(2 * 1024 * 1024), Some(two_days_ago), now));
        assert!(!f.allows_file("old.bin", Some(50 * 1024), Some(ten_days_ago), now));
        assert!(!f.allows_file("fresh.bin", Some(50 * 1024), Some(five_mins_ago), now));
    }

    #[test]
    fn local_mirror_and_filters_end_to_end() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("oe-sync-test-{stamp}"));
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(left.join("sub")).unwrap();
        std::fs::create_dir_all(left.join("ignored_dir")).unwrap();
        std::fs::create_dir_all(&right).unwrap();

        std::fs::write(left.join("a.txt"), b"hello").unwrap();
        std::fs::write(left.join("skip.ini"), b"ignored").unwrap();
        std::fs::write(left.join("sub/b.txt"), b"nested").unwrap();
        std::fs::write(left.join("ignored_dir/x.txt"), b"secret").unwrap();
        std::fs::write(right.join("extra.txt"), b"delete-me").unwrap();

        let opts = SyncOptions {
            mode: SyncMode::Mirror,
            filter: SyncFilter {
                exclude_patterns: "*.ini\nignored_dir".into(),
                skip_filtered_dirs: true,
                ..Default::default()
            },
            ..Default::default()
        };

        let cancel = AtomicBool::new(false);
        let pool = Pool::default();
        let drives = HashMap::new();
        let left_loc = SyncLocation::Local(left.clone());
        let right_loc = SyncLocation::Local(right.clone());

        let (lmap, rmap) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();

        // skipped dir should not be scanned at all
        assert!(!lmap.contains_key("ignored_dir/x.txt"));

        let (rows, filtered_out) = compare_maps(0, &left_loc, &right_loc, lmap, rmap, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
        assert_eq!(filtered_out, 1); // skip.ini

        let by_path: HashMap<&str, SyncAction> = rows.iter().map(|r| (r.rel_path.as_str(), r.action)).collect();
        assert_eq!(by_path.get("a.txt"), Some(&SyncAction::CopyRight));
        assert_eq!(by_path.get("sub/b.txt"), Some(&SyncAction::CopyRight));
        assert_eq!(by_path.get("extra.txt"), Some(&SyncAction::DeleteRight));
        // What the filter leaves out is a row to show, with nothing to do; the folder left
        // unread is no row at all. What has an action is in the queue, the rest idle.
        let state: HashMap<&str, (&RowStatus, bool)> = rows.iter().map(|r| (r.rel_path.as_str(), (&r.status, r.enabled))).collect();
        assert_eq!((by_path.get("skip.ini"), state.get("skip.ini")), (Some(&SyncAction::None), Some(&(&RowStatus::Filtered, false))));
        assert!(!by_path.contains_key("ignored_dir") && !by_path.contains_key("ignored_dir/x.txt"));
        assert_eq!(state.get("a.txt"), Some(&(&RowStatus::Pending, true)));
        assert!(rows.iter().all(|r| (r.status == RowStatus::Pending) == (r.action != SyncAction::None)));
        // The filters: in the queue are the three with an action, filtered the one left out.
        let mut sync = SyncState::load();
        sync.set_rows(rows.clone());
        let shown = |sync: &mut SyncState, status| {
            sync.status_filter = status;
            sync.shown().rows.iter().map(|&i| sync.rows[i as usize].rel_path.clone()).collect::<Vec<_>>()
        };
        // The left side's first, then what only the right has.
        assert_eq!(shown(&mut sync, StatusFilter::Pending), ["a.txt", "sub", "sub/b.txt", "extra.txt"]);
        assert_eq!(shown(&mut sync, StatusFilter::Filtered), ["skip.ini"]);
        assert_eq!(shown(&mut sync, StatusFilter::All).len(), rows.len());
        let counts = sync.counts();
        assert_eq!((counts.copy_right, counts.delete, counts.same), (3, 1, 0), "the filtered file is no part of the totals");

        // Execute the sync
        for row in &rows {
            if row.enabled && row.action != SyncAction::None {
                execute_row(row, &left_loc, &right_loc, true, false, &pool, &[], &drives, &cancel, &Known::default()).unwrap();
            }
        }

        assert_eq!(std::fs::read(right.join("a.txt")).unwrap(), b"hello");
        assert_eq!(std::fs::read(right.join("sub/b.txt")).unwrap(), b"nested");
        assert!(!right.join("extra.txt").exists());
        assert!(!right.join("skip.ini").exists());
        assert!(!right.join("ignored_dir").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn root_only_skips_subfolders() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("oe-sync-rootonly-{stamp}"));
        let left = root.join("left");
        std::fs::create_dir_all(left.join("sub")).unwrap();
        std::fs::write(left.join("top.txt"), b"top").unwrap();
        std::fs::write(left.join("sub/deep.txt"), b"deep").unwrap();

        let filter = SyncFilter { root_only: true, ..Default::default() };
        let cancel = AtomicBool::new(false);
        let pool = Pool::default();
        let drives = HashMap::new();
        let seen = AtomicUsize::new(0);
        let lmap = scan_location(&SyncLocation::Local(left), &filter, true, &pool, &[], &drives, &cancel, &seen).unwrap();
        assert_eq!(seen.load(Ordering::Relaxed), 2);
        assert!(lmap.contains_key("top.txt"));
        assert!(!lmap.contains_key("sub"));
        assert!(!lmap.contains_key("sub/deep.txt"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hash_comparison_treats_identical_content_as_same() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("oe-sync-hash-{stamp}"));
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();

        // The same content with another date, and other content of the same size.
        std::fs::write(left.join("same.txt"), b"identical-content").unwrap();
        std::fs::write(right.join("same.txt"), b"identical-content").unwrap();
        std::fs::write(left.join("other.txt"), b"identical-content").unwrap();
        std::fs::write(right.join("other.txt"), b"different-content").unwrap();

        let left_loc = SyncLocation::Local(left);
        let right_loc = SyncLocation::Local(right);
        let t1 = SystemTime::now();
        let t2 = t1 - Duration::from_secs(60);
        let side = |name: &str, modified| ScannedItem {
            is_dir: false,
            link: false,
            meta: SideMeta { id: name.into(), size: Some(17), modified: Some(modified), md5: None, drive_file: None },
        };
        let sides = |modified| BTreeMap::from([("other.txt".to_string(), side("other.txt", modified)), ("same.txt".to_string(), side("same.txt", modified))]);
        let cancel = AtomicBool::new(false);
        let actions = |compare_hash: bool| {
            let opts = SyncOptions { compare_hash, ..SyncOptions::default() };
            let (rows, _) = compare_maps(0, &left_loc, &right_loc, sides(t1), sides(t2), (false, false), &opts, t1, &cancel, &|_, _| {});
            rows.into_iter().map(|r| (r.rel_path, r.action, r.enabled)).collect::<Vec<_>>()
        };

        assert_eq!(actions(false), [("other.txt".into(), SyncAction::CopyRight, true), ("same.txt".into(), SyncAction::CopyRight, true)]);
        assert_eq!(actions(true), [("other.txt".into(), SyncAction::CopyRight, true), ("same.txt".into(), SyncAction::None, false)]);

        // Against a side that gives an MD5 (a cloud), the file on the computer is hashed.
        let mut bufs = (vec![0u8; 64], vec![0u8; 64]);
        let local = SideMeta { id: "same.txt".into(), size: Some(17), modified: Some(t1), md5: None, drive_file: None };
        let hash = compute_local_md5(&local_join_rel(match &left_loc { SyncLocation::Local(p) => p, _ => unreachable!() }, "same.txt"), &mut bufs.0, &cancel);
        let cloud = SyncLocation::Drive { email: "a@b".into(), shared_drive_id: None, shared_drive_name: None, path: Vec::new() };
        let there = |md5: Option<String>| SideMeta { id: "x".into(), size: Some(17), modified: Some(t2), md5, drive_file: None };
        assert!(same_content(&left_loc, &cloud, "same.txt", &local, &there(hash.map(|h| h.to_uppercase())), &mut bufs, &cancel));
        assert!(!same_content(&left_loc, &cloud, "same.txt", &local, &there(Some("00".into())), &mut bufs, &cancel));
        assert!(!same_content(&left_loc, &cloud, "same.txt", &local, &there(None), &mut bufs, &cancel));

        let _ = std::fs::remove_dir_all(&root);
    }

    /// A search shows the rows whose path holds what was typed, whatever the case, for a few
    /// rows as for many (which are gone through in parts at once), under the filters too.
    #[test]
    fn a_search_shows_what_looking_at_each_path_would() {
        let names = ["Relatório Final.docx", "relatorio.txt", "FOTOS/Praia 01.JPG", "fotos/praia 02.jpg", "a/ab/aab/b", "ÁRVORE/Ação.TXT", "x"];
        let actions = [SyncAction::None, SyncAction::CopyRight, SyncAction::DeleteRight];
        let rows = |n: usize| -> Vec<CompareRow> {
            (0..n)
                .map(|i| CompareRow {
                    id: i,
                    pair_index: 0,
                    rel_path: format!("pasta {}/{}", i % 97, names[i % names.len()]),
                    is_dir: false,
                    left: None,
                    right: None,
                    action: actions[i % 3],
                    enabled: i % 3 != 0,
                    status: if i % 5 == 0 { RowStatus::Done } else { RowStatus::Pending },
                })
                .collect()
        };
        for n in [0, 1, 6, 1_000, 120_001] {
            let mut sync = SyncState::load();
            sync.set_rows(rows(n));
            for (action, status) in [(ActionFilter::All, StatusFilter::All), (ActionFilter::CopyRight, StatusFilter::All), (ActionFilter::All, StatusFilter::Done), (ActionFilter::DeleteRight, StatusFilter::Pending)] {
                (sync.action_filter, sync.status_filter) = (action, status);
                for typed in ["", "a", "A", "  praia 0 ", "RELAT", "relatório", "ção.txt", "árvore/a", "pasta 9", "pasta 96/x", "ab", "aab/b", "/", "zzz", "final.docx\0", ".jpg"] {
                    sync.search = TextEdit::new(typed);
                    let wanted = typed.trim().trim_end_matches('\0').to_lowercase();
                    let each: Vec<u32> = sync
                        .rows
                        .iter()
                        .filter(|r| action.matches(r.action) && status.matches(&r.status) && r.rel_path.to_lowercase().contains(&wanted))
                        .map(|r| r.id as u32)
                        .collect();
                    assert_eq!(sync.shown().rows[..], each[..], "{typed:?} in {n} rows, {action:?} {status:?}");
                }
            }
        }
    }

    /// A run asks for each folder once, and not at all for those the comparison saw.
    #[test]
    fn a_run_asks_for_each_folder_once() {
        let folder = |id: &str| Some(SideMeta { id: id.into(), size: None, modified: None, md5: None, drive_file: None });
        let row = |pair_index, rel: &str, right| CompareRow {
            id: 0,
            pair_index,
            rel_path: rel.into(),
            is_dir: true,
            left: folder(rel),
            right,
            action: SyncAction::None,
            enabled: false,
            status: RowStatus::Pending,
        };
        let drive = SyncLocation::Drive { email: "a@b".into(), shared_drive_id: None, shared_drive_name: None, path: vec![("top".into(), "Top".into())] };
        let server = SyncLocation::Server { server_id: "s1".into(), server_name: "S".into(), path: Vec::new() };
        let here = || Some(SyncLocation::Local("x".into()));
        let pairs = [FolderPair { id: 1, left: here(), right: Some(drive.clone()) }, FolderPair { id: 2, left: here(), right: Some(server) }];
        let rows = [row(0, "a", folder("id-a")), row(0, "new", None), row(1, "docs", folder("/home/docs")), row(1, "docs/old", folder("/home/docs/old"))];
        let known = Known::from_comparison(&rows, &pairs);

        // Drive: a folder's id comes from the comparison, or is asked for once.
        let (side, root) = drive_side(&drive).unwrap();
        assert_eq!(root, "top");
        let asked = RefCell::new(Vec::new());
        let mut find = |parent: &str, name: &str| {
            asked.borrow_mut().push(format!("{parent}/{name}"));
            Ok(format!("id-{name}"))
        };
        for (rel, id) in [("", "top"), ("a", "id-a"), ("a/b/c", "id-c"), ("a/b/c", "id-c"), ("a/b/d", "id-d"), ("new", "id-new")] {
            assert_eq!(known.folder(&side, root, rel, &mut find).unwrap(), id, "{rel}");
        }
        assert_eq!(*asked.borrow(), ["id-a/b", "id-b/c", "id-b/d", "top/new"]);
        // Another account's folders are not these, and an error is not kept.
        assert_eq!(known.folder("x@y\ntop", root, "a", &mut find).unwrap(), "id-a");
        assert_eq!(asked.borrow().last().unwrap(), "top/a");
        assert!(known.folder(&side, root, "bad", &mut |_, _| Err("no".into())).is_err());
        assert_eq!(known.folder(&side, root, "bad", &mut find).unwrap(), "id-bad");

        // A server: only the folders the comparison didn't see are made, once, from the top.
        let made = RefCell::new(Vec::new());
        let mut make = |path: &str| made.borrow_mut().push(path.to_string());
        assert!(known.has_server_folders("s1", "/home", "docs/old"));
        assert!(!known.has_server_folders("s1", "/home", "docs/2026/jan"));
        known.server_folders("s1", "/home", "docs/old", &mut make);
        known.server_folders("s1", "/home", "docs/2026/jan", &mut make);
        known.server_folders("s1", "/home", "docs/2026/fev", &mut make);
        known.server_folders("s2", "/home", "docs", &mut make);
        assert_eq!(*made.borrow(), ["/home/docs/2026", "/home/docs/2026/jan", "/home/docs/2026/fev", "/home/docs"]);
        assert!(known.has_server_folders("s1", "/home", "docs/2026/jan"));
    }

    /// Files going at the same time that miss the same folder make it once: on Google Drive two
    /// makes would leave two folders of one name, and on a server a file would be sent into a
    /// folder that isn't there yet.
    #[test]
    fn folders_missed_by_several_files_at_once_are_made_once() {
        let known = Known::default();
        let made = Mutex::new(Vec::new());
        let sent_too_soon = AtomicUsize::new(0);
        std::thread::scope(|sc| {
            for worker in 0..8 {
                let (known, made, sent_too_soon) = (&known, &made, &sent_too_soon);
                sc.spawn(move || {
                    for file in 0..40 {
                        let dir = format!("a/b{}/c{}", file % 4, file % 10);
                        // Drive: finding or making a folder takes a while, as a request does.
                        let id = known
                            .folder("side", "root", &dir, &mut |parent, name| {
                                std::thread::sleep(Duration::from_millis(1));
                                made.lock().unwrap().push(format!("drive {parent}/{name}"));
                                Ok(format!("{parent}/{name}"))
                            })
                            .unwrap();
                        assert_eq!(id, format!("root/{}", dir), "worker {worker}");
                        // A server: the folder is there by the time the file is sent into it.
                        known.server_folders("s1", "/home", &dir, &mut |path| {
                            std::thread::sleep(Duration::from_millis(1));
                            made.lock().unwrap().push(format!("server {path}"));
                        });
                        if !made.lock().unwrap().contains(&format!("server /home/{dir}")) {
                            sent_too_soon.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        assert_eq!(sent_too_soon.load(Ordering::Relaxed), 0, "a file was sent into a folder not made yet");
        let mut made = made.into_inner().unwrap();
        let all = made.len();
        made.sort();
        made.dedup();
        // "a", its four "b" and the twenty "c" there are, on each of the two.
        assert_eq!((made.len(), all), (2 * (1 + 4 + 20), 2 * (1 + 4 + 20)), "each folder is made once");
    }

    /// A run between two folders of the computer copies several files at a time: every file
    /// arrives, every row ends with one status, a file that fails doesn't stop the others, and
    /// folders are made before and deleted after.
    #[test]
    fn a_run_copies_several_files_at_a_time() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("oe-sync-run-{stamp}"));
        let (left, right) = (root.join("left"), root.join("right"));
        for d in 0..6 {
            std::fs::create_dir_all(left.join(format!("d{d}/deep"))).unwrap();
            for f in 0..50 {
                std::fs::write(left.join(format!("d{d}/deep/f{f}.txt")), format!("{d}-{f}")).unwrap();
            }
        }
        // On the right only: to be deleted, the files before their folders.
        std::fs::create_dir_all(right.join("old/older")).unwrap();
        std::fs::write(right.join("old/older/gone.txt"), b"x").unwrap();
        std::fs::write(right.join("old/gone too.txt"), b"x").unwrap();

        let (left_loc, right_loc) = (SyncLocation::Local(left.clone()), SyncLocation::Local(right.clone()));
        let (pool, drives, cancel) = (Pool::default(), HashMap::new(), AtomicBool::new(false));
        let opts = SyncOptions::default();
        let compared = || {
            let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
            let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
            rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
            rows
        };
        let mut rows = compared();
        let planned: Vec<CompareRow> = rows.iter().filter(|r| r.enabled && r.action != SyncAction::None).cloned().collect();
        assert_eq!(planned.len(), 12 + 300 + 4, "12 folders and 300 files to copy, 2 files and 2 folders to delete");
        // One of the files is gone by the time it is to be copied.
        std::fs::remove_file(left.join("d3/deep/f7.txt")).unwrap();

        let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
        let known = Known::default();
        let at_once = AtOnce { uploads: 1, downloads: 1, disk: 4, bin: BIN_AT_ONCE };
        let run = Run { pairs: &pairs, skip_recycle_bin: true, segmented: false, pool: &pool, servers: &[], drives: &drives, cancel: &cancel, known: &known, at_once };
        let mut told: Vec<(usize, RowStatus)> = Vec::new();
        let mut counts = Vec::new();
        let (ok, failed, cancelled) = run_plan(&run, planned.clone(), &mut |changes, done| {
            told.extend(changes);
            counts.push(done);
        });
        assert_eq!((ok, failed, cancelled), (315, 1, false));
        assert!(counts.windows(2).all(|w| w[0] <= w[1]) && counts.last() == Some(&316), "the count goes up to the end: {counts:?}");

        // Each row started once and ended once, started before it ended.
        for row in &planned {
            let its: Vec<&RowStatus> = told.iter().filter(|(id, _)| *id == row.id).map(|(_, s)| s).collect();
            assert_eq!(its.len(), 2, "{}: {its:?}", row.rel_path);
            assert_eq!(its[0], &RowStatus::Running, "{}", row.rel_path);
            let failed = row.rel_path == "d3/deep/f7.txt";
            assert_eq!(matches!(its[1], RowStatus::Failed(_)), failed, "{}: {:?}", row.rel_path, its[1]);
            assert!(failed || its[1] == &RowStatus::Done);
        }
        // Folders are made before any file is copied, files are deleted before their folders,
        // and everything is copied before anything is deleted.
        let place = |path: &str, status: &RowStatus| {
            let id = planned.iter().find(|r| r.rel_path == path).unwrap_or_else(|| panic!("no row {path}")).id;
            told.iter().position(|(i, s)| *i == id && s == status).unwrap_or_else(|| panic!("{path} never {status:?}"))
        };
        let first_file = told.iter().position(|(id, _)| planned.iter().any(|r| r.id == *id && !r.is_dir && r.action == SyncAction::CopyRight)).unwrap();
        let last_file = told.iter().rposition(|(id, _)| planned.iter().any(|r| r.id == *id && !r.is_dir && r.action == SyncAction::CopyRight)).unwrap();
        assert!(place("d5/deep", &RowStatus::Done) < first_file && place("d0", &RowStatus::Done) < place("d0/deep", &RowStatus::Running));
        assert!(last_file < place("old/gone too.txt", &RowStatus::Running));
        assert!(place("old/older/gone.txt", &RowStatus::Done) < place("old/older", &RowStatus::Running));
        assert!(place("old/older", &RowStatus::Done) < place("old", &RowStatus::Running));

        // The right side is the left one, and comparing again finds nothing to do but the file
        // that failed (gone from the left, so nothing at all).
        assert_eq!(std::fs::read(right.join("d2/deep/f49.txt")).unwrap(), b"2-49");
        assert!(!right.join("old").exists() && !right.join("d3/deep/f7.txt").exists());
        rows = compared();
        let left_over: Vec<&str> = rows.iter().filter(|r| r.action != SyncAction::None).map(|r| r.rel_path.as_str()).collect();
        assert!(left_over.is_empty(), "comparing again: {left_over:?}");

        // Cancelled before it starts, a run does nothing and says so.
        cancel.store(true, Ordering::Relaxed);
        std::fs::write(left.join("late.txt"), b"late").unwrap();
        let late = compared().into_iter().filter(|r| r.action != SyncAction::None).collect::<Vec<_>>();
        let mut said = 0;
        assert_eq!(run_plan(&run, late, &mut |changes, _| said += changes.len()), (0, 0, true));
        assert!(said == 0 && !right.join("late.txt").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    /// A file's date is kept by hand where the system's copy doesn't keep it (everywhere but
    /// Windows, where the call isn't built), and only a file known to have lost its date on a
    /// server is counted.
    #[test]
    fn a_copy_keeps_the_date_and_only_known_losses_count() {
        let path = std::env::temp_dir().join(format!("oe-sync-date-{}", std::process::id()));
        std::fs::write(&path, b"x").unwrap();
        let old = UNIX_EPOCH + Duration::from_secs(1_577_934_245);
        crate::ops::keep_date(&path, None);
        assert!(std::fs::metadata(&path).unwrap().modified().unwrap() > old + Duration::from_secs(86_400));
        crate::ops::keep_date(&path, Some(old));
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), old);
        let _ = std::fs::remove_file(&path);

        let known = Known::default();
        for dated in [Some(true), None, Some(false), None, Some(false)] {
            known.sent(dated);
        }
        assert_eq!(known.undated.load(Ordering::Relaxed), 2);
    }

    /// A file that comes down from a server replaces the old one whole, keeping its permissions
    /// (an executable stays one) and writing through a link, which stays a link; a download that
    /// fails leaves the old file as it was and no part file.
    #[test]
    fn a_file_from_a_server_keeps_the_old_ones_permissions_and_links() {
        let dir = std::env::temp_dir().join(format!("oe-sync-write-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = UNIX_EPOCH + Duration::from_secs(1_577_934_245);
        let fill = |body: &'static [u8]| move |f: &mut std::fs::File| std::io::Write::write_all(f, body).map_err(|e| e.to_string());
        std::fs::write(dir.join("run.sh"), "old").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        write_local(&dir.join("run.sh"), Some(old), fill(b"new")).unwrap();
        assert_eq!(std::fs::read(dir.join("run.sh")).unwrap(), b"new");
        assert_eq!(std::fs::metadata(dir.join("run.sh")).unwrap().modified().unwrap(), old);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.join("run.sh")).unwrap().permissions().mode() & 0o777, 0o755);
            std::fs::write(dir.join("target.txt"), "old").unwrap();
            std::os::unix::fs::symlink(dir.join("target.txt"), dir.join("link.txt")).unwrap();
            write_local(&dir.join("link.txt"), None, fill(b"through")).unwrap();
            assert!(std::fs::symlink_metadata(dir.join("link.txt")).unwrap().file_type().is_symlink());
            assert_eq!(std::fs::read(dir.join("target.txt")).unwrap(), b"through");
        }
        assert!(write_local(&dir.join("run.sh"), None, |_| Err("lost".into())).is_err());
        assert_eq!(std::fs::read(dir.join("run.sh")).unwrap(), b"new");
        assert!(std::fs::read_dir(&dir).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".openexplorer-part")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Cancelar stops a big file's copy between two folders of the computer, as it does the
    /// app's own copies: the old file stays whole and no part file is left.
    #[test]
    fn cancel_stops_a_big_local_sync_copy() {
        let dir = std::env::temp_dir().join(format!("oe-sync-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (left, right) = (dir.join("left"), dir.join("right"));
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("big.bin"), vec![7u8; 2 * crate::ops::PART_FROM as usize]).unwrap();
        std::fs::write(right.join("big.bin"), "old").unwrap();
        let cancel = AtomicBool::new(true);
        let (l, r) = (SyncLocation::Local(left), SyncLocation::Local(right.clone()));
        let got = copy_item(&l, &r, "big.bin", false, None, None, false, &Pool::default(), &[], &HashMap::new(), &cancel, &Known::default());
        assert!(got.is_err(), "{got:?}");
        assert_eq!(std::fs::read(right.join("big.bin")).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(&right).unwrap().count(), 1, "no part file left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `rclone serve` on a temporary folder, stopped and removed when dropped.
    struct Served(std::process::Child, PathBuf);
    impl Drop for Served {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    /// A folder of the computer and a server synchronized both ways, then compared again: what
    /// is left to do, and how many files the server dated itself. Against `rclone serve`, so
    /// ignored: `cargo test --release -p openexplorer -- --ignored a_server_synchronized`.
    fn after_a_run_with(protocol: openexplorer_remote::Protocol, kind: &str, port: u16) -> (Vec<(String, SyncAction)>, usize) {
        let dir = std::env::temp_dir().join(format!("oe-sync-{kind}-{port}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (left, there) = (dir.join("left"), dir.join("served"));
        let old = |days: u64| UNIX_EPOCH + Duration::from_secs(1_600_000_000 + days * 86_400 + 7);
        let put = |path: PathBuf, body: &[u8], modified: SystemTime| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
        };
        for i in 0..6 {
            put(left.join(format!("Docs/Year {}/report {i}.txt", 2020 + i % 2)), format!("report {i}").as_bytes(), old(i));
        }
        put(left.join("top.bin"), &[5u8; 200_000], old(40));
        // Only on the server, to come down with its date.
        put(there.join("Photos/beach.jpg"), &[8u8; 50_000], old(90));
        put(there.join("notes.txt"), b"from the server", old(91));

        let mut args = vec!["serve".to_string(), kind.into(), there.display().to_string(), "--addr".into(), format!("127.0.0.1:{port}"), "--user".into(), "ana".into(), "--pass".into(), "a pass".into()];
        if kind == "ftp" {
            args.extend(["--passive-port".into(), format!("{}-{}", port + 1, port + 40)]);
        }
        let child = std::process::Command::new("rclone").args(&args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().expect("rclone on the PATH");
        let _served = Served(child, dir.clone());
        let started = std::time::Instant::now();
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(started.elapsed() < Duration::from_secs(20), "rclone serve {kind} didn't start");
            std::thread::sleep(Duration::from_millis(100));
        }

        let mut server = Server { id: format!("sync-{port}"), name: "test".into(), protocol, brand: None, host: "127.0.0.1".into(), port, user: "ana".into(), root: String::new(), key: None, host_key: None, cert: None, connections: 4, implicit: false };
        openexplorer_remote::probe(&mut server, Some("a pass")).unwrap_or_else(|e| panic!("{kind}: {e}"));
        // The run logs in with the password of the credential store, which a test doesn't
        // write to: the connections it will use are opened here and left in the pool.
        let pool = Pool::default();
        let open: Vec<_> = (0..3).map(|_| pool.take(&server, || Some("a pass".into())).unwrap()).collect();
        open.into_iter().for_each(|lease| lease.done());

        let servers = [server.clone()];
        let (left_loc, right_loc) = (SyncLocation::Local(left.clone()), SyncLocation::Server { server_id: server.id.clone(), server_name: server.name.clone(), path: Vec::new() });
        let (drives, cancel) = (HashMap::new(), AtomicBool::new(false));
        let opts = SyncOptions { mode: SyncMode::Bidirectional, ..SyncOptions::default() };
        let compared = || {
            let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &servers, &drives, &cancel, &|_| {}).unwrap_or_else(|e| panic!("{kind}: {e}"));
            let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
            rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
            rows
        };
        let rows = compared();
        let planned: Vec<CompareRow> = rows.iter().filter(|r| r.enabled && r.action != SyncAction::None).cloned().collect();
        // 3 folders and 7 files to send, 1 folder and 2 files to fetch.
        assert_eq!(planned.iter().filter(|r| r.action == SyncAction::CopyRight).count(), 10, "{kind}: {planned:?}");
        assert_eq!(planned.iter().filter(|r| r.action == SyncAction::CopyLeft).count(), 3, "{kind}: {planned:?}");

        let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
        let known = Known::from_comparison(&rows, &pairs);
        let run = Run { pairs: &pairs, skip_recycle_bin: true, segmented: false, pool: &pool, servers: &servers, drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 2, downloads: 2, disk: 2, bin: BIN_AT_ONCE } };
        let mut failures = Vec::new();
        let (ok, failed, _) = run_plan(&run, planned, &mut |changes, _| failures.extend(changes.into_iter().filter(|(_, s)| matches!(s, RowStatus::Failed(_)))));
        assert_eq!((ok, failed), (13, 0), "{kind}: {failures:?}");

        // Everything arrived, and what came down has the date the server listed.
        assert_eq!(std::fs::read(there.join("Docs/Year 2021/report 3.txt")).unwrap(), b"report 3", "{kind}");
        assert_eq!(std::fs::read(left.join("notes.txt")).unwrap(), b"from the server", "{kind}");
        let came = std::fs::metadata(left.join("Photos/beach.jpg")).unwrap().modified().unwrap();
        assert!(came.duration_since(old(90)).is_ok_and(|d| d < Duration::from_secs(60)), "{kind}: beach.jpg came dated {came:?}");

        let left_over = compared().into_iter().filter(|r| r.action != SyncAction::None).map(|r| (r.rel_path, r.action)).collect();
        (left_over, known.undated.load(Ordering::Relaxed))
    }

    /// SFTP keeps a file's date (SETSTAT): after a run, the comparison finds nothing to do.
    #[test]
    #[ignore = "needs rclone"]
    fn a_server_synchronized_by_sftp_compares_as_the_same() {
        assert_eq!(after_a_run_with(openexplorer_remote::Protocol::Sftp, "sftp", 22310), (Vec::new(), 0));
    }

    /// WebDAV keeps it where the server takes `X-OC-Mtime`, as rclone's, ownCloud and Nextcloud do.
    #[test]
    #[ignore = "needs rclone"]
    fn a_server_synchronized_by_webdav_compares_as_the_same() {
        assert_eq!(after_a_run_with(openexplorer_remote::Protocol::Dav, "webdav", 28110), (Vec::new(), 0));
    }

    /// An FTP server with no MFMT (rclone's) dates what it is sent itself: the run says how
    /// many files, and the comparison then finds each newer on the server. What came down from
    /// it compares as the same.
    #[test]
    #[ignore = "needs rclone"]
    fn an_ftp_server_without_mfmt_is_said_to_date_the_files_itself() {
        let (left_over, undated) = after_a_run_with(openexplorer_remote::Protocol::Ftp, "ftp", 21310);
        assert_eq!(undated, 7);
        assert_eq!(left_over.len(), 7, "{left_over:?}");
        assert!(left_over.iter().all(|(path, action)| *action == SyncAction::CopyLeft && (path.starts_with("Docs/") || path == "top.bin")), "{left_over:?}");
    }

    /// A folder of the test's own under the temp folder, named as nothing else is, and what it
    /// sent to the system's Recycle Bin taken out of it again when dropped: only the entries
    /// that came from this folder, whatever else the Recycle Bin holds.
    #[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    struct Binned(PathBuf, String);
    #[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    impl Binned {
        fn new(what: &str) -> Binned {
            let name = format!("oe-sync-bin-{what}-{}-{}", std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos());
            let dir = std::env::temp_dir().join(&name);
            std::fs::create_dir_all(&dir).unwrap();
            Binned(dir, name)
        }
        /// The names of this folder's files that are in the Recycle Bin now, sorted.
        fn in_the_bin(&self) -> Vec<String> {
            let mut names: Vec<String> = self.entries().iter().map(|i| i.name.to_string_lossy().into_owned()).collect();
            names.sort();
            names
        }
        fn entries(&self) -> Vec<trash::TrashItem> {
            trash::os_limited::list().unwrap_or_default().into_iter().filter(|i| i.original_parent.to_string_lossy().contains(&self.1)).collect()
        }
    }
    #[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    impl Drop for Binned {
        fn drop(&mut self) {
            let _ = trash::os_limited::purge_all(self.entries());
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Files a run deletes from a folder of the computer go to the Recycle Bin several in a
    /// request, each as an entry of its own that can be restored; one that can't be deleted
    /// fails by itself, one that is gone already is done, and folders go after their files.
    /// Through the system's own Recycle Bin: the files are the test's, and leave it at the end.
    #[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[test]
    fn files_deleted_go_to_the_recycle_bin_several_in_a_request() {
        let bin = Binned::new("run");
        let (left, right) = (bin.0.join("left"), bin.0.join("right"));
        std::fs::create_dir_all(&left).unwrap();
        // 60 files in two folders and at the top: more than two requests' worth.
        let mut names = Vec::new();
        for i in 0..60 {
            let rel = match i % 3 {
                0 => format!("top {i:02}.txt"),
                1 => format!("Old/a {i:02}.txt"),
                _ => format!("Old/Older/b {i:02}.txt"),
            };
            let path = local_join_rel(&right, &rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"x").unwrap();
            names.push(rel);
        }
        let (left_loc, right_loc) = (SyncLocation::Local(left), SyncLocation::Local(right.clone()));
        let (pool, drives, cancel, opts) = (Pool::default(), HashMap::new(), AtomicBool::new(false), SyncOptions::default());
        let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
        let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
        rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
        assert!(rows.len() == 62 && rows.iter().all(|r| r.action == SyncAction::DeleteRight));

        // One is gone before the run gets to it, and one can't be deleted: held open with no
        // sharing, which only Windows refuses a delete for.
        std::fs::remove_file(right.join("top 00.txt")).unwrap();
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::File::options().read(true).share_mode(0).open(right.join("top 03.txt")).unwrap()
        };

        let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
        let known = Known::default();
        let run = Run { pairs: &pairs, skip_recycle_bin: false, segmented: false, pool: &pool, servers: &[], drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 1, downloads: 1, disk: 4, bin: BIN_AT_ONCE } };
        assert_eq!(run.bin_of(&rows[5]), Some(right.as_path()));
        let mut told: Vec<(usize, RowStatus)> = Vec::new();
        let (ok, failed, cancelled) = run_plan(&run, rows.clone(), &mut |changes, _| told.extend(changes));
        let locked = if cfg!(windows) { 1 } else { 0 };
        assert_eq!((ok, failed, cancelled), (62 - locked, locked, false), "{:?}", told.iter().filter(|(_, s)| matches!(s, RowStatus::Failed(_))).collect::<Vec<_>>());
        #[cfg(windows)]
        drop(held);

        // Each row started once and ended once; only the file held open failed.
        for row in &rows {
            let its: Vec<&RowStatus> = told.iter().filter(|(id, _)| *id == row.id).map(|(_, s)| s).collect();
            assert_eq!((its.len(), its[0]), (2, &RowStatus::Running), "{}: {its:?}", row.rel_path);
            assert_eq!(matches!(its[1], RowStatus::Failed(_)), cfg!(windows) && row.rel_path == "top 03.txt", "{}: {:?}", row.rel_path, its[1]);
        }
        // The folders went after every file in them.
        let ended = |path: &str| told.iter().rposition(|(id, _)| rows.iter().any(|r| r.id == *id && r.rel_path == path)).unwrap();
        let last_file = names.iter().filter(|n| n.starts_with("Old/")).map(|n| ended(n)).max().unwrap();
        assert!(last_file < ended("Old/Older") && ended("Old/Older") < ended("Old"));

        // Nothing is left but the file that was held, and each file deleted is an entry of the
        // Recycle Bin by its own name: 58 of them (60 less the one gone before and the one
        // held), besides the folders.
        let left_there: Vec<String> = std::fs::read_dir(&right).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(left_there, if cfg!(windows) { vec!["top 03.txt".to_string()] } else { Vec::<String>::new() });
        let binned = bin.in_the_bin();
        let files: Vec<&String> = binned.iter().filter(|n| n.ends_with(".txt")).collect();
        assert_eq!(files.len(), 60 - 1 - locked, "{binned:?}");
        assert!(files.iter().any(|n| *n == "b 59.txt") && !files.iter().any(|n| *n == "top 00.txt"));

        // With the Recycle Bin skipped in Opções, no file is asked of it.
        let skipping = Run { skip_recycle_bin: true, ..run };
        assert_eq!(skipping.bin_of(&rows[5]), None);
    }

    /// A run that deletes folders of the right side under `root`, with the Recycle Bin or
    /// without it. One that ends with something in it stays, with what it holds, and ends as
    /// skipped; one that ends empty goes. What a folder is left holding: a file whose row was
    /// switched off, one the filter leaves out, a folder the filter left unread, a file that
    /// came after the comparison, and (on Windows, which refuses it) one that couldn't be deleted.
    fn folders_with_something_left(root: &Path, skip_recycle_bin: bool) {
        let (left, right) = (root.join("left"), root.join("right"));
        std::fs::create_dir_all(&left).unwrap();
        let put = |rel: &str| {
            let path = local_join_rel(&right, rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"x").unwrap();
        };
        for rel in ["A/a.txt", "B/b.txt", "B/kept.txt", "C/c.txt", "C/skip.ini", "D/d.txt", "D/Cache/x.bin", "E/Inner/e.txt", "F/f.txt", "G/g.txt", "H/Deep/h.txt", "H/Deep/skip.ini"] {
            put(rel);
        }
        let (left_loc, right_loc) = (SyncLocation::Local(left), SyncLocation::Local(right.clone()));
        let (pool, drives, cancel) = (Pool::default(), HashMap::new(), AtomicBool::new(false));
        let mut opts = SyncOptions::default();
        opts.filter.exclude_patterns = "*.ini\nCache".into();
        opts.filter.skip_filtered_dirs = true;
        let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
        let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
        rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
        let row = |path: &str| rows.iter().find(|r| r.rel_path == path).unwrap_or_else(|| panic!("no row for {path}"));
        assert_eq!((row("C/skip.ini").action, &row("C/skip.ini").status), (SyncAction::None, &RowStatus::Filtered));
        assert!(rows.iter().all(|r| r.rel_path != "D/Cache/x.bin"), "the folder left out is not read");
        for folder in ["A", "B", "C", "D", "E", "E/Inner", "F", "G", "H", "H/Deep"] {
            assert_eq!(row(folder).action, SyncAction::DeleteRight, "{folder}");
        }
        // B/kept.txt is switched off in the table: no part of what runs.
        let planned: Vec<CompareRow> = rows.iter().filter(|r| r.enabled && r.action != SyncAction::None && r.rel_path != "B/kept.txt").cloned().collect();
        let count = planned.len();

        put("F/new.txt");
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::File::options().read(true).share_mode(0).open(local_join_rel(&right, "G/g.txt")).unwrap()
        };

        let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
        let known = Known::default();
        let run = Run { pairs: &pairs, skip_recycle_bin, segmented: false, pool: &pool, servers: &[], drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 1, downloads: 1, disk: 4, bin: BIN_AT_ONCE } };
        let mut ended: HashMap<usize, RowStatus> = HashMap::new();
        let (ok, failed, cancelled) = run_plan(&run, planned, &mut |changes, _| ended.extend(changes));
        #[cfg(windows)]
        drop(held);

        let locked = cfg!(windows);
        for (folder, stays) in [("A", false), ("B", true), ("C", true), ("D", true), ("E", false), ("E/Inner", false), ("F", true), ("G", locked), ("H", true), ("H/Deep", true)] {
            assert_eq!(ended.get(&row(folder).id), Some(&if stays { RowStatus::Skipped } else { RowStatus::Done }), "{folder}");
            assert_eq!(local_join_rel(&right, folder).exists(), stays, "{folder}");
        }
        for file in ["B/kept.txt", "C/skip.ini", "D/Cache/x.bin", "F/new.txt", "H/Deep/skip.ini"] {
            assert!(local_join_rel(&right, file).exists(), "{file} is gone");
        }
        for file in ["B/b.txt", "C/c.txt", "D/d.txt", "F/f.txt", "H/Deep/h.txt"] {
            assert!(!local_join_rel(&right, file).exists(), "{file} is still there");
        }
        // The folders that stayed are counted apart: neither done nor failed.
        let kept = 6 + locked as usize;
        assert_eq!(known.kept.load(Ordering::Relaxed), kept);
        assert_eq!((ok, failed, cancelled), (count - kept - locked as usize, locked as usize, false));
    }

    /// Deleted for good (the Recycle Bin skipped in Opções), where what a folder took with it
    /// could not come back.
    #[test]
    fn a_folder_to_delete_stays_while_something_is_left_in_it() {
        let root = std::env::temp_dir().join(format!("oe-sync-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        folders_with_something_left(&root, true);
        // On Windows the removal failed once at the file that had been held open, right after
        // it was let go (why isn't known): tried again for a while.
        for _ in 0..40 {
            if std::fs::remove_dir_all(&root).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!root.exists(), "{} was left behind", root.display());
    }

    /// And through the system's Recycle Bin, which takes a folder with all it holds: nothing
    /// of what stayed is in it. The files are the test's, and leave it at the end.
    #[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[test]
    fn a_folder_sent_to_the_recycle_bin_stays_while_something_is_left_in_it() {
        let bin = Binned::new("kept");
        folders_with_something_left(&bin.0, false);
        let binned = bin.in_the_bin();
        for name in ["kept.txt", "skip.ini", "x.bin", "new.txt", "B", "C", "D", "F", "H", "Deep", "Cache"] {
            assert!(!binned.iter().any(|n| n == name), "{name} is in the Recycle Bin: {binned:?}");
        }
        for name in ["A", "E", "Inner", "a.txt", "e.txt"] {
            assert!(binned.iter().any(|n| n == name), "{name} is not in the Recycle Bin: {binned:?}");
        }
    }

    /// The same on a server, where a folder's removal takes all it holds (WebDAV's DELETE) or
    /// the app's own removal walks it (FTP, SFTP): a folder holding a file whose row was
    /// switched off stays with it, and the ones that end empty go. Against `rclone serve`.
    fn a_server_folder_with_something_left(protocol: openexplorer_remote::Protocol, kind: &str, port: u16) {
        let dir = std::env::temp_dir().join(format!("oe-sync-kept-{kind}-{port}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (left, there) = (dir.join("left"), dir.join("served"));
        std::fs::create_dir_all(&left).unwrap();
        for rel in ["A/a.txt", "B/b.txt", "B/kept.txt", "E/Inner/e.txt"] {
            let path = local_join_rel(&there, rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"x").unwrap();
        }
        let mut args = vec!["serve".to_string(), kind.into(), there.display().to_string(), "--addr".into(), format!("127.0.0.1:{port}"), "--user".into(), "ana".into(), "--pass".into(), "a pass".into()];
        if kind == "ftp" {
            args.extend(["--passive-port".into(), format!("{}-{}", port + 1, port + 40)]);
        }
        let child = std::process::Command::new("rclone").args(&args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().expect("rclone on the PATH");
        let _served = Served(child, dir.clone());
        let started = std::time::Instant::now();
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(started.elapsed() < Duration::from_secs(20), "rclone serve {kind} didn't start");
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut server = Server { id: format!("kept-{port}"), name: "test".into(), protocol, brand: None, host: "127.0.0.1".into(), port, user: "ana".into(), root: String::new(), key: None, host_key: None, cert: None, connections: 4, implicit: false };
        openexplorer_remote::probe(&mut server, Some("a pass")).unwrap_or_else(|e| panic!("{kind}: {e}"));
        let pool = Pool::default();
        let open: Vec<_> = (0..2).map(|_| pool.take(&server, || Some("a pass".into())).unwrap()).collect();
        open.into_iter().for_each(|lease| lease.done());

        let servers = [server.clone()];
        let (left_loc, right_loc) = (SyncLocation::Local(left), SyncLocation::Server { server_id: server.id.clone(), server_name: server.name.clone(), path: Vec::new() });
        let (drives, cancel, opts) = (HashMap::new(), AtomicBool::new(false), SyncOptions::default());
        let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &servers, &drives, &cancel, &|_| {}).unwrap_or_else(|e| panic!("{kind}: {e}"));
        let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
        rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
        assert!(rows.len() == 8 && rows.iter().all(|r| r.action == SyncAction::DeleteRight), "{kind}: {rows:?}");
        let planned: Vec<CompareRow> = rows.iter().filter(|r| r.rel_path != "B/kept.txt").cloned().collect();

        let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
        let known = Known::from_comparison(&rows, &pairs);
        let run = Run { pairs: &pairs, skip_recycle_bin: true, segmented: false, pool: &pool, servers: &servers, drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 2, downloads: 2, disk: 2, bin: BIN_AT_ONCE } };
        let mut ended: HashMap<usize, RowStatus> = HashMap::new();
        let (ok, failed, _) = run_plan(&run, planned, &mut |changes, _| ended.extend(changes));
        assert_eq!((ok, failed, known.kept.load(Ordering::Relaxed)), (6, 0, 1), "{kind}: {ended:?}");
        let b = rows.iter().find(|r| r.rel_path == "B").unwrap().id;
        assert_eq!(ended.get(&b), Some(&RowStatus::Skipped), "{kind}");
        assert!(there.join("B/kept.txt").exists() && !there.join("B/b.txt").exists(), "{kind}");
        assert!(!there.join("A").exists() && !there.join("E").exists(), "{kind}");
    }

    #[test]
    #[ignore = "needs rclone"]
    fn a_server_folder_to_delete_stays_while_something_is_left_in_it() {
        a_server_folder_with_something_left(openexplorer_remote::Protocol::Dav, "webdav", 28130);
        a_server_folder_with_something_left(openexplorer_remote::Protocol::Sftp, "sftp", 22330);
        a_server_folder_with_something_left(openexplorer_remote::Protocol::Ftp, "ftp", 21330);
    }

    /// A link from `link` to the folder `to`: a junction on Windows, which needs no privilege
    /// (a symbolic link does), a symbolic link elsewhere.
    fn link_folder(link: &Path, to: &Path) {
        // Each part by the system's own separator, which `mklink` wants.
        let to: PathBuf = to.components().collect();
        #[cfg(windows)]
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(to).output().is_ok_and(|o| o.status.success());
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(to, link).is_ok();
        assert!(made && std::fs::read_dir(link).is_ok(), "no link at {}", link.display());
    }

    /// A mirror onto a side with links to a folder that is somewhere else. Nothing goes
    /// through a link, and nothing at or under its path is copied or deleted on either side:
    /// - a link only on the right stays, and so does what it points to;
    /// - a link on the left where the right has a folder of that name: the right's files are
    ///   not taken for files missing from the left, and stay;
    /// - a folder to delete that holds a link stays, with the link.
    ///
    /// Under `root`, with the Recycle Bin or without it.
    fn links_left_alone(root: &Path, skip_recycle_bin: bool) {
        let (left, right, outside) = (root.join("left"), root.join("right"), root.join("outside"));
        let put = |path: PathBuf| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"x").unwrap();
        };
        for rel in ["outside/precious.txt", "outside/deep/more.txt", "left/same.txt", "right/same.txt", "right/gone.txt", "right/Docs/real.txt", "right/Docs/Sub/too.txt", "right/Old/old.txt", "left/Clash"] {
            put(local_join_rel(root, rel));
        }
        // A plain file on the left by the name of a link on the right.
        link_folder(&right.join("Clash"), &outside);
        link_folder(&right.join("Link"), &outside);
        link_folder(&left.join("Docs"), &outside);
        link_folder(&right.join("Old").join("Kept"), &outside);

        let (left_loc, right_loc) = (SyncLocation::Local(left), SyncLocation::Local(right.clone()));
        let (pool, drives, cancel, opts) = (Pool::default(), HashMap::new(), AtomicBool::new(false), SyncOptions::default());
        let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
        // What a link points to is not read.
        assert!(l.keys().chain(r.keys()).all(|path| !path.contains("precious") && !path.contains("more.txt")), "{:?} {:?}", l.keys(), r.keys());
        assert!(r["Link"].link && l["Docs"].link && r["Old/Kept"].link && !r["Docs"].link && !r["Old"].link);
        let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
        rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
        let action = |path: &str| rows.iter().find(|r| r.rel_path == path).map(|r| (r.action, r.status.clone())).unwrap_or_else(|| panic!("no row for {path}"));
        for path in ["Link", "Docs", "Docs/real.txt", "Docs/Sub", "Docs/Sub/too.txt", "Old/Kept", "Clash"] {
            assert_eq!(action(path), (SyncAction::None, RowStatus::Filtered), "{path}");
        }
        for path in ["gone.txt", "Old", "Old/old.txt"] {
            assert_eq!(action(path).0, SyncAction::DeleteRight, "{path}");
        }

        let planned: Vec<CompareRow> = rows.iter().filter(|r| r.enabled && r.action != SyncAction::None).cloned().collect();
        let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
        let known = Known::default();
        let run = Run { pairs: &pairs, skip_recycle_bin, segmented: false, pool: &pool, servers: &[], drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 1, downloads: 1, disk: 4, bin: BIN_AT_ONCE } };
        let (ok, failed, _) = run_plan(&run, planned, &mut |_, _| {});
        assert!(std::fs::metadata(local_join_rel(root, "left/Clash")).unwrap().is_file());
        // gone.txt and Old/old.txt went; Old stayed, for the link in it.
        assert_eq!((ok, failed, known.kept.load(Ordering::Relaxed)), (2, 0, 1));
        for gone in ["gone.txt", "Old/old.txt"] {
            assert!(!local_join_rel(&right, gone).exists(), "{gone} is still there");
        }
        for there in ["outside/precious.txt", "outside/deep/more.txt", "right/Docs/real.txt", "right/Docs/Sub/too.txt", "right/Link/precious.txt", "right/Old/Kept/precious.txt", "left/Docs/precious.txt", "right/Clash/precious.txt"] {
            assert!(local_join_rel(root, there).exists(), "{there} is gone");
        }
    }

    #[test]
    fn a_link_to_a_folder_is_left_alone_with_what_it_points_to() {
        let root = std::env::temp_dir().join(format!("oe-sync-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        links_left_alone(&root, true);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// And through the system's Recycle Bin, which would take a link's folder with it: only
    /// the two files deleted are in it.
    #[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[test]
    fn a_link_to_a_folder_is_left_alone_by_the_recycle_bin_too() {
        let bin = Binned::new("links");
        links_left_alone(&bin.0, false);
        assert_eq!(bin.in_the_bin(), ["gone.txt", "old.txt"]);
    }

    /// A server in memory: the folders and files at each path, and which folders are links.
    struct Linked(BTreeMap<&'static str, Vec<(&'static str, bool, bool)>>);
    impl openexplorer_remote::Conn for Linked {
        fn list(&mut self, dir: &str) -> openexplorer_remote::Result<Vec<openexplorer_remote::Item>> {
            let items = self.0.get(dir).ok_or_else(|| format!("{dir} was not to be read"))?;
            Ok(items.iter().map(|&(name, is_dir, link)| openexplorer_remote::Item { name: name.into(), is_dir, size: Some(1), modified: None, link }).collect())
        }
        fn stat(&mut self, _: &str) -> openexplorer_remote::Result<Option<openexplorer_remote::Item>> {
            Ok(None)
        }
        fn mkdir(&mut self, _: &str) -> openexplorer_remote::Result<()> {
            Err("no".into())
        }
        fn rename(&mut self, _: &str, _: &str) -> openexplorer_remote::Result<()> {
            Err("no".into())
        }
        fn remove_file(&mut self, _: &str) -> openexplorer_remote::Result<()> {
            Err("no".into())
        }
        fn remove_dir(&mut self, _: &str) -> openexplorer_remote::Result<()> {
            Err("no".into())
        }
        fn download(&mut self, _: &str, _: &mut dyn std::io::Write, _: openexplorer_remote::Progress) -> openexplorer_remote::Result<()> {
            Err("no".into())
        }
        fn upload(&mut self, _: &str, _: &mut dyn std::io::Read, _: u64, _: openexplorer_remote::Progress) -> openexplorer_remote::Result<()> {
            Err("no".into())
        }
        fn home(&mut self) -> openexplorer_remote::Result<String> {
            Ok("/".into())
        }
        fn is_link(&mut self, _: &str) -> openexplorer_remote::Result<bool> {
            Ok(false)
        }
        fn alive(&mut self) -> bool {
            true
        }
    }

    /// A link to a folder on a server lists as a folder. It is a row and is not gone through:
    /// the fake fails a listing of it, or of what it points to.
    #[test]
    fn a_server_link_to_a_folder_is_not_gone_through() {
        let mut conn = Linked(BTreeMap::from([
            ("/", vec![("Docs", true, true), ("real", true, false), ("top.txt", false, false), ("file-link", false, true)]),
            ("/real", vec![("a.txt", false, false), ("Up", true, true)]),
        ]));
        let (cancel, seen, mut out) = (AtomicBool::new(false), AtomicUsize::new(0), BTreeMap::new());
        // Even with its name left out by the filter, and such folders not read.
        let filter = SyncFilter { exclude_patterns: "Docs".into(), skip_filtered_dirs: true, ..SyncFilter::default() };
        scan_server_dir(&mut conn, "/", "", 0, &filter, true, &cancel, &seen, &mut out).unwrap();
        let found: Vec<(&str, bool, bool)> = out.iter().map(|(path, item)| (path.as_str(), item.is_dir, item.link)).collect();
        assert_eq!(found, [("Docs", true, true), ("file-link", false, false), ("real", true, false), ("real/Up", true, true), ("real/a.txt", false, false), ("top.txt", false, false)]);
        assert!(drive_link(true, Some("target")) && !drive_link(true, None) && !drive_link(false, Some("target")));
    }

    /// What a comparison makes of files on both sides, each with its size and how many days
    /// ago it was changed, by the rules of `mode` and the filter.
    fn compared(mode: SyncMode, filter: SyncFilter, left: &[(&str, u64, u64)], right: &[(&str, u64, u64)]) -> Vec<(String, SyncAction, RowStatus)> {
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let side = |files: &[(&str, u64, u64)]| -> Scanned {
            files
                .iter()
                .map(|&(path, size, days)| {
                    let meta = SideMeta { id: path.into(), size: Some(size), modified: Some(now - Duration::from_secs(days * 86_400)), md5: None, drive_file: None };
                    (path.to_string(), ScannedItem { is_dir: false, link: false, meta })
                })
                .collect()
        };
        let loc = SyncLocation::Local(PathBuf::from("nowhere"));
        let opts = SyncOptions { mode, filter, ..SyncOptions::default() };
        let (rows, _) = compare_maps(0, &loc, &loc, side(left), side(right), (false, false), &opts, now, &AtomicBool::new(false), &|_, _| {});
        rows.into_iter().map(|r| (r.rel_path, r.action, r.status)).collect()
    }

    /// With files over a size left out, a file over it is neither copied nor replaced: a copy
    /// over it would lose it as a deletion would. Whichever side it is on, and whichever is
    /// the newer.
    #[test]
    fn a_file_the_size_filter_leaves_out_is_neither_copied_nor_replaced() {
        const MB: u64 = 1024 * 1024;
        let filter = || SyncFilter { exclude_larger: SizeRule { enabled: true, amount: 50, unit: SizeUnit::MB }, ..SyncFilter::default() };
        let left_over = |row: &(String, SyncAction, RowStatus)| (row.1, row.2.clone()) == (SyncAction::None, RowStatus::Filtered);
        for mode in [SyncMode::Bidirectional, SyncMode::Mirror] {
            // The big one newer on the right, newer on the left, and the small one newer.
            for (left, right) in [((MB, 9), (100 * MB, 1)), ((100 * MB, 1), (MB, 9)), ((MB, 1), (100 * MB, 9)), ((100 * MB, 9), (MB, 1))] {
                let rows = compared(mode, filter(), &[("a.bin", left.0, left.1)], &[("a.bin", right.0, right.1)]);
                assert!(left_over(&rows[0]), "{mode:?} {left:?} {right:?}: {rows:?}");
            }
            // Two files under the size still go the way the rules say; one over it on one
            // side alone is left where it is.
            let rows = compared(mode, filter(), &[("small.bin", MB, 1), ("big-left.bin", 100 * MB, 1)], &[("small.bin", 2 * MB, 9)]);
            assert_eq!(rows.iter().find(|r| r.0 == "small.bin").unwrap().1, SyncAction::CopyRight, "{mode:?}");
            assert!(left_over(rows.iter().find(|r| r.0 == "big-left.bin").unwrap()), "{mode:?}");
        }
    }

    /// With files older than a week left out, the file that would be copied decides: one
    /// changed since replaces an old copy, and an old file replaces nothing.
    #[test]
    fn the_date_filter_goes_by_the_file_that_is_copied() {
        let filter = || SyncFilter { exclude_older: DateRule { enabled: true, mode: DateFilterMode::Period, amount: 7, unit: DateUnit::Days, date: String::new() }, ..SyncFilter::default() };
        let one = |mode, left: (u64, u64), right: (u64, u64)| {
            let rows = compared(mode, filter(), &[("a.txt", left.0, left.1)], &[("a.txt", right.0, right.1)]);
            (rows[0].1, rows[0].2.clone())
        };
        // Both ways: the new one is copied over the old one, from either side.
        assert_eq!(one(SyncMode::Bidirectional, (10, 1), (20, 30)).0, SyncAction::CopyRight);
        assert_eq!(one(SyncMode::Bidirectional, (10, 30), (20, 1)).0, SyncAction::CopyLeft);
        // A mirror sends the left over the right: not when the left is the old one.
        assert_eq!(one(SyncMode::Mirror, (10, 1), (20, 30)).0, SyncAction::CopyRight);
        assert_eq!(one(SyncMode::Mirror, (10, 30), (20, 1)), (SyncAction::None, RowStatus::Filtered));
        // Both old: left out.
        assert_eq!(one(SyncMode::Bidirectional, (10, 30), (20, 40)), (SyncAction::None, RowStatus::Filtered));
    }

    /// A pair whose sides are one folder, or one inside the other, is not compared.
    #[test]
    fn sides_that_are_one_folder_or_one_inside_the_other_overlap() {
        let root = std::env::temp_dir().join(format!("oe-sync-overlap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("data/sub")).unwrap();
        std::fs::create_dir_all(root.join("database")).unwrap();
        let local = |rel: &str| SyncLocation::Local(root.join(rel));
        assert!(local("data").overlaps(&local("data/sub")) && local("data/sub").overlaps(&local("data")) && local("data").overlaps(&local("data")));
        // By another way of writing it, and by a link.
        assert!(local("data").overlaps(&local("data/sub/../sub")));
        link_folder(&root.join("alias"), &root.join("data/sub"));
        assert!(local("data").overlaps(&local("alias")));
        // A name that starts the same is another folder, and so is one beside it.
        assert!(!local("data").overlaps(&local("database")) && !local("data/sub").overlaps(&local("database")));
        // Folders that aren't there yet go by how they are written.
        assert!(local("new").overlaps(&local("new/inside")) && !local("new").overlaps(&local("newer")));
        // One that isn't there inside one that is, which is read by its real path.
        assert!(local("data").overlaps(&local("data/new/deeper")) && local("alias/new").overlaps(&local("data")) && !local("database/new").overlaps(&local("data")));
        let _ = std::fs::remove_dir_all(&root);

        let drive = |email: &str, shared: Option<&str>, ids: &[&str]| SyncLocation::Drive {
            email: email.into(),
            shared_drive_id: shared.map(str::to_string),
            shared_drive_name: None,
            path: ids.iter().map(|id| (id.to_string(), format!("name of {id}"))).collect(),
        };
        assert!(drive("a@b", None, &["x"]).overlaps(&drive("a@b", None, &["x", "y"])) && drive("a@b", None, &[]).overlaps(&drive("a@b", None, &["x"])));
        assert!(!drive("a@b", None, &["x"]).overlaps(&drive("a@b", None, &["z", "y"])) && !drive("a@b", None, &["x"]).overlaps(&drive("c@d", None, &["x"])));
        assert!(!drive("a@b", None, &["x"]).overlaps(&drive("a@b", Some("shared"), &["x"])));
        let server = |id: &str, path: &[&str]| SyncLocation::Server { server_id: id.into(), server_name: id.into(), path: path.iter().map(|p| p.to_string()).collect() };
        assert!(server("s", &["home"]).overlaps(&server("s", &["home", "docs"])) && server("s", &["home"]).overlaps(&server("s", &["home"])));
        assert!(!server("s", &["home"]).overlaps(&server("t", &["home"])) && !server("s", &["home", "a"]).overlaps(&server("s", &["home", "b"])));
        assert!(!server("s", &[]).overlaps(&drive("a@b", None, &[])) && !local("data").overlaps(&server("s", &[])));
    }

    /// What sending files to the system's Recycle Bin costs one at a time and several in one
    /// request: 100 empty files each way. They are the test's own and leave the Recycle Bin at
    /// the end. Run it with `cargo test --release -p openexplorer -- --ignored --nocapture recycle_cost`.
    #[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[test]
    #[ignore = "benchmark"]
    fn recycle_cost() {
        let bin = Binned::new("cost");
        let make = |round: usize| -> Vec<PathBuf> {
            (0..100)
                .map(|i| {
                    let path = bin.0.join(format!("round {round} file {i:03}.txt"));
                    std::fs::write(&path, b"").unwrap();
                    path
                })
                .collect()
        };
        let mut line = String::new();
        for (round, at_a_time) in [1usize, 10, 25, 50, 100, 1, 50].into_iter().enumerate() {
            let files = make(round);
            let started = std::time::Instant::now();
            for chunk in files.chunks(at_a_time) {
                trash::delete_all(chunk).unwrap();
            }
            line += &format!("  {at_a_time} at a time {:.2} s", started.elapsed().as_secs_f64());
            assert!(files.iter().all(|f| !f.exists()));
        }
        println!("100 files to the Recycle Bin:{line}");
        // Requests at the same time, each of 25 files.
        let mut line = String::new();
        for (round, threads) in [2usize, 4, 1, 4].into_iter().enumerate() {
            let files = make(10 + round);
            let started = std::time::Instant::now();
            let next = AtomicUsize::new(0);
            let chunks: Vec<&[PathBuf]> = files.chunks(25).collect();
            std::thread::scope(|sc| {
                for _ in 0..threads {
                    sc.spawn(|| {
                        while let Some(chunk) = chunks.get(next.fetch_add(1, Ordering::Relaxed)) {
                            trash::delete_all(*chunk).unwrap();
                        }
                    });
                }
            });
            line += &format!("  {threads} requests at once {:.2} s", started.elapsed().as_secs_f64());
            assert!(files.iter().all(|f| !f.exists()));
        }
        println!("100 files in requests of 25:{line}");

        // A run that deletes 200 files of the right side: one at a time, as it was, and as a
        // run does it now.
        let (left, right) = (bin.0.join("left"), bin.0.join("right"));
        std::fs::create_dir_all(&left).unwrap();
        let (left_loc, right_loc) = (SyncLocation::Local(left), SyncLocation::Local(right.clone()));
        let (pool, drives, cancel, opts) = (Pool::default(), HashMap::new(), AtomicBool::new(false), SyncOptions::default());
        let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
        let mut line = String::new();
        for (round, (disk, several)) in [(1usize, 1usize), (DISK_AT_ONCE, BIN_AT_ONCE), (1, BIN_AT_ONCE), (1, 1), (DISK_AT_ONCE, BIN_AT_ONCE), (1, BIN_AT_ONCE)].into_iter().enumerate() {
            std::fs::create_dir_all(&right).unwrap();
            for i in 0..200 {
                std::fs::write(right.join(format!("run {round} file {i:03}.txt")), b"").unwrap();
            }
            let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
            let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
            rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
            assert!(rows.len() == 200 && rows.iter().all(|r| r.action == SyncAction::DeleteRight));
            let known = Known::default();
            let run = Run { pairs: &pairs, skip_recycle_bin: false, segmented: false, pool: &pool, servers: &[], drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 1, downloads: 1, disk, bin: several } };
            let started = std::time::Instant::now();
            let ended = run_plan(&run, rows, &mut |_, _| {});
            line += &format!("  {several} in a request, {} at once {:.2} s", disk.clamp(1, BIN_REQUESTS), started.elapsed().as_secs_f64());
            assert_eq!(ended, (200, 0, false));
        }
        println!("a run deleting 200 files:{line}");
        assert_eq!(bin.in_the_bin().len(), 2300);
    }

    /// What a run between two folders of the computer costs with 1, 2, 4 and 8 files at a time:
    /// 20,000 files of 4 KB in 200 folders, then 40 files of 16 MB. The trees are made under
    /// the temp folder (`oe-sync-run-bench`) and removed at the end. Run it with
    /// `cargo test --release -p openexplorer -- --ignored --nocapture run_cost`.
    #[test]
    #[ignore = "benchmark"]
    fn run_cost() {
        let root = std::env::temp_dir().join("oe-sync-run-bench");
        let _ = std::fs::remove_dir_all(&root);
        let (pool, drives, cancel, opts) = (Pool::default(), HashMap::new(), AtomicBool::new(false), SyncOptions::default());
        for (label, folders, files, size) in [("20,000 files of 4 KB", 200, 100, 4 << 10), ("40 files of 16 MB", 4, 10, 16 << 20)] {
            let (left, right) = (root.join(label).join("left"), root.join(label).join("right"));
            let body = vec![7u8; size];
            for d in 0..folders {
                std::fs::create_dir_all(left.join(format!("folder {d:03}"))).unwrap();
                for f in 0..files {
                    std::fs::write(left.join(format!("folder {d:03}/file {f:03}.bin")), &body).unwrap();
                }
            }
            let (left_loc, right_loc) = (SyncLocation::Local(left), SyncLocation::Local(right.clone()));
            let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
            let mut line = format!("{label}:");
            for disk in [1, 2, 4, 8, 1, 4] {
                let _ = std::fs::remove_dir_all(&right);
                std::fs::create_dir_all(&right).unwrap();
                let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
                let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
                rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
                let known = Known::default();
                let run = Run { pairs: &pairs, skip_recycle_bin: true, segmented: false, pool: &pool, servers: &[], drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 1, downloads: 1, disk, bin: BIN_AT_ONCE } };
                let (started, mut told) = (std::time::Instant::now(), 0);
                let (ok, failed, _) = run_plan(&run, rows, &mut |_, _| told += 1);
                assert_eq!((ok, failed), (folders + folders * files, 0));
                line += &format!("  {disk} at a time {:.2} s ({told} tellings)", started.elapsed().as_secs_f64());
            }
            println!("{line}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// How many files go at once follows the way they go, and a server keeps one connection
    /// for the panes.
    #[test]
    fn how_many_go_at_once_follows_the_way_and_the_server() {
        let disk = |p: &str| SyncLocation::Local(PathBuf::from(p));
        let drive = SyncLocation::Drive { email: "a@b".into(), shared_drive_id: None, shared_drive_name: None, path: Vec::new() };
        let on = |id: &str| SyncLocation::Server { server_id: id.into(), server_name: id.into(), path: Vec::new() };
        assert_eq!(Way::of(&disk("a"), &disk("b")), Way::Disk);
        assert_eq!((Way::of(&disk("a"), &drive), Way::of(&disk("a"), &on("s")), Way::of(&drive, &on("s"))), (Way::Up, Way::Up, Way::Up));
        assert_eq!((Way::of(&drive, &disk("a")), Way::of(&on("s"), &disk("a"))), (Way::Down, Way::Down));

        let server = |id: &str, connections| Server { id: id.into(), name: id.into(), protocol: openexplorer_remote::Protocol::Sftp, brand: None, host: "h".into(), port: 22, user: String::new(), root: "/".into(), key: None, host_key: None, cert: None, connections, implicit: false };
        let servers = [server("wide", 8), server("narrow", 2), server("single", 1)];
        let pairs = [
            FolderPair { id: 1, left: Some(disk("a")), right: Some(drive.clone()) },
            FolderPair { id: 2, left: Some(disk("a")), right: Some(on("wide")) },
            FolderPair { id: 3, left: Some(disk("a")), right: Some(on("narrow")) },
            FolderPair { id: 4, left: Some(disk("a")), right: Some(on("single")) },
        ];
        let (pool, drives, cancel, known) = (Pool::default(), HashMap::new(), AtomicBool::new(false), Known::default());
        let run = Run { pairs: &pairs, skip_recycle_bin: true, segmented: false, pool: &pool, servers: &servers, drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 5, downloads: 3, disk: 4, bin: BIN_AT_ONCE } };
        let rows = |pair_index: usize, n: usize| -> Vec<CompareRow> {
            (0..n).map(|i| CompareRow { id: i, pair_index, rel_path: format!("f{i}"), is_dir: false, left: None, right: None, action: SyncAction::CopyRight, enabled: true, status: RowStatus::Pending }).collect()
        };
        let workers = |way, rows: &[CompareRow]| run.workers(way, &rows.iter().collect::<Vec<_>>());
        assert_eq!((workers(Way::Up, &rows(0, 100)), workers(Way::Down, &rows(0, 100)), workers(Way::Disk, &rows(0, 100))), (5, 3, 4));
        assert_eq!(workers(Way::Up, &rows(0, 2)), 2, "no more than there are files");
        assert_eq!((workers(Way::Up, &rows(1, 100)), workers(Way::Up, &rows(2, 100)), workers(Way::Up, &rows(3, 100))), (5, 1, 1));
        // Rows of several servers together keep to the narrowest.
        let mixed: Vec<CompareRow> = rows(1, 50).into_iter().chain(rows(2, 50)).collect();
        assert_eq!(workers(Way::Up, &mixed), 1);
    }

    /// A tree is read whole whatever the number of readers, and the first error is the answer.
    #[test]
    fn a_tree_is_read_by_several_readers() {
        // Folder n holds a file and, while n < 400, folders 2n+1 and 2n+2.
        let read = |fail: Option<usize>| {
            move |folder: &Folder<usize>, items: &mut Vec<(String, ScannedItem)>, inside: &mut Vec<Folder<usize>>| {
                if fail == Some(folder.at) {
                    return Err(format!("folder {}", folder.at));
                }
                let meta = || SideMeta { id: String::new(), size: Some(folder.at as u64), modified: None, md5: None, drive_file: None };
                items.push((join_rel(&folder.rel, "file"), ScannedItem { is_dir: false, link: false, meta: meta() }));
                for n in [2 * folder.at + 1, 2 * folder.at + 2].into_iter().filter(|_| folder.at < 400) {
                    let rel = join_rel(&folder.rel, &n.to_string());
                    items.push((rel.clone(), ScannedItem { is_dir: true, link: false, meta: meta() }));
                    inside.push(Folder { at: n, rel, depth: folder.depth + 1 });
                }
                Ok(())
            }
        };
        let cancel = AtomicBool::new(false);
        let one = walk(0usize, 1, &cancel, read(None)).unwrap();
        // The 400 folders with folders inside make 800 more; each of the 801 holds a file.
        assert_eq!(one.len(), 800 + 801);
        assert_eq!(one["1/3/7/file"].meta.size, Some(7));
        for readers in [2, 8, 32] {
            let many = walk(0usize, readers, &cancel, read(None)).unwrap();
            assert!(many.keys().eq(one.keys()), "{readers} readers");
            assert_eq!(walk(0usize, readers, &cancel, read(Some(200))).err().as_deref(), Some("folder 200"));
        }
        // Nothing is read once cancelled.
        cancel.store(true, Ordering::Relaxed);
        assert!(walk(0usize, 4, &cancel, read(None)).unwrap().is_empty());
    }

    /// Two sides merge by path, whichever has each: only the left, only the right, or both. The
    /// rows list the left side's first (what a mirror copies), then what only the right has
    /// (what it deletes), as Air Explorer lists them; each part in path order.
    #[test]
    fn sides_merge_in_path_order() {
        let now = SystemTime::now();
        let file = || ScannedItem { is_dir: false, link: false, meta: SideMeta { id: String::new(), size: Some(1), modified: Some(now), md5: None, drive_file: None } };
        let side = |names: &[&str]| names.iter().map(|n| (n.to_string(), file())).collect::<BTreeMap<_, _>>();
        let (loc, cancel) = (SyncLocation::Local(PathBuf::from("x")), AtomicBool::new(false));
        let (rows, _) = compare_maps(3, &loc, &loc, side(&["a", "b/1", "d"]), side(&["b/1", "c", "e"]), (false, false), &SyncOptions::default(), now, &cancel, &|_, _| {});
        let got: Vec<_> = rows.iter().map(|r| (r.rel_path.as_str(), r.left.is_some(), r.right.is_some(), r.action)).collect();
        assert_eq!(
            got,
            [
                ("a", true, false, SyncAction::CopyRight),
                ("b/1", true, true, SyncAction::None),
                ("d", true, false, SyncAction::CopyRight),
                ("c", false, true, SyncAction::DeleteRight),
                ("e", false, true, SyncAction::DeleteRight),
            ]
        );
        assert!(rows.iter().all(|r| r.pair_index == 3));
    }

    /// What [`compare_maps`] is told of case for two sides compared with `opts`, as
    /// [`start_compare`] works it out.
    fn folds(left: &SyncLocation, right: &SyncLocation, opts: &SyncOptions) -> (bool, bool) {
        case_folds((ignores_case(left, &[]), ignores_case(right, &[])), &opts.effective_rules())
    }

    /// What a comparison by the rules of `mode` makes of two sides, each a list of paths with
    /// how many days ago each was changed: a path ending in `/` is a folder, in `@` a link to a
    /// folder. `ignores` says whether the left and the right side ignore case.
    fn by_case(mode: SyncMode, ignores: (bool, bool), left: &[(&str, u64)], right: &[(&str, u64)]) -> Vec<(String, SyncAction, RowStatus)> {
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let side = |items: &[(&str, u64)]| -> Scanned {
            items
                .iter()
                .map(|&(path, days)| {
                    let (path, is_dir, link) = match (path.strip_suffix('/'), path.strip_suffix('@')) {
                        (Some(dir), _) => (dir, true, false),
                        (_, Some(link)) => (link, true, true),
                        _ => (path, false, false),
                    };
                    let meta = SideMeta { id: path.into(), size: (!is_dir).then_some(1), modified: Some(now - Duration::from_secs(days * 86_400)), md5: None, drive_file: None };
                    (path.to_string(), ScannedItem { is_dir, link, meta })
                })
                .collect()
        };
        let loc = SyncLocation::Local(PathBuf::from("nowhere"));
        let opts = SyncOptions { mode, ..SyncOptions::default() };
        let folds = case_folds(ignores, &opts.effective_rules());
        let (rows, _) = compare_maps(0, &loc, &loc, side(left), side(right), folds, &opts, now, &AtomicBool::new(false), &|_, _| {});
        rows.into_iter().map(|r| (r.rel_path, r.action, r.status)).collect()
    }

    fn rows_of(expected: &[(&str, SyncAction, RowStatus)]) -> Vec<(String, SyncAction, RowStatus)> {
        expected.iter().map(|(path, action, status)| (path.to_string(), *action, status.clone())).collect()
    }

    /// Where a side ignores case, `Docs/a.txt` on one side and `docs/a.txt` on the other (or
    /// `Case.txt` and `case.txt`) are one file: one row, never a copy and a deletion of the same
    /// file, which lost it. The row is spelled as the side that tells case apart spells it, or
    /// as the right side when both ignore case. (A mirror onto a side that tells case apart
    /// pairs names as written: see the test after this one.)
    #[test]
    fn names_that_differ_only_in_case_are_one_item_where_a_side_ignores_case() {
        let left = [("Docs/", 1), ("Docs/a.txt", 1), ("Case.txt", 1)];
        let right = [("docs/", 1), ("docs/a.txt", 1), ("case.txt", 1)];
        let (none, idle) = (SyncAction::None, RowStatus::Idle);
        let as_left = rows_of(&[("Case.txt", none, idle.clone()), ("Docs", none, idle.clone()), ("Docs/a.txt", none, idle.clone())]);
        let as_right = rows_of(&[("case.txt", none, idle.clone()), ("docs", none, idle.clone()), ("docs/a.txt", none, idle.clone())]);
        assert_eq!(by_case(SyncMode::Mirror, (false, true), &left, &right), as_left);
        assert_eq!(by_case(SyncMode::Bidirectional, (true, false), &left, &right), as_right);
        assert_eq!(by_case(SyncMode::Mirror, (true, true), &left, &right), as_right);
    }

    /// Names pair by case only where the rules can write to or delete from a side that ignores
    /// it. A mirror from a side that ignores case onto one that doesn't is exact, as before: a
    /// name changed only in case on the left (`docs` to `Docs`) reaches the right.
    #[test]
    fn a_name_changed_only_in_case_reaches_a_side_that_tells_case_apart() {
        let left = [("Docs/", 1), ("Docs/a.txt", 1), ("Case.txt", 1)];
        let right = [("docs/", 1), ("docs/a.txt", 1), ("case.txt", 1)];
        let pending = RowStatus::Pending;
        let (copy, delete) = (SyncAction::CopyRight, SyncAction::DeleteRight);
        assert_eq!(
            by_case(SyncMode::Mirror, (true, false), &left, &right),
            rows_of(&[
                ("Case.txt", copy, pending.clone()),
                ("Docs", copy, pending.clone()),
                ("Docs/a.txt", copy, pending.clone()),
                ("case.txt", delete, pending.clone()),
                ("docs", delete, pending.clone()),
                ("docs/a.txt", delete, pending.clone()),
            ])
        );
        // Which rules write to which side.
        let rules = |mode: SyncMode| mode.preset_rules().unwrap();
        for mode in [SyncMode::Mirror, SyncMode::MirrorUpdate, SyncMode::Update] {
            assert_eq!(case_folds((true, false), &rules(mode)), (false, false), "{mode:?}");
            assert_eq!(case_folds((false, true), &rules(mode)), (false, true), "{mode:?}");
        }
        assert_eq!(case_folds((true, false), &rules(SyncMode::Bidirectional)), (true, false));
        let only = |left_only, right_only, left_newer, right_newer| SyncRules { left_only, right_only, left_newer, right_newer };
        let (none_l, none_r, none_n) = (LeftOnlyAction::DoNothing, RightOnlyAction::DoNothing, NewerAction::DoNothing);
        for (rules, left_written) in [
            (only(LeftOnlyAction::DeleteLeft, none_r, none_n, none_n), true),
            (only(none_l, RightOnlyAction::CopyToLeft, none_n, none_n), true),
            (only(none_l, none_r, NewerAction::CopyToLeft, none_n), true),
            (only(none_l, none_r, none_n, NewerAction::CopyToLeft), true),
            (only(none_l, RightOnlyAction::DeleteRight, NewerAction::CopyToRight, NewerAction::CopyToRight), false),
        ] {
            assert_eq!(case_folds((true, false), &rules), (left_written, false), "{rules:?}");
            assert_eq!(case_folds((false, true), &rules), (false, !left_written), "{rules:?}");
        }
    }

    /// A newer file on the right spelled otherwise is not replaced by an older one from the left
    /// where newer files on the right are kept (Espelhar e atualizar, Atualizar).
    #[test]
    fn a_newer_file_spelled_otherwise_is_kept() {
        let left = [("Docs/", 5), ("Docs/a.txt", 5), ("Case.txt", 5)];
        let right = [("docs/", 1), ("docs/a.txt", 1), ("case.txt", 1)];
        let (none, idle) = (SyncAction::None, RowStatus::Idle);
        let kept = rows_of(&[("Case.txt", none, idle.clone()), ("Docs", none, idle.clone()), ("Docs/a.txt", none, idle.clone())]);
        for mode in [SyncMode::MirrorUpdate, SyncMode::Update] {
            assert_eq!(by_case(mode, (false, true), &left, &right), kept, "{mode:?}");
        }
    }

    /// A link to a folder spelled otherwise than a folder on the other side covers that folder
    /// and all under it, whichever side the link is on: nothing is copied through it, and what
    /// is under the real folder is not deleted for missing from the link's side.
    #[test]
    fn a_link_spelled_otherwise_covers_its_twin() {
        let (none, filtered) = (SyncAction::None, RowStatus::Filtered);
        // On the right, where a copy into it would land in the folder it points to.
        let left = [("Docs/", 1), ("Docs/a.txt", 1)];
        let right = [("docs@", 1)];
        assert_eq!(by_case(SyncMode::Mirror, (true, true), &left, &right), rows_of(&[("docs", none, filtered.clone()), ("docs/a.txt", none, filtered.clone())]));
        assert_eq!(by_case(SyncMode::Mirror, (false, true), &left, &right), rows_of(&[("Docs", none, filtered.clone()), ("Docs/a.txt", none, filtered.clone())]));
        // On the left, where the right's real folder would be emptied.
        let left = [("Docs@", 1)];
        let right = [("docs/", 1), ("docs/real.txt", 1), ("docs/Sub/", 1), ("docs/Sub/too.txt", 1)];
        let all_left_alone = rows_of(&[("docs", none, filtered.clone()), ("docs/real.txt", none, filtered.clone()), ("docs/Sub", none, filtered.clone()), ("docs/Sub/too.txt", none, filtered.clone())]);
        assert_eq!(by_case(SyncMode::Mirror, (true, true), &left, &right), all_left_alone);
        assert_eq!(by_case(SyncMode::Bidirectional, (true, false), &left, &right), all_left_alone);
    }

    /// Both ways: each file of one name goes the way its dates say, once, and what one side has
    /// alone goes to the other into the folder of the same name, as that side spells it.
    #[test]
    fn both_ways_pair_names_that_differ_only_in_case() {
        let (none, idle, pending) = (SyncAction::None, RowStatus::Idle, RowStatus::Pending);
        let left = [("Docs/", 1), ("Docs/a.txt", 5), ("Docs/new.txt", 1), ("Case.txt", 1)];
        let right = [("docs/", 1), ("docs/a.txt", 1), ("docs/other.txt", 1), ("case.txt", 5)];
        assert_eq!(
            by_case(SyncMode::Bidirectional, (true, false), &left, &right),
            rows_of(&[
                ("case.txt", SyncAction::CopyRight, pending.clone()),
                ("docs", none, idle),
                ("docs/a.txt", SyncAction::CopyLeft, pending.clone()),
                ("docs/new.txt", SyncAction::CopyRight, pending.clone()),
                ("docs/other.txt", SyncAction::CopyLeft, pending.clone()),
            ])
        );
    }

    /// Two items of one name but for case on a side that tells case apart (`a.txt` and `A.txt`)
    /// are one on a side that ignores it, where either would take the other's place. A file
    /// spelled exactly as the other side's pairs with it and goes the way its dates say; the
    /// others are left alone. Folders are all left alone, with all under them.
    #[test]
    fn two_names_that_differ_only_in_case_on_one_side_are_left_alone() {
        let (none, idle, pending, filtered) = (SyncAction::None, RowStatus::Idle, RowStatus::Pending, RowStatus::Filtered);
        // From the side that tells case apart onto one that doesn't.
        let left = [("a.txt", 1), ("A.txt", 1), ("Dir/", 1), ("Dir/x.txt", 1), ("Dir/f.txt", 1), ("dir/", 1), ("dir/y.txt", 1), ("dir/f.txt", 1), ("b.txt", 1)];
        let right = [("a.txt", 5), ("b.txt", 1), ("dir/", 1), ("dir/f.txt", 5)];
        assert_eq!(
            by_case(SyncMode::Mirror, (false, true), &left, &right),
            rows_of(&[
                ("A.txt", none, filtered.clone()),
                ("a.txt", SyncAction::CopyRight, pending.clone()),
                ("b.txt", none, idle),
                ("Dir", none, filtered.clone()),
                ("dir", none, filtered.clone()),
                ("Dir/f.txt", none, filtered.clone()),
                ("dir/f.txt", none, filtered.clone()),
                ("Dir/x.txt", none, filtered.clone()),
                ("dir/y.txt", none, filtered.clone()),
                ("dir", none, filtered.clone()),
                ("dir/f.txt", none, filtered.clone()),
            ])
        );
        // No twin spelled as the other side's file, or no file there: all are left alone.
        let left = [("a.txt", 1), ("A.txt", 1)];
        let all_alone = rows_of(&[("A.txt", none, filtered.clone()), ("a.txt", none, filtered.clone()), ("A.TXT", none, filtered.clone())]);
        assert_eq!(by_case(SyncMode::Mirror, (false, true), &left, &[("A.TXT", 5)]), all_alone);
        assert_eq!(by_case(SyncMode::Mirror, (false, true), &left, &[]), rows_of(&[("A.txt", none, filtered.clone()), ("a.txt", none, filtered.clone())]));
        // Both ways with the twins on the right: the twin spelled as the left's file pairs.
        let right = [("a.txt", 1), ("A.txt", 1)];
        assert_eq!(
            by_case(SyncMode::Bidirectional, (true, false), &[("a.txt", 5)], &right),
            rows_of(&[("a.txt", SyncAction::CopyLeft, pending.clone()), ("A.txt", none, filtered.clone())])
        );
        // A mirror onto the side with the twins pairs names as written: the extra one goes.
        assert_eq!(
            by_case(SyncMode::Mirror, (true, false), &[("a.txt", 1)], &[("a.txt", 5), ("A.txt", 5)]),
            rows_of(&[("a.txt", SyncAction::CopyRight, pending.clone()), ("A.txt", SyncAction::DeleteRight, pending)])
        );
    }

    /// What only the side that ignores case has goes to the other side into its folders as that
    /// side spells them, down to what is in a folder made there: `Docs/Sub/new.txt` against
    /// `docs/sub` is `docs/sub/new.txt`, never a second `Docs` next to `docs`.
    #[test]
    fn what_one_side_alone_has_goes_into_the_folder_as_the_other_spells_it() {
        let (none, idle, pending) = (SyncAction::None, RowStatus::Idle, RowStatus::Pending);
        let left = [("Docs/", 1), ("Docs/Sub/", 1), ("Docs/Sub/new.txt", 1), ("Docs/New/", 1), ("Docs/New/deep.txt", 1)];
        let right = [("docs/", 1), ("docs/sub/", 1)];
        assert_eq!(
            by_case(SyncMode::Bidirectional, (true, false), &left, &right),
            rows_of(&[
                ("docs", none, idle.clone()),
                ("docs/New", SyncAction::CopyRight, pending.clone()),
                ("docs/New/deep.txt", SyncAction::CopyRight, pending.clone()),
                ("docs/sub", none, idle),
                ("docs/sub/new.txt", SyncAction::CopyRight, pending),
            ])
        );
    }

    /// Where both sides tell case apart (Linux and an SFTP server, Drive and Drive), names that
    /// differ in case are other items, as they always were.
    #[test]
    fn where_both_sides_tell_case_apart_names_pair_as_written() {
        let pending = RowStatus::Pending;
        let left = [("A.txt", 1), ("a.txt", 1), ("Docs/a.txt", 1), ("Case.txt", 1)];
        let right = [("docs/a.txt", 1), ("case.txt", 1)];
        assert_eq!(
            by_case(SyncMode::Mirror, (false, false), &left, &right),
            rows_of(&[
                ("A.txt", SyncAction::CopyRight, pending.clone()),
                ("Case.txt", SyncAction::CopyRight, pending.clone()),
                ("Docs/a.txt", SyncAction::CopyRight, pending.clone()),
                ("a.txt", SyncAction::CopyRight, pending.clone()),
                ("case.txt", SyncAction::DeleteRight, pending.clone()),
                ("docs/a.txt", SyncAction::DeleteRight, pending),
            ])
        );
    }

    /// On the disk of Windows, through the engine: a mirror from `Docs/a.txt` and `Case.txt`
    /// onto `docs/a.txt` and `case.txt` leaves the files there with the left's content, and one
    /// that keeps newer files on the right leaves the right's newer ones as they are.
    #[cfg(windows)]
    #[test]
    fn a_mirror_onto_names_spelled_otherwise_keeps_the_files() {
        /// Removes the folder when the test ends, failed or not.
        struct Removed(PathBuf);
        impl Drop for Removed {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let root = std::env::temp_dir().join(format!("oe-sync-case-{}", std::process::id()));
        let _removed = Removed(root.clone());
        let (left, right) = (root.join("left"), root.join("right"));
        let hour = Duration::from_secs(3600);
        for (mode, right_newer) in [(SyncMode::Mirror, false), (SyncMode::MirrorUpdate, true)] {
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(left.join("Docs")).unwrap();
            std::fs::create_dir_all(right.join("docs")).unwrap();
            let now = SystemTime::now();
            let (left_at, right_at) = if right_newer { (now - hour, now) } else { (now, now - hour) };
            for (path, body, at) in [("left/Docs/a.txt", "left", left_at), ("left/Case.txt", "left", left_at), ("right/docs/a.txt", "right", right_at), ("right/case.txt", "right", right_at)] {
                let path = local_join_rel(&root, path);
                std::fs::write(&path, body).unwrap();
                crate::ops::keep_date(&path, Some(at));
            }

            let (left_loc, right_loc) = (SyncLocation::Local(left.clone()), SyncLocation::Local(right.clone()));
            let (pool, drives, cancel) = (Pool::default(), HashMap::new(), AtomicBool::new(false));
            let opts = SyncOptions { mode, ..SyncOptions::default() };
            let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
            let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
            rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
            let planned: Vec<CompareRow> = rows.iter().filter(|r| r.enabled && r.action != SyncAction::None).cloned().collect();
            let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
            let known = Known::default();
            let run = Run { pairs: &pairs, skip_recycle_bin: true, segmented: false, pool: &pool, servers: &[], drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 1, downloads: 1, disk: 4, bin: BIN_AT_ONCE } };
            let (_, failed, _) = run_plan(&run, planned, &mut |_, _| {});
            assert_eq!(failed, 0, "{mode:?}");
            let expected = if right_newer { "right" } else { "left" };
            for path in ["docs/a.txt", "case.txt"] {
                let there = std::fs::read_to_string(local_join_rel(&right, path)).unwrap_or_else(|e| panic!("{mode:?}: {path}: {e}"));
                assert_eq!(there, expected, "{mode:?}: {path}");
            }
        }
    }

    /// What comparing two folders on the computer costs: 100,000 files of 1 KB a side in
    /// 1,000 folders, read and compared with no filter, with name filters, and by content.
    /// The tree is made once under the temp folder (`oe-sync-bench`) and kept for the next run.
    /// Run it with `cargo test --release -p openexplorer -- --ignored --nocapture compare_cost`.
    #[test]
    #[ignore = "benchmark"]
    fn compare_cost() {
        let root = std::env::temp_dir().join("oe-sync-bench");
        let (left, right) = (root.join("left"), root.join("right"));
        if !root.join("ready").exists() {
            let started = std::time::Instant::now();
            let body = [7u8; 1024];
            for side in [&left, &right] {
                for d in 0..1000 {
                    let dir = side.join(format!("pasta {:02}", d / 50)).join(format!("sub {d:04}"));
                    std::fs::create_dir_all(&dir).unwrap();
                    for f in 0..100 {
                        std::fs::write(dir.join(format!("arquivo {f:03}.bin")), body).unwrap();
                    }
                }
            }
            std::fs::write(root.join("ready"), b"").unwrap();
            println!("tree made in {:.1} s", started.elapsed().as_secs_f64());
        }
        let cancel = AtomicBool::new(false);
        let pool = Pool::default();
        let drives = HashMap::new();
        let (left_loc, right_loc) = (SyncLocation::Local(left), SyncLocation::Local(right));

        let plain = SyncOptions::default();
        let names = SyncFilter { exclude_patterns: "*.tmp\nthumbs.db\nnode_modules\n/cache/*.log".into(), ..SyncFilter::default() };
        let named = SyncOptions { filter: names, ..SyncOptions::default() };
        let hashed = SyncOptions { compare_hash: true, ..SyncOptions::default() };
        for (label, opts) in [("no filter", &plain), ("4 name filters", &named), ("by content", &hashed)] {
            let mut best = [f64::MAX; 3];
            let mut rows_n = 0;
            for _ in 0..3 {
                let t0 = std::time::Instant::now();
                let (lmap, rmap) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
                let t1 = std::time::Instant::now();
                let (rows, _) = compare_maps(0, &left_loc, &right_loc, lmap, rmap, folds(&left_loc, &right_loc, opts), opts, SystemTime::now(), &cancel, &|_, _| {});
                let t2 = std::time::Instant::now();
                rows_n = rows.len();
                let (read, compared) = ((t1 - t0).as_secs_f64(), (t2 - t1).as_secs_f64());
                if read + compared < best[2] {
                    best = [read, compared, read + compared];
                }
            }
            println!("{label}: {rows_n} rows, read {:.2} s, compare {:.2} s, total {:.2} s (best of 3)", best[0], best[1], best[2]);
        }
        // Reading one side after the other, as before the two were read at once.
        let mut best = f64::MAX;
        for _ in 0..3 {
            let (started, seen) = (std::time::Instant::now(), AtomicUsize::new(0));
            for loc in [&left_loc, &right_loc] {
                scan_location(loc, &plain.filter, true, &pool, &[], &drives, &cancel, &seen).unwrap();
            }
            best = best.min(started.elapsed().as_secs_f64());
        }
        println!("read, one side after the other: {best:.2} s (best of 3)");
        println!("a row takes {} bytes before its strings", std::mem::size_of::<CompareRow>());
    }

    #[test]
    fn custom_and_bidirectional_rules() {
        let mut opts = SyncOptions { mode: SyncMode::Bidirectional, ..Default::default() };
        let rules = opts.effective_rules();
        assert_eq!(rules.left_only, LeftOnlyAction::CopyToRight);
        assert_eq!(rules.right_only, RightOnlyAction::CopyToLeft);
        assert_eq!(rules.left_newer, NewerAction::CopyToRight);
        assert_eq!(rules.right_newer, NewerAction::CopyToLeft);

        opts.mode = SyncMode::Custom;
        opts.rules = SyncRules {
            left_only: LeftOnlyAction::DeleteLeft,
            right_only: RightOnlyAction::DoNothing,
            left_newer: NewerAction::DoNothing,
            right_newer: NewerAction::CopyToLeft,
        };
        assert_eq!(opts.effective_rules(), opts.rules);
    }
    /// A path typed or pasted in a pair's folder field becomes that side once taken (Enter, or
    /// leaving the field): quotes from Explorer's Copiar como caminho and all. One that isn't a
    /// folder stays in the field, marked, says why, and keeps Comparar from running; an
    /// emptied field empties the side, and one left as it was changes nothing.
    #[test]
    fn a_path_typed_in_a_folder_field_becomes_the_side() {
        let root = std::env::temp_dir().join("openexplorer-sync-typed");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Fotos")).unwrap();
        let mut s = crate::init();
        let pair = s.sync.pairs[0].id;
        let typed = |s: &mut State, side: Side, text: &str| {
            *side_edit(s, pair, side) = TextEdit::new(text);
            side_focus(s, pair, side, false);
        };
        typed(&mut s, Side::Left, &format!("\"{}\"", root.join("Fotos").display()));
        assert_eq!(s.sync.pairs[0].left, Some(SyncLocation::Local(root.join("Fotos"))));
        assert!(s.sync.side_edits.is_empty() && !side_invalid(&s, pair, Side::Left));
        // Not a folder: kept, marked, said; Comparar waits for it.
        let missing = root.join("Não existe");
        typed(&mut s, Side::Right, &missing.display().to_string());
        assert_eq!(s.sync.pairs[0].right, None);
        assert!(side_invalid(&s, pair, Side::Right));
        assert!(s.status.contains("Não existe"), "{}", s.status);
        s.sync.pairs[0].right = Some(SyncLocation::Local(root.clone()));
        start_compare(&mut s);
        assert_eq!(s.sync.phase, SyncPhase::Idle, "a typed path that isn't a folder is fixed first");
        assert!(side_invalid(&s, pair, Side::Right));
        // Left as it was: nothing changes; emptied: the side goes.
        typed(&mut s, Side::Right, &root.display().to_string());
        assert_eq!((s.sync.pairs[0].right.clone(), s.sync.side_edits.len()), (Some(SyncLocation::Local(root.clone())), 0));
        typed(&mut s, Side::Left, "  ");
        assert_eq!(s.sync.pairs[0].left, None);
        // A cloud's place is chosen with Procurar.
        typed(&mut s, Side::Left, "https://example.com/pasta");
        assert!(side_invalid(&s, pair, Side::Left) && s.status.contains("Procurar"), "{}", s.status);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The foot's figures: the items and the bytes to copy, and how much of each a run did.
    #[test]
    fn the_foot_counts_items_and_bytes_to_copy() {
        let now = SystemTime::now();
        let meta = |size| SideMeta { id: String::new(), size: Some(size), modified: Some(now), md5: None, drive_file: None };
        let row = |id, path: &str, action, left: Option<u64>, right: Option<u64>| CompareRow {
            id,
            pair_index: 0,
            rel_path: path.into(),
            is_dir: false,
            left: left.map(meta),
            right: right.map(meta),
            action,
            enabled: true,
            status: RowStatus::of(action),
        };
        let mut sync = SyncState::load();
        sync.set_rows(vec![
            row(0, "a", SyncAction::CopyRight, Some(100), None),
            row(1, "b", SyncAction::CopyLeft, None, Some(30)),
            row(2, "c", SyncAction::DeleteRight, None, Some(5000)),
            row(3, "d", SyncAction::None, Some(7), Some(7)),
        ]);
        let counts = sync.counts();
        assert_eq!((counts.planned(), counts.copy_bytes), (3, 130), "a deletion carries no bytes");
        sync.toggle(0);
        assert_eq!((sync.counts().planned(), sync.counts().copy_bytes), (2, 30));
        sync.toggle(0);
        sync.set_status(0, RowStatus::Running);
        sync.set_status(0, RowStatus::Done);
        sync.set_status(0, RowStatus::Done);
        sync.set_status(2, RowStatus::Done);
        assert_eq!(sync.bytes_done, 100, "each copy counts once, when it's done");
        // A row done switched off (or on again) is work left: the progress leaves it.
        sync.done_count = 2;
        sync.toggle(0);
        assert_eq!((sync.done_count, sync.bytes_done), (1, 0));
        sync.toggle(0);
        assert_eq!((sync.done_count, sync.bytes_done, sync.rows[0].status.clone()), (1, 0, RowStatus::Pending));
        sync.clear_rows();
        assert_eq!((sync.bytes_done, sync.counts().copy_bytes), (0, 0));
    }

    /// A tree of files on the left of a fresh pair, nothing on the right, compared with the rules
    /// a scheduled move uses (what only the left has goes right; nothing else), and run.
    fn moved_tree(name: &str, files: &[&str], moving: bool, before_run: impl FnOnce(&Path) -> Option<std::fs::File>) -> (PathBuf, RunEnd, Vec<CompareRow>) {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("oe-sync-{name}-{stamp}"));
        let (left, right) = (root.join("left"), root.join("right"));
        std::fs::create_dir_all(&right).unwrap();
        for rel in files {
            let path = local_join_rel(&left, rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, rel.as_bytes()).unwrap();
        }
        let pairs = [FolderPair { id: 1, left: Some(SyncLocation::Local(left.clone())), right: Some(SyncLocation::Local(right)) }];
        let rules = SyncRules { left_only: LeftOnlyAction::CopyToRight, right_only: RightOnlyAction::DoNothing, left_newer: NewerAction::DoNothing, right_newer: NewerAction::DoNothing };
        let options = SyncOptions { mode: SyncMode::Custom, rules, ..SyncOptions::default() };
        let (setup, cancel) = (local_setup(), AtomicBool::new(false));
        let rows = compare(&setup, &pairs, &options, &cancel, &|_| {}).unwrap().0;
        let held = before_run(&left);
        let end = run(&setup, &pairs, &rows, moving, &cancel, &mut |_, _| {});
        drop(held);
        (root, end, rows)
    }

    /// Every file and folder under `dir`, by path from it.
    fn tree_of(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut todo = vec![dir.to_path_buf()];
        while let Some(at) = todo.pop() {
            for e in std::fs::read_dir(&at).unwrap() {
                let path = e.unwrap().path();
                out.push(path.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"));
                if path.is_dir() {
                    todo.push(path);
                }
            }
        }
        out.sort();
        out
    }

    const MOVED_TREE: [&str; 4] = ["a.txt", "sub/b.txt", "sub/deep/c.txt", "other/d.txt"];

    /// A move takes every file to the right and then the folders they were in from the left,
    /// which is left there, empty.
    #[test]
    fn a_move_leaves_the_left_empty_and_the_right_full() {
        let (root, end, _) = moved_tree("move", &MOVED_TREE, true, |_| None);
        assert_eq!((end.ok, end.failed, end.move_failed, end.cancelled), (7, 0, 0, false), "4 files and 3 folders");
        assert_eq!(tree_of(&root.join("right")), ["a.txt", "other", "other/d.txt", "sub", "sub/b.txt", "sub/deep", "sub/deep/c.txt"]);
        assert_eq!(std::fs::read(root.join("right/sub/deep/c.txt")).unwrap(), b"sub/deep/c.txt");
        assert!(root.join("left").is_dir(), "the left side's own folder stays");
        assert_eq!(tree_of(&root.join("left")), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Without `moving`, the same run copies and deletes nothing.
    #[test]
    fn a_run_that_is_no_move_deletes_nothing() {
        let (root, end, _) = moved_tree("copy", &MOVED_TREE, false, |_| None);
        assert_eq!((end.ok, end.failed, end.move_failed), (7, 0, 0));
        assert_eq!(tree_of(&root.join("left")), tree_of(&root.join("right")));
        assert_eq!(tree_of(&root.join("left")).len(), 7);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A file a move fails to copy (locked by another program, so it can't be read) stays on the
    /// left, and so does its folder; the rest moves, and an emptied folder above it goes.
    #[cfg(windows)]
    #[test]
    fn a_move_keeps_the_file_it_failed_to_copy() {
        let files = ["sub/deep/locked.txt", "sub/deep/c.txt", "sub/b.txt", "other/d.txt"];
        let (root, end, rows) = moved_tree("move-locked", &files, true, |left| {
            let held = std::fs::File::options().read(true).write(true).open(left.join("sub/deep/locked.txt")).unwrap();
            held.lock().unwrap();
            Some(held)
        });
        assert_eq!((end.ok, end.failed, end.move_failed), (6, 1, 0), "3 files and 3 folders moved, 1 file not");
        let locked = rows.iter().find(|r| r.rel_path == "sub/deep/locked.txt").unwrap().id;
        assert!(end.rows.iter().any(|(id, status)| *id == locked && matches!(status, RowStatus::Failed(_))));
        assert_eq!(tree_of(&root.join("left")), ["sub", "sub/deep", "sub/deep/locked.txt"]);
        assert_eq!(std::fs::read(root.join("left/sub/deep/locked.txt")).unwrap(), b"sub/deep/locked.txt");
        assert_eq!(tree_of(&root.join("right")), ["other", "other/d.txt", "sub", "sub/b.txt", "sub/deep", "sub/deep/c.txt"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A [`Setup`] for folders of the computer alone, as a scheduled task would take it.
    fn local_setup() -> Setup {
        Setup {
            show_hidden: true,
            skip_recycle_bin: true,
            segmented: false,
            at_once: AtOnce { uploads: 1, downloads: 1, disk: DISK_AT_ONCE, bin: BIN_AT_ONCE },
            pool: Arc::default(),
            servers: Vec::new(),
            accounts: HashMap::new(),
            drives: HashMap::new(),
        }
    }

    /// A comparison and a run go on the thread that calls them, with what a [`Setup`] holds and
    /// no window: what a scheduled task does.
    #[test]
    fn a_comparison_and_a_run_go_on_the_calling_thread() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("oe-sync-headless-{stamp}"));
        let (left, right) = (root.join("left"), root.join("right"));
        std::fs::create_dir_all(left.join("sub")).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("a.txt"), b"a").unwrap();
        std::fs::write(left.join("sub/b.txt"), b"b").unwrap();
        std::fs::write(left.join("skip.ini"), b"x").unwrap();
        std::fs::write(right.join("extra.txt"), b"x").unwrap();
        // A pair with a side not set is passed over.
        let pairs = [
            FolderPair { id: 1, left: Some(SyncLocation::Local(left.clone())), right: None },
            FolderPair { id: 2, left: Some(SyncLocation::Local(left.clone())), right: Some(SyncLocation::Local(right.clone())) },
        ];
        let mut options = SyncOptions { mode: SyncMode::Update, ..SyncOptions::default() };
        options.filter.exclude_patterns = "*.ini".into();
        let (setup, cancel) = (local_setup(), AtomicBool::new(false));
        let said = RefCell::new(Vec::new());
        let rows = compare(&setup, &pairs, &options, &cancel, &|text| said.borrow_mut().push(text)).unwrap().0;
        assert!(!said.borrow().is_empty());
        let actions: Vec<(&str, SyncAction, usize, usize)> = rows.iter().map(|r| (r.rel_path.as_str(), r.action, r.pair_index, r.id)).collect();
        assert_eq!(
            actions,
            [("a.txt", SyncAction::CopyRight, 1, 0), ("skip.ini", SyncAction::None, 1, 1), ("sub", SyncAction::CopyRight, 1, 2), ("sub/b.txt", SyncAction::CopyRight, 1, 3), ("extra.txt", SyncAction::None, 1, 4)]
        );

        let mut told = 0;
        let end = run(&setup, &pairs, &rows, false, &cancel, &mut |changes, _| told += changes.len());
        assert_eq!((end.ok, end.failed, end.cancelled, end.undated, end.kept), (3, 0, false, 0, 0));
        let mut ended = end.rows.clone();
        ended.sort_by_key(|(id, _)| *id);
        assert_eq!(ended, [(0, RowStatus::Done), (2, RowStatus::Done), (3, RowStatus::Done)]);
        assert_eq!(told, 6, "each row started and ended");
        assert_eq!(std::fs::read(right.join("sub/b.txt")).unwrap(), b"b");
        assert!(!right.join("skip.ini").exists() && right.join("extra.txt").exists());
        // Nothing left to do, and nothing to run.
        let again = compare(&setup, &pairs, &options, &cancel, &|_| {}).unwrap().0;
        assert!(again.iter().all(|r| r.action == SyncAction::None));
        assert!(run(&setup, &pairs, &again, false, &cancel, &mut |_, _| {}).rows.is_empty());

        // Cancelled, a comparison is an error, never rows that say less than is there.
        cancel.store(true, Ordering::Relaxed);
        assert!(compare(&setup, &pairs, &options, &cancel, &|_| {}).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A side whose folder isn't there is an error, not a side with nothing in it, which a
    /// mirror would then empty the other side to match. A folder there with nothing in it is not.
    #[test]
    fn a_comparison_with_a_side_that_is_not_there_fails() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("oe-sync-missing-{stamp}"));
        let (left, right) = (root.join("left"), root.join("right"));
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(right.join("keep.txt"), b"x").unwrap();
        let pairs = [FolderPair { id: 1, left: Some(SyncLocation::Local(left.clone())), right: Some(SyncLocation::Local(right.clone())) }];
        let (setup, cancel) = (local_setup(), AtomicBool::new(false));
        let missing = compare(&setup, &pairs, &SyncOptions::default(), &cancel, &|_| {}).unwrap_err();
        assert!(missing.contains(&left.display().to_string()), "{missing}");

        std::fs::create_dir_all(&left).unwrap();
        let rows = compare(&setup, &pairs, &SyncOptions::default(), &cancel, &|_| {}).unwrap().0;
        assert_eq!(rows.iter().map(|r| (r.rel_path.as_str(), r.action)).collect::<Vec<_>>(), [("keep.txt", SyncAction::DeleteRight)]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A server that sends part of a file and then fails, or sends all of it.
    struct Halfway(bool);
    impl openexplorer_remote::Conn for Halfway {
        fn list(&mut self, _: &str) -> openexplorer_remote::Result<Vec<openexplorer_remote::Item>> {
            Err("no".into())
        }
        fn stat(&mut self, _: &str) -> openexplorer_remote::Result<Option<openexplorer_remote::Item>> {
            Err("no".into())
        }
        fn mkdir(&mut self, _: &str) -> openexplorer_remote::Result<()> {
            Err("no".into())
        }
        fn rename(&mut self, _: &str, _: &str) -> openexplorer_remote::Result<()> {
            Err("no".into())
        }
        fn remove_file(&mut self, _: &str) -> openexplorer_remote::Result<()> {
            Err("no".into())
        }
        fn remove_dir(&mut self, _: &str) -> openexplorer_remote::Result<()> {
            Err("no".into())
        }
        fn download(&mut self, _: &str, out: &mut dyn std::io::Write, _: openexplorer_remote::Progress) -> openexplorer_remote::Result<()> {
            out.write_all(b"the first half").map_err(|e| e.to_string())?;
            if self.0 { Ok(()) } else { Err("the connection dropped".into()) }
        }
        fn upload(&mut self, _: &str, _: &mut dyn std::io::Read, _: u64, _: openexplorer_remote::Progress) -> openexplorer_remote::Result<()> {
            Err("no".into())
        }
        fn home(&mut self) -> openexplorer_remote::Result<String> {
            Ok("/".into())
        }
        fn is_link(&mut self, _: &str) -> openexplorer_remote::Result<bool> {
            Ok(false)
        }
        fn alive(&mut self) -> bool {
            true
        }
    }

    /// A download from a server that fails half way leaves no file where it was going: the
    /// next comparison would find one there newer than the server's, and leave it so. Nor a
    /// part file. One that ends is there, with the server's date.
    #[test]
    fn a_failed_download_leaves_no_file() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("oe-sync-part-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        let (to, cancel, old) = (dir.join("file.bin"), AtomicBool::new(false), UNIX_EPOCH + Duration::from_secs(1_600_000_000));
        assert!(write_local(&to, Some(old), |f| openexplorer_remote::Conn::download(&mut Halfway(false), "/file.bin", f, &mut |_| !cancel.load(Ordering::Relaxed))).is_err());
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(left.is_empty(), "left behind: {left:?}");

        write_local(&to, Some(old), |f| openexplorer_remote::Conn::download(&mut Halfway(true), "/file.bin", f, &mut |_| !cancel.load(Ordering::Relaxed))).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"the first half");
        assert_eq!(std::fs::metadata(&to).unwrap().modified().unwrap(), old);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A copy between folders of the computer that replaces a file and fails half way (the file
    /// copied is locked by another program, so reading it fails) leaves the file it was to
    /// replace as it was, and no part file. Locks on Windows are kept to; elsewhere no copy
    /// minds them.
    #[cfg(windows)]
    #[test]
    fn a_failed_replacement_keeps_the_old_file() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("oe-sync-replace-{stamp}"));
        let (left, right) = (root.join("left"), root.join("right"));
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("a.txt"), vec![7u8; 1 << 20]).unwrap();
        std::fs::write(right.join("a.txt"), b"old").unwrap();
        let held = std::fs::File::options().read(true).write(true).open(left.join("a.txt")).unwrap();
        held.lock().unwrap();
        let (pool, drives, cancel) = (Pool::default(), HashMap::new(), AtomicBool::new(false));
        let (left_loc, right_loc) = (SyncLocation::Local(left.clone()), SyncLocation::Local(right.clone()));
        let meta = SideMeta { id: String::new(), size: Some(3), modified: None, md5: None, drive_file: None };
        let copied = copy_item(&left_loc, &right_loc, "a.txt", false, Some(&meta), Some(&meta), false, &pool, &[], &drives, &cancel, &Known::default());
        drop(held);
        assert!(copied.is_err());
        assert_eq!(std::fs::read(right.join("a.txt")).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(&right).unwrap().count(), 1, "a part file is left");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A copy between folders of the computer that replaces a file goes through a part file:
    /// one that can't then be named as the file (a folder by that name took the file's place
    /// since the comparison) fails, and leaves no part file behind.
    #[test]
    fn a_failed_copy_between_folders_leaves_no_part_file() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("oe-sync-blocked-{stamp}"));
        let (left, right) = (root.join("left"), root.join("right"));
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(right.join("a.txt")).unwrap();
        std::fs::write(left.join("a.txt"), b"a").unwrap();
        let (pool, drives, cancel) = (Pool::default(), HashMap::new(), AtomicBool::new(false));
        let (left_loc, right_loc) = (SyncLocation::Local(left.clone()), SyncLocation::Local(right.clone()));
        let meta = SideMeta { id: String::new(), size: Some(1), modified: None, md5: None, drive_file: None };
        let copied = copy_item(&left_loc, &right_loc, "a.txt", false, Some(&meta), Some(&meta), false, &pool, &[], &drives, &cancel, &Known::default());
        assert!(copied.is_err());
        assert!(right.join("a.txt").is_dir());
        let there: Vec<_> = std::fs::read_dir(&right).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(there, ["a.txt"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
