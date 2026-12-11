//! Sandboxed JavaScript community plugins powered by `rune-psychoscript`.
//!
//! Each subfolder of the plugins directory holding an `init.js` loads into its own VM, exposing
//! commands on local folders and optional custom pane views. File access is strictly confined to
//! the active root folders via `@openexplorer` (`list`, `walk`) and `ui.image`.

use std::cell::{Cell, Ref, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use rune::{El, Image, ImageCache, SurfaceFit, Tx, Waker, el};
use rune_psychoscript::{Data, HostNode, JsError, JsFn, JsObj, LogLevel, Script, ScriptOptions, Sources};

use crate::State;
#[cfg(test)]
use crate::model::Location;

/// One command exported by a plugin.
pub struct PluginCommand {
    #[cfg_attr(not(test), allow(dead_code))]
    pub id: String,
    pub label: String,
    pub view: Option<JsFn>,
}

#[derive(Default)]
struct LoadedMeta {
    name: String,
    commands: Vec<PluginCommand>,
}

/// One loaded community plugin (`<plugins_dir>/<id>/init.js`).
pub struct Plugin {
    pub id: String,
    script: Script,
    meta: Rc<RefCell<LoadedMeta>>,
}

impl Plugin {
    pub fn name(&self) -> Ref<'_, str> {
        Ref::map(self.meta.borrow(), |m| m.name.as_str())
    }

    pub fn commands(&self) -> Ref<'_, [PluginCommand]> {
        Ref::map(self.meta.borrow(), |m| m.commands.as_slice())
    }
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
    pending_dir: Option<PathBuf>,
    pending_ops: Arc<AtomicUsize>,
    pending_images: Rc<RefCell<Vec<Image>>>,
}

impl Plugins {
    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Plugin> {
        self.plugins.iter()
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.plugins.iter().position(|p| p.id == id)
    }

    pub fn has_pending_dir(&self) -> bool {
        self.pending_dir.is_some()
    }

    /// Sets a custom plugins directory to load during [`setup`](crate::setup) (used by scenes).
    pub fn set_dir(&mut self, dir: PathBuf) {
        self.pending_dir = Some(dir);
    }

    /// Starts plugins from `pending_dir` if set, otherwise `default_dir`.
    pub fn start_with_default(&mut self, default_dir: PathBuf, images: Rc<ImageCache>, waker: Waker) {
        let dir = self.pending_dir.take().unwrap_or(default_dir);
        self.start(&dir, images, waker);
    }

    /// Loads every `<dir>/<id>/init.js` plugin and attaches `images` and `waker`.
    pub fn start(&mut self, dir: &Path, images: Rc<ImageCache>, waker: Waker) {
        self.images = Some(images);
        self.waker = Some(waker);
        self.plugins.clear();
        if !dir.is_dir() {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut subdirs: Vec<(String, PathBuf)> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.is_dir() && p.join("init.js").is_file() {
                    Some((e.file_name().to_string_lossy().into_owned(), p))
                } else {
                    None
                }
            })
            .collect();
        subdirs.sort_by(|a, b| a.0.cmp(&b.0));

        for (id, folder) in subdirs {
            if let Some(plugin) = self.load_one(&id, &folder) {
                self.plugins.push(plugin);
            }
        }
    }

    fn load_one(&self, id: &str, folder: &Path) -> Option<Plugin> {
        let sources = match Sources::from_dir(folder) {
            Ok(s) => s,
            Err(err) => {
                openexplorer_gdrive::log(&format!("plugin {id}: failed to read sources: {err}"));
                return None;
            }
        };
        let meta_out = Rc::new(RefCell::new(LoadedMeta {
            name: id.to_string(),
            commands: Vec::new(),
        }));
        let meta_ref = meta_out.clone();
        let fallback_name = id.to_string();
        let roots_host = self.allowed_roots.clone();
        let ops_counter = self.pending_ops.clone();
        let roots_node = self.allowed_roots.clone();
        let gen_node = self.roots_gen.clone();
        let verify_ver_node = self.verify_ver.clone();
        let verified_node = self.verified_images.clone();
        let ops_node = self.pending_ops.clone();
        let waker_node = self.waker.clone();
        let images_node = self.images.clone();
        let pending_imgs = self.pending_images.clone();
        let log_id = id.to_string();

        let opts = ScriptOptions::new()
            .on_log(move |level, msg| {
                if matches!(level, LogLevel::Warn | LogLevel::Error) {
                    openexplorer_gdrive::log(&format!("plugin {log_id}: {msg}"));
                }
            })
            .setup(move |host| {
                let roots_list = roots_host.clone();
                let ops_list = ops_counter.clone();
                let list_fn = host.async_function("list", move |ctx, args, done| {
                    let Some(raw_path) = args.first().copied().and_then(|v| ctx.as_str(v)) else {
                        return Err(JsError::type_error("list(path): expected string path"));
                    };
                    let roots = roots_list.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let guard = PendingGuard::new(&ops_list);
                    rune_psychoscript::spawn_blocking(move || {
                        let _guard = guard;
                        if !done.is_live() {
                            return;
                        }
                        match list_dir_confined(Path::new(&raw_path), &roots) {
                            Ok(items) => done.complete(Data::List(items)),
                            Err(err) => done.reject(err),
                        }
                    });
                    Ok(())
                })?;

                let roots_walk = roots_host.clone();
                let ops_walk = ops_counter.clone();
                let walk_fn = host.async_function("walk", move |ctx, args, done| {
                    let Some(raw_path) = args.first().copied().and_then(|v| ctx.as_str(v)) else {
                        return Err(JsError::type_error("walk(path): expected string path"));
                    };
                    let roots = roots_walk.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let guard = PendingGuard::new(&ops_walk);
                    rune_psychoscript::spawn_blocking(move || {
                        let _guard = guard;
                        if !done.is_live() {
                            return;
                        }
                        match walk_dir_confined(Path::new(&raw_path), &roots, || done.is_live()) {
                            Ok(items) => done.complete(Data::List(items)),
                            Err(err) => done.reject(err),
                        }
                    });
                    Ok(())
                })?;

                let list_k = host.ctx().key("list");
                let walk_k = host.ctx().key("walk");
                let mod_obj = host.ctx().new_object_with(&[(list_k, list_fn), (walk_k, walk_fn)]);
                host.register_module("@openexplorer", mod_obj);
                Ok(())
            })
            .start(move |ctx, mod_val, _| {
                let mut next = LoadedMeta {
                    name: fallback_name.clone(),
                    commands: Vec::new(),
                };
                if let Some(obj) = JsObj::pin(ctx, mod_val) {
                    if let Some(name) = obj.get_str(ctx, "name").filter(|s| !s.trim().is_empty()) {
                        next.name = name;
                    }
                    if let Some(arr) = obj.get(ctx, "commands")
                        && let Some(len) = ctx.array_len(arr)
                    {
                        for i in 0..len {
                            let Some(item_val) = ctx.array_get(arr, i) else { continue };
                            let Some(item) = JsObj::pin(ctx, item_val) else { continue };
                            let Some(cmd_id) = item.get_str(ctx, "id") else { continue };
                            let Some(label) = item.get_str(ctx, "label") else { continue };
                            let view = item.get_fn(ctx, "view");
                            next.commands.push(PluginCommand { id: cmd_id, label, view });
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
                    let roots_ver = gen_node.load(Ordering::Relaxed);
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
                                let _guard = guard;
                                let result = verify_image_path(Path::new(&raw_path), &roots);
                                if gen_bg.load(Ordering::Relaxed) == roots_ver {
                                    let next = match result {
                                        Ok(canon) => VerifyState::Allowed(canon),
                                        Err(_) => VerifyState::Denied,
                                    };
                                    verified_bg.lock().unwrap_or_else(|e| e.into_inner()).insert(key, next);
                                    ver_bg.fetch_add(1, Ordering::Relaxed);
                                    if let Some(waker) = &waker_bg {
                                        waker();
                                    }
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
        Some(Plugin {
            id: id.to_string(),
            script,
            meta: meta_out,
        })
    }

    /// Updates the allowed filesystem roots to `roots`, resetting per-root caches when changed.
    pub fn sync_roots(&self, roots: Vec<PathBuf>) {
        let mut cur = self.allowed_roots.lock().unwrap_or_else(|e| e.into_inner());
        if *cur == roots {
            return;
        }
        *cur = roots;
        drop(cur);
        self.roots_gen.fetch_add(1, Ordering::Relaxed);
        self.verified_images.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.pending_images.borrow_mut().clear();
    }

    /// Advances plugin timers and async host completions; returns `true` when any script changed.
    pub fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        self.pending_images.borrow_mut().retain(|img| !img.is_ready());
        let cur_verify = self.verify_ver.load(Ordering::Relaxed);
        let mut changed = cur_verify != self.polled_verify_ver;
        self.polled_verify_ver = cur_verify;
        for plugin in &self.plugins {
            changed |= plugin.script.poll(now, tx);
        }
        changed
    }

    /// Whether background `@openexplorer` work and requested cover decodes have settled (for `--settle`).
    pub fn settled(&self) -> bool {
        if self.pending_ops.load(Ordering::Relaxed) > 0 {
            return false;
        }
        if self.rendered_verify_ver.get() != self.verify_ver.load(Ordering::Relaxed) {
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
        if let Some(err) = plugin.script.error() {
            return wrap_pane_el(p, plugin.script.error_card::<State>(&err, dark));
        }
        let view_fn = {
            let meta = plugin.meta.borrow();
            meta.commands.get(ci).and_then(|c| c.view.clone())
        };
        let Some(view_fn) = view_fn else {
            return el().w_full().grow(1.0);
        };
        let cur_verify = self.verify_ver.load(Ordering::Relaxed);
        self.rendered_verify_ver.set(cur_verify);
        let ver = mix_version(
            plugin.script.version(),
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
        match plugin.script.render_fn::<State>(&id, ver, dark, &view_fn, &args) {
            Ok(Some(rendered)) => wrap_pane_el(p, rendered),
            Ok(None) => el().w_full().grow(1.0),
            Err(err) => wrap_pane_el(p, plugin.script.error_card::<State>(&err, dark)),
        }
    }
}

struct PendingGuard(Arc<AtomicUsize>);

impl PendingGuard {
    fn new(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        PendingGuard(counter.clone())
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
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

/// Normalizes a path without touching disk, rejecting any `..` (`ParentDir`) traversal.
fn normalize_lexical(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => return None,
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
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
        plugins.start(&tmp, dummy_cache(), Arc::new(|| {}));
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
        s.plugins.start(&repo_plugins, dummy_cache(), Arc::new(|| {}));
        let gi = s.plugins.index_of("games").expect("games plugin");
        s.panes[0].go(Location::Local(games_dir.clone()));
        s.panes[0].plugin_view = Some((gi, 0, s.panes[0].moves));
        s.plugins.sync_roots(vec![games_dir]);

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
            rt.state.plugins.plugins[gi].script.error().is_none(),
            "{:?}",
            rt.state.plugins.plugins[gi].script.error()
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
}
