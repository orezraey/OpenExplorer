//! Linux's own icons, as its file managers show them: looked up by name in the user's icon theme,
//! then the themes it inherits and hicolor (the freedesktop.org Icon Theme Specification), and
//! drawn from their SVG or PNG files. A file type's icon name comes from the shared MIME database
//! (`globs2`, `generic-icons`), the user's folders' (Documents, Downloads…) from `user-dirs.dirs`.
//!
//! The lookups read only the folders and settings handed in, so the tests run on any system;
//! only Linux and the other freedesktop systems use them for the app.

#![cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use resvg::tiny_skia;

use super::{IconBitmaps, IconKey, JUMBO, LARGE, Rgba, SMALL};
use crate::model::DriveKind;

/// The system's icon for `key`, `None` when no theme has one (the app's own icon shows then).
pub fn lookup(key: &IconKey, big: bool) -> Option<IconBitmaps> {
    static SYSTEM: OnceLock<System> = OnceLock::new();
    let system = SYSTEM.get_or_init(|| System::load(Env::from_process()));
    let names = system.names(key, crate::mounts::list)?;
    system.themes.bitmaps(&names, big)
}

/// Where the freedesktop files are: the XDG variables, or their defaults.
#[derive(Clone, Debug, Default)]
pub struct Env {
    pub home: Option<PathBuf>,
    pub config_home: Option<PathBuf>,
    pub data_home: Option<PathBuf>,
    pub data_dirs: Vec<PathBuf>,
    /// `XDG_CURRENT_DESKTOP`, lowercased ("gnome", "kde", "x-cinnamon"…).
    pub desktop: String,
}

impl Env {
    fn from_process() -> Env {
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = var("HOME");
        let config_home = var("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")));
        let data_home = var("XDG_DATA_HOME").or_else(|| home.as_ref().map(|h| h.join(".local/share")));
        let dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        let data_dirs = dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from).collect();
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
        Env { home, config_home, data_home, data_dirs, desktop }
    }

    /// The data folders, the user's first.
    fn data(&self) -> impl Iterator<Item = &PathBuf> {
        self.data_home.iter().chain(&self.data_dirs)
    }

    /// The folders icon themes live in, most important first, as GTK looks:
    /// `~/.local/share/icons`, `~/.icons`, then each data folder's `icons`.
    fn icon_bases(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        let all = self.data_home.iter().map(|d| d.join("icons")).chain(self.home.iter().map(|h| h.join(".icons"))).chain(self.data_dirs.iter().map(|d| d.join("icons")));
        for base in all {
            if !out.contains(&base) {
                out.push(base);
            }
        }
        out
    }
}

/// What the lookups need, read once.
struct System {
    home: Option<PathBuf>,
    themes: Themes,
    mime: MimeDb,
    /// The user's folders by their `user-dirs.dirs` name ("DOCUMENTS").
    user_dirs: Vec<(String, PathBuf)>,
}

impl System {
    fn load(env: Env) -> System {
        let bases = env.icon_bases();
        let kde = env.desktop.contains("kde");
        // The desktop's own theme comes after the user's chain, for the icons it lacks.
        let defaults: &[&str] = if kde { &["breeze", "Adwaita"] } else { &["Adwaita", "breeze"] };
        let themes = Themes::new(&bases, &wanted_themes(&env), defaults);
        let user_dirs = env.home.as_deref().map(|h| user_dirs(read_config(&env, "user-dirs.dirs").as_deref(), h)).unwrap_or_default();
        System { home: env.home.clone(), themes, mime: MimeDb::load(&env), user_dirs }
    }

    /// The icon names to try for `key`, the most specific first; `None` for a folder with no
    /// icon of its own (it shows [`IconKey::Folder`]). `mounts` lists the disks, read only for
    /// a path.
    fn names(&self, key: &IconKey, mounts: impl FnOnce() -> Vec<(PathBuf, DriveKind)>) -> Option<Vec<String>> {
        let owned = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        match key {
            IconKey::Computer => Some(owned(&["computer"])),
            IconKey::Folder => Some(owned(&["folder"])),
            IconKey::Ext(ext) => Some(self.mime.icon_names(ext)),
            IconKey::Dir(path) => special_folder(path, self.home.as_deref(), &self.user_dirs).map(owned),
            IconKey::Path(path) => {
                if let Some(names) = special_folder(path, self.home.as_deref(), &self.user_dirs) {
                    return Some(owned(names));
                }
                if let Some((_, kind)) = mounts().into_iter().find(|(m, _)| m == path) {
                    return Some(owned(disk(kind)));
                }
                if path.is_dir() {
                    return Some(owned(&["folder"]));
                }
                let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                Some(self.mime.icon_names(&ext))
            }
        }
    }
}

/// A disk's icon names by its kind, as Files and Dolphin show them.
fn disk(kind: DriveKind) -> &'static [&'static str] {
    match kind {
        DriveKind::Removable => &["drive-removable-media", "media-removable", "drive-harddisk"],
        DriveKind::Optical => &["drive-optical", "media-optical", "drive-removable-media", "drive-harddisk"],
        DriveKind::Network => &["folder-remote", "network-server", "folder"],
        DriveKind::Fixed | DriveKind::Other => &["drive-harddisk"],
    }
}

/// The icon names of the home folder and the user's folders (`XDG_DOCUMENTS_DIR` and the like),
/// `None` for any other path.
fn special_folder(path: &Path, home: Option<&Path>, user_dirs: &[(String, PathBuf)]) -> Option<&'static [&'static str]> {
    if home == Some(path) {
        return Some(&["user-home", "folder"]);
    }
    let (name, _) = user_dirs.iter().find(|(_, p)| p == path)?;
    Some(match name.as_str() {
        "DESKTOP" => &["user-desktop", "folder"],
        "DOCUMENTS" => &["folder-documents", "folder"],
        "DOWNLOAD" => &["folder-download", "folder"],
        "MUSIC" => &["folder-music", "folder"],
        "PICTURES" => &["folder-pictures", "folder"],
        "VIDEOS" => &["folder-videos", "folder"],
        "TEMPLATES" => &["folder-templates", "folder"],
        "PUBLICSHARE" => &["folder-publicshare", "folder"],
        _ => return None,
    })
}

/// The user's folders from `user-dirs.dirs` (`XDG_DOCUMENTS_DIR="$HOME/Documentos"`), or, with
/// no such file, xdg-user-dirs' English defaults under `home`.
fn user_dirs(text: Option<&str>, home: &Path) -> Vec<(String, PathBuf)> {
    let Some(text) = text else {
        let defaults = [("DESKTOP", "Desktop"), ("DOCUMENTS", "Documents"), ("DOWNLOAD", "Downloads"), ("MUSIC", "Music"), ("PICTURES", "Pictures"), ("VIDEOS", "Videos"), ("TEMPLATES", "Templates"), ("PUBLICSHARE", "Public")];
        return defaults.iter().map(|(k, d)| (k.to_string(), home.join(d))).collect();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once('=') else { continue };
        let Some(name) = key.strip_prefix("XDG_").and_then(|k| k.strip_suffix("_DIR")) else { continue };
        let value = value.trim().trim_matches('"');
        let path = match value.strip_prefix("$HOME") {
            Some("") => home.to_path_buf(),
            Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
            Some(_) => continue,
            None if value.starts_with('/') => PathBuf::from(value),
            None => continue,
        };
        out.push((name.to_string(), path));
    }
    out
}

/// A file of the user's config folder (`~/.config`).
fn read_config(env: &Env, rel: &str) -> Option<String> {
    std::fs::read_to_string(env.config_home.as_ref()?.join(rel)).ok()
}

// ---------------------------------------------------------------------------------------------
// The user's theme

/// The icon themes the user's settings name, the desktop's own setting first: KDE's
/// `kdeglobals`; GNOME's, Cinnamon's or MATE's gsettings; Xfce's xfconf; then GTK's
/// `settings.ini`. Only the first one installed is used; the others may be stale.
fn wanted_themes(env: &Env) -> Vec<String> {
    let desktop = &env.desktop;
    let kde = || read_config(env, "kdeglobals").as_deref().and_then(kde_theme);
    let mut out = Vec::new();
    if desktop.contains("kde") {
        out.extend(kde());
    } else {
        let (program, args): (&str, &[&str]) = if desktop.contains("cinnamon") {
            ("gsettings", &["get", "org.cinnamon.desktop.interface", "icon-theme"])
        } else if desktop.contains("mate") {
            ("gsettings", &["get", "org.mate.interface", "icon-theme"])
        } else if desktop.contains("xfce") {
            ("xfconf-query", &["-c", "xsettings", "-p", "/Net/IconThemeName"])
        } else {
            ("gsettings", &["get", "org.gnome.desktop.interface", "icon-theme"])
        };
        out.extend(run(program, args).as_deref().and_then(setting_value));
    }
    for gtk in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
        out.extend(read_config(env, gtk).as_deref().and_then(gtk_theme));
    }
    if !desktop.contains("kde") {
        out.extend(kde());
    }
    out
}

/// What `program` prints, when it runs and succeeds within two seconds. Every lookup waits for
/// the theme, so a setting tool stuck on its bus is killed rather than waited for.
fn run(program: &str, args: &[&str]) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let mut child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    // A theme name is a short line, well within the pipe's buffer, so the child never blocked
    // writing it before it exited.
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    status.success().then_some(out)
}

/// A theme name as gsettings (`'Adwaita'`) or xfconf-query (`Adwaita`) prints it.
fn setting_value(out: &str) -> Option<String> {
    let name = out.trim().trim_matches('\'').trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// `gtk-icon-theme-name` of a GTK `settings.ini`.
fn gtk_theme(text: &str) -> Option<String> {
    ini(text).get("Settings")?.get("gtk-icon-theme-name").and_then(|v| setting_value(v.trim_matches('"')))
}

/// `[Icons] Theme` of KDE's `kdeglobals`. With none set, KDE uses Breeze, which comes first in
/// [`System::load`]'s defaults on KDE; elsewhere a `kdeglobals` a KDE app left says nothing.
fn kde_theme(text: &str) -> Option<String> {
    ini(text).get("Icons").and_then(|s| s.get("Theme")).and_then(|v| setting_value(v))
}

/// The sections of an INI-like file (`index.theme`, `settings.ini`), each a key → value map.
fn ini(text: &str) -> HashMap<String, HashMap<String, String>> {
    let mut out: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut section = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.to_string();
        } else if let Some((key, value)) = line.split_once('=') {
            out.entry(section.clone()).or_default().insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Icon themes

/// How a theme's folder matches sizes (`Type=` in `index.theme`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Fixed,
    Scalable,
    Threshold,
}

/// One of a theme's folders (`48x48/places`, `scalable/mimetypes`).
#[derive(Clone, Debug)]
struct SubDir {
    size: u32,
    scale: u32,
    min: u32,
    max: u32,
    threshold: u32,
    kind: Kind,
}

impl SubDir {
    /// The specification's `DirectoryMatchesSize`, at scale 1.
    fn matches(&self, px: u32) -> bool {
        self.scale == 1
            && match self.kind {
                Kind::Fixed => px == self.size,
                Kind::Scalable => self.min <= px && px <= self.max,
                Kind::Threshold => px.abs_diff(self.size) <= self.threshold,
            }
    }

    /// The specification's `DirectorySizeDistance`, at scale 1 (Threshold by `Size` ±
    /// `Threshold`, as GTK reads it).
    fn distance(&self, px: u32) -> u32 {
        let (lo, hi) = match self.kind {
            Kind::Fixed => (self.size, self.size),
            Kind::Scalable => (self.min, self.max),
            Kind::Threshold => (self.size.saturating_sub(self.threshold), self.size + self.threshold),
        };
        // At most one is above zero: below `lo`, above `hi`, or neither.
        (lo * self.scale).saturating_sub(px) + px.saturating_sub(hi * self.scale)
    }
}

/// An icon's file in one of its theme's folders.
#[derive(Clone, Debug)]
struct File {
    dir: usize,
    base: usize,
    svg: bool,
    path: PathBuf,
}

/// A theme's folders and every icon in them, read once.
#[derive(Debug, Default)]
struct Theme {
    inherits: Vec<String>,
    dirs: Vec<SubDir>,
    /// Each icon name's files, in the order the specification looks at them: by folder in
    /// `Directories`' order, then by base folder, PNG before SVG.
    files: HashMap<String, Vec<File>>,
}

impl Theme {
    /// Theme `name`, its `index.theme` from the first of `bases` that has one, its icons from
    /// all of them.
    fn load(name: &str, bases: &[PathBuf]) -> Option<Theme> {
        let index = bases.iter().map(|b| b.join(name).join("index.theme")).find(|p| p.is_file())?;
        let sections = ini(&std::fs::read_to_string(index).ok()?);
        let main = sections.get("Icon Theme")?;
        let list = |key: &str| main.get(key).map(|v| v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()).unwrap_or_else(Vec::new);
        let mut folders = list("Directories");
        for d in list("ScaledDirectories") {
            if !folders.contains(&d) {
                folders.push(d);
            }
        }
        let mut theme = Theme { inherits: list("Inherits"), ..Theme::default() };
        for folder in folders {
            let Some(section) = sections.get(&folder) else { continue };
            let number = |key: &str| section.get(key).and_then(|v| v.parse::<u32>().ok());
            let Some(size) = number("Size") else { continue };
            // Programs' icons, most of hicolor, are never asked for: not indexed, not kept.
            if section.get("Context").is_some_and(|c| c == "Applications") {
                continue;
            }
            let kind = match section.get("Type").map(String::as_str) {
                Some("Fixed") => Kind::Fixed,
                Some("Scalable") => Kind::Scalable,
                _ => Kind::Threshold,
            };
            let dir = theme.dirs.len();
            theme.dirs.push(SubDir { size, scale: number("Scale").unwrap_or(1).max(1), min: number("MinSize").unwrap_or(size), max: number("MaxSize").unwrap_or(size), threshold: number("Threshold").unwrap_or(2), kind });
            for (base, root) in bases.iter().enumerate() {
                let Ok(entries) = std::fs::read_dir(root.join(name).join(&folder)) else { continue };
                for entry in entries.flatten() {
                    let path = entry.path();
                    let (Some(stem), Some(ext)) = (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str())) else { continue };
                    let svg = match ext {
                        "png" => false,
                        "svg" => true,
                        _ => continue,
                    };
                    theme.files.entry(stem.to_string()).or_default().push(File { dir, base, svg, path });
                }
            }
        }
        for files in theme.files.values_mut() {
            files.sort_by_key(|f| (f.dir, f.base, f.svg));
        }
        Some(theme)
    }

    /// The file of icon `name` for `px` pixels: one whose folder is for that size, else the
    /// nearest (the specification's `LookupIcon`).
    fn find(&self, name: &str, px: u32) -> Option<&File> {
        let files = self.files.get(name)?;
        files.iter().find(|f| self.dirs[f.dir].matches(px)).or_else(|| files.iter().min_by_key(|f| self.dirs[f.dir].distance(px)))
    }
}

/// The themes an icon is looked for in, in order: the user's, those it inherits (depth first),
/// the desktop's defaults, hicolor last.
struct Themes {
    themes: Vec<Theme>,
}

impl Themes {
    /// The first installed of `wanted`, then `defaults`, each with what it inherits.
    fn new(bases: &[PathBuf], wanted: &[String], defaults: &[&str]) -> Themes {
        let installed = |name: &str| bases.iter().any(|b| b.join(name).join("index.theme").is_file());
        let mut themes = Themes { themes: Vec::new() };
        let mut seen = HashSet::new();
        if let Some(user) = wanted.iter().find(|n| installed(n)) {
            themes.add(user, bases, &mut seen);
        }
        for name in defaults {
            themes.add(name, bases, &mut seen);
        }
        themes.themes.extend(Theme::load("hicolor", bases));
        themes
    }

    fn add(&mut self, name: &str, bases: &[PathBuf], seen: &mut HashSet<String>) {
        if name == "hicolor" || !seen.insert(name.to_string()) {
            return;
        }
        let Some(theme) = Theme::load(name, bases) else { return };
        let parents = theme.inherits.clone();
        self.themes.push(theme);
        for parent in parents {
            self.add(&parent, bases, seen);
        }
    }

    /// The file for `px` pixels of the first of `names` any theme has, as GTK falls back: each
    /// name through every theme before the next name.
    fn find(&self, names: &[String], px: u32) -> Option<&File> {
        names.iter().find_map(|n| self.themes.iter().find_map(|t| t.find(n, px)))
    }

    /// The icon of the first of `names` a theme has, at the sizes the app draws; a size whose
    /// file is no bigger than the one below it is left out (the smaller one stretches instead).
    fn bitmaps(&self, names: &[String], big: bool) -> Option<IconBitmaps> {
        let small = draw(self.find(names, SMALL)?, SMALL)?;
        let large = self.find(names, LARGE).and_then(|f| draw(f, LARGE)).filter(|l| l.0 > small.0);
        let below = large.as_ref().map_or(small.0, |l| l.0);
        let jumbo = if big { self.find(names, JUMBO).and_then(|f| draw(f, JUMBO)).filter(|j| j.0 > below) } else { None };
        Some(IconBitmaps { small, large, jumbo })
    }
}

// ---------------------------------------------------------------------------------------------
// File types

/// The shared MIME database's file names and icons, from each data folder's `mime`.
#[derive(Debug, Default)]
struct MimeDb {
    /// Type by lowercased extension, with its glob's weight.
    by_ext: HashMap<String, (u32, String)>,
    /// `icons`: a type's own icon name, when it isn't the type with `-` for `/`.
    icons: HashMap<String, String>,
    /// `generic-icons`: the icon of the kind of type (`x-office-document`).
    generic: HashMap<String, String>,
    /// `aliases`: an old name of a type → its name now.
    aliases: HashMap<String, String>,
}

/// Icon names for a file of no known type (GIO's `application/octet-stream`).
const UNKNOWN: &[&str] = &["application-octet-stream", "application-x-generic", "unknown", "text-x-generic"];

impl MimeDb {
    /// The user's data folder first: what it says wins over the system's.
    fn load(env: &Env) -> MimeDb {
        let mut db = MimeDb::default();
        for dir in env.data() {
            let read = |name: &str| std::fs::read_to_string(dir.join("mime").join(name)).ok();
            if let Some(text) = read("globs2") {
                db.add_globs(&text);
            }
            for (name, map, sep) in [("icons", &mut db.icons, ':'), ("generic-icons", &mut db.generic, ':'), ("aliases", &mut db.aliases, ' ')] {
                for line in read(name).iter().flat_map(|t| t.lines()) {
                    if let Some((k, v)) = line.split_once(sep) {
                        map.entry(k.trim().to_string()).or_insert_with(|| v.trim().to_string());
                    }
                }
            }
        }
        db
    }

    /// `globs2` lines (`weight:type:glob[:flags]`) of the plain `*.ext` kind; for one extension
    /// the highest weight wins, the first read on a tie.
    fn add_globs(&mut self, text: &str) {
        for line in text.lines() {
            if line.starts_with('#') {
                continue;
            }
            let mut parts = line.split(':');
            let (Some(weight), Some(mime), Some(glob)) = (parts.next(), parts.next(), parts.next()) else { continue };
            let case_sensitive = parts.next().is_some_and(|f| f.split(',').any(|f| f == "cs"));
            let (Ok(weight), Some(ext)) = (weight.parse::<u32>(), glob.strip_prefix("*.")) else { continue };
            if ext.is_empty() || ext.contains(['*', '?', '[', '.']) || (case_sensitive && ext != ext.to_lowercase()) {
                continue;
            }
            let ext = ext.to_lowercase();
            if self.by_ext.get(&ext).is_none_or(|(w, _)| weight > *w) {
                self.by_ext.insert(ext, (weight, mime.to_string()));
            }
        }
    }

    /// The icon names for a file with extension `ext`, as GIO tries them: the type's own icon,
    /// the type itself (`video-x-matroska`), its generic icon, its media's (`video-x-generic`),
    /// then an unknown file's.
    fn icon_names(&self, ext: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if let Some((_, mime)) = self.by_ext.get(ext) {
            let mime = self.aliases.get(mime).unwrap_or(mime);
            out.extend(self.icons.get(mime).cloned());
            out.push(mime.replace('/', "-"));
            out.extend(self.generic.get(mime).cloned());
            if let Some((media, _)) = mime.split_once('/') {
                out.push(format!("{media}-x-generic"));
            }
        }
        for name in UNKNOWN.iter().map(|n| n.to_string()) {
            if !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------
// Drawing

/// Icon file `file` drawn for `px` pixels: an SVG at that size, a PNG at its own size or shrunk
/// to `px`.
fn draw(file: &File, px: u32) -> Option<Rgba> {
    let data = std::fs::read(&file.path).ok()?;
    if file.svg { draw_svg(&data, px) } else { draw_png(&data, px) }
}

/// An SVG (or SVGZ) drawn `px` pixels square, centred if it isn't square.
fn draw_svg(data: &[u8], px: u32) -> Option<Rgba> {
    let tree = resvg::usvg::Tree::from_data(data, &resvg::usvg::Options::default()).ok()?;
    let (w, h) = (tree.size().width(), tree.size().height());
    let scale = (px as f32 / w).min(px as f32 / h);
    let (dx, dy) = ((px as f32 - w * scale) / 2.0, (px as f32 - h * scale) / 2.0);
    let mut pixmap = tiny_skia::Pixmap::new(px, px)?;
    resvg::render(&tree, tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, dx, dy), &mut pixmap.as_mut());
    Some(straight(&pixmap))
}

/// A PNG at its own size when that's at most `px`, else shrunk to fit `px`: halved while it's
/// twice as big or more (each half averages 2×2 pixels), then scaled the rest of the way.
fn draw_png(data: &[u8], px: u32) -> Option<Rgba> {
    let mut image = tiny_skia::Pixmap::decode_png(data).ok()?;
    while image.width().max(image.height()) > px {
        let big = image.width().max(image.height());
        let scale = if big >= px * 2 { 0.5 } else { px as f32 / big as f32 };
        let (w, h) = (((image.width() as f32 * scale).round() as u32).max(1), ((image.height() as f32 * scale).round() as u32).max(1));
        let mut smaller = tiny_skia::Pixmap::new(w, h)?;
        let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
        smaller.draw_pixmap(0, 0, image.as_ref(), &paint, tiny_skia::Transform::from_scale(scale, scale), None);
        image = smaller;
    }
    Some(straight(&image))
}

/// A pixmap's pixels as straight-alpha RGBA (tiny-skia keeps them premultiplied).
fn straight(pixmap: &tiny_skia::Pixmap) -> Rgba {
    let px = pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    (pixmap.width(), pixmap.height(), px)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own under the system's temp folder, emptied first.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("openexplorer-freedesktop-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, data: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }

    /// A square SVG filled with `color`, `side` units wide.
    fn svg(color: &str, side: u32) -> Vec<u8> {
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{side}" height="{side}"><rect width="{side}" height="{side}" fill="{color}"/></svg>"#).into_bytes()
    }

    /// A PNG `side` pixels square of one colour.
    fn png(side: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut pixmap = tiny_skia::Pixmap::new(side, side).unwrap();
        pixmap.fill(tiny_skia::Color::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]));
        pixmap.encode_png().unwrap()
    }

    /// Two themes as Adwaita and hicolor lay them out: `Mine` (inheriting `Parent`) has a
    /// scalable folder icon and a 16 px PNG for documents; `Parent` has 48 px PNGs; hicolor
    /// has the computer, split over two base folders as `~/.local/share/icons` and
    /// `/usr/share/icons` split it.
    fn themes(root: &Path) -> Vec<PathBuf> {
        let (user, system) = (root.join("user/icons"), root.join("system/icons"));
        write(
            &system.join("Mine/index.theme"),
            b"[Icon Theme]\nName=Mine\nInherits=Parent,hicolor\nDirectories=16x16/places,scalable/places\n\n[16x16/places]\nSize=16\nType=Fixed\n\n[scalable/places]\nSize=128\nMinSize=8\nMaxSize=512\nType=Scalable\n",
        );
        write(&system.join("Mine/scalable/places/folder.svg"), &svg("#3584e4", 128));
        write(&system.join("Mine/16x16/places/folder-documents.png"), &png(16, [10, 20, 30, 255]));
        write(&system.join("Parent/index.theme"), b"[Icon Theme]\nName=Parent\nInherits=Mine\nDirectories=48x48/places,48x48/mimetypes\n\n[48x48/places]\nSize=48\nType=Fixed\n\n[48x48/mimetypes]\nSize=48\nType=Fixed\n");
        write(&system.join("Parent/48x48/places/folder-documents.png"), &png(48, [40, 50, 60, 255]));
        write(&system.join("Parent/48x48/mimetypes/video-x-generic.png"), &png(48, [70, 80, 90, 255]));
        write(
            &system.join("hicolor/index.theme"),
            b"[Icon Theme]\nName=Hicolor\nDirectories=scalable/devices,scalable/apps\n\n[scalable/devices]\nSize=48\nMinSize=1\nMaxSize=512\nType=Scalable\n\n[scalable/apps]\nContext=Applications\nSize=48\nMinSize=1\nMaxSize=512\nType=Scalable\n",
        );
        write(&user.join("hicolor/scalable/devices/computer.svg"), &svg("#000", 48));
        write(&system.join("hicolor/scalable/apps/vlc.svg"), &svg("#f80", 48));
        vec![user, system]
    }

    /// The user's theme answers first, the one it inherits next, hicolor last, in whichever
    /// base folder the file is; a name no theme has gives nothing.
    #[test]
    fn icons_are_found_through_the_theme_chain() {
        let root = scratch("chain");
        let bases = themes(&root);
        let t = Themes::new(&bases, &["Missing".into(), "Mine".into()], &["Adwaita"]);
        assert_eq!(t.themes.len(), 3, "Mine, Parent and hicolor, Parent's loop back to Mine ignored");
        let find = |name: &str, px| t.find(&[name.to_string()], px).map(|f| f.path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/"));
        assert_eq!(find("folder", 32).as_deref(), Some("system/icons/Mine/scalable/places/folder.svg"));
        // 16 px is in Mine itself: the nearest there wins over the parent's 48 px.
        assert_eq!(find("folder-documents", 16).as_deref(), Some("system/icons/Mine/16x16/places/folder-documents.png"));
        assert_eq!(find("folder-documents", 96).as_deref(), Some("system/icons/Mine/16x16/places/folder-documents.png"));
        assert_eq!(find("video-x-generic", 32).as_deref(), Some("system/icons/Parent/48x48/mimetypes/video-x-generic.png"));
        assert_eq!(find("computer", 32).as_deref(), Some("user/icons/hicolor/scalable/devices/computer.svg"));
        assert_eq!(find("printer", 32), None);
        assert_eq!(find("vlc", 32), None, "programs' icons aren't indexed");
        // A later name only when no theme has the first.
        assert!(t.find(&["printer".into(), "computer".into()], 32).is_some_and(|f| f.path.ends_with("computer.svg")));

        // An SVG draws at every size; the 16 px PNG gives only the small icon.
        let folder = t.bitmaps(&["folder".into()], true).unwrap();
        assert_eq!((folder.small.0, folder.large.as_ref().map(|l| l.0), folder.jumbo.as_ref().map(|j| j.0)), (SMALL, Some(LARGE), Some(JUMBO)));
        assert_eq!(&folder.small.2[..4], &[0x35, 0x84, 0xe4, 255]);
        let docs = t.bitmaps(&["folder-documents".into()], true).unwrap();
        assert_eq!((docs.small.0, docs.large.is_none(), docs.jumbo.is_none()), (16, true, true));
        let small = t.bitmaps(&["folder".into()], false).unwrap();
        assert!(small.jumbo.is_none(), "256 px only when asked for");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The specification's size rules: an exact folder first, else the nearest.
    #[test]
    fn folders_match_sizes_as_the_specification_says() {
        let fixed = SubDir { size: 48, scale: 1, min: 48, max: 48, threshold: 2, kind: Kind::Fixed };
        let scalable = SubDir { size: 128, scale: 1, min: 8, max: 512, threshold: 2, kind: Kind::Scalable };
        let threshold = SubDir { size: 32, scale: 1, min: 32, max: 32, threshold: 2, kind: Kind::Threshold };
        let doubled = SubDir { size: 16, scale: 2, min: 16, max: 16, threshold: 2, kind: Kind::Threshold };
        assert!(fixed.matches(48) && !fixed.matches(47));
        assert_eq!((fixed.distance(32), fixed.distance(96)), (16, 48));
        assert!(scalable.matches(8) && scalable.matches(512) && !scalable.matches(600));
        assert_eq!(scalable.distance(600), 88);
        assert!(threshold.matches(30) && threshold.matches(34) && !threshold.matches(35));
        assert_eq!(threshold.distance(40), 6);
        assert!(!doubled.matches(32), "a @2 folder is for scale 2");
        assert_eq!(doubled.distance(32), 0);
    }

    /// A type's icon names: its own, its generic one, its media's, then an unknown file's.
    #[test]
    fn file_types_name_their_icons_as_gio_does() {
        let mut db = MimeDb::default();
        db.add_globs(
            "# comment\n50:video/matroska:*.mkv\n50:image/png:*.png\n40:image/apng:*.png\n50:application/x-compressed-tar:*.tar.gz\n50:text/x-c++src:*.C:cs\n50:text/x-csrc:*.c\n50:application/vnd.oasis.opendocument.text:*.odt\n50:text/x-readme:README*\n",
        );
        db.add_globs("40:image/apng:*.png\n");
        db.generic.insert("application/vnd.oasis.opendocument.text".into(), "x-office-document".into());
        db.aliases.insert("video/matroska".into(), "video/x-matroska".into());
        let names = |ext: &str| db.icon_names(ext);
        assert_eq!(names("mkv")[..2], ["video-x-matroska", "video-x-generic"]);
        assert_eq!(names("png")[0], "image-png", "the higher weight wins");
        assert_eq!(names("odt")[..3], ["application-vnd.oasis.opendocument.text", "x-office-document", "application-x-generic"]);
        assert_eq!(names("c")[0], "text-x-csrc", "the case-sensitive *.C doesn't take .c");
        assert_eq!(names("gz"), UNKNOWN, "*.tar.gz is no plain extension");
        assert_eq!(names(""), UNKNOWN);
    }

    /// The user's folders come from `user-dirs.dirs`, in any language; without it, the English
    /// defaults. The home folder and each of them have their icon; another folder has none.
    #[test]
    fn the_users_folders_have_their_icons() {
        let home = Path::new("/home/ana");
        let text = "# written by xdg-user-dirs-update\nXDG_DESKTOP_DIR=\"$HOME/Área de trabalho\"\nXDG_DOCUMENTS_DIR=\"$HOME/Documentos\"\nXDG_DOWNLOAD_DIR=\"/data/Downloads\"\nXDG_PUBLICSHARE_DIR=\"$HOME/\"\nXDG_BAD_DIR=\"$HOMEX/a\"\n";
        let dirs = user_dirs(Some(text), home);
        let icon = |p: &str| special_folder(Path::new(p), Some(home), &dirs).map(|n| n[0]);
        assert_eq!(icon("/home/ana"), Some("user-home"), "the home folder, though PUBLICSHARE points there too");
        assert_eq!(icon("/home/ana/Área de trabalho"), Some("user-desktop"));
        assert_eq!(icon("/home/ana/Documentos"), Some("folder-documents"));
        assert_eq!(icon("/data/Downloads"), Some("folder-download"));
        assert_eq!(icon("/home/ana/Documents"), None);
        assert_eq!(dirs.len(), 4, "$HOMEX isn't $HOME");
        let defaults = user_dirs(None, home);
        assert_eq!(special_folder(Path::new("/home/ana/Pictures"), Some(home), &defaults), Some(&["folder-pictures", "folder"][..]));
    }

    /// Each key asks for the names Files and Dolphin show: a disk by its kind, a user's folder
    /// by its role, a folder listed with no role of its own nothing (it shows `Folder`).
    #[test]
    fn keys_ask_for_the_system_names() {
        let root = scratch("keys");
        let home = root.join("home");
        std::fs::create_dir_all(home.join("Music")).unwrap();
        std::fs::create_dir_all(home.join("Projetos")).unwrap();
        let system = System { home: Some(home.clone()), themes: Themes { themes: Vec::new() }, mime: MimeDb::default(), user_dirs: user_dirs(None, &home) };
        let mounts = || vec![(PathBuf::from("/"), DriveKind::Fixed), (PathBuf::from("/media/ana/PEN"), DriveKind::Removable), (PathBuf::from("/mnt/nas"), DriveKind::Network)];
        let first = |key: IconKey| system.names(&key, mounts).map(|n| n[0].clone());
        assert_eq!(first(IconKey::Computer).as_deref(), Some("computer"));
        assert_eq!(first(IconKey::Folder).as_deref(), Some("folder"));
        assert_eq!(first(IconKey::Path("/".into())).as_deref(), Some("drive-harddisk"));
        assert_eq!(first(IconKey::Path("/media/ana/PEN".into())).as_deref(), Some("drive-removable-media"));
        assert_eq!(first(IconKey::Path("/mnt/nas".into())).as_deref(), Some("folder-remote"));
        assert_eq!(first(IconKey::Path(home.clone())).as_deref(), Some("user-home"));
        assert_eq!(first(IconKey::Path(home.join("Music"))).as_deref(), Some("folder-music"));
        assert_eq!(first(IconKey::Path(home.join("Projetos"))).as_deref(), Some("folder"));
        assert_eq!(first(IconKey::Path(home.join("setup.exe"))).as_deref(), Some(UNKNOWN[0]));
        assert_eq!(first(IconKey::Dir(home.join("Music"))).as_deref(), Some("folder-music"));
        assert_eq!(first(IconKey::Dir(home.join("Projetos"))), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The desktop's own setting names the theme; GTK's and KDE's files are read as they write.
    #[test]
    fn the_users_theme_is_read_from_the_settings() {
        assert_eq!(setting_value("'Papirus-Dark'\n").as_deref(), Some("Papirus-Dark"));
        assert_eq!(setting_value("elementary\n").as_deref(), Some("elementary"));
        assert_eq!(setting_value("''\n"), None);
        assert_eq!(gtk_theme("[Settings]\ngtk-theme-name=Adwaita-dark\ngtk-icon-theme-name = Yaru\n").as_deref(), Some("Yaru"));
        assert_eq!(gtk_theme("[Settings]\ngtk-theme-name=Adwaita\n"), None);
        assert_eq!(kde_theme("[General]\nColorScheme=BreezeDark\n\n[Icons]\nTheme=Papirus\n").as_deref(), Some("Papirus"));
        assert_eq!(kde_theme("[General]\nColorScheme=BreezeDark\n"), None);

        let root = scratch("settings");
        let env = Env { config_home: Some(root.clone()), desktop: "kde".into(), ..Env::default() };
        write(&root.join("kdeglobals"), b"[Icons]\nTheme=Papirus\n");
        write(&root.join("gtk-3.0/settings.ini"), b"[Settings]\ngtk-icon-theme-name=breeze\n");
        assert_eq!(wanted_themes(&env), ["Papirus", "breeze"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Pixels come out straight, not premultiplied: a half-transparent red stays full red.
    /// A PNG bigger than asked shrinks to the size; a smaller one keeps its own.
    #[test]
    fn icons_draw_with_straight_alpha() {
        let (w, h, px) = draw_svg(br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="20"><rect width="10" height="20" fill="#ff0000" fill-opacity="0.5"/></svg>"##, 32).unwrap();
        assert_eq!((w, h), (32, 32));
        let at = |x: usize, y: usize| &px[(y * 32 + x) * 4..(y * 32 + x) * 4 + 4];
        assert_eq!(at(0, 16)[3], 0, "a tall SVG is centred, clear at the sides");
        assert_eq!(at(16, 16)[0], 255);
        assert!((at(16, 16)[3] as i32 - 128).abs() <= 1);
        let (w, h, px) = draw_png(&png(256, [0, 0, 255, 128]), 32).unwrap();
        assert_eq!((w, h), (32, 32));
        assert_eq!(&px[..3], &[0, 0, 255]);
        assert!((px[3] as i32 - 128).abs() <= 1);
        assert_eq!(draw_png(&png(24, [0, 0, 0, 255]), 32).unwrap().0, 24);
        assert!(draw_png(b"not a png", 32).is_none());
    }

    /// The real system's icons, written as PNGs to `OPENEXPLORER_ICON_DUMP` (when set) to look
    /// at. Ignored: it reads this computer's theme.
    /// `cargo test -p openexplorer sysicons::freedesktop::tests::the_systems_icons_load -- --ignored --exact --nocapture`
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    #[ignore]
    fn the_systems_icons_load() {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
        let keys = [
            IconKey::Computer,
            IconKey::Folder,
            IconKey::Path("/".into()),
            IconKey::Path(home.clone()),
            IconKey::Ext("pdf".into()),
            IconKey::Ext("mkv".into()),
            IconKey::Ext("png".into()),
            IconKey::Ext("txt".into()),
            IconKey::Ext("zip".into()),
            IconKey::Ext("odt".into()),
            IconKey::Ext("".into()),
        ];
        let dump = std::env::var_os("OPENEXPLORER_ICON_DUMP").map(PathBuf::from);
        let mut missing = Vec::new();
        for (i, key) in keys.iter().enumerate() {
            let started = std::time::Instant::now();
            let got = lookup(key, true);
            let ms = started.elapsed().as_secs_f64() * 1000.0;
            let Some(b) = got else {
                missing.push(key.clone());
                continue;
            };
            println!("{key:?}: small {}, large {:?}, jumbo {:?} in {ms:.1} ms", b.small.0, b.large.as_ref().map(|l| l.0), b.jumbo.as_ref().map(|j| j.0));
            if let Some(dir) = &dump {
                std::fs::create_dir_all(dir).unwrap();
                for (size, (w, h, px)) in [Some(("small", &b.small)), b.large.as_ref().map(|l| ("large", l)), b.jumbo.as_ref().map(|j| ("jumbo", j))].into_iter().flatten() {
                    let mut pixmap = tiny_skia::Pixmap::new(*w, *h).unwrap();
                    for (dst, src) in pixmap.pixels_mut().iter_mut().zip(px.as_chunks::<4>().0) {
                        *dst = tiny_skia::ColorU8::from_rgba(src[0], src[1], src[2], src[3]).premultiply();
                    }
                    pixmap.save_png(dir.join(format!("{i:02}-{size}.png"))).unwrap();
                }
            }
        }
        assert!(missing.is_empty(), "no system icon for {missing:?}");
    }
}
