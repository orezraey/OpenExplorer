//! Sandboxed JavaScript community plugins powered by `rune-psychoscript`.
//!
//! Each subfolder of the plugins directory holding an `init.js` loads into its own VM, exposing
//! commands on local folders and optional custom pane views. File access is strictly confined to
//! the active root folders via `@openexplorer` (`list`, `walk`) and `ui.image`.

use std::cell::{Cell, Ref, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf, Prefix};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use openexplorer_i18n::{t, tr};
use rune::{El, Image, ImageCache, SurfaceFit, Tx, Waker, el};
use rune_psychoscript::{Completer, Data, HostNode, JsError, JsFn, JsObj, LogLevel, Script, ScriptOptions, Sources};
use serde::{Deserialize, Serialize};

use crate::State;
use crate::model::Location;

const MAX_READ_TEXT_BYTES: usize = 256 * 1024;
const MAX_FETCH_BYTES: usize = 1024 * 1024;
const MAX_FETCH_REQ_BODY_BYTES: usize = 256 * 1024;
const MAX_FETCH_HOPS: usize = 3;
const MAX_IMAGE_FETCH_BYTES: usize = 2 * 1024 * 1024;
const MAX_IMAGE_DIMENSION: usize = 4096;
const MAX_PLUGIN_IMAGE_CACHE_FILES: usize = 256;
const MAX_PLUGIN_IMAGE_CACHE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_REMOTE_IMAGE_ENTRIES: usize = 256;
const MAX_PLUGIN_SETTINGS: usize = 16;
const MAX_SETTING_VAL_BYTES: usize = 4096;
const MAX_STORAGE_BYTES: usize = 64 * 1024;
const MAX_STORAGE_KEYS: usize = 64;
const MAX_STORAGE_DEPTH: usize = 32;
const MAX_NETWORK_HOSTS: usize = 16;

/// Where a runnable plugin command appears in a pane's context menu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CommandScope {
    /// Only when right-clicking the open folder itself (no selected items).
    #[default]
    Folder,
    /// Only when one or more items are selected.
    Selection,
    /// Both on empty folder background and with selected items.
    Any,
}

/// Validates a lowercase hostname allowed in `permissions.network` (no wildcards, ports, paths, or private/local hosts).
pub fn is_safe_network_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    #[cfg(test)]
    if host == "127.0.0.1" {
        return true;
    }
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.parse::<IpAddr>().is_ok()
    {
        return false;
    }
    if !host.contains('.') || host.contains('*') || host.contains(':') || host.contains('/') || host.contains('@') {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
    })
}

/// Capabilities explicitly declared by a plugin and individually approved/revoked by the user.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PluginPermissions {
    pub read_files: bool,
    pub open_files: bool,
    pub network: Vec<String>,
}

impl PluginPermissions {
    pub fn normalized(&self) -> Self {
        let mut net: Vec<String> = self
            .network
            .iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| is_safe_network_host(h))
            .collect();
        net.sort();
        net.dedup();
        net.truncate(MAX_NETWORK_HOSTS);
        Self {
            read_files: self.read_files,
            open_files: self.open_files,
            network: net,
        }
    }

    pub fn is_empty(&self) -> bool {
        !self.read_files && !self.open_files && self.network.is_empty()
    }

    pub fn count(&self) -> usize {
        usize::from(self.read_files) + usize::from(self.open_files) + self.network.len()
    }

    /// Capabilities in `self` that are not currently granted in `granted`.
    pub fn pending_against(&self, granted: &Self) -> Self {
        let grant_set: HashSet<&str> = granted.network.iter().map(String::as_str).collect();
        Self {
            read_files: self.read_files && !granted.read_files,
            open_files: self.open_files && !granted.open_files,
            network: self
                .network
                .iter()
                .filter(|h| !grant_set.contains(h.as_str()))
                .cloned()
                .collect(),
        }
    }

    /// Capabilities both declared in `self` and approved in `granted`.
    pub fn effective_against(&self, granted: &Self) -> Self {
        let grant_set: HashSet<&str> = granted.network.iter().map(String::as_str).collect();
        Self {
            read_files: self.read_files && granted.read_files,
            open_files: self.open_files && granted.open_files,
            network: self
                .network
                .iter()
                .filter(|h| grant_set.contains(h.as_str()))
                .cloned()
                .collect(),
        }
    }

    pub fn is_network_allowed(&self, host: &str) -> bool {
        let low = host.trim().to_ascii_lowercase();
        self.network.iter().any(|h| h == &low)
    }
}

fn clean_meta_str(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_control() {
            continue;
        }
        if out.chars().count() >= max_chars {
            break;
        }
        out.push(ch);
    }
    out
}

fn sanitize_setting_defs(defs: Vec<PluginSettingDef>) -> Vec<PluginSettingDef> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(defs.len().min(MAX_PLUGIN_SETTINGS));
    for d in defs {
        if !is_valid_setting_id(&d.id) || !seen.insert(d.id.clone()) {
            continue;
        }
        let label = {
            let l = clean_meta_str(&d.label, 128);
            if l.is_empty() { d.id.clone() } else { l }
        };
        let description = clean_meta_str(&d.description, 512);
        out.push(PluginSettingDef {
            id: d.id,
            label,
            description,
            secret: d.secret,
        });
        if out.len() >= MAX_PLUGIN_SETTINGS {
            break;
        }
    }
    out
}

fn scrub_secrets(msg: &str, defs: &Arc<Mutex<Vec<PluginSettingDef>>>, vals: &Arc<Mutex<BTreeMap<String, String>>>) -> String {
    let secret_vals: Vec<String> = {
        let ds = defs.lock().unwrap_or_else(|e| e.into_inner());
        let vs = vals.lock().unwrap_or_else(|e| e.into_inner());
        ds.iter()
            .filter(|d| d.secret)
            .filter_map(|d| vs.get(&d.id))
            .filter(|v| v.len() >= 4)
            .cloned()
            .collect()
    };
    let mut out = msg.to_string();
    for secret in secret_vals {
        if out.contains(&secret) {
            out = out.replace(&secret, "[secret]");
        }
    }
    out
}

#[derive(Default)]
struct RemoteImageCache {
    map: HashMap<String, VerifyState>,
    order: VecDeque<String>,
}

impl RemoteImageCache {
    fn get(&self, url: &str) -> Option<VerifyState> {
        self.map.get(url).cloned()
    }

    fn insert(&mut self, url: String, state: VerifyState) {
        if !self.map.contains_key(&url) {
            let mut rotations = self.order.len();
            while self.map.len() >= MAX_REMOTE_IMAGE_ENTRIES && rotations > 0 {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                if matches!(self.map.get(&oldest), Some(VerifyState::Pending)) {
                    self.order.push_back(oldest);
                    rotations -= 1;
                } else {
                    self.map.remove(&oldest);
                }
            }
            self.order.push_back(url.clone());
        }
        self.map.insert(url, state);
    }

    fn remove(&mut self, url: &str) {
        self.map.remove(url);
    }

    fn remove_paths(&mut self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        self.map
            .retain(|_, v| !matches!(v, VerifyState::Allowed(p) if paths.iter().any(|ev| ev == p)));
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
}

fn draw_scaled_image(
    images: &Option<Rc<ImageCache>>,
    canon: &Path,
    w: f32,
    h: f32,
    mut node: El,
    pending_imgs: &RefCell<Vec<Image>>,
) -> El {
    if let Some(images) = images {
        let size_pt = scaled_cover_pt(w, h);
        let img = images.file_scaled(canon, size_pt, 2.0);
        node = node.pixels_fit(img.pixels(), SurfaceFit::Fill);
        if !img.is_ready() {
            let mut pending = pending_imgs.borrow_mut();
            let id = img.id();
            if !pending.iter().any(|existing| existing.id() == id) {
                pending.push(img);
            }
        }
    }
    node
}

/// Configuration field declared by `module.exports.settings` and edited in Opções › Plugins.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSettingDef {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub secret: bool,
}

fn is_valid_setting_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-'))
}

fn setting_keyring_entry(plugin_id: &str, setting_id: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new("openexplorer", &format!("plugin:{plugin_id}:{setting_id}"))
        .map_err(|e| e.to_string())
}

fn load_setting_secret(plugin_id: &str, setting_id: &str) -> String {
    if cfg!(test) {
        return String::new();
    }
    setting_keyring_entry(plugin_id, setting_id)
        .and_then(|e| e.get_password().map_err(|e| e.to_string()))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn save_setting_secret(plugin_id: &str, setting_id: &str, value: &str) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    let entry = setting_keyring_entry(plugin_id, setting_id)?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        let _ = entry.delete_credential();
    } else {
        entry.set_password(trimmed).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// One command exported by a plugin.
pub struct PluginCommand {
    pub id: String,
    pub label: String,
    pub scope: CommandScope,
    pub view: Option<JsFn>,
    pub run: Option<JsFn>,
    pub on_zoom: Option<JsFn>,
}

#[derive(Default)]
struct LoadedMeta {
    name: String,
    version: Option<String>,
    description: Option<String>,
    permissions: PluginPermissions,
    settings: Vec<PluginSettingDef>,
    commands: Vec<PluginCommand>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct CachedMeta {
    name: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    permissions: PluginPermissions,
    #[serde(default)]
    settings: Vec<PluginSettingDef>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct StoredPluginState {
    disabled: BTreeSet<String>,
    meta: HashMap<String, CachedMeta>,
    granted: HashMap<String, PluginPermissions>,
    settings: HashMap<String, BTreeMap<String, String>>,
}

static STATE_SAVE_NONCE: AtomicU64 = AtomicU64::new(1);
const MAX_STATE_BYTES: u64 = 1024 * 1024;

fn is_safe_plugin_folder_name(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id != ".."
        && !id.ends_with([' ', '.'])
        && !id.contains(['/', '\\', ':', '\0'])
        && !id.chars().any(char::is_control)
        && !crate::plugin_catalog::is_windows_reserved(id)
}

fn atomic_write_bytes(path: &Path, bytes: &[u8], sync_to_disk: bool) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| "invalid storage path".to_string())?;
    if let Ok(meta) = std::fs::symlink_metadata(parent)
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        return Err("storage directory must not be a symlink".into());
    }
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let meta = std::fs::symlink_metadata(parent).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("storage directory must not be a symlink".into());
    }
    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("plugin-data.json");
    let nonce = STATE_SAVE_NONCE.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{fname}.{}.{nonce}.tmp", std::process::id()));
    use std::io::Write as _;
    let res = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut f| {
            f.write_all(bytes)?;
            if sync_to_disk {
                f.sync_all()?;
            }
            Ok(())
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.map_err(|e| e.to_string())
}

impl StoredPluginState {
    fn load(path: &Path) -> Self {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return Self::default();
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_STATE_BYTES {
            return Self::default();
        }
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save(&self, path: &Path) {
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = atomic_write_bytes(path, json.as_bytes(), true);
        }
    }
}

/// One loaded or disabled community plugin (`<plugins_dir>/<id>/init.js`).
pub struct Plugin {
    pub id: String,
    dir: PathBuf,
    script: Option<Script>,
    meta: Rc<RefCell<LoadedMeta>>,
    action_roots: Arc<Mutex<Vec<PathBuf>>>,
    declared_perms: Arc<Mutex<PluginPermissions>>,
    granted_perms: Arc<Mutex<PluginPermissions>>,
    setting_defs: Arc<Mutex<Vec<PluginSettingDef>>>,
    setting_values: Arc<Mutex<BTreeMap<String, String>>>,
    alive: Arc<AtomicBool>,
    cache_lock: Arc<Mutex<()>>,
    remote_images: Arc<Mutex<RemoteImageCache>>,
    enabled: bool,
    static_error: Option<String>,
}

impl Plugin {
    pub fn name(&self) -> Ref<'_, str> {
        Ref::map(self.meta.borrow(), |m| m.name.as_str())
    }

    pub fn commands(&self) -> Ref<'_, [PluginCommand]> {
        Ref::map(self.meta.borrow(), |m| m.commands.as_slice())
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn version(&self) -> Option<String> {
        self.meta.borrow().version.clone()
    }

    pub fn description(&self) -> Option<String> {
        self.meta.borrow().description.clone()
    }

    pub fn declared_permissions(&self) -> PluginPermissions {
        self.declared_perms.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn granted_permissions(&self) -> PluginPermissions {
        self.granted_perms.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn pending_permissions(&self) -> PluginPermissions {
        self.declared_permissions()
            .pending_against(&self.granted_permissions())
    }

    pub fn settings_defs(&self) -> Vec<PluginSettingDef> {
        self.setting_defs.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn settings_values(&self) -> BTreeMap<String, String> {
        self.setting_values.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn error(&self) -> Option<String> {
        if let Some(err) = &self.static_error {
            return Some(err.clone());
        }
        self.script
            .as_ref()
            .and_then(|s| s.error())
            .map(|e| e.message)
    }
}

/// Host navigation / open action sent from `@openexplorer.navigate` / `@openexplorer.open`.
pub(crate) enum PluginAction {
    Navigate {
        plugin_id: String,
        path: PathBuf,
        completer: Option<Completer>,
        guard: Option<PendingGuard>,
    },
    Open {
        plugin_id: String,
        path: PathBuf,
        completer: Option<Completer>,
        guard: Option<PendingGuard>,
    },
}

impl PluginAction {
    pub(crate) fn plugin_id(&self) -> &str {
        match self {
            PluginAction::Navigate { plugin_id, .. } | PluginAction::Open { plugin_id, .. } => plugin_id,
        }
    }

    pub(crate) fn is_live(&self) -> bool {
        match self {
            PluginAction::Navigate { completer, .. } | PluginAction::Open { completer, .. } => {
                completer.as_ref().is_none_or(Completer::is_live)
            }
        }
    }

    pub(crate) fn settle_ok(&mut self) {
        match self {
            PluginAction::Navigate { completer, guard, .. } | PluginAction::Open { completer, guard, .. } => {
                if let Some(c) = completer.take() {
                    c.complete(Data::Bool(true));
                }
                let _ = guard.take();
            }
        }
    }

    pub(crate) fn settle_err(&mut self, err: &str) {
        match self {
            PluginAction::Navigate { completer, guard, .. } | PluginAction::Open { completer, guard, .. } => {
                if let Some(c) = completer.take() {
                    c.reject(err);
                }
                let _ = guard.take();
            }
        }
    }
}

impl Drop for PluginAction {
    fn drop(&mut self) {
        self.settle_err("cancelled");
    }
}

/// Confirmation prompt sent to the UI when a plugin requests `@openexplorer.move(paths, to)`.
pub struct MovePrompt {
    pub plugin_name: String,
    pub file_count: usize,
    pub sources: Vec<PathBuf>,
    pub dst: PathBuf,
    pub folders: Vec<(String, usize)>,
    pub reload: Vec<Location>,
    completer: Option<Completer>,
}

impl MovePrompt {
    /// Builds a preview prompt for headless UI scenes without touching real files or VM completers.
    pub fn preview(plugin_name: String, dst: PathBuf, file_count: usize, folders: Vec<(String, usize)>) -> Self {
        MovePrompt {
            plugin_name,
            file_count,
            sources: Vec::new(),
            dst,
            folders,
            reload: Vec::new(),
            completer: None,
        }
    }

    /// Whether the plugin VM or promise was torn down before the user answered.
    pub fn is_stale(&self) -> bool {
        self.completer.as_ref().is_some_and(|c| !c.is_live())
    }

    /// Resolves `@openexplorer.move(...)` with `{ queued: n }`.
    pub fn settle_queued(&mut self, queued: usize) {
        if let Some(c) = self.completer.take() {
            c.complete(move_result_queued(queued));
        }
    }

    /// Resolves `@openexplorer.move(...)` with `{ cancelled: true }`.
    pub fn settle_cancelled(&mut self) {
        if let Some(c) = self.completer.take() {
            c.complete(move_result_cancelled());
        }
    }
}

impl Drop for MovePrompt {
    fn drop(&mut self) {
        if let Some(c) = self.completer.take() {
            c.complete(move_result_cancelled());
        }
    }
}

fn move_result_queued(queued: usize) -> Data {
    let mut map = BTreeMap::new();
    map.insert("queued".into(), Data::Integer(i64::try_from(queued).unwrap_or(i64::MAX)));
    Data::Map(map)
}

fn move_result_cancelled() -> Data {
    let mut map = BTreeMap::new();
    map.insert("cancelled".into(), Data::Bool(true));
    Data::Map(map)
}

const REMOTE_IMAGE_RETRY_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Clone)]
enum VerifyState {
    Pending,
    Allowed(PathBuf),
    Denied,
    Cooldown(std::time::Instant),
}

/// All loaded plugins and the shared host state they access.
#[derive(Default)]
pub struct Plugins {
    plugins: Vec<Plugin>,
    allowed_roots: Arc<Mutex<Vec<PathBuf>>>,
    roots_gen: Arc<AtomicU64>,
    verify_ver: Arc<AtomicU64>,
    polled_verify_ver: u64,
    rendered_verify_ver: Cell<u64>,
    verified_images: Arc<Mutex<HashMap<(u64, String), VerifyState>>>,
    images: Option<Rc<ImageCache>>,
    waker: Option<Waker>,
    outbox: Option<Sender<crate::Msg>>,
    dir: Option<PathBuf>,
    state_path: Option<PathBuf>,
    image_cache_root: Option<PathBuf>,
    state: StoredPluginState,
    pending_dir: Option<PathBuf>,
    pending_ops: Arc<AtomicUsize>,
    pending_images: Rc<RefCell<Vec<Image>>>,
    last_error: Arc<Mutex<Option<String>>>,
}

/// Mock installed plugin entry for headless Opções scenes without touching disk or VMs.
pub struct PreviewPlugin<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub version: Option<&'a str>,
    pub description: Option<&'a str>,
    pub permissions: PluginPermissions,
    pub granted: PluginPermissions,
    pub settings: &'a [(&'a str, &'a str, &'a str, bool)],
    pub enabled: bool,
    pub error: Option<&'a str>,
}

impl Plugins {
    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }

    pub fn len(&self) -> usize {
        self.plugins.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Plugin> {
        self.plugins.iter()
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.plugins.iter().position(|p| p.id == id)
    }

    pub fn is_installed(&self, id: &str) -> bool {
        self.plugins.iter().any(|p| p.id == id)
    }

    pub fn installed_version(&self, id: &str) -> Option<String> {
        self.plugins.iter().find(|p| p.id == id).and_then(Plugin::version)
    }

    pub fn dir(&self) -> PathBuf {
        self.dir
            .clone()
            .unwrap_or_else(|| openexplorer_gdrive::config_dir().join("plugins"))
    }

    pub fn has_pending_dir(&self) -> bool {
        self.pending_dir.is_some()
    }

    /// Sets a custom plugins directory to load during [`setup`](crate::setup) (used by scenes).
    pub fn set_dir(&mut self, dir: PathBuf) {
        self.pending_dir = Some(dir);
    }

    #[cfg(test)]
    pub(crate) fn set_state_path(&mut self, path: PathBuf) {
        if self.image_cache_root.is_none() {
            self.image_cache_root = path.parent().map(|p| p.join("plugins-images"));
        }
        self.state_path = Some(path);
    }

    /// Populates mock installed plugins for headless Opções scenes without touching disk or VMs.
    pub fn set_preview_plugins(&mut self, items: Vec<PreviewPlugin<'_>>) {
        self.pending_dir = None;
        self.state_path = None;
        self.image_cache_root = None;
        self.state = StoredPluginState::default();
        self.plugins = items
            .into_iter()
            .map(|item| {
                let declared = item.permissions.normalized();
                let granted = declared.effective_against(&item.granted.normalized());
                let defs: Vec<PluginSettingDef> = item
                    .settings
                    .iter()
                    .map(|(id, label, desc, secret)| PluginSettingDef {
                        id: (*id).to_string(),
                        label: (*label).to_string(),
                        description: (*desc).to_string(),
                        secret: *secret,
                    })
                    .collect();
                Plugin {
                    id: item.id.to_string(),
                    dir: PathBuf::new(),
                    script: None,
                    meta: Rc::new(RefCell::new(LoadedMeta {
                        name: item.name.to_string(),
                        version: item.version.map(str::to_string),
                        description: item.description.map(str::to_string),
                        permissions: declared.clone(),
                        settings: defs.clone(),
                        commands: Vec::new(),
                    })),
                    action_roots: Arc::new(Mutex::new(Vec::new())),
                    declared_perms: Arc::new(Mutex::new(declared)),
                    granted_perms: Arc::new(Mutex::new(granted)),
                    setting_defs: Arc::new(Mutex::new(defs)),
                    setting_values: Arc::new(Mutex::new(BTreeMap::new())),
                    alive: Arc::new(AtomicBool::new(true)),
                    cache_lock: Arc::new(Mutex::new(())),
                    remote_images: Arc::new(Mutex::new(RemoteImageCache::default())),
                    enabled: item.enabled,
                    static_error: item.error.map(str::to_string),
                }
            })
            .collect();
    }

    /// Starts plugins from `pending_dir` if set, otherwise `default_dir` + persisted state file.
    pub fn start_with_default(
        &mut self,
        default_dir: PathBuf,
        images: Rc<ImageCache>,
        waker: Waker,
        outbox: Option<Sender<crate::Msg>>,
    ) {
        let dir = if let Some(custom) = self.pending_dir.take() {
            self.state_path = None;
            self.image_cache_root = None;
            custom
        } else {
            self.state_path = Some(openexplorer_gdrive::config_dir().join("plugins-state.json"));
            self.image_cache_root = crate::cache::root().parent().map(|p| p.join("plugins-images"));
            default_dir
        };
        self.start(&dir, images, waker, outbox);
    }

    /// Loads every `<dir>/<id>/init.js` plugin and attaches `images`, `waker` and `outbox`.
    pub fn start(&mut self, dir: &Path, images: Rc<ImageCache>, waker: Waker, outbox: Option<Sender<crate::Msg>>) {
        self.dir = Some(dir.to_path_buf());
        self.images = Some(images);
        self.waker = Some(waker);
        self.outbox = outbox;
        self.state = self
            .state_path
            .as_deref()
            .map(StoredPluginState::load)
            .unwrap_or_default();
        self.scan_dir(dir);
    }

    /// Re-scans the configured plugins directory, preserving enabled/disabled state.
    pub fn reload(&mut self) {
        let dir = self.dir();
        self.scan_dir(&dir);
    }

    fn save_state(&self) {
        if let Some(path) = &self.state_path {
            self.state.save(path);
        }
    }

    fn scan_dir(&mut self, dir: &Path) {
        for p in &self.plugins {
            p.alive.store(false, Ordering::Release);
        }
        self.plugins.clear();
        *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if !dir.is_dir() {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut subdirs: Vec<(String, PathBuf)> = rd
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if !is_safe_plugin_folder_name(&name) {
                    return None;
                }
                let p = e.path();
                let Ok(meta) = std::fs::symlink_metadata(&p) else {
                    return None;
                };
                if !meta.file_type().is_symlink() && meta.is_dir() && p.join("init.js").is_file() {
                    Some((name, p))
                } else {
                    None
                }
            })
            .collect();
        subdirs.sort_by(|a, b| a.0.cmp(&b.0));

        let mut meta_changed = false;
        for (id, folder) in subdirs {
            let enabled = !self.state.disabled.contains(&id);
            let cached = self.state.meta.get(&id).cloned();
            let prev_cached_settings = cached.as_ref().map(|c| sanitize_setting_defs(c.settings.clone())).unwrap_or_default();
            let initial = match cached {
                Some(c) => LoadedMeta {
                    name: {
                        let n = clean_meta_str(&c.name, 128);
                        if n.is_empty() { id.clone() } else { n }
                    },
                    version: c.version.map(|v| clean_meta_str(&v, 64)).filter(|v| !v.is_empty()),
                    description: c.description.map(|d| clean_meta_str(&d, 512)).filter(|d| !d.is_empty()),
                    permissions: c.permissions.normalized(),
                    settings: prev_cached_settings.clone(),
                    commands: Vec::new(),
                },
                None => LoadedMeta {
                    name: id.clone(),
                    version: None,
                    description: None,
                    permissions: PluginPermissions::default(),
                    settings: Vec::new(),
                    commands: Vec::new(),
                },
            };
            let initial_perms = initial.permissions.clone();
            let initial_settings = initial.settings.clone();
            let granted_raw = self.state.granted.get(&id).cloned().unwrap_or_default().normalized();
            let declared_perms = Arc::new(Mutex::new(initial_perms.clone()));
            let granted_perms = Arc::new(Mutex::new(initial_perms.effective_against(&granted_raw)));
            let setting_defs = Arc::new(Mutex::new(initial_settings.clone()));
            let stored_plain = self.state.settings.get(&id).cloned().unwrap_or_default();
            let setting_values = Arc::new(Mutex::new(resolve_effective_settings(&id, &initial_settings, &stored_plain)));
            let alive = Arc::new(AtomicBool::new(enabled));
            let cache_lock = Arc::new(Mutex::new(()));
            let remote_images = Arc::new(Mutex::new(RemoteImageCache::default()));
            let meta_out = Rc::new(RefCell::new(initial));
            let action_roots = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
            let (script, static_error) = if enabled {
                match self.load_script(
                    &id,
                    &folder,
                    &meta_out,
                    &action_roots,
                    &declared_perms,
                    &granted_perms,
                    &setting_defs,
                    &setting_values,
                    &stored_plain,
                    &alive,
                    &cache_lock,
                    &remote_images,
                ) {
                    Ok(s) => {
                        let m = meta_out.borrow();
                        let fresh_perms = m.permissions.clone();
                        let fresh = CachedMeta {
                            name: m.name.clone(),
                            version: m.version.clone(),
                            description: m.description.clone(),
                            permissions: fresh_perms.clone(),
                            settings: m.settings.clone(),
                        };
                        let stale = self.state.meta.get(&id).is_none_or(|prev| {
                            prev.name != fresh.name
                                || prev.version != fresh.version
                                || prev.description != fresh.description
                                || prev.permissions != fresh.permissions
                                || prev.settings != fresh.settings
                        });
                        if stale {
                            self.state.meta.insert(id.clone(), fresh);
                            meta_changed = true;
                        }
                        if reconcile_settings_schema(
                            &id,
                            &prev_cached_settings,
                            &m.settings,
                            &mut self.state.settings,
                            &setting_values,
                        ) {
                            meta_changed = true;
                        }
                        let current_plain = self.state.settings.get(&id).cloned().unwrap_or_default();
                        *setting_values.lock().unwrap_or_else(|e| e.into_inner()) =
                            resolve_effective_settings(&id, &m.settings, &current_plain);
                        let trimmed = fresh_perms.effective_against(&granted_raw);
                        *granted_perms.lock().unwrap_or_else(|e| e.into_inner()) = trimmed.clone();
                        if trimmed != granted_raw {
                            if trimmed.is_empty() {
                                self.state.granted.remove(&id);
                            } else {
                                self.state.granted.insert(id.clone(), trimmed);
                            }
                            meta_changed = true;
                        }
                        (Some(s), None)
                    }
                    Err(err) => (None, Some(err)),
                }
            } else {
                (None, None)
            };
            self.plugins.push(Plugin {
                id,
                dir: folder,
                script,
                meta: meta_out,
                action_roots,
                declared_perms,
                granted_perms,
                setting_defs,
                setting_values,
                alive,
                cache_lock,
                remote_images,
                enabled,
                static_error,
            });
        }
        if meta_changed {
            self.save_state();
        }
    }

    fn storage_file(&self, id: &str) -> Option<PathBuf> {
        if !is_safe_plugin_folder_name(id) {
            return None;
        }
        let base = self.state_path.as_deref()?.parent()?;
        Some(base.join("plugins-storage").join(format!("{id}.json")))
    }

    fn image_cache_dir(&self, id: &str) -> Option<PathBuf> {
        if !is_safe_plugin_folder_name(id) {
            return None;
        }
        self.image_cache_root.as_ref().map(|root| root.join(id))
    }

    #[allow(clippy::too_many_arguments)]
    fn load_script(
        &self,
        id: &str,
        folder: &Path,
        meta_out: &Rc<RefCell<LoadedMeta>>,
        action_roots: &Arc<Mutex<Vec<PathBuf>>>,
        declared_perms: &Arc<Mutex<PluginPermissions>>,
        granted_perms: &Arc<Mutex<PluginPermissions>>,
        setting_defs: &Arc<Mutex<Vec<PluginSettingDef>>>,
        setting_values: &Arc<Mutex<BTreeMap<String, String>>>,
        _stored_plain: &BTreeMap<String, String>,
        alive: &Arc<AtomicBool>,
        cache_lock: &Arc<Mutex<()>>,
        remote_images: &Arc<Mutex<RemoteImageCache>>,
    ) -> Result<Script, String> {
        let sources = Sources::from_dir(folder).map_err(|err| {
            openexplorer_gdrive::log(&format!("plugin {id}: failed to read sources: {err}"));
            err.to_string()
        })?;
        let meta_ref = meta_out.clone();
        let meta_move = meta_out.clone();
        let fallback_name = id.to_string();
        let plugin_id_open = id.to_string();
        let plugin_id_nav = id.to_string();
        let action_roots_host = action_roots.clone();
        let declared_host = declared_perms.clone();
        let declared_start = declared_perms.clone();
        let granted_host = granted_perms.clone();
        let setting_defs_host = setting_defs.clone();
        let setting_defs_start = setting_defs.clone();
        let setting_vals_host = setting_values.clone();
        let storage_path = self.storage_file(id);
        let initial_storage = storage_path
            .as_deref()
            .map(load_plugin_storage)
            .unwrap_or_default();
        let storage_map = Arc::new(Mutex::new(initial_storage));
        let roots_host = self.allowed_roots.clone();
        let ops_counter = self.pending_ops.clone();
        let outbox_host = self.outbox.clone();
        let waker_host = self.waker.clone();
        let roots_node = self.allowed_roots.clone();
        let gen_node = self.roots_gen.clone();
        let verify_ver_node = self.verify_ver.clone();
        let verified_node = self.verified_images.clone();
        let remote_images_node = remote_images.clone();
        let alive_img_node = alive.clone();
        let cache_lock_node = cache_lock.clone();
        let alive_fetch = alive.clone();
        let img_cache_dir = self.image_cache_dir(id);
        let dec_img_node = declared_perms.clone();
        let gr_img_node = granted_perms.clone();
        let ops_node = self.pending_ops.clone();
        let waker_node = self.waker.clone();
        let images_node = self.images.clone();
        let pending_imgs = self.pending_images.clone();
        let log_id = id.to_string();
        let scrub_defs = setting_defs.clone();
        let scrub_vals = setting_values.clone();
        let last_err_log = self.last_error.clone();
        let waker_log = self.waker.clone();

        let opts = ScriptOptions::new()
            .on_log(move |level, msg| {
                if matches!(level, LogLevel::Warn | LogLevel::Error) {
                    let clean = scrub_secrets(msg, &scrub_defs, &scrub_vals);
                    openexplorer_gdrive::log(&format!("plugin {log_id}: {clean}"));
                    if level == LogLevel::Error {
                        *last_err_log.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{log_id}: {clean}"));
                        if let Some(waker) = &waker_log {
                            waker();
                        }
                    }
                }
            })
            .setup(move |host| {
                let roots_list = roots_host.clone();
                let ar_list = action_roots_host.clone();
                let ops_list = ops_counter.clone();
                let list_fn = host.async_function("list", move |ctx, args, done| {
                    let Some(raw_path) = args.first().copied().and_then(|v| ctx.as_str(v)) else {
                        return Err(JsError::type_error("list(path): expected string path"));
                    };
                    let roots = effective_roots(&roots_list, &ar_list);
                    let guard = PendingGuard::new(&ops_list);
                    rune_psychoscript::spawn_blocking(move || {
                        if !done.is_live() {
                            return;
                        }
                        let res = list_dir_confined(Path::new(&raw_path), &roots);
                        drop(guard);
                        match res {
                            Ok(items) => done.complete(Data::List(items)),
                            Err(err) => done.reject(err),
                        }
                    });
                    Ok(())
                })?;

                let roots_walk = roots_host.clone();
                let ar_walk = action_roots_host.clone();
                let ops_walk = ops_counter.clone();
                let walk_fn = host.async_function("walk", move |ctx, args, done| {
                    let Some(raw_path) = args.first().copied().and_then(|v| ctx.as_str(v)) else {
                        return Err(JsError::type_error("walk(path): expected string path"));
                    };
                    let roots = effective_roots(&roots_walk, &ar_walk);
                    let guard = PendingGuard::new(&ops_walk);
                    rune_psychoscript::spawn_blocking(move || {
                        if !done.is_live() {
                            return;
                        }
                        let res = walk_dir_confined(Path::new(&raw_path), &roots, || done.is_live());
                        drop(guard);
                        match res {
                            Ok(items) => done.complete(Data::List(items)),
                            Err(err) => done.reject(err),
                        }
                    });
                    Ok(())
                })?;

                let roots_move = roots_host.clone();
                let ar_move = action_roots_host.clone();
                let ops_move = ops_counter.clone();
                let outbox_move = outbox_host.clone();
                let waker_move = waker_host.clone();
                let meta_for_move = meta_move.clone();
                let move_fn = host.async_function("move", move |ctx, args, done| {
                    let Some(arr_val) = args.first().copied() else {
                        return Err(JsError::type_error("move(paths, to): expected array of string paths and string destination"));
                    };
                    let Some(len) = ctx.array_len(arr_val) else {
                        return Err(JsError::type_error("move(paths, to): expected array of string paths"));
                    };
                    let Some(raw_to) = args.get(1).copied().and_then(|v| ctx.as_str(v)) else {
                        return Err(JsError::type_error("move(paths, to): expected string destination"));
                    };
                    if raw_to.trim().is_empty() {
                        return Err(JsError::type_error("move(paths, to): expected non-empty destination path"));
                    }
                    let mut raw_paths = Vec::with_capacity(len);
                    for i in 0..len {
                        let Some(elem) = ctx.array_get(arr_val, i) else {
                            return Err(JsError::type_error("move(paths, to): expected array of string paths"));
                        };
                        let Some(s) = ctx.as_str(elem) else {
                            return Err(JsError::type_error("move(paths, to): every path must be a string"));
                        };
                        if s.trim().is_empty() {
                            return Err(JsError::type_error("move(paths, to): paths must not be empty"));
                        }
                        raw_paths.push(s);
                    }
                    let plugin_name = meta_for_move.borrow().name.clone();
                    let roots = effective_roots(&roots_move, &ar_move);
                    let outbox_bg = outbox_move.clone();
                    let waker_bg = waker_move.clone();
                    let guard = PendingGuard::new(&ops_move);
                    rune_psychoscript::spawn_blocking(move || {
                        if !done.is_live() {
                            return;
                        }
                        match validate_move_request(&raw_paths, &raw_to, &roots) {
                            Ok(v) if v.sources.is_empty() => {
                                drop(guard);
                                done.complete(move_result_queued(0));
                            }
                            Ok(v) => {
                                let Some(outbox) = outbox_bg else {
                                    drop(guard);
                                    done.reject("host unavailable");
                                    return;
                                };
                                let count = v.sources.len();
                                let prompt = MovePrompt {
                                    plugin_name,
                                    file_count: count,
                                    sources: v.sources,
                                    dst: v.dst,
                                    folders: v.folders,
                                    reload: v.reload,
                                    completer: Some(done),
                                };
                                match outbox.send(crate::Msg::PluginMove(Box::new(prompt))) {
                                    Ok(()) => {
                                        drop(guard);
                                        if let Some(waker) = &waker_bg {
                                            waker();
                                        }
                                    }
                                    Err(std::sync::mpsc::SendError(crate::Msg::PluginMove(mut rejected))) => {
                                        drop(guard);
                                        if let Some(c) = rejected.completer.take() {
                                            c.reject("host unavailable");
                                        }
                                    }
                                    Err(_) => {}
                                }
                            }
                            Err(err) => {
                                drop(guard);
                                done.reject(err);
                            }
                        }
                    });
                    Ok(())
                })?;

                let roots_read = roots_host.clone();
                let ar_read = action_roots_host.clone();
                let ops_read = ops_counter.clone();
                let dec_read = declared_host.clone();
                let gr_read = granted_host.clone();
                let read_text_fn = host.async_function("readText", move |ctx, args, done| {
                    let Some(raw_path) = args.first().copied().and_then(|v| ctx.as_str(v)) else {
                        return Err(JsError::type_error("readText(path): expected string path"));
                    };
                    if !effective_perms(&dec_read, &gr_read).read_files {
                        done.reject("permission required: readFiles");
                        return Ok(());
                    }
                    let roots = effective_roots(&roots_read, &ar_read);
                    let dec_bg = dec_read.clone();
                    let gr_bg = gr_read.clone();
                    let guard = PendingGuard::new(&ops_read);
                    rune_psychoscript::spawn_blocking(move || {
                        if !done.is_live() {
                            return;
                        }
                        if !effective_perms(&dec_bg, &gr_bg).read_files {
                            drop(guard);
                            done.reject("permission required: readFiles");
                            return;
                        }
                        let res = read_text_confined(Path::new(&raw_path), &roots);
                        if !effective_perms(&dec_bg, &gr_bg).read_files {
                            drop(guard);
                            done.reject("permission required: readFiles");
                            return;
                        }
                        drop(guard);
                        match res {
                            Ok(text) => done.complete(Data::String(text)),
                            Err(err) => done.reject(err),
                        }
                    });
                    Ok(())
                })?;

                let roots_open = roots_host.clone();
                let ar_open = action_roots_host.clone();
                let ops_open = ops_counter.clone();
                let outbox_open = outbox_host.clone();
                let waker_open = waker_host.clone();
                let dec_open = declared_host.clone();
                let gr_open = granted_host.clone();
                let id_open = plugin_id_open.clone();
                let open_fn = host.async_function("open", move |ctx, args, done| {
                    let Some(raw_path) = args.first().copied().and_then(|v| ctx.as_str(v)) else {
                        return Err(JsError::type_error("open(path): expected string path"));
                    };
                    if !effective_perms(&dec_open, &gr_open).open_files {
                        done.reject("permission required: openFiles");
                        return Ok(());
                    }
                    let roots = effective_roots(&roots_open, &ar_open);
                    let dec_bg = dec_open.clone();
                    let gr_bg = gr_open.clone();
                    let id_bg = id_open.clone();
                    let outbox_bg = outbox_open.clone();
                    let waker_bg = waker_open.clone();
                    let guard = PendingGuard::new(&ops_open);
                    rune_psychoscript::spawn_blocking(move || {
                        if !done.is_live() {
                            return;
                        }
                        if !effective_perms(&dec_bg, &gr_bg).open_files {
                            done.reject("permission required: openFiles");
                            drop(guard);
                            return;
                        }
                        match check_action_confined_path(Path::new(&raw_path), &roots, false) {
                            Ok(path) => {
                                send_plugin_action(
                                    outbox_bg,
                                    waker_bg,
                                    PluginAction::Open {
                                        plugin_id: id_bg,
                                        path,
                                        completer: Some(done),
                                        guard: Some(guard),
                                    },
                                );
                            }
                            Err(err) => {
                                done.reject(err);
                                drop(guard);
                            }
                        }
                    });
                    Ok(())
                })?;

                let roots_nav = roots_host.clone();
                let ar_nav = action_roots_host.clone();
                let ops_nav = ops_counter.clone();
                let outbox_nav = outbox_host.clone();
                let waker_nav = waker_host.clone();
                let id_nav = plugin_id_nav.clone();
                let navigate_fn = host.async_function("navigate", move |ctx, args, done| {
                    let Some(raw_path) = args.first().copied().and_then(|v| ctx.as_str(v)) else {
                        return Err(JsError::type_error("navigate(path): expected string path"));
                    };
                    let roots = effective_roots(&roots_nav, &ar_nav);
                    let id_bg = id_nav.clone();
                    let outbox_bg = outbox_nav.clone();
                    let waker_bg = waker_nav.clone();
                    let guard = PendingGuard::new(&ops_nav);
                    rune_psychoscript::spawn_blocking(move || {
                        if !done.is_live() {
                            return;
                        }
                        match check_action_confined_path(Path::new(&raw_path), &roots, true) {
                            Ok(path) => {
                                send_plugin_action(
                                    outbox_bg,
                                    waker_bg,
                                    PluginAction::Navigate {
                                        plugin_id: id_bg,
                                        path,
                                        completer: Some(done),
                                        guard: Some(guard),
                                    },
                                );
                            }
                            Err(err) => {
                                done.reject(err);
                                drop(guard);
                            }
                        }
                    });
                    Ok(())
                })?;

                let ops_fetch = ops_counter.clone();
                let dec_fetch = declared_host.clone();
                let gr_fetch = granted_host.clone();
                let alive_fetch_cmd = alive_fetch.clone();
                let fetch_fn = host.async_function("fetch", move |ctx, args, done| {
                    let Some(raw_url) = args.first().copied().and_then(|v| ctx.as_str(v)) else {
                        return Err(JsError::type_error("fetch(url, options?): expected string url"));
                    };
                    let opts = parse_fetch_options(ctx, args.get(1).copied())?;
                    let dec_bg = dec_fetch.clone();
                    let gr_bg = gr_fetch.clone();
                    let alive_bg = alive_fetch_cmd.clone();
                    let guard = PendingGuard::new(&ops_fetch);
                    rune_psychoscript::spawn_blocking(move || {
                        if !done.is_live() || !alive_bg.load(Ordering::Acquire) {
                            return;
                        }
                        let res = fetch_confined(
                            &raw_url,
                            opts,
                            || effective_perms(&dec_bg, &gr_bg),
                            || done.is_live() && alive_bg.load(Ordering::Acquire),
                        );
                        drop(guard);
                        match res {
                            Ok(data) => done.complete(data),
                            Err(err) => done.reject(err),
                        }
                    });
                    Ok(())
                })?;

                let st_get = storage_map.clone();
                let storage_get_fn = host.ctx().new_local_fn("get", move |ctx, args| {
                    let Some(key) = ctx.as_str(args.get(0)) else {
                        return Err(ctx.type_error("storage.get(key): expected string key"));
                    };
                    let map = st_get.lock().unwrap_or_else(|e| e.into_inner());
                    match map.get(&key) {
                        Some(v) => Ok(json_to_data(v, 0).to_val(ctx)),
                        None => Ok(rune_psychoscript::bridge::Val::UNDEFINED),
                    }
                });

                let st_set = storage_map.clone();
                let path_set = storage_path.clone();
                let storage_set_fn = host.ctx().new_local_fn("set", move |ctx, args| {
                    let Some(key) = ctx.as_str(args.get(0)) else {
                        return Err(ctx.type_error("storage.set(key, val): expected string key"));
                    };
                    if key.is_empty() || key.len() > 64 || key.chars().any(char::is_control) {
                        return Err(ctx.type_error("storage.set(key, val): invalid key"));
                    }
                    let mut budget = MAX_STORAGE_BYTES * 2;
                    let json_val = data_to_json(&Data::from_val(ctx, args.get(1)), 0, &mut budget)
                        .map_err(|e| ctx.error(&e))?;
                    let mut guard = st_set.lock().unwrap_or_else(|e| e.into_inner());
                    let mut next = guard.clone();
                    next.insert(key, json_val);
                    if next.len() > MAX_STORAGE_KEYS {
                        return Err(ctx.error("plugin storage key limit exceeded"));
                    }
                    let serialized = serde_json::to_vec(&next).map_err(|e| ctx.error(&e.to_string()))?;
                    if serialized.len() > MAX_STORAGE_BYTES {
                        return Err(ctx.error("plugin storage size limit exceeded"));
                    }
                    if let Some(p) = &path_set {
                        atomic_write_bytes(p, &serialized, false).map_err(|e| ctx.error(&e))?;
                    }
                    *guard = next;
                    Ok(rune_psychoscript::bridge::Val::UNDEFINED)
                });

                let st_rm = storage_map.clone();
                let path_rm = storage_path.clone();
                let storage_rm_fn = host.ctx().new_local_fn("remove", move |ctx, args| {
                    let Some(key) = ctx.as_str(args.get(0)) else {
                        return Err(ctx.type_error("storage.remove(key): expected string key"));
                    };
                    let mut guard = st_rm.lock().unwrap_or_else(|e| e.into_inner());
                    if !guard.contains_key(&key) {
                        return Ok(rune_psychoscript::bridge::Val::UNDEFINED);
                    }
                    let mut next = guard.clone();
                    next.remove(&key);
                    let serialized = serde_json::to_vec(&next).map_err(|e| ctx.error(&e.to_string()))?;
                    if let Some(p) = &path_rm {
                        atomic_write_bytes(p, &serialized, false).map_err(|e| ctx.error(&e))?;
                    }
                    *guard = next;
                    Ok(rune_psychoscript::bridge::Val::UNDEFINED)
                });

                let get_k = host.ctx().key("get");
                let set_k = host.ctx().key("set");
                let rm_k = host.ctx().key("remove");
                let storage_obj = host.ctx().new_object_with(&[
                    (get_k, storage_get_fn),
                    (set_k, storage_set_fn),
                    (rm_k, storage_rm_fn),
                ]);

                let sdefs_get = setting_defs_host.clone();
                let svals_get = setting_vals_host.clone();
                let settings_get_fn = host.ctx().new_local_fn("get", move |ctx, args| {
                    let Some(key) = ctx.as_str(args.get(0)) else {
                        return Err(ctx.type_error("settings.get(key): expected string key"));
                    };
                    let declared = sdefs_get
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .iter()
                        .any(|d| d.id == key);
                    if !declared {
                        return Ok(rune_psychoscript::bridge::Val::UNDEFINED);
                    }
                    let vals = svals_get.lock().unwrap_or_else(|e| e.into_inner());
                    match vals.get(&key) {
                        Some(v) if !v.is_empty() => Ok(Data::String(v.clone()).to_val(ctx)),
                        _ => Ok(rune_psychoscript::bridge::Val::UNDEFINED),
                    }
                });
                let sget_k = host.ctx().key("get");
                let settings_obj = host.ctx().new_object_with(&[(sget_k, settings_get_fn)]);

                let list_k = host.ctx().key("list");
                let walk_k = host.ctx().key("walk");
                let move_k = host.ctx().key("move");
                let read_text_k = host.ctx().key("readText");
                let open_k = host.ctx().key("open");
                let nav_k = host.ctx().key("navigate");
                let fetch_k = host.ctx().key("fetch");
                let storage_k = host.ctx().key("storage");
                let settings_k = host.ctx().key("settings");
                let mod_obj = host.ctx().new_object_with(&[
                    (list_k, list_fn),
                    (walk_k, walk_fn),
                    (move_k, move_fn),
                    (read_text_k, read_text_fn),
                    (open_k, open_fn),
                    (nav_k, navigate_fn),
                    (fetch_k, fetch_fn),
                    (storage_k, storage_obj),
                    (settings_k, settings_obj),
                ]);
                host.register_module("@openexplorer", mod_obj);
                Ok(())
            })
            .start(move |ctx, mod_val, _| {
                let mut next = LoadedMeta {
                    name: fallback_name.clone(),
                    version: None,
                    description: None,
                    permissions: PluginPermissions::default(),
                    settings: Vec::new(),
                    commands: Vec::new(),
                };
                if let Some(obj) = JsObj::pin(ctx, mod_val) {
                    if let Some(name) = obj
                        .get_str(ctx, "name")
                        .map(|s| clean_meta_str(&s, 128))
                        .filter(|s| !s.is_empty())
                    {
                        next.name = name;
                    }
                    next.version = obj
                        .get_str(ctx, "version")
                        .map(|s| clean_meta_str(&s, 64))
                        .filter(|s| !s.is_empty());
                    next.description = obj
                        .get_str(ctx, "description")
                        .map(|s| clean_meta_str(&s, 512))
                        .filter(|s| !s.is_empty());
                    if let Some(perms_val) = obj.get(ctx, "permissions")
                        && let Some(perms_obj) = JsObj::pin(ctx, perms_val)
                    {
                        let read_files = perms_obj
                            .get(ctx, "readFiles")
                            .is_some_and(|v| Data::from_val(ctx, v).as_bool() == Some(true));
                        let open_files = perms_obj
                            .get(ctx, "openFiles")
                            .is_some_and(|v| Data::from_val(ctx, v).as_bool() == Some(true));
                        let mut network = Vec::new();
                        if let Some(net_val) = perms_obj.get(ctx, "network")
                            && let Some(len) = ctx.array_len(net_val)
                        {
                            for i in 0..len.min(MAX_NETWORK_HOSTS * 2) {
                                if let Some(elem) = ctx.array_get(net_val, i)
                                    && let Some(s) = ctx.as_str(elem)
                                {
                                    network.push(s);
                                }
                            }
                        }
                        next.permissions = PluginPermissions {
                            read_files,
                            open_files,
                            network,
                        }
                        .normalized();
                    }
                    if let Some(s_val) = obj.get(ctx, "settings")
                        && let Some(len) = ctx.array_len(s_val)
                    {
                        let mut raw_settings = Vec::with_capacity(len.min(MAX_PLUGIN_SETTINGS * 2));
                        for i in 0..len.min(MAX_PLUGIN_SETTINGS * 2) {
                            let Some(item_val) = ctx.array_get(s_val, i) else { continue };
                            let Some(item) = JsObj::pin(ctx, item_val) else { continue };
                            let Some(sid) = item.get_str(ctx, "id") else { continue };
                            let label = item.get_str(ctx, "label").unwrap_or_default();
                            let description = item.get_str(ctx, "description").unwrap_or_default();
                            let secret = item
                                .get(ctx, "secret")
                                .is_some_and(|v| Data::from_val(ctx, v).as_bool() == Some(true));
                            raw_settings.push(PluginSettingDef {
                                id: sid,
                                label,
                                description,
                                secret,
                            });
                        }
                        next.settings = sanitize_setting_defs(raw_settings);
                    }
                    if let Some(arr) = obj.get(ctx, "commands")
                        && let Some(len) = ctx.array_len(arr)
                    {
                        for i in 0..len {
                            let Some(item_val) = ctx.array_get(arr, i) else { continue };
                            let Some(item) = JsObj::pin(ctx, item_val) else { continue };
                            let Some(cmd_id) = item.get_str(ctx, "id") else { continue };
                            let Some(label) = item.get_str(ctx, "label") else { continue };
                            let scope = match item.get_str(ctx, "scope").as_deref() {
                                Some("selection") => CommandScope::Selection,
                                Some("any") => CommandScope::Any,
                                _ => CommandScope::Folder,
                            };
                            let view = item.get_fn(ctx, "view");
                            let run = item.get_fn(ctx, "run");
                            let on_zoom = item.get_fn(ctx, "onZoom");
                            next.commands.push(PluginCommand {
                                id: cmd_id,
                                label,
                                scope,
                                view,
                                run,
                                on_zoom,
                            });
                        }
                    }
                }
                *declared_start.lock().unwrap_or_else(|e| e.into_inner()) = next.permissions.clone();
                *setting_defs_start.lock().unwrap_or_else(|e| e.into_inner()) = next.settings.clone();
                *meta_ref.borrow_mut() = next;
                Ok(())
            })
            .node(
                HostNode::new("image", move |args| {
                    let raw_path = args.string("path").unwrap_or("").to_owned();
                    let raw_url = args.string("url").unwrap_or("").to_owned();
                    let w = args.number("w").unwrap_or(0.0).max(0.0) as f32;
                    let h = args.number("h").unwrap_or(0.0).max(0.0) as f32;
                    let radius = args.number("radius").unwrap_or(0.0).max(0.0) as f32;
                    let mut node = el().size(w, h);
                    if radius > 0.0 {
                        node = node.radius(radius);
                    }
                    if w <= 0.0 || h <= 0.0 {
                        return Ok(node);
                    }
                    if !raw_path.is_empty() {
                        let roots = roots_node.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        if !check_confined_lexical(Path::new(&raw_path), &roots) {
                            return Ok(node);
                        }
                        let roots_ver = gen_node.load(Ordering::Acquire);
                        let key = (roots_ver, raw_path.clone());
                        let state = {
                            let mut map = verified_node.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(existing) = map.get(&key) {
                                Some(existing.clone())
                            } else {
                                map.insert(key.clone(), VerifyState::Pending);
                                None
                            }
                        };
                        match state {
                            Some(VerifyState::Allowed(canon)) => {
                                node = draw_scaled_image(&images_node, &canon, w, h, node, &pending_imgs);
                            }
                            Some(VerifyState::Pending | VerifyState::Denied | VerifyState::Cooldown(_)) => {}
                            None => {
                                let verified_bg = verified_node.clone();
                                let gen_bg = gen_node.clone();
                                let ver_bg = verify_ver_node.clone();
                                let waker_bg = waker_node.clone();
                                let guard = PendingGuard::new(&ops_node);
                                rune_psychoscript::spawn_blocking(move || {
                                    let result = verify_image_path(Path::new(&raw_path), &roots);
                                    let mut inserted = false;
                                    {
                                        let mut map = verified_bg.lock().unwrap_or_else(|e| e.into_inner());
                                        if gen_bg.load(Ordering::Acquire) == roots_ver {
                                            let next = match result {
                                                Ok(canon) => VerifyState::Allowed(canon),
                                                Err(_) => VerifyState::Denied,
                                            };
                                            map.insert(key, next);
                                            ver_bg.fetch_add(1, Ordering::Release);
                                            inserted = true;
                                        }
                                    }
                                    drop(guard);
                                    if inserted && let Some(waker) = &waker_bg {
                                        waker();
                                    }
                                });
                            }
                        }
                        return Ok(node);
                    }
                    if raw_url.is_empty() || !alive_img_node.load(Ordering::Acquire) {
                        return Ok(node);
                    }
                    let Ok((host, _, _)) = parse_fetch_origin(&raw_url) else {
                        return Ok(node);
                    };
                    if !effective_perms(&dec_img_node, &gr_img_node).is_network_allowed(&host) {
                        return Ok(node);
                    }
                    let Some(cache_dir) = img_cache_dir.clone() else {
                        return Ok(node);
                    };
                    let state = {
                        let mut map = remote_images_node.lock().unwrap_or_else(|e| e.into_inner());
                        match map.get(&raw_url) {
                            Some(VerifyState::Cooldown(until)) if std::time::Instant::now() >= until => {
                                map.insert(raw_url.clone(), VerifyState::Pending);
                                None
                            }
                            Some(existing) => Some(existing),
                            None => {
                                map.insert(raw_url.clone(), VerifyState::Pending);
                                None
                            }
                        }
                    };
                    match state {
                        Some(VerifyState::Allowed(cached_path)) => {
                            node = draw_scaled_image(&images_node, &cached_path, w, h, node, &pending_imgs);
                        }
                        Some(VerifyState::Pending | VerifyState::Denied | VerifyState::Cooldown(_)) => {}
                        None => {
                            let remote_bg = remote_images_node.clone();
                            let dec_bg = dec_img_node.clone();
                            let gr_bg = gr_img_node.clone();
                            let alive_bg = alive_img_node.clone();
                            let cache_lock_bg = cache_lock_node.clone();
                            let ver_bg = verify_ver_node.clone();
                            let waker_bg = waker_node.clone();
                            let guard = PendingGuard::new(&ops_node);
                            rune_psychoscript::spawn_blocking(move || {
                                use sha2::Digest as _;
                                let (outcome, evicted) = if !alive_bg.load(Ordering::Acquire)
                                    || !effective_perms(&dec_bg, &gr_bg).is_network_allowed(&host)
                                {
                                    (None, Vec::new())
                                } else {
                                    let hash = hex::encode(sha2::Sha256::digest(raw_url.as_bytes()));
                                    let dest = cache_dir.join(format!("{hash}.img"));
                                    let valid_existing = std::fs::symlink_metadata(&dest)
                                        .ok()
                                        .is_some_and(|m| {
                                            !m.file_type().is_symlink()
                                                && m.is_file()
                                                && m.len() <= MAX_IMAGE_FETCH_BYTES as u64
                                                && imagesize::size(&dest).is_ok_and(|sz| {
                                                    (1..=MAX_IMAGE_DIMENSION).contains(&sz.width)
                                                        && (1..=MAX_IMAGE_DIMENSION).contains(&sz.height)
                                                })
                                        });
                                    if valid_existing {
                                        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&dest) {
                                            let _ = f.set_modified(std::time::SystemTime::now());
                                        }
                                        (Some(VerifyState::Allowed(dest)), Vec::new())
                                    } else {
                                        match fetch_image_bytes_confined(
                                            &raw_url,
                                            || effective_perms(&dec_bg, &gr_bg),
                                            || alive_bg.load(Ordering::Acquire),
                                        ) {
                                            Ok(bytes) => {
                                                if !alive_bg.load(Ordering::Acquire)
                                                    || !effective_perms(&dec_bg, &gr_bg).is_network_allowed(&host)
                                                {
                                                    (None, Vec::new())
                                                } else {
                                                    let _cache_guard =
                                                        cache_lock_bg.lock().unwrap_or_else(|e| e.into_inner());
                                                    if !alive_bg.load(Ordering::Acquire) {
                                                        (None, Vec::new())
                                                    } else if atomic_write_bytes(&dest, &bytes, false).is_ok() {
                                                        let evicted = prune_image_cache_dir(&cache_dir, Some(&dest));
                                                        (Some(VerifyState::Allowed(dest)), evicted)
                                                    } else {
                                                        (
                                                            Some(VerifyState::Cooldown(
                                                                std::time::Instant::now() + REMOTE_IMAGE_RETRY_COOLDOWN,
                                                            )),
                                                            Vec::new(),
                                                        )
                                                    }
                                                }
                                            }
                                            Err(FetchImageError::Permanent) => (Some(VerifyState::Denied), Vec::new()),
                                            Err(FetchImageError::Transient) => (
                                                Some(VerifyState::Cooldown(
                                                    std::time::Instant::now() + REMOTE_IMAGE_RETRY_COOLDOWN,
                                                )),
                                                Vec::new(),
                                            ),
                                        }
                                    }
                                };
                                let redraw = matches!(outcome, Some(VerifyState::Allowed(_)));
                                {
                                    let mut map = remote_bg.lock().unwrap_or_else(|e| e.into_inner());
                                    map.remove_paths(&evicted);
                                    match outcome {
                                        Some(st) => map.insert(raw_url, st),
                                        None => map.remove(&raw_url),
                                    }
                                    if redraw {
                                        ver_bg.fetch_add(1, Ordering::Release);
                                    }
                                }
                                drop(guard);
                                if redraw && let Some(waker) = &waker_bg {
                                    waker();
                                }
                            });
                        }
                    }
                    Ok(node)
                })
                .props(|name| matches!(name, "path" | "url" | "w" | "h" | "radius")),
            );

        let script = Script::with_options(id, sources, opts);
        if let Some(waker) = &self.waker {
            script.set_waker(waker.clone());
        }
        if let Some(err) = script.error() {
            openexplorer_gdrive::log(&format!("plugin {id}: failed to start: {err}"));
        }
        Ok(script)
    }

    /// Updates cached metadata for `id` so disabled plugins updated from the catalog immediately
    /// reflect their new version, description, and declared permissions before being re-enabled.
    #[cfg(test)]
    pub fn cache_catalog_meta(
        &mut self,
        id: &str,
        name: &str,
        version: &str,
        description: &str,
        permissions: PluginPermissions,
    ) {
        let settings = self
            .state
            .meta
            .get(id)
            .map(|c| c.settings.clone())
            .unwrap_or_default();
        self.state.meta.insert(
            id.to_string(),
            CachedMeta {
                name: name.to_string(),
                version: (!version.trim().is_empty()).then(|| version.to_string()),
                description: (!description.trim().is_empty()).then(|| description.to_string()),
                permissions: permissions.normalized(),
                settings,
            },
        );
        self.save_state();
    }

    /// Updates declared settings values for plugin `id` live (saving secrets to OS keyring).
    pub fn set_plugin_settings(&mut self, id: &str, values: BTreeMap<String, String>) -> Result<(), String> {
        let Some(pi) = self.index_of(id) else {
            return Err(t!("plugins.err_not_found").into());
        };
        let defs = self.plugins[pi].settings_defs();
        let mut validated = Vec::with_capacity(defs.len());
        for def in &defs {
            let trimmed = values
                .get(&def.id)
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if trimmed.len() > MAX_SETTING_VAL_BYTES {
                return Err(tr!("plugins.err_setting_too_long", label = def.label.as_str()));
            }
            if trimmed.chars().any(char::is_control) {
                return Err(tr!("plugins.err_setting_control_chars", label = def.label.as_str()));
            }
            validated.push((def, trimmed));
        }

        let mut plain = BTreeMap::new();
        let mut effective = BTreeMap::new();
        for (def, trimmed) in validated {
            if def.secret {
                save_setting_secret(id, &def.id, &trimmed)?;
                if !trimmed.is_empty() {
                    effective.insert(def.id.clone(), trimmed);
                }
            } else if !trimmed.is_empty() {
                plain.insert(def.id.clone(), trimmed.clone());
                effective.insert(def.id.clone(), trimmed);
            }
        }
        if plain.is_empty() {
            self.state.settings.remove(id);
        } else {
            self.state.settings.insert(id.to_string(), plain);
        }
        *self.plugins[pi]
            .setting_values
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = effective;
        self.verify_ver.fetch_add(1, Ordering::Release);
        self.save_state();
        if let Some(w) = &self.waker {
            w();
        }
        Ok(())
    }

    /// Updates user-granted permissions for plugin `id` immediately without restarting its VM.
    pub fn set_permissions(&mut self, id: &str, approved: PluginPermissions) {
        let mut norm = approved.normalized();
        if let Some(pi) = self.index_of(id) {
            let declared = self.plugins[pi].declared_permissions();
            norm = declared.effective_against(&norm);
            *self.plugins[pi]
                .granted_perms
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = norm.clone();
            self.plugins[pi]
                .remote_images
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        }
        if norm.is_empty() {
            self.state.granted.remove(id);
        } else {
            self.state.granted.insert(id.to_string(), norm);
        }
        self.verify_ver.fetch_add(1, Ordering::Release);
        self.save_state();
        if let Some(w) = &self.waker {
            w();
        }
    }

    /// Applies verified catalog metadata and approved permissions, reloads plugins from disk,
    /// trims grants against declared permissions, and persists plugin state in one pass.
    pub fn finish_catalog_install(
        &mut self,
        id: &str,
        name: &str,
        version: &str,
        description: &str,
        permissions: PluginPermissions,
        approved: Option<PluginPermissions>,
    ) {
        let existing_settings = self
            .state
            .meta
            .get(id)
            .map(|c| sanitize_setting_defs(c.settings.clone()))
            .unwrap_or_default();
        self.state.meta.insert(
            id.to_string(),
            CachedMeta {
                name: name.to_string(),
                version: (!version.trim().is_empty()).then(|| version.to_string()),
                description: (!description.trim().is_empty()).then(|| description.to_string()),
                permissions: permissions.normalized(),
                settings: existing_settings,
            },
        );
        if let Some(perms) = approved {
            let norm = perms.normalized();
            if norm.is_empty() {
                self.state.granted.remove(id);
            } else {
                self.state.granted.insert(id.to_string(), norm);
            }
        }
        self.reload();
        if let Some(pi) = self.index_of(id) {
            let declared = self.plugins[pi].declared_permissions();
            let current = self.plugins[pi].granted_permissions();
            let trimmed = declared.effective_against(&current);
            *self.plugins[pi]
                .granted_perms
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = trimmed.clone();
            if trimmed.is_empty() {
                self.state.granted.remove(id);
            } else {
                self.state.granted.insert(id.to_string(), trimmed);
            }
        }
        self.save_state();
    }

    /// Snapshots `(plugin_id, command_ids)` before a reload or uninstall so active/inactive pane
    /// views can be remapped accurately even when alphabetical indices shift.
    pub fn view_snapshot(&self) -> Vec<(String, Vec<String>)> {
        self.plugins
            .iter()
            .map(|p| {
                let cmds = p.commands().iter().map(|c| c.id.clone()).collect();
                (p.id.clone(), cmds)
            })
            .collect()
    }

    /// Resolves `(plugin_id, cmd_id)` to current `(pi, ci)` if that plugin exists and is enabled.
    pub fn find_command(&self, plugin_id: &str, cmd_id: &str) -> Option<(usize, usize)> {
        let pi = self.index_of(plugin_id)?;
        let plugin = &self.plugins[pi];
        if !plugin.enabled {
            return None;
        }
        let ci = plugin.commands().iter().position(|c| c.id == cmd_id)?;
        Some((pi, ci))
    }

    /// Enables or disables plugin `id`, tearing down or starting its JS VM and saving state.
    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<(), String> {
        let Some(pi) = self.index_of(id) else {
            return Err(t!("plugins.err_not_found").into());
        };
        if !enabled {
            self.state.disabled.insert(id.to_string());
            let plugin = &mut self.plugins[pi];
            plugin.enabled = false;
            plugin.alive.store(false, Ordering::Release);
            plugin.script = None;
            plugin.static_error = None;
            plugin.action_roots.lock().unwrap_or_else(|e| e.into_inner()).clear();
            plugin.remote_images.lock().unwrap_or_else(|e| e.into_inner()).clear();
            let cached = {
                let mut m = plugin.meta.borrow_mut();
                m.commands.clear();
                CachedMeta {
                    name: m.name.clone(),
                    version: m.version.clone(),
                    description: m.description.clone(),
                    permissions: m.permissions.clone(),
                    settings: m.settings.clone(),
                }
            };
            self.state.meta.insert(id.to_string(), cached);
            self.verify_ver.fetch_add(1, Ordering::Release);
            self.save_state();
            return Ok(());
        }

        let dir = self.plugins[pi].dir.clone();
        if !dir.is_dir() {
            return Err(t!("plugins.err_folder_missing").into());
        }
        self.state.disabled.remove(id);
        self.plugins[pi].script = None;
        self.plugins[pi].alive.store(false, Ordering::Release);
        self.plugins[pi].action_roots.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.plugins[pi].remote_images.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let meta_rc = self.plugins[pi].meta.clone();
        let roots_rc = self.plugins[pi].action_roots.clone();
        let dec_rc = self.plugins[pi].declared_perms.clone();
        let gr_rc = self.plugins[pi].granted_perms.clone();
        let sdefs_rc = self.plugins[pi].setting_defs.clone();
        let svals_rc = self.plugins[pi].setting_values.clone();
        let cache_lock_rc = self.plugins[pi].cache_lock.clone();
        let remote_images_rc = self.plugins[pi].remote_images.clone();
        let prev_dec = dec_rc.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let prev_gr = gr_rc.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let prev_defs = sdefs_rc.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let prev_cached_settings = sanitize_setting_defs(
            self.state
                .meta
                .get(id)
                .map(|c| c.settings.clone())
                .unwrap_or_default(),
        );
        *dec_rc.lock().unwrap_or_else(|e| e.into_inner()) = PluginPermissions::default();
        *gr_rc.lock().unwrap_or_else(|e| e.into_inner()) = PluginPermissions::default();
        *sdefs_rc.lock().unwrap_or_else(|e| e.into_inner()) = prev_cached_settings.clone();
        let stored_plain = self.state.settings.get(id).cloned().unwrap_or_default();
        let granted_raw = self.state.granted.get(id).cloned().unwrap_or_default().normalized();
        let fresh_alive = Arc::new(AtomicBool::new(true));
        let (script, static_error) = match self.load_script(
            id,
            &dir,
            &meta_rc,
            &roots_rc,
            &dec_rc,
            &gr_rc,
            &sdefs_rc,
            &svals_rc,
            &stored_plain,
            &fresh_alive,
            &cache_lock_rc,
            &remote_images_rc,
        ) {
            Ok(s) => {
                let m = meta_rc.borrow();
                let _ = reconcile_settings_schema(
                    id,
                    &prev_cached_settings,
                    &m.settings,
                    &mut self.state.settings,
                    &svals_rc,
                );
                let current_plain = self.state.settings.get(id).cloned().unwrap_or_default();
                let effective_vals = resolve_effective_settings(id, &m.settings, &current_plain);
                *svals_rc.lock().unwrap_or_else(|e| e.into_inner()) = effective_vals;
                let trimmed = m.permissions.effective_against(&granted_raw);
                *gr_rc.lock().unwrap_or_else(|e| e.into_inner()) = trimmed.clone();
                if trimmed != granted_raw {
                    if trimmed.is_empty() {
                        self.state.granted.remove(id);
                    } else {
                        self.state.granted.insert(id.to_string(), trimmed);
                    }
                }
                self.state.meta.insert(
                    id.to_string(),
                    CachedMeta {
                        name: m.name.clone(),
                        version: m.version.clone(),
                        description: m.description.clone(),
                        permissions: m.permissions.clone(),
                        settings: m.settings.clone(),
                    },
                );
                (Some(s), None)
            }
            Err(err) => {
                fresh_alive.store(false, Ordering::Release);
                *dec_rc.lock().unwrap_or_else(|e| e.into_inner()) = prev_dec;
                *gr_rc.lock().unwrap_or_else(|e| e.into_inner()) = prev_gr;
                *sdefs_rc.lock().unwrap_or_else(|e| e.into_inner()) = prev_defs;
                (None, Some(err))
            }
        };
        let plugin = &mut self.plugins[pi];
        plugin.alive = fresh_alive;
        plugin.enabled = true;
        plugin.script = script;
        plugin.static_error = static_error;
        self.verify_ver.fetch_add(1, Ordering::Release);
        self.save_state();
        Ok(())
    }

    /// Removes plugin `id` from disk (refusing symlinks) and unloads its VM.
    pub fn uninstall(&mut self, id: &str) -> Result<String, String> {
        if !is_safe_plugin_folder_name(id) {
            return Err(t!("plugins.err_invalid_id").into());
        }
        let dir = self.dir();
        if let Ok(meta) = std::fs::symlink_metadata(&dir)
            && (meta.file_type().is_symlink() || !meta.is_dir())
        {
            return Err(t!("plugins.err_dir_not_dir").into());
        }
        let target = dir.join(id);
        if let Ok(meta) = std::fs::symlink_metadata(&target) {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(t!("plugins.err_remove_symlink").into());
            }
            std::fs::remove_dir_all(&target).map_err(|e| e.to_string())?;
        }
        let name = self
            .index_of(id)
            .map(|pi| self.plugins[pi].name().to_string())
            .unwrap_or_else(|| id.to_string());
        let cache_lock_arc = if let Some(pi) = self.index_of(id) {
            let plugin = &self.plugins[pi];
            plugin.alive.store(false, Ordering::Release);
            plugin.remote_images.lock().unwrap_or_else(|e| e.into_inner()).clear();
            for def in plugin.settings_defs() {
                if def.secret {
                    let _ = save_setting_secret(id, &def.id, "");
                }
            }
            Some(plugin.cache_lock.clone())
        } else {
            None
        };
        self.plugins.retain(|p| p.id != id);
        self.state.disabled.remove(id);
        self.state.meta.remove(id);
        self.state.granted.remove(id);
        self.state.settings.remove(id);
        if let Some(sf) = self.storage_file(id) {
            let _ = std::fs::remove_file(sf);
        }
        let _cache_guard = cache_lock_arc
            .as_ref()
            .map(|l| l.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(ic_dir) = self.image_cache_dir(id)
            && let Ok(meta) = std::fs::symlink_metadata(&ic_dir)
            && !meta.file_type().is_symlink()
            && meta.is_dir()
        {
            let _ = std::fs::remove_dir_all(ic_dir);
        }
        self.verify_ver.fetch_add(1, Ordering::Release);
        self.save_state();
        Ok(name)
    }

    /// Reconciles `pane.plugin_view` on active panes and inactive tabs, remapping `(pi, ci)` across
    /// alphabetical shifts when `prev` is supplied and clearing views whose command stopped existing.
    pub fn reconcile_views(
        &self,
        prev: Option<&[(String, Vec<String>)]>,
        panes: &mut [crate::model::Pane],
        tabs: &mut [crate::tabs::PaneTabs],
    ) {
        let tab_panes = tabs
            .iter_mut()
            .flat_map(|t| t.items.iter_mut())
            .filter_map(|slot| slot.pane.as_mut());
        for pane in panes.iter_mut().chain(tab_panes) {
            let Some((pi, ci, moves)) = pane.plugin_view else {
                continue;
            };
            let next = match prev {
                Some(snap) => snap.get(pi).and_then(|(pid, cmds)| {
                    let cid = cmds.get(ci)?;
                    let (new_pi, new_ci) = self.find_command(pid, cid)?;
                    let valid = self.plugins[new_pi]
                        .commands()
                        .get(new_ci)
                        .is_some_and(|c| c.view.is_some());
                    valid.then_some((new_pi, new_ci, moves))
                }),
                None => self
                    .plugins
                    .get(pi)
                    .is_some_and(|p| p.enabled && p.commands().get(ci).is_some_and(|c| c.view.is_some()))
                    .then_some((pi, ci, moves)),
            };
            pane.plugin_view = next;
        }
    }

    /// Clears `pane.plugin_view` on any pane whose active plugin command was disabled or removed.
    #[cfg(test)]
    pub fn reconcile_pane_views(&self, panes: &mut [crate::model::Pane]) {
        self.reconcile_views(None, panes, &mut []);
    }

    /// Returns the latest unhandled async runtime error reported by any plugin script, if any.
    pub fn take_error(&self) -> Option<String> {
        self.last_error.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Whether plugin `id` currently exists and is enabled.
    pub fn is_plugin_enabled(&self, id: &str) -> bool {
        self.index_of(id).is_some_and(|pi| self.plugins[pi].enabled)
    }

    /// Whether plugin `id` is currently enabled and holds effective `openFiles` permission.
    pub fn plugin_allows_open(&self, id: &str) -> bool {
        self.index_of(id).is_some_and(|pi| {
            let p = &self.plugins[pi];
            p.enabled && effective_perms(&p.declared_perms, &p.granted_perms).open_files
        })
    }

    /// Collects permitted roots for a specific plugin (`allowed_roots` + its own `action_roots`).
    pub fn roots_for_plugin(&self, id: &str) -> Vec<PathBuf> {
        let mut roots = self.allowed_roots.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(pi) = self.index_of(id) {
            let ars = self.plugins[pi].action_roots.lock().unwrap_or_else(|e| e.into_inner());
            for ar in ars.iter() {
                if !roots.iter().any(|r| r == ar) {
                    roots.push(ar.clone());
                }
            }
        }
        roots
    }

    /// Dispatches a `Ctrl+wheel` or pinch zoom delta to `onZoom(delta)` on plugin `pi`, command `ci`.
    pub fn dispatch_zoom(&self, pi: usize, ci: usize, delta: f64) -> bool {
        if !delta.is_finite() || delta == 0.0 {
            return false;
        }
        let Some(plugin) = self.plugins.get(pi) else {
            return false;
        };
        if !plugin.enabled {
            return false;
        }
        let Some(script) = &plugin.script else {
            return false;
        };
        if script.error().is_some() {
            return false;
        }
        let on_zoom = {
            let meta = plugin.meta.borrow();
            meta.commands.get(ci).and_then(|c| c.on_zoom.clone())
        };
        let Some(on_zoom) = on_zoom else {
            return false;
        };
        if let Err(err) = script.eval_fn(&on_zoom, &[Data::Number(delta)]) {
            openexplorer_gdrive::log(&format!("plugin {}: onZoom error: {err}", plugin.id));
        }
        self.verify_ver.fetch_add(1, Ordering::Release);
        true
    }

    /// Collects all currently permitted roots (active views + active open command folders).
    pub fn current_roots(&self) -> Vec<PathBuf> {
        let mut roots = self.allowed_roots.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for plugin in &self.plugins {
            let ars = plugin.action_roots.lock().unwrap_or_else(|e| e.into_inner());
            for ar in ars.iter() {
                if !roots.iter().any(|r| r == ar) {
                    roots.push(ar.clone());
                }
            }
        }
        roots
    }

    /// Re-validates a previously queued `MovePrompt` right before starting `local_transfer`
    /// so TOCTOU swaps or closed-folder moves cannot bypass symlink or root confinement.
    pub fn revalidate_move(&self, sources: &[PathBuf], dst: &Path) -> Result<Vec<PathBuf>, String> {
        let roots = self.current_roots();
        let clean_to = normalize_lexical(dst)
            .ok_or_else(|| "path traversal (`..`) is not allowed".to_string())?;
        let to_meta = std::fs::symlink_metadata(&clean_to).map_err(|e| e.to_string())?;
        if to_meta.file_type().is_symlink() || !to_meta.is_dir() {
            return Err("destination folder is no longer valid".into());
        }
        let canon_to = check_confined_no_symlinks(&clean_to, &roots)?;
        let mut live_sources = Vec::with_capacity(sources.len());
        let mut seen = HashSet::new();
        for src in sources {
            let Some(clean_src) = normalize_lexical(src) else {
                continue;
            };
            let Ok(meta) = std::fs::symlink_metadata(&clean_src) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            let Ok(canon_src) = check_confined_no_symlinks(&clean_src, &roots) else {
                continue;
            };
            let Some(parent) = clean_src.parent() else {
                continue;
            };
            let Ok(canon_parent) = check_confined_no_symlinks(parent, &roots) else {
                continue;
            };
            if canon_parent != canon_to && seen.insert(canon_src) {
                live_sources.push(clean_src);
            }
        }
        Ok(live_sources)
    }

    /// Updates the allowed filesystem roots to `roots` for custom views, clearing any plugin's
    /// temporary action roots whose folders are no longer open in a local Explore pane.
    pub fn sync_roots(&self, roots: Vec<PathBuf>, open_local_roots: &[PathBuf]) {
        for plugin in &self.plugins {
            let mut ars = plugin.action_roots.lock().unwrap_or_else(|e| e.into_inner());
            ars.retain(|dir| open_local_roots.iter().any(|open| open == dir));
        }
        let mut cur = self.allowed_roots.lock().unwrap_or_else(|e| e.into_inner());
        if *cur == roots {
            return;
        }
        *cur = roots;
        drop(cur);
        self.roots_gen.fetch_add(1, Ordering::Release);
        self.verified_images.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.pending_images.borrow_mut().clear();
    }

    /// Runs plugin `pi`, command `ci`'s action function `run(folder, selection)` on local `folder`.
    pub fn run_command(
        &self,
        pi: usize,
        ci: usize,
        folder: &Path,
        selection: &[PathBuf],
        tx: Option<&mut Tx>,
    ) -> Result<(), String> {
        let Some(plugin) = self.plugins.get(pi) else {
            return Err("plugin not found".into());
        };
        if !plugin.enabled {
            return Err("plugin is disabled".into());
        }
        let Some(script) = &plugin.script else {
            return Err("plugin failed to start".into());
        };
        let run_fn = {
            let meta = plugin.meta.borrow();
            meta.commands.get(ci).and_then(|c| c.run.clone())
        };
        let Some(run_fn) = run_fn else {
            return Err("plugin command has no run handler".into());
        };
        let folder_buf = folder.to_path_buf();
        let added = {
            let mut ars = plugin.action_roots.lock().unwrap_or_else(|e| e.into_inner());
            if !ars.iter().any(|r| r == &folder_buf) {
                ars.push(folder_buf.clone());
                true
            } else {
                false
            }
        };
        let sel_list = Data::List(
            selection
                .iter()
                .map(|p| Data::String(p.to_string_lossy().into_owned()))
                .collect(),
        );
        let res = script
            .spawn_fn(
                &run_fn,
                &[Data::String(folder.to_string_lossy().into_owned()), sel_list],
                tx,
            )
            .map_err(|e| e.message);
        if res.is_err() && added {
            plugin
                .action_roots
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|r| r != &folder_buf);
        }
        res
    }

    /// Advances plugin timers and async host completions; returns `true` when any script changed.
    pub fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        self.pending_images.borrow_mut().retain(|img| !img.is_ready());
        let cur_verify = self.verify_ver.load(Ordering::Acquire);
        let mut changed = cur_verify != self.polled_verify_ver;
        self.polled_verify_ver = cur_verify;
        for plugin in &self.plugins {
            if plugin.enabled
                && let Some(script) = &plugin.script
            {
                changed |= script.poll(now, tx);
            }
        }
        changed
    }

    /// Whether background `@openexplorer` work and requested cover decodes have settled (for `--settle`).
    pub fn settled(&self) -> bool {
        if self.pending_ops.load(Ordering::Acquire) > 0 {
            return false;
        }
        if self.rendered_verify_ver.get() != self.verify_ver.load(Ordering::Acquire) {
            return false;
        }
        let mut imgs = self.pending_images.borrow_mut();
        imgs.retain(|img| !img.is_ready());
        imgs.is_empty()
    }

    /// Renders plugin `pi`, command `ci`'s custom view for local `folder` in pane `p`.
    pub fn render_pane_view(&self, p: usize, pi: usize, ci: usize, folder: &Path, listing_ver: u64, dark: bool) -> El {
        let Some(plugin) = self.plugins.get(pi) else {
            return el().w_full().grow(1.0);
        };
        if !plugin.enabled {
            return el().w_full().grow(1.0);
        }
        let Some(script) = &plugin.script else {
            return el().w_full().grow(1.0);
        };
        let cur_verify = self.verify_ver.load(Ordering::Acquire);
        self.rendered_verify_ver.set(cur_verify);
        if let Some(err) = script.error() {
            return wrap_pane_el(p, false, script.error_card::<State>(&err, dark));
        }
        let (view_fn, has_zoom) = {
            let meta = plugin.meta.borrow();
            match meta.commands.get(ci) {
                Some(c) => (c.view.clone(), c.on_zoom.is_some()),
                None => (None, false),
            }
        };
        let Some(view_fn) = view_fn else {
            return el().w_full().grow(1.0);
        };
        let ver = mix_version(
            script.version(),
            folder,
            ci,
            listing_ver,
            cur_verify,
        );
        let id = format!("pane-{p}-{ci}");
        let args = [
            Data::String(folder.to_string_lossy().into_owned()),
            Data::Integer(i64::try_from(listing_ver).unwrap_or(i64::MAX)),
        ];
        match script.render_fn::<State>(&id, ver, dark, &view_fn, &args) {
            Ok(Some(rendered)) => wrap_pane_el(p, has_zoom, rendered),
            Ok(None) => el().w_full().grow(1.0),
            Err(err) => wrap_pane_el(p, false, script.error_card::<State>(&err, dark)),
        }
    }
}

pub(crate) struct PendingGuard(Arc<AtomicUsize>);

impl PendingGuard {
    fn new(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::Release);
        PendingGuard(counter.clone())
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

fn wrap_pane_el(p: usize, has_zoom: bool, child: El) -> El {
    let mut box_el = el().key(format!("plugin-pane-{p}")).w_full().grow(1.0).min_h(0.0);
    if has_zoom {
        box_el = box_el
            .on_wheel(move |s: &mut State, e: rune::WheelEvent, _tx: &mut Tx| {
                if !(e.mods.ctrl || e.mods.cmd) {
                    return false;
                }
                let delta = if e.dy > 0.0 {
                    1.0
                } else if e.dy < 0.0 {
                    -1.0
                } else {
                    return true;
                };
                if let Some((pi, ci, _)) = s.panes[p].plugin_view {
                    let _ = s.plugins.dispatch_zoom(pi, ci, delta);
                }
                true
            })
            .on_magnify(move |s: &mut State, e: rune::MagnifyEvent, _tx: &mut Tx| {
                if !e.delta.is_finite() || e.delta.abs() < 0.001 {
                    return false;
                }
                let step = (f64::from(e.delta) * 4.0).clamp(-2.0, 2.0);
                if let Some((pi, ci, _)) = s.panes[p].plugin_view {
                    let _ = s.plugins.dispatch_zoom(pi, ci, step);
                }
                true
            });
    }
    box_el.child(child)
}

fn mix_version(script_ver: u64, folder: &Path, cmd_idx: usize, listing_ver: u64, verify_ver: u64) -> u64 {
    let mut h = DefaultHasher::new();
    folder.hash(&mut h);
    cmd_idx.hash(&mut h);
    listing_ver.hash(&mut h);
    verify_ver.hash(&mut h);
    script_ver ^ h.finish().rotate_left(17)
}

pub(crate) fn effective_roots(
    shared: &Arc<Mutex<Vec<PathBuf>>>,
    action_roots: &Arc<Mutex<Vec<PathBuf>>>,
) -> Vec<PathBuf> {
    let mut roots = shared.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let ars = action_roots.lock().unwrap_or_else(|e| e.into_inner());
    for ar in ars.iter() {
        if !roots.iter().any(|r| r == ar) {
            roots.push(ar.clone());
        }
    }
    roots
}

pub(crate) struct ValidatedMove {
    pub sources: Vec<PathBuf>,
    pub dst: PathBuf,
    pub folders: Vec<(String, usize)>,
    pub reload: Vec<Location>,
}

pub(crate) fn validate_move_request(
    raw_paths: &[String],
    raw_to: &str,
    roots: &[PathBuf],
) -> Result<ValidatedMove, String> {
    let raw_to_path = Path::new(raw_to);
    if !raw_to_path.is_absolute() {
        return Err("destination path must be absolute".into());
    }
    let clean_to = normalize_lexical(raw_to_path)
        .ok_or_else(|| "path traversal (`..`) is not allowed".to_string())?;
    let to_meta = std::fs::symlink_metadata(&clean_to).map_err(|e| e.to_string())?;
    if to_meta.file_type().is_symlink() {
        return Err("symlinks cannot be used as a move destination".into());
    }
    if !to_meta.is_dir() {
        return Err("destination path must be an existing folder".into());
    }
    let canon_to = check_confined_no_symlinks(&clean_to, roots)?;

    if raw_paths.is_empty() {
        return Ok(ValidatedMove {
            sources: Vec::new(),
            dst: clean_to,
            folders: Vec::new(),
            reload: Vec::new(),
        });
    }

    let mut sources = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut folder_counts: HashMap<String, usize> = HashMap::new();
    let mut reload_paths: Vec<PathBuf> = vec![clean_to.clone()];
    let mut reload_seen: HashSet<PathBuf> = HashSet::from([canon_to.clone()]);

    for raw_src in raw_paths {
        let src_path = Path::new(raw_src);
        if !src_path.is_absolute() {
            return Err("source path must be absolute".into());
        }
        let clean_src = normalize_lexical(src_path)
            .ok_or_else(|| "path traversal (`..`) is not allowed".to_string())?;
        let meta = std::fs::symlink_metadata(&clean_src).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            return Err("symlinks cannot be moved by plugins".into());
        }
        if !meta.is_file() {
            return Err("only regular files can be moved by plugins".into());
        }
        let parent = clean_src
            .parent()
            .ok_or_else(|| "source path has no parent folder".to_string())?;
        let canon_parent = check_confined_no_symlinks(parent, roots)?;
        let canon_src = check_confined_no_symlinks(&clean_src, roots)?;
        if !seen.insert(canon_src) {
            continue;
        }
        if canon_parent == canon_to {
            continue;
        }
        let label = canon_parent
            .strip_prefix(&canon_to)
            .ok()
            .and_then(|rel| rel.components().next())
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .or_else(|| parent.file_name().map(|n| n.to_string_lossy().into_owned()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| parent.display().to_string());
        *folder_counts.entry(label).or_default() += 1;
        if reload_seen.insert(canon_parent) {
            reload_paths.push(parent.to_path_buf());
        }
        sources.push(clean_src);
    }

    let mut folders: Vec<(String, usize)> = folder_counts.into_iter().collect();
    folders.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let reload = reload_paths.into_iter().map(Location::Local).collect();

    Ok(ValidatedMove {
        sources,
        dst: clean_to,
        folders,
        reload,
    })
}

/// Target point size passed to `ImageCache::file_scaled`, quantized into tiers so smooth
/// Ctrl+scroll resizing decodes at high enough detail without flooding the cache per pixel step.
pub(crate) fn scaled_cover_pt(w: f32, h: f32) -> f32 {
    let side = w.max(h);
    if !side.is_finite() || side <= 1.0 {
        return 1.0;
    }
    if side <= 128.0 {
        128.0
    } else if side <= 192.0 {
        192.0
    } else if side <= 288.0 {
        288.0
    } else if side <= 432.0 {
        432.0
    } else {
        ((side / 128.0).ceil() * 128.0).clamp(1.0, 2048.0)
    }
}

fn component_eq(a: Component<'_>, b: Component<'_>) -> bool {
    if crate::ops::IGNORES_CASE {
        a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// Whether `candidate` sits inside `root` (component-by-component, respecting platform case rules).
fn is_within_root(candidate: &Path, root: &Path) -> bool {
    let mut cand = candidate.components();
    for rc in root.components() {
        let Some(cc) = cand.next() else {
            return false;
        };
        if !component_eq(cc, rc) {
            return false;
        }
    }
    true
}

/// Normalizes a path without touching disk, rejecting `..` traversal and Windows verbatim/device prefixes (`\\?\`, `\\.\`).
fn normalize_lexical(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => return None,
            Component::CurDir => {}
            Component::Prefix(p)
                if matches!(
                    p.kind(),
                    Prefix::Verbatim(_)
                        | Prefix::VerbatimUNC(_, _)
                        | Prefix::VerbatimDisk(_)
                        | Prefix::DeviceNS(_)
                ) =>
            {
                return None;
            }
            other => out.push(other.as_os_str()),
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// Verifies `clean_path` sits inside a root both canonically and lexically with no intermediate symlinks.
fn check_confined_no_symlinks(clean_path: &Path, roots: &[PathBuf]) -> Result<PathBuf, String> {
    let canon = check_confined_disk(clean_path, roots)?;
    for root in roots {
        if let Some(norm_root) = normalize_lexical(root)
            && is_within_root(clean_path, &norm_root)
        {
            let root_comps = norm_root.components().count();
            let mut cur = PathBuf::new();
            for (i, comp) in clean_path.components().enumerate() {
                cur.push(comp.as_os_str());
                if i >= root_comps {
                    let meta = std::fs::symlink_metadata(&cur).map_err(|e| e.to_string())?;
                    if meta.file_type().is_symlink() {
                        return Err("symlinks are not allowed in plugin paths".into());
                    }
                }
            }
            return Ok(canon);
        }
    }
    Err("path is outside allowed plugin roots".into())
}

/// Zero-I/O lexical pre-check for `ui.image` on the UI thread (full symlink safety is checked off-thread).
pub(crate) fn check_confined_lexical(path: &Path, roots: &[PathBuf]) -> bool {
    let Some(norm_path) = normalize_lexical(path) else {
        return false;
    };
    roots.iter().any(|root| {
        normalize_lexical(root).is_some_and(|norm_root| is_within_root(&norm_path, &norm_root))
    })
}

/// Disk-backed confinement check for `@openexplorer` (`list`, `walk`) and `ui.image`.
pub(crate) fn check_confined_disk(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, String> {
    if normalize_lexical(path).is_none() {
        return Err("path traversal (`..`) is not allowed".into());
    }
    let canon = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    for root in roots {
        if let Ok(canon_root) = std::fs::canonicalize(root)
            && is_within_root(&canon, &canon_root)
        {
            return Ok(canon);
        }
    }
    Err("path is outside allowed plugin roots".into())
}

fn verify_image_path(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() {
        return Err("symlink images are not allowed".into());
    }
    let canon = check_confined_disk(path, roots)?;
    if !canon.is_file() {
        return Err("image path is not a regular file".into());
    }
    Ok(canon)
}

fn modified_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

pub(crate) fn list_dir_confined(path: &Path, roots: &[PathBuf]) -> Result<Vec<Data>, String> {
    let canon = check_confined_disk(path, roots)?;
    let rd = std::fs::read_dir(&canon).map_err(|e| e.to_string())?;
    let mut rows: Vec<(String, Data)> = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        let is_dir = meta.is_dir();
        let size = if is_dir { 0 } else { i64::try_from(meta.len()).unwrap_or(i64::MAX) };
        let modified = modified_secs(&meta);
        let mut map = BTreeMap::new();
        map.insert("name".into(), Data::String(name.clone()));
        map.insert("isDir".into(), Data::Bool(is_dir));
        map.insert("size".into(), Data::Integer(size));
        map.insert("modified".into(), Data::Integer(modified));
        rows.push((name, Data::Map(map)));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(rows.into_iter().map(|(_, d)| d).collect())
}

pub(crate) fn walk_dir_confined(path: &Path, roots: &[PathBuf], live: impl Fn() -> bool) -> Result<Vec<Data>, String> {
    let canon = check_confined_disk(path, roots)?;
    let mut stack = vec![(canon, String::new())];
    let mut rows: Vec<(String, Data)> = Vec::new();
    while let Some((dir, prefix)) = stack.pop() {
        if !live() {
            return Err("cancelled".into());
        }
        let rd = std::fs::read_dir(&dir).map_err(|e| e.to_string())?;
        for entry in rd.flatten() {
            if !live() {
                return Err("cancelled".into());
            }
            let child = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&child) else { continue };
            if meta.file_type().is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            if meta.is_dir() {
                stack.push((child, rel));
            } else if meta.is_file() {
                let size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
                let mut map = BTreeMap::new();
                map.insert("path".into(), Data::String(rel.clone()));
                map.insert("size".into(), Data::Integer(size));
                rows.push((rel, Data::Map(map)));
            }
        }
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(rows.into_iter().map(|(_, d)| d).collect())
}

fn effective_perms(
    declared: &Arc<Mutex<PluginPermissions>>,
    granted: &Arc<Mutex<PluginPermissions>>,
) -> PluginPermissions {
    let dec = declared.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let gr = granted.lock().unwrap_or_else(|e| e.into_inner()).clone();
    dec.effective_against(&gr)
}

fn data_to_json(d: &Data, depth: usize, budget: &mut usize) -> Result<serde_json::Value, String> {
    use serde_json::Value as J;
    if depth > MAX_STORAGE_DEPTH {
        return Err("plugin storage value exceeds maximum nesting depth".into());
    }
    let charge = |budget: &mut usize, cost: usize| -> Result<(), String> {
        *budget = budget
            .checked_sub(cost)
            .ok_or_else(|| "plugin storage size limit exceeded".to_string())?;
        Ok(())
    };
    charge(budget, 4)?;
    match d {
        Data::Nil => Ok(J::Null),
        Data::Bool(b) => Ok(J::Bool(*b)),
        Data::Integer(i) => Ok(J::from(*i)),
        Data::Number(n) => Ok(serde_json::Number::from_f64(*n).map_or(J::Null, J::Number)),
        Data::String(s) => {
            charge(budget, s.len())?;
            Ok(J::String(s.clone()))
        }
        Data::Bytes(b) => {
            charge(budget, b.len() * 4)?;
            Ok(J::Array(b.iter().map(|&x| J::from(x)).collect()))
        }
        Data::List(items) => {
            let mut arr = Vec::with_capacity(items.len().min(1024));
            for item in items {
                arr.push(data_to_json(item, depth + 1, budget)?);
            }
            Ok(J::Array(arr))
        }
        Data::Map(fields) => {
            let mut obj = serde_json::Map::new();
            for (k, v) in fields {
                charge(budget, k.len())?;
                obj.insert(k.clone(), data_to_json(v, depth + 1, budget)?);
            }
            Ok(J::Object(obj))
        }
    }
}

fn json_to_data(v: &serde_json::Value, depth: usize) -> Data {
    use serde_json::Value as J;
    if depth > MAX_STORAGE_DEPTH {
        return Data::Nil;
    }
    match v {
        J::Null => Data::Nil,
        J::Bool(b) => Data::Bool(*b),
        J::Number(n) => n
            .as_i64()
            .map_or_else(|| Data::Number(n.as_f64().unwrap_or(0.0)), Data::Integer),
        J::String(s) => Data::String(s.clone()),
        J::Array(items) => Data::List(items.iter().map(|x| json_to_data(x, depth + 1)).collect()),
        J::Object(fields) => Data::Map(
            fields
                .iter()
                .map(|(k, val)| (k.clone(), json_to_data(val, depth + 1)))
                .collect(),
        ),
    }
}

fn load_plugin_storage(path: &Path) -> BTreeMap<String, serde_json::Value> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return BTreeMap::new();
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_STORAGE_BYTES as u64 {
        return BTreeMap::new();
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub(crate) fn check_action_confined_path(path: &Path, roots: &[PathBuf], need_dir: bool) -> Result<PathBuf, String> {
    let clean = normalize_lexical(path).ok_or_else(|| "path traversal (`..`) is not allowed".to_string())?;
    if !clean.is_absolute() {
        return Err("expected an absolute path".into());
    }
    let meta = std::fs::symlink_metadata(&clean).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() {
        return Err("symlinks are not allowed in plugin paths".into());
    }
    if need_dir && !meta.is_dir() {
        return Err("expected a folder path".into());
    }
    check_confined_no_symlinks(&clean, roots)?;
    Ok(clean)
}

fn read_text_confined(path: &Path, roots: &[PathBuf]) -> Result<String, String> {
    let clean = normalize_lexical(path).ok_or_else(|| "path traversal (`..`) is not allowed".to_string())?;
    if !clean.is_absolute() {
        return Err("expected an absolute path".into());
    }
    let meta = std::fs::symlink_metadata(&clean).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("readText requires a regular non-symlink file".into());
    }
    if meta.len() > MAX_READ_TEXT_BYTES as u64 {
        return Err("file exceeds 256 KB readText limit".into());
    }
    let canon = check_confined_no_symlinks(&clean, roots)?;
    use std::io::Read as _;
    let file = std::fs::File::open(&canon).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("readText requires a regular non-symlink file".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_READ_TEXT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_READ_TEXT_BYTES {
        return Err("file exceeds 256 KB readText limit".into());
    }
    String::from_utf8(bytes).map_err(|_| "file is not valid UTF-8 text".into())
}

fn send_plugin_action(
    outbox: Option<Sender<crate::Msg>>,
    waker: Option<Waker>,
    mut action: PluginAction,
) {
    let Some(outbox) = outbox else {
        action.settle_err("host unavailable");
        return;
    };
    match outbox.send(crate::Msg::PluginAction(Box::new(action))) {
        Ok(()) => {
            if let Some(w) = &waker {
                w();
            }
        }
        Err(std::sync::mpsc::SendError(crate::Msg::PluginAction(mut rejected))) => {
            rejected.settle_err("host unavailable");
        }
        Err(_) => {}
    }
}

#[derive(Clone)]
struct FetchOptions {
    method: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
}

const MAX_FETCH_HEADER_KEY_BYTES: usize = 128;
const MAX_FETCH_HEADER_VAL_BYTES: usize = 8192;

fn is_forbidden_fetch_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "proxy-connection"
            | "upgrade"
            | "te"
            | "trailer"
            | "keep-alive"
            | "proxy-authorization"
    )
}

fn parse_fetch_options(
    ctx: &mut rune_psychoscript::bridge::HostCtx<'_>,
    val: Option<rune_psychoscript::bridge::Val>,
) -> Result<FetchOptions, JsError> {
    let mut out = FetchOptions {
        method: "GET".into(),
        headers: Vec::new(),
        body: None,
    };
    let Some(v) = val else {
        return Ok(out);
    };
    if v.is_nullish() {
        return Ok(out);
    }
    if !ctx.is_plain_object(v) {
        return Err(JsError::type_error("fetch options must be an object"));
    }
    if let Some(m_val) = ctx.obj_get_str(v, "method")
        && !m_val.is_nullish()
    {
        let Some(m) = ctx.as_str(m_val) else {
            return Err(JsError::type_error("fetch method must be a string"));
        };
        let upper = m.trim().to_ascii_uppercase();
        if !matches!(upper.as_str(), "GET" | "HEAD" | "POST") {
            return Err(JsError::type_error("fetch supports GET, HEAD, or POST only"));
        }
        out.method = upper;
    }
    if let Some(h_val) = ctx.obj_get_str(v, "headers")
        && !h_val.is_nullish()
    {
        if !ctx.is_plain_object(h_val) {
            return Err(JsError::type_error("fetch headers must be an object"));
        }
        let mut bad: Option<&'static str> = None;
        ctx.obj_for_each(h_val, |k, item| {
            if bad.is_some() {
                return;
            }
            if out.headers.len() >= 16 {
                bad = Some("too many fetch headers (max 16)");
                return;
            }
            let Some(val_str) = ctx.as_str(item) else {
                bad = Some("fetch header values must be strings");
                return;
            };
            if k.is_empty()
                || k.len() > MAX_FETCH_HEADER_KEY_BYTES
                || val_str.len() > MAX_FETCH_HEADER_VAL_BYTES
                || k.chars().any(|c| c.is_control() || c.is_whitespace() || c == ':')
                || val_str.chars().any(char::is_control)
                || is_forbidden_fetch_header(k)
            {
                bad = Some("invalid or disallowed fetch header");
                return;
            }
            out.headers.push((k.to_string(), val_str));
        });
        if let Some(msg) = bad {
            return Err(JsError::type_error(msg));
        }
    }
    if let Some(b_val) = ctx.obj_get_str(v, "body")
        && !b_val.is_nullish()
    {
        let Some(b) = ctx.as_str(b_val) else {
            return Err(JsError::type_error("fetch body must be a string"));
        };
        if b.len() > MAX_FETCH_REQ_BODY_BYTES {
            return Err(JsError::type_error("fetch body exceeds 256 KB limit"));
        }
        if matches!(out.method.as_str(), "GET" | "HEAD") {
            return Err(JsError::type_error("GET and HEAD requests cannot carry a body"));
        }
        out.body = Some(b);
    }
    Ok(out)
}

fn parse_fetch_origin(url: &str) -> Result<(String, u16, bool), String> {
    if url.is_empty() || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("invalid fetch URL".into());
    }
    let (rest, is_test_local) = if let Some(r) = url.strip_prefix("https://") {
        (r, false)
    } else {
        #[cfg(test)]
        if let Some(r) = url.strip_prefix("http://127.0.0.1:") {
            (r, true)
        } else {
            return Err("fetch requires an https:// URL".into());
        }
        #[cfg(not(test))]
        return Err("fetch requires an https:// URL".into());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err("invalid fetch URL authority".into());
    }
    if is_test_local {
        if authority.is_empty() || !authority.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid local test port".into());
        }
        let port = authority.parse::<u16>().map_err(|_| "invalid local test port".to_string())?;
        return Ok(("127.0.0.1".into(), port, true));
    }
    let (host, port_opt) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(port) = port_opt
        && port != "443"
    {
        return Err("fetch only allows standard HTTPS port 443".into());
    }
    let host_low = host.to_ascii_lowercase();
    if !is_safe_network_host(&host_low) {
        return Err("fetch host is not allowed".into());
    }
    Ok((host_low, 443, false))
}

#[cfg_attr(test, allow(dead_code))]
fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || v4.is_multicast()
                || a == 0
                || a >= 240
                || (a == 100 && (64..=127).contains(&b))
                || (a == 192 && b == 0 && (c == 0 || c == 2))
                || (a == 192 && b == 88 && c == 99)
                || (a == 198 && (b == 18 || b == 19))
                || (a == 198 && b == 51 && c == 100)
                || (a == 203 && b == 0 && c == 113))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(v4));
            }
            let segs = v6.segments();
            (segs[0] & 0xe000) == 0x2000
                && !(segs[0] == 0x2001 && segs[1] == 0)
                && !(segs[0] == 0x2001 && segs[1] == 2 && segs[2] == 0)
                && !(segs[0] == 0x2001 && (segs[1] & 0xfff0) == 0x0010)
                && !(segs[0] == 0x2001 && segs[1] == 0x0db8)
                && segs[0] != 0x2002
        }
    }
}

#[cfg(not(test))]
#[derive(Debug, Default)]
struct PublicIpResolver;

#[cfg(not(test))]
impl ureq::unversioned::resolver::Resolver for PublicIpResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let addrs = ureq::unversioned::resolver::DefaultResolver::default().resolve(uri, config, timeout)?;
        let mut safe = self.empty();
        for addr in &*addrs {
            if !is_public_ip(addr.ip()) {
                return Err(ureq::Error::Io(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "network target resolved to a non-public address",
                )));
            }
            safe.push(*addr);
        }
        if safe.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(safe)
    }
}

fn resolve_redirect_url(base: &str, location: &str) -> Result<String, String> {
    let loc = location.trim();
    if loc.starts_with("https://") || loc.starts_with("http://") {
        return Ok(loc.to_string());
    }
    let scheme_end = base.find("://").ok_or_else(|| "invalid base URL".to_string())? + 3;
    let authority_end = base[scheme_end..]
        .find(['/', '?', '#'])
        .map_or(base.len(), |i| scheme_end + i);
    let origin = &base[..authority_end];
    if loc.starts_with("//") {
        let scheme = &base[..scheme_end - 3];
        return Ok(format!("{scheme}:{loc}"));
    }
    if loc.starts_with('/') {
        return Ok(format!("{origin}{loc}"));
    }
    let path_end = base[authority_end..]
        .find(['?', '#'])
        .map_or(base.len(), |i| authority_end + i);
    let base_path = &base[..path_end];
    let prefix = base_path[..authority_end.max(base_path.rfind('/').unwrap_or(authority_end))].trim_end_matches('/');
    Ok(format!("{prefix}/{loc}"))
}

fn is_sensitive_cross_origin_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization" | "cookie" | "proxy-authorization" | "x-api-key"
    )
}

fn is_body_descriptor_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "content-type" | "content-encoding" | "content-language" | "content-location"
    )
}

fn resolve_effective_settings(
    plugin_id: &str,
    defs: &[PluginSettingDef],
    plain: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for def in defs {
        let val = if def.secret {
            load_setting_secret(plugin_id, &def.id)
        } else {
            plain.get(&def.id).map(|s| s.trim().to_string()).unwrap_or_default()
        };
        if !val.is_empty() {
            out.insert(def.id.clone(), val);
        }
    }
    out
}

fn reconcile_settings_schema(
    plugin_id: &str,
    prev_defs: &[PluginSettingDef],
    next_defs: &[PluginSettingDef],
    state_settings: &mut HashMap<String, BTreeMap<String, String>>,
    setting_values: &Arc<Mutex<BTreeMap<String, String>>>,
) -> bool {
    let mut changed = false;
    let next_by_id: HashMap<&str, &PluginSettingDef> = next_defs.iter().map(|d| (d.id.as_str(), d)).collect();
    for old in prev_defs {
        let keep_secret = next_by_id.get(old.id.as_str()).is_some_and(|n| n.secret);
        if old.secret && !keep_secret {
            let _ = save_setting_secret(plugin_id, &old.id, "");
        }
    }
    if let Some(plain) = state_settings.get_mut(plugin_id) {
        let before = plain.len();
        plain.retain(|k, _| next_by_id.get(k.as_str()).is_some_and(|n| !n.secret));
        if plain.len() != before {
            changed = true;
        }
        if plain.is_empty() {
            state_settings.remove(plugin_id);
        }
    }
    let mut vals = setting_values.lock().unwrap_or_else(|e| e.into_inner());
    vals.retain(|k, _| next_by_id.contains_key(k.as_str()));
    changed
}

fn prune_image_cache_dir(dir: &Path, keep: Option<&Path>) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return removed;
    };
    let mut entries: Vec<(std::time::SystemTime, u64, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            if name.to_string_lossy().starts_with('.') {
                return None;
            }
            let p = e.path();
            let meta = std::fs::symlink_metadata(&p).ok()?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return None;
            }
            Some((meta.modified().unwrap_or(UNIX_EPOCH), meta.len(), p))
        })
        .collect();
    let mut total: u64 = entries.iter().map(|(_, len, _)| *len).sum();
    if entries.len() <= MAX_PLUGIN_IMAGE_CACHE_FILES && total <= MAX_PLUGIN_IMAGE_CACHE_BYTES {
        return removed;
    }
    entries.sort_by_key(|(mtime, _, _)| *mtime);
    let mut remaining = entries.len();
    for (_, len, path) in entries {
        if remaining <= MAX_PLUGIN_IMAGE_CACHE_FILES && total <= MAX_PLUGIN_IMAGE_CACHE_BYTES {
            break;
        }
        if keep.is_some_and(|k| k == path) {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => {
                remaining = remaining.saturating_sub(1);
                total = total.saturating_sub(len);
                removed.push(path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                remaining = remaining.saturating_sub(1);
                total = total.saturating_sub(len);
                removed.push(path);
            }
            Err(_) => {}
        }
    }
    removed
}

enum FetchImageError {
    Transient,
    Permanent,
}

fn build_fetch_agent() -> ureq::Agent {
    let builder = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .max_redirects(0)
        .proxy(None)
        .http_status_as_error(false);
    #[cfg(not(test))]
    {
        use ureq::unversioned::transport::{Connector, RustlsConnector, TcpConnector};
        let config = builder.https_only(true).build();
        let connector = ().chain(TcpConnector::default()).chain(RustlsConnector::default());
        ureq::Agent::with_parts(config, connector, PublicIpResolver)
    }
    #[cfg(test)]
    {
        builder.build().into()
    }
}

fn fetch_image_bytes_confined(
    url: &str,
    perms_fn: impl Fn() -> PluginPermissions,
    alive: impl Fn() -> bool,
) -> Result<Vec<u8>, FetchImageError> {
    let mut cur_url = url.to_string();
    let agent = build_fetch_agent();
    for hop in 0..=MAX_FETCH_HOPS {
        if !alive() {
            return Err(FetchImageError::Transient);
        }
        let (host, _, _) = parse_fetch_origin(&cur_url).map_err(|_| FetchImageError::Permanent)?;
        if !perms_fn().is_network_allowed(&host) {
            return Err(FetchImageError::Transient);
        }
        let mut resp = agent.get(&cur_url).call().map_err(|_| FetchImageError::Transient)?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) else {
                return Err(FetchImageError::Permanent);
            };
            if hop >= MAX_FETCH_HOPS {
                return Err(FetchImageError::Permanent);
            }
            cur_url = resolve_redirect_url(&cur_url, loc).map_err(|_| FetchImageError::Permanent)?;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(if matches!(status, 408 | 425 | 429) || status >= 500 {
                FetchImageError::Transient
            } else {
                FetchImageError::Permanent
            });
        }
        let bytes = resp
            .body_mut()
            .with_config()
            .limit(MAX_IMAGE_FETCH_BYTES as u64 + 1)
            .read_to_vec()
            .map_err(|_| FetchImageError::Transient)?;
        if bytes.len() > MAX_IMAGE_FETCH_BYTES {
            return Err(FetchImageError::Permanent);
        }
        if !alive() || !perms_fn().is_network_allowed(&host) {
            return Err(FetchImageError::Transient);
        }
        let size = imagesize::blob_size(&bytes).map_err(|_| FetchImageError::Permanent)?;
        if size.width == 0 || size.height == 0 || size.width > MAX_IMAGE_DIMENSION || size.height > MAX_IMAGE_DIMENSION {
            return Err(FetchImageError::Permanent);
        }
        return Ok(bytes);
    }
    Err(FetchImageError::Permanent)
}

fn fetch_confined(
    url: &str,
    opts: FetchOptions,
    perms_fn: impl Fn() -> PluginPermissions,
    alive: impl Fn() -> bool,
) -> Result<Data, String> {
    let mut cur_url = url.to_string();
    let mut cur_method = opts.method;
    let mut cur_body = opts.body;
    let mut cur_headers = opts.headers;
    let agent = build_fetch_agent();

    for hop in 0..=MAX_FETCH_HOPS {
        if !alive() {
            return Err("plugin request cancelled".into());
        }
        let (host, port, _is_test_local) = parse_fetch_origin(&cur_url)?;
        if !perms_fn().is_network_allowed(&host) {
            return Err(format!("permission required: network ({host})"));
        }

        let mut resp = match cur_method.as_str() {
            "HEAD" => {
                let mut req = agent.head(&cur_url);
                for (k, v) in &cur_headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                req.call().map_err(|e| e.to_string())?
            }
            "POST" => {
                let mut req = agent.post(&cur_url);
                for (k, v) in &cur_headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                req.send(cur_body.as_deref().unwrap_or("")).map_err(|e| e.to_string())?
            }
            _ => {
                let mut req = agent.get(&cur_url);
                for (k, v) in &cur_headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                req.call().map_err(|e| e.to_string())?
            }
        };

        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) else {
                return Err(format!("HTTP {status} redirect missing location"));
            };
            if hop >= MAX_FETCH_HOPS {
                return Err("too many redirects".into());
            }
            let next_url = resolve_redirect_url(&cur_url, loc)?;
            let (next_host, next_port, _) = parse_fetch_origin(&next_url)?;
            if next_host != host || next_port != port {
                cur_headers.retain(|(k, _)| !is_sensitive_cross_origin_header(k));
                if matches!(status, 307 | 308) && cur_body.is_some() {
                    return Err("cross-origin redirect with request body is not allowed".into());
                }
            }
            cur_url = next_url;
            if matches!(status, 301..=303) {
                cur_method = "GET".into();
                cur_body = None;
                cur_headers.retain(|(k, _)| !is_body_descriptor_header(k));
            }
            continue;
        }

        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = resp
            .body_mut()
            .with_config()
            .limit(MAX_FETCH_BYTES as u64 + 1)
            .read_to_vec()
            .map_err(|e| e.to_string())?;
        if bytes.len() > MAX_FETCH_BYTES {
            return Err("fetch response exceeds 1 MB limit".into());
        }
        if !alive() || !perms_fn().is_network_allowed(&host) {
            return Err(format!("permission required: network ({host})"));
        }

        let mut map = BTreeMap::new();
        map.insert("ok".into(), Data::Bool((200..300).contains(&status)));
        map.insert("status".into(), Data::Integer(i64::from(status)));
        map.insert("contentType".into(), Data::String(content_type));
        map.insert("text".into(), Data::String(String::from_utf8_lossy(&bytes).into_owned()));
        return Ok(Data::Map(map));
    }
    Err("too many redirects".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "oe-plugins-test-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn dummy_cache() -> Rc<ImageCache> {
        Rc::new(ImageCache::new(Arc::new(|| {})))
    }

    fn make_dir_link(target: &Path, link: &Path) {
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_dir(target, link).is_ok() {
                return;
            }
            let out = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .expect("run mklink /J");
            assert!(out.status.success(), "mklink /J failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).expect("create symlink");
    }

    #[test]
    fn loads_plugin_from_temp_dir() {
        let tmp = make_temp_dir("load");
        let sample = tmp.join("hello");
        std::fs::create_dir_all(&sample).unwrap();
        std::fs::write(
            sample.join("init.js"),
            r#"const ui = require("@rune/ui");
module.exports = {
    name: "Hello Plugin",
    commands: [
        { id: "hi", label: "Show greeting", view(v, folder) { return ui.text(`Hi ${folder}`); } }
    ]
};
"#,
        )
        .unwrap();

        let mut plugins = Plugins::default();
        plugins.start(&tmp, dummy_cache(), Arc::new(|| {}), None);
        assert_eq!(plugins.plugins.len(), 1);
        let p = &plugins.plugins[0];
        assert_eq!(p.id, "hello");
        assert_eq!(&*p.name(), "Hello Plugin");
        let cmds = p.commands();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].id, "hi");
        assert_eq!(cmds[0].label, "Show greeting");
        assert!(cmds[0].view.is_some());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn list_and_walk_confine_to_root_and_skip_links() {
        let tmp = make_temp_dir("confine");
        let root = tmp.join("root");
        let outside = tmp.join("outside");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::write(root.join("sub").join("b.txt"), b"world!").unwrap();
        std::fs::write(outside.join("secret.txt"), b"nope").unwrap();

        let link_out = root.join("link_out");
        make_dir_link(&outside, &link_out);
        assert!(std::fs::symlink_metadata(&link_out).is_ok(), "link_out must exist for link-skip test");

        let roots = vec![root.clone()];

        let listed = list_dir_confined(&root, &roots).expect("list root");
        let names: Vec<&str> = listed.iter().filter_map(|d| d.get("name").as_str()).collect();
        assert!(names.contains(&"a.txt"), "{names:?}");
        assert!(names.contains(&"sub"), "{names:?}");
        assert!(!names.contains(&"link_out"), "list must skip symlinks/junctions: {names:?}");

        let walked = walk_dir_confined(&root, &roots, || true).expect("walk root");
        let rels: Vec<&str> = walked.iter().filter_map(|d| d.get("path").as_str()).collect();
        assert_eq!(rels, vec!["a.txt", "sub/b.txt"]);

        // Outside root, `..` traversal, and links pointing outside root must be rejected.
        assert!(list_dir_confined(&outside, &roots).is_err());
        assert!(list_dir_confined(&root.join("..").join("outside"), &roots).is_err());
        assert!(list_dir_confined(&link_out, &roots).is_err());
        assert!(verify_image_path(&link_out.join("secret.txt"), &roots).is_err());

        // Same folder in another letter case is accepted on Windows/macOS and rejected on Linux.
        let flipped_str = root.to_string_lossy().to_uppercase();
        let flipped = PathBuf::from(flipped_str);
        if flipped != root {
            assert_eq!(list_dir_confined(&flipped, &roots).is_ok(), crate::ops::IGNORES_CASE);
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn image_node_lexical_confinement_and_scaling() {
        let tmp = make_temp_dir("img-lex");
        let root = tmp.join("Games");
        let outside = tmp.join("Other");
        let roots = vec![root.clone()];

        assert!(check_confined_lexical(&root.join("Halo").join("cover.png"), &roots));
        assert!(!check_confined_lexical(&root.join("..").join("Other").join("secret.png"), &roots));
        assert!(!check_confined_lexical(&outside.join("secret.png"), &roots));

        let flipped = PathBuf::from(root.to_string_lossy().to_uppercase()).join("Halo").join("cover.png");
        if flipped != root.join("Halo").join("cover.png") {
            assert_eq!(check_confined_lexical(&flipped, &roots), crate::ops::IGNORES_CASE);
        }

        // Cover scale uses bucketed resolution tiers around the larger requested card dimension.
        assert_eq!(scaled_cover_pt(116.0, 174.0), 192.0);
        assert_eq!(scaled_cover_pt(84.0, 126.0), 128.0);
        assert_eq!(scaled_cover_pt(176.0, 264.0), 288.0);
        assert_eq!(scaled_cover_pt(240.0, 360.0), 432.0);
        assert_eq!(scaled_cover_pt(0.0, 0.0), 1.0);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn games_sample_plugin_loads_and_renders() {
        let repo_plugins = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        assert!(repo_plugins.join("games").join("init.js").is_file());

        let tmp = make_temp_dir("games-sample");
        let games_dir = tmp.join("Games");
        std::fs::create_dir_all(games_dir.join("Ember Keep")).unwrap();
        std::fs::create_dir_all(games_dir.join("Lantern Road")).unwrap();
        // Minimal 1x1 PNG bytes.
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
            0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        std::fs::write(games_dir.join("Ember Keep").join("cover.png"), png).unwrap();

        let mut s = State::placeholder();
        let state_path = tmp.join("plugins-state.json");
        s.plugins.set_state_path(state_path.clone());
        s.plugins.start(&repo_plugins, dummy_cache(), Arc::new(|| {}), Some(s.outbox.clone()));
        let gi = s.plugins.index_of("games").expect("games plugin");
        s.panes[0].go(Location::Local(games_dir.clone()));
        s.panes[0].plugin_view = Some((gi, 0, s.panes[0].moves));
        s.plugins.sync_roots(vec![games_dir.clone()], &[games_dir]);

        fn render_test_pane(s: &State, cx: &mut rune::Cx<State>) -> El {
            let Some((pi, ci, _)) = s.panes[0].plugin_view else {
                return rune::el();
            };
            let Location::Local(ref dir) = s.panes[0].loc else {
                return rune::el();
            };
            s.plugins.render_pane_view(0, pi, ci, dir, s.panes[0].version, cx.system_dark())
        }

        let mut rt = rune::Runtime::new(
            s,
            render_test_pane,
            (800.0, 600.0),
            rune::Env::new(false, 1.0),
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        rt.update(|s, tx| {
            let _ = s.plugins.poll(0.0, tx);
        });
        rt.frame(1.0 / 60.0);
        while Instant::now() < deadline && (!rt.state.plugins.settled() || rt.presented("game-Ember Keep").is_none()) {
            std::thread::sleep(Duration::from_millis(10));
            rt.update(|s, tx| {
                let _ = s.plugins.poll(0.05, tx);
            });
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.state.plugins.settled(), "games plugin did not finish scanning/decoding");
        assert!(
            rt.state.plugins.plugins[gi].error().is_none(),
            "{:?}",
            rt.state.plugins.plugins[gi].error()
        );
        assert!(rt.presented("size-small").is_some(), "small size toggle missing from rendered games view");
        assert!(rt.presented("size-large").is_some(), "size toggle missing from rendered games view");
        assert!(rt.presented("size-xl").is_some(), "xl size toggle missing from rendered games view");
        assert!(rt.presented("size-plus").is_some(), "+ size button missing from rendered games view");
        assert!(rt.presented("size-minus").is_some(), "- size button missing from rendered games view");
        assert!(rt.presented("size-value").is_some(), "px indicator missing from rendered games view");
        assert!(rt.presented("games-refresh").is_some(), "refresh button missing from rendered games view");
        assert!(rt.presented("game-Ember Keep").is_some(), "Ember Keep tile missing from rendered games view");
        assert!(rt.presented("game-Lantern Road").is_some(), "Lantern Road tile missing from rendered games view");
        let g_meta = &rt.state.plugins.plugins[gi];
        assert_eq!(g_meta.version().as_deref(), Some("2.0"));
        assert_eq!(
            g_meta.declared_permissions().network,
            vec![
                "api.steampowered.com".to_string(),
                "cdn2.steamgriddb.com".to_string(),
                "shared.fastly.steamstatic.com".to_string(),
                "store.steampowered.com".to_string(),
                "www.steamgriddb.com".to_string(),
            ]
        );
        let g_defs = g_meta.settings_defs();
        assert_eq!(g_defs.len(), 1);
        assert_eq!(g_defs[0].id, "sgdbApiKey");
        assert!(g_defs[0].secret);
        let verified_allowed = rt
            .state
            .plugins
            .verified_images
            .lock()
            .unwrap()
            .values()
            .any(|v| matches!(v, VerifyState::Allowed(_)));
        assert!(verified_allowed, "Ember Keep cover.png should be verified and allowed");

        // Clicking size presets persists numeric coverWidth in oe.storage.
        rt.click("size-small");
        rt.frame(1.0 / 60.0);
        let stored_sm = std::fs::read_to_string(tmp.join("plugins-storage").join("games.json")).expect("games storage json");
        assert!(stored_sm.contains("\"coverWidth\":80"), "{stored_sm}");
        rt.click("size-xl");
        rt.frame(1.0 / 60.0);
        let stored_xl = std::fs::read_to_string(tmp.join("plugins-storage").join("games.json")).expect("games storage json");
        assert!(stored_xl.contains("\"coverWidth\":240"), "{stored_xl}");
        rt.click("size-medium");
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
        let stored = std::fs::read_to_string(tmp.join("plugins-storage").join("games.json")).expect("games storage json");
        assert!(stored.contains("\"coverWidth\":128"), "{stored}");

        // Normal wheel without Ctrl leaves coverWidth untouched; Ctrl+wheel zooms up to 280px and back down.
        let tile_rect = |r: &rune::Runtime<State>, key: &str| {
            r.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing element {key}"))
                .rect
        };
        let before_tile = tile_rect(&rt, "game-Ember Keep");
        assert!(
            (before_tile[2] - 140.0).abs() < 0.5,
            "expected settled Medium tile width ~140, got {}",
            before_tile[2]
        );
        let plain_wheel = rune::WheelEvent::new(0.0, 120.0).at(200.0, 200.0);
        rt.wheel_event(plain_wheel);
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(
            tile_rect(&rt, "game-Ember Keep")[2],
            before_tile[2],
            "plain wheel without Ctrl must not resize covers"
        );
        let stored_plain_wheel =
            std::fs::read_to_string(tmp.join("plugins-storage").join("games.json")).expect("games storage json");
        assert!(stored_plain_wheel.contains("\"coverWidth\":128"), "{stored_plain_wheel}");
        let mut zoom_in = rune::WheelEvent::new(0.0, 120.0).at(200.0, 200.0);
        zoom_in.mods.ctrl = true;
        rt.wheel_event(zoom_in);
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
        let after_zoom_in = tile_rect(&rt, "game-Ember Keep")[2];
        assert!(
            after_zoom_in > before_tile[2] && (after_zoom_in - 156.0).abs() < 0.5,
            "Ctrl+wheel up must enlarge cover width ({} -> {after_zoom_in})",
            before_tile[2]
        );
        let stored_zoom = std::fs::read_to_string(tmp.join("plugins-storage").join("games.json")).expect("games storage json");
        assert!(stored_zoom.contains("\"coverWidth\":144"), "{stored_zoom}");
        for _ in 0..10 {
            let mut more = rune::WheelEvent::new(0.0, 120.0).at(200.0, 200.0);
            more.mods.ctrl = true;
            rt.wheel_event(more);
            rt.frame(1.0 / 60.0);
        }
        let max_stored = std::fs::read_to_string(tmp.join("plugins-storage").join("games.json")).expect("games storage json");
        assert!(max_stored.contains("\"coverWidth\":280"), "expected 280px max cap: {max_stored}");
        let mut zoom_out = rune::WheelEvent::new(0.0, -120.0).at(200.0, 200.0);
        zoom_out.mods.ctrl = true;
        rt.wheel_event(zoom_out);
        rt.frame(1.0 / 60.0);
        let after_zoom_out = std::fs::read_to_string(tmp.join("plugins-storage").join("games.json")).expect("games storage json");
        assert!(after_zoom_out.contains("\"coverWidth\":264"), "{after_zoom_out}");
        rt.click("size-medium");
        rt.frame(1.0 / 60.0);

        // First click selects the game tile; second click triggers oe.navigate(game.path).
        rt.click("game-Ember Keep");
        rt.frame(1.0 / 60.0);
        rt.click("game-Ember Keep");
        rt.frame(1.0 / 60.0);
        let deadline_nav = Instant::now() + Duration::from_secs(3);
        let mut got_nav = false;
        while Instant::now() < deadline_nav && !got_nav {
            rt.update(|s, tx| {
                let _ = s.plugins.poll(0.05, tx);
            });
            while let Ok(msg) = rt.state.inbox.try_recv() {
                if let crate::Msg::PluginAction(act) = msg
                    && matches!(&*act, PluginAction::Navigate { path, .. } if path.ends_with("Ember Keep"))
                {
                    got_nav = true;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(got_nav, "double click/second click on selected game must emit PluginAction::Navigate");

        // Wrapped rows must stay tightly spaced instead of stretching across the viewport height.
        rt.click("size-large");
        rt.frame(1.0 / 60.0);
        let mut narrow_rt = rune::Runtime::new(
            rt.state,
            render_test_pane,
            (280.0, 700.0),
            rune::Env::new(false, 1.0),
        );
        for _ in 0..40 {
            narrow_rt.frame(1.0 / 60.0);
        }
        let r1 = tile_rect(&narrow_rt, "game-Ember Keep");
        let r2 = tile_rect(&narrow_rt, "game-Lantern Road");
        let row_gap = r2[1] - (r1[1] + r1[3]);
        assert!(
            (0.0..=24.0).contains(&row_gap),
            "wrapped second row should sit right below first row, got gap={row_gap} (r1={r1:?}, r2={r2:?})"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn make_dangling_link(link: &Path, scratch: &Path) {
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_file(scratch.join("missing"), link).is_ok() {
                return;
            }
            let target = scratch.join("dangling-target");
            std::fs::create_dir_all(&target).unwrap();
            make_dir_link(&target, link);
            std::fs::remove_dir(&target).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(scratch.join("missing"), link).expect("create dangling symlink");
    }

    fn pump_state_until(s: &mut State, timeout_secs: u64, mut pred: impl FnMut(&State) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(timeout_secs);
        let mut now = 0.0;
        while Instant::now() < deadline {
            let _ = crate::poll(s, now, &mut Tx::default());
            if pred(s) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
            now += 0.01;
        }
        panic!("timed out waiting for state condition (status: {:?})", s.status);
    }

    #[test]
    fn flatten_sample_plugin_moves_nested_files_with_keep_both_and_undo() {
        let repo_plugins = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        assert!(repo_plugins.join("flatten").join("init.js").is_file());

        let tmp = make_temp_dir("flatten-sample");
        let root = tmp.join("Games");
        let scratch = tmp.join("scratch");
        std::fs::create_dir_all(root.join("A")).unwrap();
        std::fs::create_dir_all(root.join("B")).unwrap();
        std::fs::create_dir_all(root.join("C")).unwrap();
        std::fs::create_dir_all(root.join("D")).unwrap();
        std::fs::create_dir_all(root.join("E")).unwrap();
        std::fs::create_dir_all(root.join("foo")).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();

        std::fs::write(root.join("top.txt"), "already-top").unwrap();
        std::fs::write(root.join("A").join("cover.jpg"), "from-A").unwrap();
        std::fs::write(root.join("B").join("cover.jpg"), "from-B").unwrap();
        std::fs::write(root.join("foo").join("foo"), "inside-foo").unwrap();
        std::fs::write(root.join("C").join("Readme.txt"), "r1").unwrap();
        std::fs::write(root.join("D").join("README.txt"), "r2").unwrap();
        std::fs::write(root.join("E").join("broken.txt"), "real-file").unwrap();

        let dangling = root.join("broken.txt");
        make_dangling_link(&dangling, &scratch);
        assert!(
            std::fs::symlink_metadata(&dangling).is_ok() && !dangling.exists(),
            "dangling link must exist as a symlink whose target is absent"
        );

        let mut s = State::placeholder();
        s.is_placeholder = false;
        s.plugins
            .start(&repo_plugins, dummy_cache(), Arc::new(|| {}), Some(s.outbox.clone()));
        let fi = s.plugins.index_of("flatten").expect("flatten plugin");
        s.panes[0].go(Location::Local(root.clone()));
        crate::sync_plugin_roots(&s);

        s.plugins
            .run_command(fi, 0, &root, &[], None)
            .expect("spawn flatten command");
        pump_state_until(&mut s, 5, |st| matches!(st.dialog, Some(crate::actions::Dialog::PluginMove(_))));

        if let Some(crate::actions::Dialog::PluginMove(prompt)) = &s.dialog {
            assert_eq!(prompt.plugin_name, "Flatten");
            assert_eq!(prompt.dst, root);
            assert_eq!(prompt.file_count, 6);
            assert!(prompt.sources.iter().all(|p| !p.to_string_lossy().starts_with(r"\\?\")));
            assert!(!prompt.sources.iter().any(|p| p == &root.join("top.txt")));
            assert_eq!(prompt.folders.len(), 6);
            assert!(prompt.folders.iter().all(|(_, n)| *n == 1));
        } else {
            panic!("expected Dialog::PluginMove");
        }

        crate::actions::confirm_plugin_move(&mut s);
        pump_state_until(&mut s, 10, |st| {
            !crate::actions::transfers_running(st) && st.undo.lens() == (1, 0)
        });

        assert_eq!(std::fs::read_to_string(root.join("top.txt")).unwrap(), "already-top");
        assert_eq!(std::fs::read_to_string(root.join("cover.jpg")).unwrap(), "from-A");
        assert_eq!(std::fs::read_to_string(root.join("cover (2).jpg")).unwrap(), "from-B");
        assert!(root.join("foo").is_dir(), "subfolder `foo` must remain a directory");
        assert_eq!(std::fs::read_to_string(root.join("foo (2)")).unwrap(), "inside-foo");

        if crate::ops::IGNORES_CASE {
            assert_eq!(std::fs::read_to_string(root.join("Readme.txt")).unwrap(), "r1");
            assert_eq!(std::fs::read_to_string(root.join("README (2).txt")).unwrap(), "r2");
        } else {
            assert_eq!(std::fs::read_to_string(root.join("Readme.txt")).unwrap(), "r1");
            assert_eq!(std::fs::read_to_string(root.join("README.txt")).unwrap(), "r2");
        }

        // Dangling link must remain untouched and NOT be overwritten by E/broken.txt.
        assert!(
            std::fs::symlink_metadata(&dangling)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false),
            "dangling link at broken.txt was overwritten!"
        );
        assert_eq!(std::fs::read_to_string(root.join("broken (2).txt")).unwrap(), "real-file");

        // Empty subfolders remain untouched (flatten does not delete folders).
        for sub in ["A", "B", "C", "D", "E", "foo"] {
            assert!(root.join(sub).is_dir(), "empty subfolder {sub} should still exist");
        }

        // Undo returns every moved file back to its original subfolder.
        crate::undo::undo(&mut s, false);
        pump_state_until(&mut s, 10, |st| st.undo.lens() == (0, 1));

        assert_eq!(std::fs::read_to_string(root.join("A").join("cover.jpg")).unwrap(), "from-A");
        assert_eq!(std::fs::read_to_string(root.join("B").join("cover.jpg")).unwrap(), "from-B");
        assert_eq!(std::fs::read_to_string(root.join("foo").join("foo")).unwrap(), "inside-foo");
        assert_eq!(std::fs::read_to_string(root.join("C").join("Readme.txt")).unwrap(), "r1");
        assert_eq!(std::fs::read_to_string(root.join("D").join("README.txt")).unwrap(), "r2");
        assert_eq!(std::fs::read_to_string(root.join("E").join("broken.txt")).unwrap(), "real-file");
        assert!(!root.join("cover.jpg").exists());
        assert!(!root.join("cover (2).jpg").exists());
        assert!(!root.join("foo (2)").exists());
        assert!(!root.join("broken (2).txt").exists());
        assert!(
            std::fs::symlink_metadata(&dangling)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn move_validation_rejects_symlinks_traversal_and_outside_roots() {
        let tmp = make_temp_dir("move-validate");
        let root = tmp.join("root");
        let root2 = tmp.join("root2");
        let outside = tmp.join("outside");
        std::fs::create_dir_all(root.join("PackA").join("DLC")).unwrap();
        std::fs::create_dir_all(root.join("PackB")).unwrap();
        std::fs::create_dir_all(&root2).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("top.txt"), b"top").unwrap();
        std::fs::write(root.join("PackA").join("DLC").join("1.bin"), b"1").unwrap();
        std::fs::write(root.join("PackA").join("2.bin"), b"2").unwrap();
        std::fs::write(root.join("PackB").join("3.bin"), b"3").unwrap();
        std::fs::write(outside.join("secret.txt"), b"nope").unwrap();

        let dir_link = root.join("sub_link");
        make_dir_link(&outside, &dir_link);
        assert!(std::fs::symlink_metadata(&dir_link).is_ok());

        let inside_link = root.join("inside_link");
        make_dir_link(&root.join("PackA"), &inside_link);
        assert!(std::fs::symlink_metadata(&inside_link).is_ok());

        #[cfg(unix)]
        {
            let file_link = root.join("PackB").join("link.bin");
            std::os::unix::fs::symlink(root.join("PackA").join("2.bin"), &file_link).unwrap();
            assert!(
                validate_move_request(
                    &[file_link.to_string_lossy().into_owned()],
                    &root.to_string_lossy(),
                    std::slice::from_ref(&root),
                )
                .is_err()
            );
        }

        let roots = vec![root.clone()];
        let to = root.to_string_lossy().into_owned();
        let ok_file = root.join("PackA").join("2.bin").to_string_lossy().into_owned();

        // Symlink / junction source rejected, and intermediate symlink inside root rejected too.
        assert!(validate_move_request(&[dir_link.to_string_lossy().into_owned()], &to, &roots).is_err());
        assert!(
            validate_move_request(
                &[inside_link.join("2.bin").to_string_lossy().into_owned()],
                &to,
                &roots,
            )
            .is_err()
        );
        // Directory source rejected.
        assert!(validate_move_request(&[root.join("PackA").to_string_lossy().into_owned()], &to, &roots).is_err());
        // Relative source or destination rejected.
        assert!(validate_move_request(&["PackA/2.bin".into()], &to, &roots).is_err());
        assert!(validate_move_request(std::slice::from_ref(&ok_file), ".", &roots).is_err());
        // Empty paths still validates destination.
        assert!(validate_move_request(&[], &outside.to_string_lossy(), &roots).is_err());
        assert!(validate_move_request(&[], &to, &roots).unwrap().sources.is_empty());
        // Path traversal `..` rejected in source and destination.
        assert!(
            validate_move_request(
                &[root.join("..").join("outside").join("secret.txt").to_string_lossy().into_owned()],
                &to,
                &roots,
            )
            .is_err()
        );
        assert!(
            validate_move_request(
                std::slice::from_ref(&ok_file),
                &root.join("..").join("outside").to_string_lossy(),
                &roots,
            )
            .is_err()
        );
        #[cfg(windows)]
        {
            let verbatim = format!(r"\\?\{}", ok_file);
            assert!(validate_move_request(&[verbatim], &to, &roots).is_err());
        }
        // Outside root rejected.
        assert!(
            validate_move_request(&[outside.join("secret.txt").to_string_lossy().into_owned()], &to, &roots).is_err()
        );
        assert!(
            validate_move_request(std::slice::from_ref(&ok_file), &outside.to_string_lossy(), &roots).is_err()
        );
        // Symlink / junction destination rejected even when pointing inside root.
        assert!(
            validate_move_request(std::slice::from_ref(&ok_file), &inside_link.to_string_lossy(), &roots).is_err()
        );
        // Deduplicates sources, skips files already directly in `dst`, groups nested dirs and sorts desc.
        let grouped = validate_move_request(
            &[
                root.join("top.txt").to_string_lossy().into_owned(),
                root.join("PackA").join("DLC").join("1.bin").to_string_lossy().into_owned(),
                ok_file.clone(),
                ok_file.replace('\\', "/"),
                root.join("PackB").join("3.bin").to_string_lossy().into_owned(),
            ],
            &to,
            &roots,
        )
        .expect("grouped move");
        assert_eq!(grouped.sources.len(), 3);
        assert_eq!(grouped.folders, vec![("PackA".into(), 2), ("PackB".into(), 1)]);

        // Concurrent action_roots track multiple open folders and clear only removed ones.
        let plugin_dir = tmp.join("plugins");
        let p_dir = plugin_dir.join("dummy");
        std::fs::create_dir_all(&p_dir).unwrap();
        std::fs::write(
            p_dir.join("init.js"),
            r#"module.exports = { name: "Dummy", commands: [{ id: "go", label: "Go", async run(f) { throw new Error("boom"); } }] };"#,
        )
        .unwrap();
        let mut plugins = Plugins::default();
        plugins.start(&plugin_dir, dummy_cache(), Arc::new(|| {}), None);
        plugins.run_command(0, 0, &root, &[], None).expect("run dummy 1");
        plugins.run_command(0, 0, &root2, &[], None).expect("run dummy 2");
        assert_eq!(plugins.plugins[0].action_roots.lock().unwrap().len(), 2);
        plugins.sync_roots(vec![], std::slice::from_ref(&root));
        assert_eq!(*plugins.plugins[0].action_roots.lock().unwrap(), vec![root]);
        plugins.sync_roots(vec![], &[]);
        assert!(plugins.plugins[0].action_roots.lock().unwrap().is_empty());

        let mut tx = Tx::default();
        let _ = plugins.poll(0.05, &mut tx);
        let err = plugins.take_error().expect("async run error surfaced");
        assert!(err.contains("boom"), "{err}");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn plugin_move_dialog_renders_and_truncates_folders_past_four() {
        for dark in [false, true] {
            let mut s = State::placeholder();
            s.is_placeholder = false;
            s.settings.theme = if dark {
                crate::settings::Theme::Dark
            } else {
                crate::settings::Theme::Light
            };
            crate::plugins_flatten_confirm_scene(&mut s);
            let mut rt = rune::Runtime::new(s, crate::ui::view, (1280.0, 800.0), rune::Env::new(dark, 1.0));
            for _ in 0..3 {
                rt.frame(1.0 / 60.0);
            }
            for key in ["plugin-move-dialog", "plugin-move-folders", "plugin-move-cancel", "plugin-move-confirm"] {
                let found = rt
                    .elements()
                    .into_iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key} (dark={dark})"));
                assert!(found.rect[2] > 0.0 && found.rect[3] > 0.0, "{key} has empty rect: {:?}", found.rect);
            }
        }
    }

    #[test]
    fn plugin_move_dialog_queues_behind_open_dialog_and_settles_on_cancel_and_confirm() {
        let tmp = make_temp_dir("move-dialog");
        let root = tmp.join("root");
        let plugin_dir = tmp.join("plugins");
        let p_dir = plugin_dir.join("mover");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(&p_dir).unwrap();
        std::fs::write(root.join("sub").join("item.txt"), b"hello").unwrap();
        std::fs::write(
            p_dir.join("init.js"),
            r#"const oe = require("@openexplorer");
let lastResult = null;
module.exports = {
    name: "Mover",
    commands: [
        {
            id: "go",
            label: "Move",
            async run(folder) {
                const entries = await oe.walk(folder);
                const paths = entries.map(e => folder + (folder.includes("\\") ? "\\" : "/") + e.path.replace("/", folder.includes("\\") ? "\\" : "/"));
                lastResult = await oe.move(paths, folder);
            }
        }
    ],
    getLast() { return lastResult; }
};
"#,
        )
        .unwrap();

        let mut s = State::placeholder();
        s.is_placeholder = false;
        s.plugins
            .start(&plugin_dir, dummy_cache(), Arc::new(|| {}), Some(s.outbox.clone()));
        s.panes[0].go(Location::Local(root.clone()));
        crate::sync_plugin_roots(&s);

        let get_last_fn = s.plugins.plugins[0]
            .script
            .as_ref()
            .and_then(|sc| {
                sc.module()
                    .and_then(|m| sc.with_ctx(|ctx| m.get_fn(ctx, "getLast")).flatten())
            })
            .expect("getLast fn");

        // Block s.dialog with another dialog, then trigger plugin move: it must queue in plugin_move_waiting.
        s.dialog = Some(crate::actions::Dialog::EmptyTrash { email: "test".into() });
        s.plugins.run_command(0, 0, &root, &[], None).expect("run mover");
        pump_state_until(&mut s, 5, |st| !st.plugin_move_waiting.is_empty());
        assert!(matches!(s.dialog, Some(crate::actions::Dialog::EmptyTrash { .. })));

        // Closing the active dialog promotes the waiting plugin move prompt.
        s.dialog = None;
        pump_state_until(&mut s, 5, |st| matches!(st.dialog, Some(crate::actions::Dialog::PluginMove(_))));

        // Cancelling settles the JS promise with { cancelled: true } and leaves the file unmoved.
        crate::actions::cancel_plugin_move(&mut s);
        pump_state_until(&mut s, 5, |st| {
            let res = st.plugins.plugins[0]
                .script
                .as_ref()
                .and_then(|sc| sc.eval_fn(&get_last_fn, &[]).ok())
                .unwrap_or(Data::Nil);
            res.get("cancelled").as_bool() == Some(true)
        });
        assert!(root.join("sub").join("item.txt").is_file());

        // Trigger again with no dialog open, then confirm: settles with { queued: 1 } and moves the file.
        s.plugins.run_command(0, 0, &root, &[], None).expect("run mover 2");
        pump_state_until(&mut s, 5, |st| matches!(st.dialog, Some(crate::actions::Dialog::PluginMove(_))));
        crate::actions::confirm_plugin_move(&mut s);
        pump_state_until(&mut s, 10, |st| {
            let res = st.plugins.plugins[0]
                .script
                .as_ref()
                .and_then(|sc| sc.eval_fn(&get_last_fn, &[]).ok())
                .unwrap_or(Data::Nil);
            res.get("queued").as_i64() == Some(1) && !crate::actions::transfers_running(st)
        });
        assert!(root.join("item.txt").is_file());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scan_skips_staging_dirs_reconcile_remaps_tabs_and_uninstall_refuses_symlinks_without_dropping() {
        let tmp = make_temp_dir("reconcile-and-safety");
        let plugins_dir = tmp.join("plugins");
        let view_js = |id: &str| {
            format!(
                r#"const ui = require("@rune/ui");
module.exports = {{
    name: "{id}",
    commands: [{{ id: "v", label: "View", view() {{ return ui.text("{id}"); }} }}]
}};"#
            )
        };
        std::fs::create_dir_all(plugins_dir.join("beta")).unwrap();
        std::fs::write(plugins_dir.join("beta").join("init.js"), view_js("beta")).unwrap();
        std::fs::create_dir_all(plugins_dir.join(".install-temp-1")).unwrap();
        std::fs::write(plugins_dir.join(".install-temp-1").join("init.js"), view_js("temp")).unwrap();
        std::fs::create_dir_all(plugins_dir.join(".backup-old-1")).unwrap();
        std::fs::write(plugins_dir.join(".backup-old-1").join("init.js"), view_js("old")).unwrap();

        let dummy_cache = || Rc::new(rune::ImageCache::new(Arc::new(|| {})));
        let mut plugins = Plugins::default();
        plugins.set_state_path(tmp.join("plugins-state.json"));
        plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
        assert_eq!(plugins.len(), 1, "staging/hidden dirs must be skipped");
        assert!(plugins.is_installed("beta"));

        // Put active view for "beta" in panes[0] and an inactive tab slot, then add "alpha" (sorts before "beta").
        let mut s = State::placeholder();
        let bi = plugins.index_of("beta").unwrap();
        s.panes[0].plugin_view = Some((bi, 0, s.panes[0].moves));
        let mut bg_pane = crate::model::Pane::new(crate::model::Location::Mock(Vec::new()));
        bg_pane.plugin_view = Some((bi, 0, bg_pane.moves));
        s.tabs[0].items.push(crate::tabs::TabSlot {
            id: 99,
            pane: Some(bg_pane),
            search: String::new(),
            searched: String::new(),
            search_scope: Default::default(),
            name: None,
        });

        std::fs::create_dir_all(plugins_dir.join("alpha")).unwrap();
        std::fs::write(plugins_dir.join("alpha").join("init.js"), view_js("alpha")).unwrap();

        let snap = plugins.view_snapshot();
        plugins.reload();
        plugins.reconcile_views(Some(&snap), &mut s.panes, &mut s.tabs);

        let new_bi = plugins.index_of("beta").unwrap();
        assert_ne!(new_bi, bi, "alpha inserted before beta must shift beta index");
        assert_eq!(s.panes[0].plugin_view, Some((new_bi, 0, s.panes[0].moves)));
        assert_eq!(s.tabs[0].items.last().unwrap().pane.as_ref().unwrap().plugin_view, Some((new_bi, 0, 0)));

        // Replace alpha folder with a symlink (or file when symlinks aren't permitted) -> uninstall must fail AND keep alpha in memory.
        std::fs::remove_dir_all(plugins_dir.join("alpha")).unwrap();
        let target_real = tmp.join("real-target");
        std::fs::create_dir_all(&target_real).unwrap();
        #[cfg(windows)]
        if std::os::windows::fs::symlink_dir(&target_real, plugins_dir.join("alpha")).is_err() {
            std::fs::write(plugins_dir.join("alpha"), b"not a dir").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target_real, plugins_dir.join("alpha")).unwrap();

        assert!(plugins.uninstall("alpha").is_err(), "uninstall must refuse symlink/non-dir");
        assert!(plugins.is_installed("alpha"), "failed uninstall must not drop entry from memory");

        // Disabling beta makes find_command return None, run_command return Err, and clears both active and inactive tab views.
        plugins.set_enabled("beta", false).unwrap();
        assert!(plugins.find_command("beta", "v").is_none());
        assert!(plugins.run_command(new_bi, 0, &tmp, &[], None).is_err());
        plugins.reconcile_views(None, &mut s.panes, &mut s.tabs);
        assert!(s.panes[0].plugin_view.is_none());
        assert!(s.tabs[0].items.last().unwrap().pane.as_ref().unwrap().plugin_view.is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn permissions_validation_persistence_and_live_toggle() {
        assert!(is_safe_network_host("store.steampowered.com"));
        assert!(!is_safe_network_host("*.steampowered.com"));
        assert!(!is_safe_network_host("localhost"));
        assert!(!is_safe_network_host("foo.local"));
        assert!(!is_safe_network_host("169.254.169.254"));
        assert!(!is_safe_network_host("10.0.0.1"));
        assert!(!is_safe_network_host("example.com:8080"));
        assert!(!is_public_ip("127.0.0.1".parse().unwrap()));
        assert!(!is_public_ip("10.1.2.3".parse().unwrap()));
        assert!(!is_public_ip("169.254.169.254".parse().unwrap()));
        assert!(!is_public_ip("100.64.0.1".parse().unwrap()));
        assert!(is_public_ip("8.8.8.8".parse().unwrap()));

        let tmp = make_temp_dir("perms-persist");
        let plugins_dir = tmp.join("plugins");
        let p_dir = plugins_dir.join("reader");
        std::fs::create_dir_all(&p_dir).unwrap();
        std::fs::write(
            p_dir.join("init.js"),
            r#"module.exports = {
    name: "Reader",
    permissions: {
        readFiles: true,
        openFiles: true,
        network: ["STORE.STEAMPOWERED.COM", "localhost", "*.bad.com"]
    },
    commands: [{ id: "go", label: "Go", run() {} }]
};"#,
        )
        .unwrap();

        let state_path = tmp.join("plugins-state.json");
        let dummy_cache = || Rc::new(rune::ImageCache::new(Arc::new(|| {})));
        let mut plugins = Plugins::default();
        plugins.set_state_path(state_path.clone());
        plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);

        let dec = plugins.plugins[0].declared_permissions();
        assert!(dec.read_files);
        assert!(dec.open_files);
        assert_eq!(dec.network, vec!["store.steampowered.com".to_string()]);
        assert_eq!(plugins.plugins[0].pending_permissions(), dec);

        // Live toggle grants read_files and store.steampowered.com without VM restart.
        let partial = PluginPermissions {
            read_files: true,
            open_files: false,
            network: vec!["store.steampowered.com".into(), "extra.com".into()],
        };
        plugins.set_permissions("reader", partial);
        let gr = plugins.plugins[0].granted_permissions();
        assert!(gr.read_files);
        assert!(!gr.open_files);
        assert_eq!(gr.network, vec!["store.steampowered.com".to_string()]);
        assert_eq!(
            plugins.plugins[0].pending_permissions(),
            PluginPermissions {
                read_files: false,
                open_files: true,
                network: Vec::new(),
            }
        );

        // Restart preserves grants.
        let mut restarted = Plugins::default();
        restarted.set_state_path(state_path);
        restarted.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
        assert_eq!(restarted.plugins[0].granted_permissions(), gr);

        // Uninstall clears grant and storage file cleanly.
        let storage_file = tmp.join("plugins-storage").join("reader.json");
        std::fs::create_dir_all(storage_file.parent().unwrap()).unwrap();
        std::fs::write(&storage_file, b"{}").unwrap();
        restarted.uninstall("reader").unwrap();
        assert!(!storage_file.exists());
        assert!(!restarted.state.granted.contains_key("reader"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn api_read_text_open_navigate_storage_and_selection() {
        let tmp = make_temp_dir("apis-expanded");
        let root = tmp.join("root");
        let sub = root.join("sub");
        let outside = tmp.join("outside.txt");
        let plugins_dir = tmp.join("plugins");
        let p_dir = plugins_dir.join("apicheck");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&p_dir).unwrap();
        std::fs::write(root.join("note.txt"), b"hello open explorer").unwrap();
        std::fs::write(root.join("big.txt"), vec![b'a'; MAX_READ_TEXT_BYTES + 1]).unwrap();
        std::fs::write(&outside, b"secret").unwrap();

        std::fs::write(
            p_dir.join("init.js"),
            r#"const oe = require("@openexplorer");
let log = { runs: 0, readErr: null, text: null, openErr: null, navOk: null, bigErr: null, outErr: null, sel: null, stored: null };
module.exports = {
    name: "ApiCheck",
    permissions: { readFiles: true, openFiles: true },
    commands: [
        {
            id: "test",
            label: "Test",
            scope: "any",
            async run(folder, selection) {
                log.readErr = null;
                log.text = null;
                log.bigErr = null;
                log.outErr = null;
                log.openErr = null;
                try {
                    log.sel = selection;
                    oe.storage.set("k", { a: 42 });
                    log.stored = oe.storage.get("k");
                    try {
                        log.text = await oe.readText(folder + (folder.includes("\\") ? "\\" : "/") + "note.txt");
                    } catch (e) {
                        log.readErr = String(e && e.message ? e.message : e);
                    }
                    try {
                        await oe.readText(folder + (folder.includes("\\") ? "\\" : "/") + "big.txt");
                    } catch (e) {
                        log.bigErr = String(e && e.message ? e.message : e);
                    }
                    try {
                        await oe.readText(folder + (folder.includes("\\") ? "\\..\\" : "/../") + "outside.txt");
                    } catch (e) {
                        log.outErr = String(e && e.message ? e.message : e);
                    }
                    try {
                        await oe.open(folder + (folder.includes("\\") ? "\\" : "/") + "note.txt");
                    } catch (e) {
                        log.openErr = String(e && e.message ? e.message : e);
                    }
                } finally {
                    log.runs += 1;
                }
            }
        },
        {
            id: "nav",
            label: "Nav",
            async run(folder) {
                log.navOk = await oe.navigate(folder + (folder.includes("\\") ? "\\" : "/") + "sub");
            }
        }
    ],
    getLog() { return log; }
};"#,
        )
        .unwrap();

        let state_path = tmp.join("plugins-state.json");
        let mut s = State::placeholder();
        s.is_placeholder = false;
        s.plugins.set_state_path(state_path.clone());
        s.plugins
            .start(&plugins_dir, dummy_cache(), Arc::new(|| {}), Some(s.outbox.clone()));
        s.panes[0].go(Location::Local(root.clone()));
        crate::sync_plugin_roots(&s);

        let get_log = s.plugins.plugins[0]
            .script
            .as_ref()
            .and_then(|sc| sc.module().and_then(|m| sc.with_ctx(|ctx| m.get_fn(ctx, "getLog")).flatten()))
            .expect("getLog");

        // Without granted permissions, readText and open reject, while storage & selection succeed.
        s.plugins
            .run_command(0, 0, &root, &[root.join("note.txt")], None)
            .expect("run api test denied");
        pump_state_until(&mut s, 5, |st| {
            let v = st.plugins.plugins[0].script.as_ref().and_then(|sc| sc.eval_fn(&get_log, &[]).ok()).unwrap_or(Data::Nil);
            v.get("runs").as_i64() == Some(1)
        });
        let v1 = s.plugins.plugins[0].script.as_ref().unwrap().eval_fn(&get_log, &[]).unwrap();
        assert!(v1.get("readErr").as_str().unwrap().contains("permission required"));
        assert!(v1.get("openErr").as_str().unwrap().contains("permission required"));
        assert_eq!(v1.get("stored").get("a").as_i64(), Some(42));

        // Grant readFiles (leave openFiles false), verify readText succeeds while big/outside fail.
        s.plugins.set_permissions(
            "apicheck",
            PluginPermissions { read_files: true, open_files: false, network: Vec::new() },
        );
        s.plugins
            .run_command(0, 0, &root, &[root.join("note.txt")], None)
            .expect("run api test granted");
        pump_state_until(&mut s, 5, |st| {
            let v = st.plugins.plugins[0].script.as_ref().and_then(|sc| sc.eval_fn(&get_log, &[]).ok()).unwrap_or(Data::Nil);
            v.get("runs").as_i64() == Some(2)
        });
        let v2 = s.plugins.plugins[0].script.as_ref().unwrap().eval_fn(&get_log, &[]).unwrap();
        assert_eq!(v2.get("text").as_str(), Some("hello open explorer"));
        assert!(v2.get("bigErr").as_str().is_some_and(|m| m.contains("256 KB")));
        assert!(v2.get("outErr").as_str().is_some());

        // Navigate command moves pane[0] into `sub` when PluginAction arrives via inbox.
        s.plugins.run_command(0, 1, &root, &[], None).expect("run nav");
        let sub_canon = std::fs::canonicalize(&sub).unwrap();
        pump_state_until(&mut s, 5, |st| {
            let loc_ok = matches!(
                &st.panes[0].loc,
                Location::Local(p) if std::fs::canonicalize(p).ok().as_ref() == Some(&sub_canon)
            );
            let nav_ok = st.plugins.plugins[0]
                .script
                .as_ref()
                .and_then(|sc| sc.eval_fn(&get_log, &[]).ok())
                .and_then(|v| v.get("navOk").as_bool())
                == Some(true);
            loc_ok && nav_ok
        });
        let v3 = s.plugins.plugins[0].script.as_ref().unwrap().eval_fn(&get_log, &[]).unwrap();
        assert_eq!(v3.get("navOk").as_bool(), Some(true));

        // Storage persisted across restart.
        let mut restarted = Plugins::default();
        restarted.set_state_path(state_path);
        restarted.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
        let get_log2 = restarted.plugins[0]
            .script
            .as_ref()
            .and_then(|sc| sc.module().and_then(|m| sc.with_ctx(|ctx| m.get_fn(ctx, "getLog")).flatten()))
            .expect("getLog2");
        restarted.run_command(0, 0, &root, &[], None).unwrap();
        let v4 = restarted.plugins[0].script.as_ref().unwrap().eval_fn(&get_log2, &[]).unwrap();
        assert_eq!(v4.get("stored").get("a").as_i64(), Some(42));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn api_fetch_respects_permissions_redirects_and_limits() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for stream in listener.incoming().take(3) {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/");
                if path == "/ok" {
                    let body = b"{\"ok\":true}";
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body);
                } else if path == "/redir-evil" {
                    let head = "HTTP/1.1 302 Found\r\nLocation: https://evil.example.com/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(head.as_bytes());
                } else {
                    let body = vec![b'x'; MAX_FETCH_BYTES + 10];
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                }
            }
        });

        let perms_none = PluginPermissions::default();
        assert!(
            fetch_confined(
                &format!("http://127.0.0.1:{port}/ok"),
                FetchOptions { method: "GET".into(), headers: Vec::new(), body: None },
                || perms_none.clone(),
                || true,
            )
            .is_err()
        );

        let perms_local = PluginPermissions {
            read_files: false,
            open_files: false,
            network: vec!["127.0.0.1".into()],
        };
        let ok = fetch_confined(
            &format!("http://127.0.0.1:{port}/ok"),
            FetchOptions { method: "GET".into(), headers: Vec::new(), body: None },
            || perms_local.clone(),
            || true,
        )
        .expect("allowed local fetch");
        assert_eq!(ok.get("ok").as_bool(), Some(true));
        assert_eq!(ok.get("status").as_i64(), Some(200));
        assert_eq!(ok.get("text").as_str(), Some("{\"ok\":true}"));

        // Redirect to unapproved domain must fail cleanly.
        let redir_err = fetch_confined(
            &format!("http://127.0.0.1:{port}/redir-evil"),
            FetchOptions { method: "GET".into(), headers: Vec::new(), body: None },
            || perms_local.clone(),
            || true,
        )
        .unwrap_err();
        assert!(redir_err.contains("permission required"), "{redir_err}");

        // Oversized response must fail cleanly.
        let big_err = fetch_confined(
            &format!("http://127.0.0.1:{port}/big"),
            FetchOptions { method: "GET".into(), headers: Vec::new(), body: None },
            || perms_local.clone(),
            || true,
        )
        .unwrap_err();
        assert!(
            big_err.contains("1 MB") || big_err.contains("limit"),
            "{big_err}"
        );

        let _ = server.join();
    }

    #[test]
    fn network_hardening_ip_filters_redirects_headers_and_action_revalidation() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        // 1. Special-use / tunneling IPv4 & IPv6 blocks are rejected by is_public_ip.
        for bad_ip in [
            "::127.0.0.1",
            "64:ff9b::169.254.169.254",
            "2002:7f00:0001::",
            "2001::1",
            "2001:db8::1",
            "fec0::1",
            "192.0.0.1",
            "240.0.0.1",
        ] {
            let addr: IpAddr = bad_ip.parse().unwrap();
            assert!(!is_public_ip(addr), "should block non-public IP {bad_ip}");
        }
        assert!(is_public_ip("1.1.1.1".parse().unwrap()));
        assert!(is_public_ip("2606:4700:4700::1111".parse().unwrap()));

        // 2. resolve_redirect_url ignores slashes inside query/fragment strings.
        assert_eq!(
            resolve_redirect_url("https://api.example.com/v1/items?cb=https://a/b#x/y", "next.json").unwrap(),
            "https://api.example.com/v1/next.json"
        );
        assert_eq!(
            resolve_redirect_url("https://api.example.com?cb=https://a/b", "next.json").unwrap(),
            "https://api.example.com/next.json"
        );

        // 3. Forbidden hop-by-hop headers are rejected.
        for h in ["te", "Trailer", "Keep-Alive", "Proxy-Authorization", "Host", "Content-Length"] {
            assert!(is_forbidden_fetch_header(h), "should forbid header {h}");
        }

        // 4. Cross-origin redirect strips Authorization/Cookie and Content-Type on 302->GET, and blocks 307 POST.
        fn read_http_req(stream: &mut std::net::TcpStream) -> String {
            let mut raw = Vec::new();
            let mut buf = [0u8; 2048];
            let header_end = loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    return String::from_utf8_lossy(&raw).into_owned();
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let head_str = String::from_utf8_lossy(&raw[..header_end]).to_ascii_lowercase();
            let content_len: usize = head_str
                .lines()
                .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
                .unwrap_or(0);
            while raw.len() < header_end + content_len {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            String::from_utf8_lossy(&raw).into_owned()
        }

        let target_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let target_port = target_listener.local_addr().unwrap().port();
        let target_srv = std::thread::spawn(move || {
            let mut captured = String::new();
            if let Some(Ok(mut stream)) = target_listener.incoming().next() {
                captured = read_http_req(&mut stream);
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
            captured
        });

        let redir_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let redir_port = redir_listener.local_addr().unwrap().port();
        let redir_srv = std::thread::spawn(move || {
            for stream in redir_listener.incoming().take(2) {
                let Ok(mut stream) = stream else { break };
                let req = read_http_req(&mut stream);
                let path = req.split_whitespace().nth(1).unwrap_or("/");
                let status = if path == "/307" { "307 Temporary Redirect" } else { "302 Found" };
                let head = format!(
                    "HTTP/1.1 {status}\r\nLocation: http://127.0.0.1:{target_port}/landed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        });

        let perms_local = PluginPermissions {
            read_files: false,
            open_files: false,
            network: vec!["127.0.0.1".into()],
        };
        let ok = fetch_confined(
            &format!("http://127.0.0.1:{redir_port}/302"),
            FetchOptions {
                method: "POST".into(),
                headers: vec![
                    ("Authorization".into(), "Bearer secret".into()),
                    ("Cookie".into(), "sid=abc".into()),
                    ("Content-Type".into(), "application/json".into()),
                    ("X-Custom".into(), "keep".into()),
                ],
                body: Some("{\"a\":1}".into()),
            },
            || perms_local.clone(),
            || true,
        )
        .expect("302 cross-origin redirect succeeds without leaking credentials");
        assert_eq!(ok.get("text").as_str(), Some("ok"));
        let landed_req = target_srv.join().unwrap().to_ascii_lowercase();
        assert!(!landed_req.contains("authorization:"), "auth leaked: {landed_req}");
        assert!(!landed_req.contains("cookie:"), "cookie leaked: {landed_req}");
        assert!(!landed_req.contains("content-type:"), "content-type leaked on 302 GET downgrade: {land_req}", land_req = landed_req);
        assert!(landed_req.contains("x-custom: keep"), "{landed_req}");

        let err_307 = fetch_confined(
            &format!("http://127.0.0.1:{redir_port}/307"),
            FetchOptions {
                method: "POST".into(),
                headers: Vec::new(),
                body: Some("secret".into()),
            },
            || perms_local.clone(),
            || true,
        )
        .unwrap_err();
        assert!(err_307.contains("cross-origin"), "{err_307}");
        let _ = redir_srv.join();

        // 5. data_to_json rejects deeply nested structures instead of overflowing the stack.
        let mut deep = Data::Integer(1);
        for _ in 0..40 {
            deep = Data::List(vec![deep]);
        }
        let mut budget = MAX_STORAGE_BYTES * 2;
        assert!(data_to_json(&deep, 0, &mut budget).is_err());

        // 6. handle_plugin_action rejects revoked openFiles, disabled plugins, and open dialogs.
        let tmp = make_temp_dir("action-recheck");
        let root = tmp.join("root");
        let plugins_dir = tmp.join("plugins");
        let p_dir = plugins_dir.join("act");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&p_dir).unwrap();
        std::fs::write(root.join("note.txt"), b"hi").unwrap();
        std::fs::write(
            p_dir.join("init.js"),
            r#"module.exports = { name: "Act", permissions: { openFiles: true }, commands: [] };"#,
        )
        .unwrap();

        let mut s = State::placeholder();
        s.is_placeholder = false;
        s.plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), Some(s.outbox.clone()));
        s.panes[0].go(Location::Local(root.clone()));
        crate::sync_plugin_roots(&s);

        // Open permission is missing: rejected.
        crate::handle_plugin_action(
            &mut s,
            PluginAction::Open {
                plugin_id: "act".into(),
                path: root.join("note.txt"),
                completer: None,
                guard: None,
            },
        );
        // Disable plugin -> Navigate rejected.
        s.plugins.set_enabled("act", false).unwrap();
        crate::handle_plugin_action(
            &mut s,
            PluginAction::Navigate {
                plugin_id: "act".into(),
                path: root.clone(),
                completer: None,
                guard: None,
            },
        );
        // Re-enable plugin -> still open root, dialog open rejects Navigate and leaves loc unchanged.
        s.plugins.set_enabled("act", true).unwrap();
        s.dialog = Some(crate::actions::Dialog::Options(Box::new(
            crate::settings::OptionsView::open(crate::settings::OptionsTab::General, &s.settings),
        )));
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        crate::handle_plugin_action(
            &mut s,
            PluginAction::Navigate {
                plugin_id: "act".into(),
                path: sub,
                completer: None,
                guard: None,
            },
        );
        assert!(matches!(&s.panes[0].loc, Location::Local(p) if p == &root));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn remote_image_node_caches_validates_downscales_revokes_and_cleans_on_uninstall() {
        use sha2::Digest as _;
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
            0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let ok_hits = Arc::new(AtomicUsize::new(0));
        let ok_hits_srv = ok_hits.clone();
        let bad_hits = Arc::new(AtomicUsize::new(0));
        let bad_hits_srv = bad_hits.clone();
        let png_vec = png.to_vec();
        let srv = std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/");
                if path == "/cover.png" {
                    ok_hits_srv.fetch_add(1, Ordering::Relaxed);
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        png_vec.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&png_vec);
                } else {
                    bad_hits_srv.fetch_add(1, Ordering::Relaxed);
                    let body = b"not-an-image";
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body);
                }
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        });

        let tmp = make_temp_dir("remote-img");
        let plugins_dir = tmp.join("plugins");
        let p_dir = plugins_dir.join("netimg");
        let root = tmp.join("root");
        std::fs::create_dir_all(&p_dir).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let ok_url = format!("http://127.0.0.1:{port}/cover.png");
        let bad_url = format!("http://127.0.0.1:{port}/bad.bin");
        std::fs::write(
            p_dir.join("init.js"),
            format!(
                r#"const ui = require("@rune/ui");
let curUrl = "{ok_url}";
let curW = 64;
let curH = 96;
module.exports = {{
    name: "NetImg",
    permissions: {{ network: ["127.0.0.1"] }},
    commands: [
        {{
            id: "show",
            label: "Show",
            view() {{
                return ui.col({{ w: "full", h: "full" }}, [
                    ui.image({{ key: "img-net", url: curUrl, w: curW, h: curH, radius: 6 }})
                ]);
            }}
        }}
    ],
    setTarget(u, w, h) {{ curUrl = u; curW = w; curH = h; }}
}};"#
            ),
        )
        .unwrap();

        let state_path = tmp.join("plugins-state.json");
        let mut s = State::placeholder();
        s.plugins.set_state_path(state_path.clone());
        s.plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
        s.panes[0].go(Location::Local(root.clone()));
        s.panes[0].plugin_view = Some((0, 0, s.panes[0].moves));
        s.plugins.sync_roots(vec![root.clone()], std::slice::from_ref(&root));

        fn render_net(s: &State, cx: &mut rune::Cx<State>) -> El {
            let Some((pi, ci, _)) = s.panes[0].plugin_view else {
                return rune::el();
            };
            let Location::Local(ref dir) = s.panes[0].loc else {
                return rune::el();
            };
            s.plugins.render_pane_view(0, pi, ci, dir, s.panes[0].version, cx.system_dark())
        }

        let mut rt = rune::Runtime::new(s, render_net, (400.0, 300.0), rune::Env::new(false, 1.0));
        rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(ok_hits.load(Ordering::Relaxed), 0, "must not fetch without granted permission");

        // Grant permission -> downloads once, caches PNG on disk, settles cleanly.
        rt.update(|s, _| {
            s.plugins.set_permissions(
                "netimg",
                PluginPermissions { read_files: false, open_files: false, network: vec!["127.0.0.1".into()] },
            );
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        rt.frame(1.0 / 60.0);
        while Instant::now() < deadline && !rt.state.plugins.settled() {
            std::thread::sleep(Duration::from_millis(10));
            rt.update(|s, tx| {
                let _ = s.plugins.poll(0.05, tx);
            });
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.state.plugins.settled());
        assert_eq!(ok_hits.load(Ordering::Relaxed), 1);

        let cache_dir = tmp.join("plugins-images").join("netimg");
        let ok_file = cache_dir.join(format!("{}.img", hex::encode(sha2::Sha256::digest(ok_url.as_bytes()))));
        assert!(ok_file.is_file(), "cached remote image file missing");

        // Resizing Small -> Large triggers downscaled decode without any second HTTP fetch.
        rt.update(|s, _| {
            let sc = s.plugins.plugins[0].script.as_ref().unwrap();
            let f = sc.module().and_then(|m| sc.with_ctx(|ctx| m.get_fn(ctx, "setTarget")).flatten()).unwrap();
            let _ = sc.eval_fn(&f, &[Data::String(ok_url.clone()), Data::Integer(116), Data::Integer(174)]);
            s.panes[0].version += 1;
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(ok_hits.load(Ordering::Relaxed), 1, "resize must reuse disk cache");
        assert_eq!(scaled_cover_pt(64.0, 96.0), 128.0);
        assert_eq!(scaled_cover_pt(116.0, 174.0), 192.0);

        // Non-image payload is rejected and never written to disk cache.
        rt.update(|s, _| {
            let sc = s.plugins.plugins[0].script.as_ref().unwrap();
            let f = sc.module().and_then(|m| sc.with_ctx(|ctx| m.get_fn(ctx, "setTarget")).flatten()).unwrap();
            let _ = sc.eval_fn(&f, &[Data::String(bad_url.clone()), Data::Integer(64), Data::Integer(96)]);
            s.panes[0].version += 1;
        });
        let deadline_bad = Instant::now() + Duration::from_secs(3);
        rt.frame(1.0 / 60.0);
        while Instant::now() < deadline_bad && (!rt.state.plugins.settled() || bad_hits.load(Ordering::Relaxed) == 0) {
            std::thread::sleep(Duration::from_millis(10));
            rt.update(|s, tx| {
                let _ = s.plugins.poll(0.05, tx);
            });
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(bad_hits.load(Ordering::Relaxed), 1);
        let bad_file = cache_dir.join(format!("{}.img", hex::encode(sha2::Sha256::digest(bad_url.as_bytes()))));
        assert!(!bad_file.exists(), "invalid image bytes must not be cached on disk");

        // Revoking network permission clears in-memory remote image cache and stops drawing/fetching it.
        rt.update(|s, _| {
            let sc = s.plugins.plugins[0].script.as_ref().unwrap();
            let f = sc.module().and_then(|m| sc.with_ctx(|ctx| m.get_fn(ctx, "setTarget")).flatten()).unwrap();
            let _ = sc.eval_fn(&f, &[Data::String(ok_url.clone()), Data::Integer(64), Data::Integer(96)]);
            s.panes[0].version += 1;
            s.plugins.set_permissions("netimg", PluginPermissions::default());
        });
        rt.frame(1.0 / 60.0);
        assert!(
            rt.state.plugins.plugins[0].remote_images.lock().unwrap().map.is_empty(),
            "permission change must clear cached remote image states"
        );
        assert_eq!(ok_hits.load(Ordering::Relaxed), 1, "revoked permission must not refetch");

        // Uninstall deletes the plugin image cache directory.
        rt.update(|s, _| {
            s.plugins.uninstall("netimg").unwrap();
        });
        assert!(!cache_dir.exists(), "uninstall must delete plugin image cache directory");

        let _ = srv.join();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn remote_image_cache_keeps_pending_when_evicting_oldest() {
        let mut cache = RemoteImageCache::default();
        cache.insert("https://a/0.png".into(), VerifyState::Pending);
        for i in 1..MAX_REMOTE_IMAGE_ENTRIES {
            cache.insert(format!("https://a/{i}.png"), VerifyState::Denied);
        }
        cache.insert("https://a/new.png".into(), VerifyState::Allowed(PathBuf::from("new.img")));
        assert!(matches!(cache.get("https://a/0.png"), Some(VerifyState::Pending)));
        assert!(cache.get("https://a/1.png").is_none());
        assert!(cache.get("https://a/new.png").is_some());
    }

    #[test]
    fn remote_image_transient_failure_uses_cooldown_without_retry_loop() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = stop.clone();
        let srv = std::thread::spawn(move || {
            while !stop_srv.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buf = [0u8; 1024];
                        let _ = stream.read(&mut buf);
                        hits_srv.fetch_add(1, Ordering::Relaxed);
                        let _ = stream.write_all(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let tmp = make_temp_dir("remote-img-cooldown");
        let plugins_dir = tmp.join("plugins");
        let p_dir = plugins_dir.join("netcool");
        let root = tmp.join("root");
        std::fs::create_dir_all(&p_dir).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let url = format!("http://127.0.0.1:{port}/cover.png");
        std::fs::write(
            p_dir.join("init.js"),
            format!(
                r#"const ui = require("@rune/ui");
module.exports = {{
    name: "NetCool",
    permissions: {{ network: ["127.0.0.1"] }},
    commands: [{{
        id: "show",
        label: "Show",
        view() {{
            return ui.col({{ w: "full", h: "full" }}, [
                ui.image({{ key: "img-cool", url: "{url}", w: 64, h: 96 }})
            ]);
        }}
    }}]
}};"#
            ),
        )
        .unwrap();

        let state_path = tmp.join("plugins-state.json");
        let mut s = State::placeholder();
        s.plugins.set_state_path(state_path);
        s.plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
        s.plugins.set_permissions(
            "netcool",
            PluginPermissions { read_files: false, open_files: false, network: vec!["127.0.0.1".into()] },
        );
        s.panes[0].go(Location::Local(root.clone()));
        s.panes[0].plugin_view = Some((0, 0, s.panes[0].moves));
        s.plugins.sync_roots(vec![root.clone()], std::slice::from_ref(&root));

        fn render_cool(s: &State, cx: &mut rune::Cx<State>) -> El {
            let Some((pi, ci, _)) = s.panes[0].plugin_view else { return rune::el() };
            let Location::Local(ref dir) = s.panes[0].loc else { return rune::el() };
            s.plugins.render_pane_view(0, pi, ci, dir, s.panes[0].version, cx.system_dark())
        }

        let mut rt = rune::Runtime::new(s, render_cool, (400.0, 300.0), rune::Env::new(false, 1.0));
        let deadline = Instant::now() + Duration::from_secs(3);
        rt.frame(1.0 / 60.0);
        while Instant::now() < deadline && (!rt.state.plugins.settled() || hits.load(Ordering::Relaxed) == 0) {
            std::thread::sleep(Duration::from_millis(10));
            rt.update(|s, tx| {
                let _ = s.plugins.poll(0.05, tx);
            });
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.state.plugins.settled(), "transient failure must settle instead of tight-looping");
        // Additional forced redraws must hit Cooldown and never issue another HTTP request.
        for _ in 0..5 {
            rt.update(|s, _| {
                s.panes[0].version += 1;
            });
            rt.frame(1.0 / 60.0);
        }
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(hits.load(Ordering::Relaxed), 1, "transient failure must enter cooldown after 1 attempt");
        let guard = rt.state.plugins.plugins[0].remote_images.lock().unwrap();
        assert!(matches!(guard.get(&url), Some(VerifyState::Cooldown(_))));
        drop(guard);

        stop.store(true, Ordering::Release);
        let _ = srv.join();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn settings_api_reads_live_validates_and_clears_on_uninstall() {
        let tmp = make_temp_dir("settings-api");
        let plugins_dir = tmp.join("plugins");
        let p_dir = plugins_dir.join("cfg");
        std::fs::create_dir_all(&p_dir).unwrap();
        std::fs::write(
            p_dir.join("init.js"),
            r#"const oe = require("@openexplorer");
module.exports = {
    name: "CfgPlugin",
    settings: [
        { id: "mode", label: "Mode", description: "Grid mode", secret: false },
        { id: "sgdbApiKey", label: "API Key", description: "Secret key", secret: true }
    ],
    readAll() {
        return {
            mode: oe.settings.get("mode") ?? null,
            key: oe.settings.get("sgdbApiKey") ?? null,
            unknown: oe.settings.get("undeclared") ?? null
        };
    }
};"#,
        )
        .unwrap();

        let state_path = tmp.join("plugins-state.json");
        let mut plugins = Plugins::default();
        plugins.set_state_path(state_path.clone());
        plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
        assert_eq!(plugins.plugins[0].settings_defs().len(), 2);

        let read_all = |ps: &Plugins| {
            let sc = ps.plugins[0].script.as_ref().unwrap();
            let f = sc
                .module()
                .and_then(|m| sc.with_ctx(|ctx| m.get_fn(ctx, "readAll")).flatten())
                .unwrap();
            sc.eval_fn(&f, &[]).unwrap()
        };

        let r0 = read_all(&plugins);
        assert!(matches!(r0.get("mode"), Data::Nil));
        assert!(matches!(r0.get("key"), Data::Nil));
        assert!(matches!(r0.get("unknown"), Data::Nil));

        // Validation rejects control characters and > 4 KB values with localized errors, without saving partial values.
        let err_ctrl = plugins
            .set_plugin_settings("cfg", BTreeMap::from([("mode".into(), "bad\nline".into())]))
            .unwrap_err();
        assert_eq!(err_ctrl, tr!("plugins.err_setting_control_chars", label = "Mode"));
        let err_len = plugins
            .set_plugin_settings(
                "cfg",
                BTreeMap::from([("mode".into(), "ok".into()), ("sgdbApiKey".into(), "x".repeat(4097))]),
            )
            .unwrap_err();
        assert_eq!(err_len, tr!("plugins.err_setting_too_long", label = "API Key"));
        assert!(matches!(read_all(&plugins).get("mode"), Data::Nil));

        // Live update makes both plain and secret values immediately visible to JS without restart.
        plugins
            .set_plugin_settings(
                "cfg",
                BTreeMap::from([
                    ("mode".into(), "  compact  ".into()),
                    ("sgdbApiKey".into(), "secret_123".into()),
                    ("undeclared".into(), "ignored".into()),
                ]),
            )
            .expect("save settings");
        let r1 = read_all(&plugins);
        assert_eq!(r1.get("mode").as_str(), Some("compact"));
        assert_eq!(r1.get("key").as_str(), Some("secret_123"));
        assert!(matches!(r1.get("unknown"), Data::Nil));

        // Plain settings persist on disk, while secret values stay out of plaintext state JSON.
        let state_txt = std::fs::read_to_string(&state_path).unwrap();
        assert!(state_txt.contains("\"compact\""));
        assert!(!state_txt.contains("secret_123"));

        let mut restarted = Plugins::default();
        restarted.set_state_path(state_path.clone());
        restarted.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
        let r2 = read_all(&restarted);
        assert_eq!(r2.get("mode").as_str(), Some("compact"));
        // In cfg!(test), OS keyring lookup is skipped cleanly so secret stays empty after restart.
        assert!(matches!(r2.get("key"), Data::Nil));

        // Even when cached state.meta is missing/stale on startup, scan_dir refreshes setting_values
        // against newly parsed module.exports.settings so saved plain values remain readable.
        restarted.state.meta.clear();
        restarted.save_state();
        let mut stale_restart = Plugins::default();
        stale_restart.set_state_path(state_path.clone());
        stale_restart.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
        let r3 = read_all(&stale_restart);
        assert_eq!(r3.get("mode").as_str(), Some("compact"));

        stale_restart.uninstall("cfg").unwrap();
        assert!(!stale_restart.state.settings.contains_key("cfg"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
