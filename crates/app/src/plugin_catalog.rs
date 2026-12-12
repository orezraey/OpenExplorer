//! Optional remote community plugin catalog and SHA-256-verified on-demand installer.
//!
//! No community plugin ships inside the Open Explorer executable or installer: users browse the
//! catalog in **Options › Plugins** and download individual plugins straight into their local
//! `plugins/` folder with size caps, path/URL confinement, and SHA-256 verification.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use openexplorer_i18n::{t, tr};
use rune::TextEdit;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::State;

/// Default HTTPS catalog endpoint serving available optional plugins.
pub const DEFAULT_CATALOG_URL: &str =
    "https://raw.githubusercontent.com/orezraey/OpenExplorer/main/plugins/catalog.json";

const MAX_CATALOG_BYTES: usize = 1024 * 1024;
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_PLUGIN_TOTAL_BYTES: usize = 2 * 1024 * 1024;
const MAX_FILES_PER_PLUGIN: usize = 32;

static STAGING_NONCE: AtomicU64 = AtomicU64::new(1);

/// Active sub-tab inside Opções › Plugins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubTab {
    #[default]
    Installed,
    Catalog,
}

/// Filter dropdown inside Opções › Plugins › Catálogo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CatalogFilter {
    #[default]
    All,
    Official,
    Community,
    Views,
    Actions,
}

impl CatalogFilter {
    pub const ALL: [CatalogFilter; 5] = [
        CatalogFilter::All,
        CatalogFilter::Official,
        CatalogFilter::Community,
        CatalogFilter::Views,
        CatalogFilter::Actions,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CatalogFilter::All => t!("plugins.filter_all"),
            CatalogFilter::Official => t!("plugins.filter_official"),
            CatalogFilter::Community => t!("plugins.filter_community"),
            CatalogFilter::Views => t!("plugins.filter_views"),
            CatalogFilter::Actions => t!("plugins.filter_actions"),
        }
    }
}

/// Primary capability category of a catalog plugin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginKind {
    View,
    Action,
    #[default]
    #[serde(other)]
    Other,
}

impl PluginKind {
    pub fn label(self) -> Option<&'static str> {
        match self {
            PluginKind::View => Some(t!("plugins.kind_view")),
            PluginKind::Action => Some(t!("plugins.kind_action")),
            PluginKind::Other => None,
        }
    }
}

/// One downloadable file belonging to a catalog plugin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogFile {
    pub path: String,
    pub url: String,
    pub sha256: String,
}

/// One plugin entry advertised in `catalog.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogPlugin {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub official: bool,
    #[serde(default)]
    pub kind: PluginKind,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub descriptions: HashMap<String, String>,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub permissions: crate::plugins::PluginPermissions,
    #[serde(default)]
    pub files: Vec<CatalogFile>,
}

impl CatalogPlugin {
    /// Description in the active UI locale when present, otherwise the English catalog text.
    pub fn localized_description(&self) -> &str {
        let loc = openexplorer_i18n::locale().id();
        self.descriptions
            .get(loc)
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.description)
    }

    pub fn matches_filter(&self, filter: CatalogFilter) -> bool {
        match filter {
            CatalogFilter::All => true,
            CatalogFilter::Official => self.official,
            CatalogFilter::Community => !self.official,
            CatalogFilter::Views => self.kind == PluginKind::View,
            CatalogFilter::Actions => self.kind == PluginKind::Action,
        }
    }
}

/// Parsed remote plugin catalog (`schema == 1`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    pub schema: u32,
    #[serde(default)]
    pub site_url: Option<String>,
    #[serde(default)]
    pub plugins: Vec<CatalogPlugin>,
}

/// Fetch lifecycle state for the remote catalog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CatalogState {
    #[default]
    Idle,
    Loading,
    Ready(Catalog),
    Failed(String),
}

/// Persisted-for-session catalog cache and in-flight installs kept on `State`.
#[derive(Default)]
pub struct CatalogStore {
    pub state: CatalogState,
    pub fetch_seq: u64,
    pub installing: HashSet<String>,
    pub last_install_error: Option<(String, String)>,
}

/// What clicking Save / Allow & Install in [`PermissionsDialog`] applies to.
#[derive(Clone, Debug)]
pub enum PermissionsTarget {
    Installed { id: String },
    CatalogInstall { entry: Box<CatalogPlugin> },
}

/// Opção C modal state for reviewing and toggling individual plugin permissions.
#[derive(Clone, Debug)]
pub struct PermissionsDialog {
    pub target: PermissionsTarget,
    pub name: String,
    pub declared: crate::plugins::PluginPermissions,
    pub draft: crate::plugins::PluginPermissions,
    pub initially_pending: crate::plugins::PluginPermissions,
}

impl PermissionsDialog {
    pub fn for_installed(
        id: String,
        name: String,
        declared: crate::plugins::PluginPermissions,
        granted: crate::plugins::PluginPermissions,
    ) -> Self {
        let declared = declared.normalized();
        let granted = declared.effective_against(&granted.normalized());
        let initially_pending = declared.pending_against(&granted);
        Self {
            target: PermissionsTarget::Installed { id },
            name,
            declared,
            draft: granted,
            initially_pending,
        }
    }

    pub fn for_catalog(
        entry: CatalogPlugin,
        installed: bool,
        existing_declared: crate::plugins::PluginPermissions,
        existing_granted: crate::plugins::PluginPermissions,
    ) -> Self {
        let declared = entry.permissions.normalized();
        let granted = declared.effective_against(&existing_granted.normalized());
        let initially_pending = declared.pending_against(&granted);
        // On fresh install, pre-select requested permissions; on update, only pre-select
        // newly added permissions so capabilities the user previously revoked stay off.
        let to_preselect = if installed {
            declared.pending_against(&existing_declared.normalized())
        } else {
            initially_pending.clone()
        };
        let mut draft = granted;
        if to_preselect.read_files {
            draft.read_files = true;
        }
        if to_preselect.open_files {
            draft.open_files = true;
        }
        for host in &to_preselect.network {
            if !draft.is_network_allowed(host) {
                draft.network.push(host.clone());
            }
        }
        draft = declared.effective_against(&draft.normalized());
        Self {
            name: entry.name.clone(),
            target: PermissionsTarget::CatalogInstall { entry: Box::new(entry) },
            declared,
            draft,
            initially_pending,
        }
    }

    pub fn is_install(&self) -> bool {
        matches!(self.target, PermissionsTarget::CatalogInstall { .. })
    }
}

/// Modal state for editing one installed plugin's declared settings in Opções › Plugins.
pub struct SettingsDialog {
    pub plugin_id: String,
    pub name: String,
    pub defs: Vec<crate::plugins::PluginSettingDef>,
    pub edits: Vec<TextEdit>,
    pub revealed: Vec<bool>,
    pub error: Option<String>,
}

impl SettingsDialog {
    pub fn open(
        plugin_id: String,
        name: String,
        defs: Vec<crate::plugins::PluginSettingDef>,
        values: &std::collections::BTreeMap<String, String>,
    ) -> Self {
        let edits = defs
            .iter()
            .map(|d| {
                let ed = TextEdit::new(values.get(&d.id).map(String::as_str).unwrap_or(""));
                if d.secret { ed.secure() } else { ed }
            })
            .collect();
        let revealed = vec![false; defs.len()];
        Self {
            plugin_id,
            name,
            defs,
            edits,
            revealed,
            error: None,
        }
    }
}

/// Ephemeral UI state of the Opções › Plugins page kept on `OptionsView`.
pub struct Page {
    pub subtab: SubTab,
    pub search: TextEdit,
    pub filter: CatalogFilter,
    pub confirm_remove: Option<String>,
    pub perm_dialog: Option<PermissionsDialog>,
    pub settings_dialog: Option<SettingsDialog>,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            subtab: SubTab::Installed,
            search: TextEdit::new(""),
            filter: CatalogFilter::All,
            confirm_remove: None,
            perm_dialog: None,
            settings_dialog: None,
        }
    }
}

/// Background answers delivered through `Msg::PluginCatalog`.
pub enum Answer {
    Fetched {
        seq: u64,
        result: Result<Catalog, String>,
    },
    Installed {
        id: String,
        name: String,
        version: String,
        description: String,
        permissions: crate::plugins::PluginPermissions,
        approved: Option<crate::plugins::PluginPermissions>,
        result: Result<(), String>,
    },
}

/// Catalog URL override for testing/mirroring, defaulting to [`DEFAULT_CATALOG_URL`].
pub fn catalog_url() -> String {
    std::env::var("OPENEXPLORER_PLUGIN_CATALOG")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_CATALOG_URL.to_string())
}

pub(crate) fn is_windows_reserved(stem_or_name: &str) -> bool {
    let base = stem_or_name.split('.').next().unwrap_or(stem_or_name);
    matches!(
        base.to_ascii_lowercase().as_str(),
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
}

/// Validates a folder-safe plugin id (`[a-z0-9][a-z0-9_-]{0,47}`, no reserved names).
pub fn is_safe_plugin_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 48 {
        return false;
    }
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return false;
    }
    if !bytes
        .iter()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
    {
        return false;
    }
    !is_windows_reserved(id)
}

/// Validates a relative asset path inside `<plugins_dir>/<id>/`.
pub fn is_safe_rel_path(rel: &str) -> bool {
    if rel.is_empty()
        || rel.len() > 128
        || rel.starts_with('/')
        || rel.starts_with('\\')
        || rel.contains('\\')
        || rel.contains(':')
        || rel.chars().any(|c| c.is_control())
    {
        return false;
    }
    let mut count = 0usize;
    for seg in rel.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.ends_with(' ')
            || seg.ends_with('.')
            || is_windows_reserved(seg)
        {
            return false;
        }
        count += 1;
    }
    count > 0
}

/// Accepts HTTPS URLs only (plus localhost HTTP in unit tests), rejecting whitespace, `@` userinfo, and empty hosts.
pub fn is_allowed_url(url: &str) -> bool {
    if url.is_empty() || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let rest = if let Some(r) = url.strip_prefix("https://") {
        r
    } else {
        #[cfg(test)]
        if let Some(r) = url
            .strip_prefix("http://127.0.0.1:")
            .or_else(|| url.strip_prefix("http://[::1]:"))
        {
            return !r.is_empty();
        }
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    if authority.starts_with('[') {
        authority.contains(']')
    } else {
        let host = authority.split(':').next().unwrap_or("");
        !host.is_empty()
    }
}

fn is_valid_sha256(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Validates one catalog plugin entry before offering or installing it.
pub(crate) fn validate_plugin_entry(entry: &CatalogPlugin) -> Result<(), String> {
    if !is_safe_plugin_id(&entry.id) {
        return Err(t!("plugins.err_invalid_id").into());
    }
    if entry.name.trim().is_empty()
        || entry.version.trim().is_empty()
        || entry.files.is_empty()
        || entry.files.len() > MAX_FILES_PER_PLUGIN
    {
        return Err(t!("plugins.err_invalid_entry").into());
    }
    let mut seen_paths = HashSet::new();
    let mut has_init = false;
    for f in &entry.files {
        if !is_safe_rel_path(&f.path)
            || !seen_paths.insert(f.path.to_ascii_lowercase())
            || !is_allowed_url(&f.url)
            || !is_valid_sha256(&f.sha256)
        {
            return Err(t!("plugins.err_invalid_entry").into());
        }
        if f.path == "init.js" {
            has_init = true;
        }
    }
    if !has_init {
        return Err(t!("plugins.err_missing_init").into());
    }
    if entry.permissions.network.len() > 16
        || entry
            .permissions
            .network
            .iter()
            .any(|h| !crate::plugins::is_safe_network_host(&h.trim().to_ascii_lowercase()))
    {
        return Err(t!("plugins.err_invalid_entry").into());
    }
    Ok(())
}

/// Parses and validates a catalog JSON payload, discarding invalid/duplicate plugin rows safely.
pub fn parse_catalog(bytes: &[u8]) -> Result<Catalog, String> {
    let mut cat: Catalog = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if cat.schema != 1 {
        return Err(tr!("plugins.err_schema", version = cat.schema.to_string()));
    }
    cat.site_url = cat
        .site_url
        .filter(|u| u.starts_with("https://") && is_allowed_url(u));
    let mut seen_ids = HashSet::new();
    cat.plugins
        .retain(|entry| validate_plugin_entry(entry).is_ok() && seen_ids.insert(entry.id.clone()));
    for entry in &mut cat.plugins {
        entry.permissions = entry.permissions.normalized();
    }
    Ok(cat)
}

fn http_agent() -> ureq::Agent {
    let builder = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .max_redirects(5);
    #[cfg(not(test))]
    let builder = builder.https_only(true);
    builder.build().into()
}

fn read_bounded(agent: &ureq::Agent, url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut resp = agent
        .get(url)
        .header("User-Agent", &format!("OpenExplorer/{}", crate::updater::VERSION))
        .call()
        .map_err(|e| e.to_string())?;
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(max_bytes as u64 + 1)
        .read_to_vec()
        .map_err(|e| e.to_string())?;
    if bytes.len() > max_bytes {
        return Err(t!("plugins.err_download_too_large").into());
    }
    Ok(bytes)
}

/// Downloads and validates a remote `catalog.json` synchronously (call off UI thread).
pub fn fetch_from_url(url: &str) -> Result<Catalog, String> {
    if !is_allowed_url(url) {
        return Err(t!("plugins.err_bad_catalog_url").into());
    }
    let agent = http_agent();
    let bytes = read_bounded(&agent, url, MAX_CATALOG_BYTES)?;
    parse_catalog(&bytes)
}

struct StagingCleanup(Option<PathBuf>);

impl Drop for StagingCleanup {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Downloads all files for `entry`, checks SHA-256 digests, stages atomically, and installs
/// under `<plugins_dir>/<entry.id>/`.
pub fn install_to_dir(entry: &CatalogPlugin, plugins_dir: &Path) -> Result<(), String> {
    validate_plugin_entry(entry)?;
    if let Ok(meta) = std::fs::symlink_metadata(plugins_dir)
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        return Err(t!("plugins.err_dir_not_dir").into());
    }
    std::fs::create_dir_all(plugins_dir).map_err(|e| e.to_string())?;

    let target = plugins_dir.join(&entry.id);
    if let Ok(meta) = std::fs::symlink_metadata(&target)
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        return Err(t!("plugins.err_over_symlink").into());
    }

    let pid = std::process::id();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let nonce = STAGING_NONCE.fetch_add(1, Ordering::Relaxed);
    let staging = plugins_dir.join(format!(".install-{}-{pid}-{ts}-{nonce}", entry.id));
    let mut guard = StagingCleanup(Some(staging.clone()));
    std::fs::create_dir(&staging).map_err(|e| e.to_string())?;

    let agent = http_agent();
    let mut total_bytes: usize = 0;
    use std::io::Write as _;
    for file in &entry.files {
        let bytes = read_bounded(&agent, &file.url, MAX_FILE_BYTES)?;
        total_bytes = total_bytes
            .checked_add(bytes.len())
            .ok_or_else(|| t!("plugins.err_total_too_large").to_string())?;
        if total_bytes > MAX_PLUGIN_TOTAL_BYTES {
            return Err(t!("plugins.err_total_too_large").into());
        }
        let actual_sha = hex::encode(Sha256::digest(&bytes));
        if !actual_sha.eq_ignore_ascii_case(&file.sha256) {
            return Err(tr!("plugins.err_integrity", path = file.path.as_str()));
        }
        let mut dest = staging.clone();
        for seg in file.path.split('/') {
            dest.push(seg);
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .map_err(|e| e.to_string())?;
        f.write_all(&bytes).map_err(|e| e.to_string())?;
    }

    if entry.size_bytes > 0 && total_bytes as u64 != entry.size_bytes {
        return Err(tr!("plugins.err_size_mismatch", name = entry.name.as_str()));
    }

    if !staging.join("init.js").is_file() {
        return Err(t!("plugins.err_missing_init").into());
    }

    let backup = plugins_dir.join(format!(".backup-{}-{pid}-{ts}-{nonce}", entry.id));
    let had_existing = match std::fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(t!("plugins.err_over_symlink").into());
            }
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.to_string()),
    };
    if had_existing {
        std::fs::rename(&target, &backup).map_err(|e| e.to_string())?;
    }
    if let Err(err) = std::fs::rename(&staging, &target) {
        if had_existing {
            let _ = std::fs::rename(&backup, &target);
        }
        return Err(err.to_string());
    }
    guard.0 = None;
    if had_existing {
        let _ = std::fs::remove_dir_all(&backup);
    }
    Ok(())
}

struct WorkerGuard<F: FnOnce() -> Answer> {
    out: Option<std::sync::mpsc::Sender<crate::Msg>>,
    wake: Option<rune::Waker>,
    fallback: Option<F>,
}

impl<F: FnOnce() -> Answer> WorkerGuard<F> {
    fn finish(&mut self, answer: Answer) {
        self.fallback = None;
        if let Some(out) = self.out.take() {
            let _ = out.send(crate::Msg::PluginCatalog(answer));
        }
        if let Some(w) = &self.wake {
            w();
        }
    }
}

impl<F: FnOnce() -> Answer> Drop for WorkerGuard<F> {
    fn drop(&mut self) {
        if let (Some(out), Some(make)) = (self.out.take(), self.fallback.take()) {
            let _ = out.send(crate::Msg::PluginCatalog(make()));
            if let Some(w) = &self.wake {
                w();
            }
        }
    }
}

/// Triggers an asynchronous fetch of the remote plugin catalog if idle (or when `force` is true).
pub fn fetch(s: &mut State, force: bool) {
    if !force && matches!(s.plugin_catalog.state, CatalogState::Loading | CatalogState::Ready(_)) {
        return;
    }
    if force {
        s.plugin_catalog.last_install_error = None;
    }
    s.plugin_catalog.fetch_seq = s.plugin_catalog.fetch_seq.wrapping_add(1);
    let seq = s.plugin_catalog.fetch_seq;
    s.plugin_catalog.state = CatalogState::Loading;
    let url = catalog_url();
    let mut guard = WorkerGuard {
        out: Some(s.outbox.clone()),
        wake: s.waker.clone(),
        fallback: Some(move || Answer::Fetched {
            seq,
            result: Err(t!("plugins.err_bad_catalog_url").into()),
        }),
    };
    std::thread::spawn(move || {
        let result = fetch_from_url(&url);
        guard.finish(Answer::Fetched { seq, result });
    });
}

/// Triggers an asynchronous verified download and installation of `entry`.
pub fn install(
    s: &mut State,
    entry: CatalogPlugin,
    approved: Option<crate::plugins::PluginPermissions>,
) {
    if !s.plugin_catalog.installing.insert(entry.id.clone()) {
        return;
    }
    s.plugin_catalog.last_install_error = None;
    let plugins_dir = s.plugins.dir();
    let id = entry.id.clone();
    let name = entry.name.clone();
    let version = entry.version.clone();
    let description = entry.localized_description().to_string();
    let permissions = entry.permissions.normalized();
    let approved_norm = approved.map(|p| permissions.effective_against(&p.normalized()));
    let fb_id = id.clone();
    let fb_name = name.clone();
    let fb_ver = version.clone();
    let fb_desc = description.clone();
    let fb_perms = permissions.clone();
    let mut guard = WorkerGuard {
        out: Some(s.outbox.clone()),
        wake: s.waker.clone(),
        fallback: Some(move || Answer::Installed {
            id: fb_id,
            name: fb_name,
            version: fb_ver,
            description: fb_desc,
            permissions: fb_perms,
            approved: None,
            result: Err(t!("plugins.err_invalid_entry").into()),
        }),
    };
    std::thread::spawn(move || {
        let result = install_to_dir(&entry, &plugins_dir);
        guard.finish(Answer::Installed {
            id,
            name,
            version,
            description,
            permissions,
            approved: approved_norm,
            result,
        });
    });
}

/// Applies background catalog fetch or plugin install answers to `State`.
pub fn arrived(s: &mut State, answer: Answer) {
    match answer {
        Answer::Fetched { seq, result } => {
            if seq != s.plugin_catalog.fetch_seq {
                return;
            }
            s.plugin_catalog.state = match result {
                Ok(cat) => CatalogState::Ready(cat),
                Err(err) => CatalogState::Failed(err),
            };
            if let Some(crate::actions::Dialog::Options(opt)) = &mut s.dialog
                && opt.plugins.perm_dialog.as_ref().is_some_and(PermissionsDialog::is_install)
            {
                opt.plugins.perm_dialog = None;
            }
        }
        Answer::Installed {
            id,
            name,
            version,
            description,
            permissions,
            approved,
            result,
        } => {
            s.plugin_catalog.installing.remove(&id);
            match result {
                Ok(()) => {
                    s.plugin_catalog.last_install_error = None;
                    let snap = s.plugins.view_snapshot();
                    s.plugins.finish_catalog_install(&id, &name, &version, &description, permissions, approved);
                    s.plugins.reconcile_views(Some(&snap), &mut s.panes, &mut s.tabs);
                    if let Some(crate::actions::Dialog::Options(opt)) = &mut s.dialog {
                        if opt.plugins.confirm_remove.as_deref() == Some(id.as_str()) {
                            opt.plugins.confirm_remove = None;
                        }
                        if let Some(pd) = &opt.plugins.perm_dialog {
                            let clear = match &pd.target {
                                PermissionsTarget::Installed { id: tid } => {
                                    tid == &id || s.plugins.iter().all(|p| p.id != *tid)
                                }
                                PermissionsTarget::CatalogInstall { entry } => entry.id == id,
                            };
                            if clear {
                                opt.plugins.perm_dialog = None;
                            }
                        }
                        if let Some(sd) = &opt.plugins.settings_dialog
                            && (sd.plugin_id == id || s.plugins.iter().all(|p| p.id != sd.plugin_id))
                        {
                            opt.plugins.settings_dialog = None;
                        }
                    }
                    crate::sync_plugin_roots(s);
                    s.status = tr!("plugins.installed_notice", name = name);
                }
                Err(err) => {
                    s.plugin_catalog.last_install_error = Some((name, err.clone()));
                    crate::fail(s, err);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::UNIX_EPOCH;

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "oe-plugin-cat-test-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn repo_catalog_json_is_valid_and_matches_sample_plugins_sha256() {
        let repo_plugins = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        let raw = std::fs::read(repo_plugins.join("catalog.json")).expect("read repo catalog.json");
        let parsed = parse_catalog(&raw).expect("parse repo catalog.json");
        let raw_val: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        let declared_len = raw_val["plugins"].as_array().unwrap().len();
        assert_eq!(parsed.plugins.len(), declared_len, "every catalog entry in repo catalog.json must be valid");
        assert!(parsed.site_url.is_some());

        for entry in &parsed.plugins {
            let mut total = 0u64;
            for f in &entry.files {
                let mut disk_path = repo_plugins.join(&entry.id);
                for seg in f.path.split('/') {
                    disk_path.push(seg);
                }
                let raw_file = std::fs::read(&disk_path).unwrap_or_else(|e| panic!("missing {disk_path:?}: {e}"));
                // Normalize CRLF -> LF to match raw.githubusercontent.com bytes.
                let lf_bytes: Vec<u8> = raw_file.into_iter().filter(|&b| b != b'\r').collect();
                total += lf_bytes.len() as u64;
                let actual = hex::encode(Sha256::digest(&lf_bytes));
                assert_eq!(actual, f.sha256, "sha256 mismatch for {}/{}", entry.id, f.path);
            }
            assert_eq!(entry.size_bytes, total, "size_bytes mismatch for {}", entry.id);
        }
    }

    #[test]
    fn catalog_rejects_unsafe_ids_paths_urls_and_bad_sha256() {
        assert!(is_safe_plugin_id("games"));
        assert!(is_safe_plugin_id("comic-reader_2"));
        for bad_id in ["", "Games", "../evil", "con", "COM1", "a/b", &"x".repeat(49)] {
            assert!(!is_safe_plugin_id(bad_id), "should reject plugin id: {bad_id:?}");
        }

        assert!(is_safe_rel_path("init.js"));
        assert!(is_safe_rel_path("lib/helper.js"));
        for bad_rel in ["", "../init.js", "/init.js", r"a\b.js", "con.js", "./init.js", "a:b", "init.js ", "init.js."] {
            assert!(!is_safe_rel_path(bad_rel), "should reject rel path: {bad_rel:?}");
        }

        assert!(is_allowed_url("https://example.com/plugins/init.js"));
        assert!(!is_allowed_url("http://evil.com/init.js"));
        assert!(!is_allowed_url("file:///etc/passwd"));
        assert!(!is_allowed_url("https://evil.com/\ninit.js"));
        assert!(!is_allowed_url("https://"));
        assert!(!is_allowed_url("https://user:pass@evil.com/init.js"));
        assert!(!is_allowed_url("https://evil.com/init.js?q=with space"));

        let valid = CatalogPlugin {
            id: "good".into(),
            name: "Good".into(),
            version: "1.0".into(),
            author: "Test".into(),
            official: false,
            kind: PluginKind::View,
            description: "Desc".into(),
            descriptions: HashMap::new(),
            size_bytes: 10,
            permissions: Default::default(),
            files: vec![CatalogFile {
                path: "init.js".into(),
                url: "https://example.com/init.js".into(),
                sha256: "a".repeat(64),
            }],
        };
        assert!(validate_plugin_entry(&valid).is_ok());

        let mut no_init = valid.clone();
        no_init.files[0].path = "other.js".into();
        assert!(validate_plugin_entry(&no_init).is_err());

        let mut bad_sha = valid.clone();
        bad_sha.files[0].sha256 = "short".into();
        assert!(validate_plugin_entry(&bad_sha).is_err());

        let mut dup = valid.clone();
        dup.files.push(CatalogFile {
            path: "Init.js".into(),
            ..valid.files[0].clone()
        });
        assert!(validate_plugin_entry(&dup).is_err());

        // parse_catalog rejects unsupported schema, unsafe site_url, and deduplicates plugin IDs.
        let bad_schema = br#"{"schema":2,"plugins":[]}"#;
        assert!(parse_catalog(bad_schema).is_err());

        let mut dup_id = valid.clone();
        dup_id.version = "2.0".into();
        let mixed = serde_json::to_vec(&serde_json::json!({
            "schema": 1,
            "site_url": "http://insecure.invalid/",
            "plugins": [valid, bad_sha, dup_id]
        }))
        .unwrap();
        let parsed = parse_catalog(&mixed).unwrap();
        assert!(parsed.site_url.is_none());
        assert_eq!(parsed.plugins.len(), 1);
        assert_eq!(parsed.plugins[0].id, "good");
        assert_eq!(parsed.plugins[0].version, "1.0");
    }

    #[test]
    fn catalog_install_from_local_http_server_loads_enables_disables_and_uninstalls() {
        let js = br#"const ui = require("@rune/ui");
module.exports = {
    name: "Hello Plug",
    version: "1.2",
    description: "Says hello",
    commands: [
        { id: "hi", label: "Say hi", view(v, folder) { return ui.text(`Hi ${folder}`); } }
    ]
};
"#;
        let js_sha = hex::encode(Sha256::digest(js));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let cat_json = serde_json::to_vec(&serde_json::json!({
            "schema": 1,
            "site_url": "https://example.com/plugins",
            "plugins": [{
                "id": "hello",
                "name": "Hello Plug",
                "version": "1.2",
                "author": "Tester",
                "official": false,
                "kind": "view",
                "description": "Says hello",
                "size_bytes": js.len(),
                "files": [{
                    "path": "init.js",
                    "url": format!("http://127.0.0.1:{port}/hello/init.js"),
                    "sha256": js_sha
                }]
            }]
        }))
        .unwrap();

        let cat_body = cat_json.clone();
        let js_body = js.to_vec();
        let server = std::thread::spawn(move || {
            for stream in listener.incoming().take(5) {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/");
                let (ctype, body): (&str, &[u8]) = if path == "/catalog.json" {
                    ("application/json", &cat_body)
                } else {
                    ("application/javascript", &js_body)
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            }
        });

        let cat = fetch_from_url(&format!("http://127.0.0.1:{port}/catalog.json")).expect("fetch catalog");
        assert_eq!(cat.plugins.len(), 1);
        let entry = cat.plugins[0].clone();

        let tmp = make_temp_dir("install");
        let plugins_dir = tmp.join("plugins");
        let state_file = tmp.join("plugins-state.json");

        // Mismatched SHA-256 leaves no target folder or staging leftovers.
        let mut tampered = entry.clone();
        tampered.files[0].sha256 = "0".repeat(64);
        assert!(install_to_dir(&tampered, &plugins_dir).is_err());
        assert!(!plugins_dir.join("hello").exists());

        // Declared size mismatch is also rejected cleanly.
        let mut wrong_size = entry.clone();
        wrong_size.size_bytes += 1;
        assert!(install_to_dir(&wrong_size, &plugins_dir).is_err());
        assert!(!plugins_dir.join("hello").exists());

        // Valid install places init.js without leftover staging folders.
        install_to_dir(&entry, &plugins_dir).expect("valid install");
        // In-place upgrade replaces existing folder cleanly without .backup-* leftovers.
        install_to_dir(&entry, &plugins_dir).expect("upgrade install");
        assert!(plugins_dir.join("hello").join("init.js").is_file());
        let leftover: Vec<_> = std::fs::read_dir(&plugins_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
            .collect();
        assert!(leftover.is_empty(), "unexpected staging leftovers: {leftover:?}");

        let _ = server.join();

        let dummy_cache = || Rc::new(rune::ImageCache::new(Arc::new(|| {})));
        let mut plugins = crate::plugins::Plugins::default();
        plugins.set_state_path(state_file.clone());
        plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
        assert!(plugins.is_installed("hello"));
        assert_eq!(plugins.installed_version("hello").as_deref(), Some("1.2"));

        let mut panes: [crate::model::Pane; crate::MAX_PANES] =
            std::array::from_fn(|_| crate::model::Pane::new(crate::model::Location::Mock(Vec::new())));
        panes[0].plugin_view = Some((0, 0, panes[0].moves));
        plugins.reconcile_pane_views(&mut panes);
        assert!(panes[0].plugin_view.is_some());

        // Disable tears down VM, clears active pane view, and persists across restart.
        plugins.set_enabled("hello", false).expect("disable hello");
        assert!(!plugins.iter().next().unwrap().enabled());
        plugins.reconcile_pane_views(&mut panes);
        assert!(panes[0].plugin_view.is_none());

        let mut restarted = crate::plugins::Plugins::default();
        restarted.set_state_path(state_file.clone());
        restarted.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
        let h = restarted.iter().next().unwrap();
        assert!(!h.enabled(), "disabled state must persist across restarts");
        assert_eq!(&*h.name(), "Hello Plug");
        assert_eq!(h.version().as_deref(), Some("1.2"));

        // Re-enable restores VM cleanly.
        restarted.set_enabled("hello", true).expect("re-enable hello");
        assert!(restarted.iter().next().unwrap().enabled());
        assert_eq!(restarted.iter().next().unwrap().commands().len(), 1);

        // Disabled plugin cache_catalog_meta + reload updates metadata without enabling.
        restarted.set_enabled("hello", false).expect("disable hello 2");
        restarted.cache_catalog_meta(
            "hello",
            "Hello Plug",
            "1.3",
            "Updated desc",
            crate::plugins::PluginPermissions {
                read_files: true,
                open_files: false,
                network: vec!["store.steampowered.com".into()],
            },
        );
        restarted.reload();
        let h2 = restarted.iter().next().unwrap();
        assert!(!h2.enabled());
        assert_eq!(h2.version().as_deref(), Some("1.3"));
        assert_eq!(h2.description().as_deref(), Some("Updated desc"));
        assert!(h2.declared_permissions().read_files);
        assert_eq!(h2.pending_permissions().network, vec!["store.steampowered.com".to_string()]);

        // Stale Fetched answer with older seq is ignored.
        let mut s = State::placeholder();
        s.plugin_catalog.fetch_seq = 5;
        s.plugin_catalog.state = CatalogState::Ready(Catalog {
            schema: 1,
            site_url: None,
            plugins: Vec::new(),
        });
        arrived(
            &mut s,
            Answer::Fetched {
                seq: 4,
                result: Err("stale timeout".into()),
            },
        );
        assert!(matches!(s.plugin_catalog.state, CatalogState::Ready(_)));

        // Non-directory target blocks install_to_dir cleanly.
        std::fs::write(plugins_dir.join("blocked"), b"file").unwrap();
        let mut blocked = entry.clone();
        blocked.id = "blocked".into();
        assert!(install_to_dir(&blocked, &plugins_dir).is_err());

        // Uninstall deletes plugin directory and state.
        let removed_name = restarted.uninstall("hello").expect("uninstall hello");
        assert_eq!(removed_name, "Hello Plug");
        assert!(!restarted.is_installed("hello"));
        assert!(!plugins_dir.join("hello").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn options_plugins_ui_renders_in_light_dark_and_narrow_window() {
        for (dark, size, subtab) in [
            (false, (1280.0, 800.0), SubTab::Installed),
            (true, (1280.0, 800.0), SubTab::Catalog),
            (false, (900.0, 700.0), SubTab::Catalog),
        ] {
            let mut s = State::placeholder();
            s.is_placeholder = false;
            s.settings.theme = if dark {
                crate::settings::Theme::Dark
            } else {
                crate::settings::Theme::Light
            };
            crate::plugins_options_scene(&mut s, subtab);
            let mut rt = rune::Runtime::new(s, crate::ui::view, size, rune::Env::new(dark, 1.0));
            for _ in 0..3 {
                rt.frame(1.0 / 60.0);
            }
            let expected: &[&str] = match subtab {
                SubTab::Installed => &["opt-tab-Plugins", "opt-plugins-subtabs", "card-plugins-installed", "plugins-reload"],
                SubTab::Catalog => &[
                    "opt-tab-Plugins",
                    "opt-plugins-subtabs",
                    "plugins-catalog-filters",
                    "card-plugins-catalog",
                    "plugins-community-site",
                ],
            };
            for key in expected {
                let found = rt
                    .elements()
                    .into_iter()
                    .find(|e| e.key.as_deref() == Some(*key))
                    .unwrap_or_else(|| panic!("missing {key} (dark={dark}, size={size:?}, subtab={subtab:?})"));
                assert!(
                    found.rect[2] > 0.0 && found.rect[3] > 0.0,
                    "{key} has empty rect: {:?}",
                    found.rect
                );
                assert!(
                    found.rect[0] >= 0.0 && found.rect[0] + found.rect[2] <= size.0 + 1.0,
                    "{key} overflows width {:?} at {:?}",
                    found.rect,
                    size
                );
            }
        }

        // Opção C permissions modal renders cleanly in Light, Dark, and narrow 900x700.
        for (dark, size) in [(false, (1280.0, 800.0)), (true, (1280.0, 800.0)), (false, (900.0, 700.0))] {
            let mut s = State::placeholder();
            s.is_placeholder = false;
            s.settings.theme = if dark {
                crate::settings::Theme::Dark
            } else {
                crate::settings::Theme::Light
            };
            crate::plugins_permissions_scene(&mut s);
            let mut rt = rune::Runtime::new(s, crate::ui::view, size, rune::Env::new(dark, 1.0));
            for _ in 0..3 {
                rt.frame(1.0 / 60.0);
            }
            for key in ["plugin-permissions-dialog", "plugin-perm-card", "plugin-perm-revoke-all", "plugin-perm-save"] {
                let found = rt
                    .elements()
                    .into_iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key} (dark={dark}, size={size:?})"));
                assert!(found.rect[2] > 0.0 && found.rect[3] > 0.0, "{key} empty rect: {:?}", found.rect);
                assert!(
                    found.rect[0] >= 0.0 && found.rect[0] + found.rect[2] <= size.0 + 1.0,
                    "{key} overflows width {:?} at {:?}",
                    found.rect,
                    size
                );
            }
        }

        // Plugin Settings modal renders cleanly in Light, Dark, and narrow 900x700.
        for (dark, size) in [(false, (1280.0, 800.0)), (true, (1280.0, 800.0)), (false, (900.0, 700.0))] {
            let mut s = State::placeholder();
            s.is_placeholder = false;
            s.settings.theme = if dark {
                crate::settings::Theme::Dark
            } else {
                crate::settings::Theme::Light
            };
            crate::plugins_settings_scene(&mut s);
            let mut rt = rune::Runtime::new(s, crate::ui::view, size, rune::Env::new(dark, 1.0));
            for _ in 0..3 {
                rt.frame(1.0 / 60.0);
            }
            for key in [
                "plugin-settings-dialog",
                "plugin-settings-card",
                "plugin-settings-clear",
                "plugin-settings-save",
                "cfg-row-sgdbApiKey",
            ] {
                let found = rt
                    .elements()
                    .into_iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key} (dark={dark}, size={size:?})"));
                assert!(found.rect[2] > 0.0 && found.rect[3] > 0.0, "{key} empty rect: {:?}", found.rect);
                assert!(
                    found.rect[0] >= 0.0 && found.rect[0] + found.rect[2] <= size.0 + 1.0,
                    "{key} overflows width {:?} at {:?}",
                    found.rect,
                    size
                );
            }
        }

        // Catalog update does not pre-select permissions that were previously declared and revoked.
        let update_entry = CatalogPlugin {
            id: "demo".into(),
            name: "Demo".into(),
            version: "1.1".into(),
            author: "Test".into(),
            official: true,
            kind: PluginKind::View,
            description: "Desc".into(),
            descriptions: HashMap::new(),
            size_bytes: 10,
            permissions: crate::plugins::PluginPermissions {
                read_files: true,
                open_files: true,
                network: vec!["api.example.com".into()],
            },
            files: vec![CatalogFile {
                path: "init.js".into(),
                url: "https://example.com/init.js".into(),
                sha256: "a".repeat(64),
            }],
        };
        let prev_declared = crate::plugins::PluginPermissions {
            read_files: true,
            open_files: false,
            network: Vec::new(),
        };
        let prev_granted = crate::plugins::PluginPermissions::default();
        let dlg = PermissionsDialog::for_catalog(update_entry, true, prev_declared, prev_granted);
        assert!(!dlg.draft.read_files, "previously revoked readFiles must remain unchecked on update");
        assert!(dlg.draft.open_files, "newly declared openFiles should pre-select on update");
        assert_eq!(dlg.draft.network, vec!["api.example.com".to_string()]);
    }
}

