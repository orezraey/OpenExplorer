//! Sandboxed JavaScript community plugins powered by `rune-psychoscript`.
//!
//! Each subfolder of the plugins directory holding an `init.js` loads into its own VM, exposing
//! commands on local folders and optional custom pane views. File access is strictly confined to
//! the active root folders via `@openexplorer` (`list`, `walk`) and `ui.image`.

use std::cell::{Cell, Ref, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf, Prefix};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use openexplorer_i18n::t;
use rune::{El, Image, ImageCache, SurfaceFit, Tx, Waker, el};
use rune_psychoscript::{Completer, Data, HostNode, JsError, JsFn, JsObj, LogLevel, Script, ScriptOptions, Sources};
use serde::{Deserialize, Serialize};

use crate::State;
use crate::model::Location;

/// One command exported by a plugin.
pub struct PluginCommand {
    pub id: String,
    pub label: String,
    pub view: Option<JsFn>,
    pub run: Option<JsFn>,
}

#[derive(Default)]
struct LoadedMeta {
    name: String,
    version: Option<String>,
    description: Option<String>,
    commands: Vec<PluginCommand>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct CachedMeta {
    name: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct StoredPluginState {
    disabled: BTreeSet<String>,
    meta: HashMap<String, CachedMeta>,
}

static STATE_SAVE_NONCE: AtomicU64 = AtomicU64::new(1);
const MAX_STATE_BYTES: u64 = 1024 * 1024;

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
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let Ok(json) = serde_json::to_string_pretty(self) else {
            return;
        };
        let Some(parent) = path.parent() else {
            return;
        };
        let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("plugins-state.json");
        let nonce = STATE_SAVE_NONCE.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".{fname}.{}.{nonce}.tmp", std::process::id()));
        use std::io::Write as _;
        let res = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .and_then(|mut f| {
                f.write_all(json.as_bytes())?;
                f.sync_all()
            })
            .and_then(|()| std::fs::rename(&tmp, path));
        if res.is_err() {
            let _ = std::fs::remove_file(&tmp);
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

#[derive(Clone)]
enum VerifyState {
    Pending,
    Allowed(PathBuf),
    Denied,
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
        self.state_path = Some(path);
    }

    /// Populates mock installed plugins for headless Opções scenes without touching disk or VMs.
    pub fn set_preview_plugins(&mut self, items: Vec<PreviewPlugin<'_>>) {
        self.pending_dir = None;
        self.state_path = None;
        self.state = StoredPluginState::default();
        self.plugins = items
            .into_iter()
            .map(|item| Plugin {
                id: item.id.to_string(),
                dir: PathBuf::new(),
                script: None,
                meta: Rc::new(RefCell::new(LoadedMeta {
                    name: item.name.to_string(),
                    version: item.version.map(str::to_string),
                    description: item.description.map(str::to_string),
                    commands: Vec::new(),
                })),
                action_roots: Arc::new(Mutex::new(Vec::new())),
                enabled: item.enabled,
                static_error: item.error.map(str::to_string),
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
            custom
        } else {
            self.state_path = Some(openexplorer_gdrive::config_dir().join("plugins-state.json"));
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
                if name.starts_with('.') {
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
            let initial = match cached {
                Some(c) => LoadedMeta {
                    name: if c.name.is_empty() { id.clone() } else { c.name },
                    version: c.version,
                    description: c.description,
                    commands: Vec::new(),
                },
                None => LoadedMeta {
                    name: id.clone(),
                    version: None,
                    description: None,
                    commands: Vec::new(),
                },
            };
            let meta_out = Rc::new(RefCell::new(initial));
            let action_roots = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
            let (script, static_error) = if enabled {
                match self.load_script(&id, &folder, &meta_out, &action_roots) {
                    Ok(s) => {
                        let m = meta_out.borrow();
                        let fresh = CachedMeta {
                            name: m.name.clone(),
                            version: m.version.clone(),
                            description: m.description.clone(),
                        };
                        let stale = self.state.meta.get(&id).is_none_or(|prev| {
                            prev.name != fresh.name || prev.version != fresh.version || prev.description != fresh.description
                        });
                        if stale {
                            self.state.meta.insert(id.clone(), fresh);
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
                enabled,
                static_error,
            });
        }
        if meta_changed {
            self.save_state();
        }
    }

    fn load_script(
        &self,
        id: &str,
        folder: &Path,
        meta_out: &Rc<RefCell<LoadedMeta>>,
        action_roots: &Arc<Mutex<Vec<PathBuf>>>,
    ) -> Result<Script, String> {
        let sources = Sources::from_dir(folder).map_err(|err| {
            openexplorer_gdrive::log(&format!("plugin {id}: failed to read sources: {err}"));
            err.to_string()
        })?;
        let meta_ref = meta_out.clone();
        let meta_move = meta_out.clone();
        let fallback_name = id.to_string();
        let action_roots_host = action_roots.clone();
        let roots_host = self.allowed_roots.clone();
        let ops_counter = self.pending_ops.clone();
        let outbox_host = self.outbox.clone();
        let waker_host = self.waker.clone();
        let roots_node = self.allowed_roots.clone();
        let gen_node = self.roots_gen.clone();
        let verify_ver_node = self.verify_ver.clone();
        let verified_node = self.verified_images.clone();
        let ops_node = self.pending_ops.clone();
        let waker_node = self.waker.clone();
        let images_node = self.images.clone();
        let pending_imgs = self.pending_images.clone();
        let log_id = id.to_string();
        let last_err_log = self.last_error.clone();
        let waker_log = self.waker.clone();

        let opts = ScriptOptions::new()
            .on_log(move |level, msg| {
                if matches!(level, LogLevel::Warn | LogLevel::Error) {
                    openexplorer_gdrive::log(&format!("plugin {log_id}: {msg}"));
                }
                if level == LogLevel::Error {
                    *last_err_log.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{log_id}: {msg}"));
                    if let Some(waker) = &waker_log {
                        waker();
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

                let list_k = host.ctx().key("list");
                let walk_k = host.ctx().key("walk");
                let move_k = host.ctx().key("move");
                let mod_obj = host.ctx().new_object_with(&[(list_k, list_fn), (walk_k, walk_fn), (move_k, move_fn)]);
                host.register_module("@openexplorer", mod_obj);
                Ok(())
            })
            .start(move |ctx, mod_val, _| {
                let mut next = LoadedMeta {
                    name: fallback_name.clone(),
                    version: None,
                    description: None,
                    commands: Vec::new(),
                };
                if let Some(obj) = JsObj::pin(ctx, mod_val) {
                    if let Some(name) = obj.get_str(ctx, "name").filter(|s| !s.trim().is_empty()) {
                        next.name = name;
                    }
                    next.version = obj.get_str(ctx, "version").filter(|s| !s.trim().is_empty());
                    next.description = obj.get_str(ctx, "description").filter(|s| !s.trim().is_empty());
                    if let Some(arr) = obj.get(ctx, "commands")
                        && let Some(len) = ctx.array_len(arr)
                    {
                        for i in 0..len {
                            let Some(item_val) = ctx.array_get(arr, i) else { continue };
                            let Some(item) = JsObj::pin(ctx, item_val) else { continue };
                            let Some(cmd_id) = item.get_str(ctx, "id") else { continue };
                            let Some(label) = item.get_str(ctx, "label") else { continue };
                            let view = item.get_fn(ctx, "view");
                            let run = item.get_fn(ctx, "run");
                            next.commands.push(PluginCommand { id: cmd_id, label, view, run });
                        }
                    }
                }
                *meta_ref.borrow_mut() = next;
                Ok(())
            })
            .node(
                HostNode::new("image", move |args| {
                    let raw_path = args.string("path").unwrap_or("").to_owned();
                    let w = args.number("w").unwrap_or(0.0).max(0.0) as f32;
                    let h = args.number("h").unwrap_or(0.0).max(0.0) as f32;
                    let radius = args.number("radius").unwrap_or(0.0).max(0.0) as f32;
                    let mut node = el().size(w, h);
                    if radius > 0.0 {
                        node = node.radius(radius);
                    }
                    if raw_path.is_empty() || w <= 0.0 || h <= 0.0 {
                        return Ok(node);
                    }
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
                            if let Some(images) = &images_node {
                                let size_pt = scaled_cover_pt(w, h);
                                let img = images.file_scaled(&canon, size_pt, 2.0);
                                node = node.pixels_fit(img.pixels(), SurfaceFit::Fill);
                                if !img.is_ready() {
                                    let mut pending = pending_imgs.borrow_mut();
                                    let id = img.id();
                                    if !pending.iter().any(|existing| existing.id() == id) {
                                        pending.push(img);
                                    }
                                }
                            }
                        }
                        Some(VerifyState::Pending | VerifyState::Denied) => {}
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
                    Ok(node)
                })
                .props(|name| matches!(name, "path" | "w" | "h" | "radius")),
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
    /// reflect their new version and description before being re-enabled.
    pub fn cache_catalog_meta(&mut self, id: &str, name: &str, version: &str, description: &str) {
        self.state.meta.insert(
            id.to_string(),
            CachedMeta {
                name: name.to_string(),
                version: (!version.trim().is_empty()).then(|| version.to_string()),
                description: (!description.trim().is_empty()).then(|| description.to_string()),
            },
        );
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
            plugin.script = None;
            plugin.static_error = None;
            plugin.action_roots.lock().unwrap_or_else(|e| e.into_inner()).clear();
            let cached = {
                let mut m = plugin.meta.borrow_mut();
                m.commands.clear();
                CachedMeta {
                    name: m.name.clone(),
                    version: m.version.clone(),
                    description: m.description.clone(),
                }
            };
            self.state.meta.insert(id.to_string(), cached);
            self.save_state();
            return Ok(());
        }

        let dir = self.plugins[pi].dir.clone();
        if !dir.is_dir() {
            return Err(t!("plugins.err_folder_missing").into());
        }
        self.state.disabled.remove(id);
        let meta_rc = self.plugins[pi].meta.clone();
        let roots_rc = self.plugins[pi].action_roots.clone();
        let (script, static_error) = match self.load_script(id, &dir, &meta_rc, &roots_rc) {
            Ok(s) => {
                let m = meta_rc.borrow();
                self.state.meta.insert(
                    id.to_string(),
                    CachedMeta {
                        name: m.name.clone(),
                        version: m.version.clone(),
                        description: m.description.clone(),
                    },
                );
                (Some(s), None)
            }
            Err(err) => (None, Some(err)),
        };
        let plugin = &mut self.plugins[pi];
        plugin.enabled = true;
        plugin.script = script;
        plugin.static_error = static_error;
        self.save_state();
        Ok(())
    }

    /// Removes plugin `id` from disk (refusing symlinks) and unloads its VM.
    pub fn uninstall(&mut self, id: &str) -> Result<String, String> {
        let safe_name = !id.is_empty()
            && !id.starts_with('.')
            && id != ".."
            && !id.contains(['/', '\\', ':', '\0'])
            && !id.chars().any(char::is_control)
            && !crate::plugin_catalog::is_windows_reserved(id);
        if !safe_name {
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
        self.plugins.retain(|p| p.id != id);
        self.state.disabled.remove(id);
        self.state.meta.remove(id);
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

    /// Runs plugin `pi`, command `ci`'s action function `run(folder)` on local `folder`.
    pub fn run_command(&self, pi: usize, ci: usize, folder: &Path, tx: Option<&mut Tx>) -> Result<(), String> {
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
        let res = script
            .spawn_fn(&run_fn, &[Data::String(folder.to_string_lossy().into_owned())], tx)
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
        if let Some(err) = script.error() {
            return wrap_pane_el(p, script.error_card::<State>(&err, dark));
        }
        let view_fn = {
            let meta = plugin.meta.borrow();
            meta.commands.get(ci).and_then(|c| c.view.clone())
        };
        let Some(view_fn) = view_fn else {
            return el().w_full().grow(1.0);
        };
        let cur_verify = self.verify_ver.load(Ordering::Acquire);
        self.rendered_verify_ver.set(cur_verify);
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
            Ok(Some(rendered)) => wrap_pane_el(p, rendered),
            Ok(None) => el().w_full().grow(1.0),
            Err(err) => wrap_pane_el(p, script.error_card::<State>(&err, dark)),
        }
    }
}

struct PendingGuard(Arc<AtomicUsize>);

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

fn wrap_pane_el(p: usize, child: El) -> El {
    el().key(format!("plugin-pane-{p}")).w_full().grow(1.0).min_h(0.0).child(child)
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

/// Target point size passed to `ImageCache::file_scaled` so high-res covers decode down to the
/// card's actual display dimensions instead of retaining full source textures in memory.
pub(crate) fn scaled_cover_pt(w: f32, h: f32) -> f32 {
    w.max(h).clamp(1.0, 2048.0)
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

        // Cover scale uses the larger dimension of the requested card size.
        assert_eq!(scaled_cover_pt(116.0, 174.0), 174.0);
        assert_eq!(scaled_cover_pt(84.0, 126.0), 126.0);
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
        s.plugins.start(&repo_plugins, dummy_cache(), Arc::new(|| {}), None);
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
        assert!(rt.presented("size-large").is_some(), "size toggle missing from rendered games view");
        assert!(rt.presented("game-Ember Keep").is_some(), "Ember Keep tile missing from rendered games view");
        assert!(rt.presented("game-Lantern Road").is_some(), "Lantern Road tile missing from rendered games view");
        let verified_allowed = rt
            .state
            .plugins
            .verified_images
            .lock()
            .unwrap()
            .values()
            .any(|v| matches!(v, VerifyState::Allowed(_)));
        assert!(verified_allowed, "Ember Keep cover.png should be verified and allowed");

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
            .run_command(fi, 0, &root, None)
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
        plugins.run_command(0, 0, &root, None).expect("run dummy 1");
        plugins.run_command(0, 0, &root2, None).expect("run dummy 2");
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
        s.plugins.run_command(0, 0, &root, None).expect("run mover");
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
        s.plugins.run_command(0, 0, &root, None).expect("run mover 2");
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
        assert!(plugins.run_command(new_bi, 0, &tmp, None).is_err());
        plugins.reconcile_views(None, &mut s.panes, &mut s.tabs);
        assert!(s.panes[0].plugin_view.is_none());
        assert!(s.tabs[0].items.last().unwrap().pane.as_ref().unwrap().plugin_view.is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
