//! The quick look at an image: Space on an image in a pane shows it over the whole window, as
//! large as it fits, with Rune's zoom bar under it. Left and Right, and the arrows at the sides,
//! step through the pane's images (only the selected ones when the cursor is in a selection of
//! several); Space and Esc close it, Enter and Abrir open the file in its program.
//!
//! A file on this computer decodes on Rune's worker straight from its path. One in a cloud or on
//! a server is read into memory on a thread first, then decodes from there. The newest image
//! asked for wins: a read for one left behind stops, and what it brings is dropped.
//!
//! On Windows, a file on this computer Rune can't show (HEIC, camera RAW, over 8192 pixels a
//! side) shows the large thumbnail Windows makes of it instead, when Windows can make one.

use std::cell::Cell;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use openexplorer_i18n::{t, tr};
use rune::{Align, El, Image, ImageCache, Key, KeyEvent, Mods, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, ImageZoom, Kit, Preview, Spinner, image_zoom};

use crate::layout::PICKER_PANE;
use crate::model::{Entry, Kind, Location, format_date, format_size, shown};
use crate::{Msg, State, icons, ui};

/// The most bytes read of an image in a cloud or on a server (or a file here this big): past
/// it, the preview says it's too large instead.
pub const CAP: u64 = 64 << 20;

/// Width of Rune's zoom bar under the image (`image_zoom::Preview`), which it centres on its own:
/// 2 pt of padding each side, three 24 pt icon buttons (−, +, close), the level's 58 pt, a 1 pt
/// divider with 2 pt each side and four 2 pt gaps between its five parts:
/// 4 + 72 + 58 + 5 + 8 = 147. The counter sits left of it.
const ZOOM_BAR_W: f32 = 147.0;
/// From the window's top to the header, and from the bottom to the counter (Rune's zoom bar sits
/// as far up from the bottom).
const EDGE: f32 = 12.0;
/// The arrows' chips, square.
const CHIP: f32 = 30.0;

thread_local! {
    /// The window's longer side in points and its scale, as the preview last showed in it: what
    /// an SVG is drawn for. A first preview takes this guess.
    static VIEWPORT: Cell<(f32, f32)> = const { Cell::new((1600.0, 1.0)) };
}

/// What every preview shares: the decoder, made in `setup`, and the number of the latest image
/// asked for, which a read on a thread checks to stop once it's no longer wanted.
#[derive(Default)]
pub struct Previews {
    images: Option<ImageCache>,
    latest: Arc<AtomicU64>,
}

impl Previews {
    pub fn start(&mut self, images: ImageCache) {
        // JPEG XL, for every decoder: `image` keeps its decoders for the whole process, and a
        // second call adds nothing (its signatures, a list, are added only the first time).
        if image::hooks::register_decoding_hook("jxl".into(), Box::new(|r| Ok(Box::new(Jxl(jxl_oxide::integration::JxlDecoder::new(r)?))))) {
            image::hooks::register_format_detection_hook("jxl".into(), &[0xff, 0x0a], None);
            image::hooks::register_format_detection_hook("jxl".into(), b"\0\0\0\x0cJXL \r\n\x87\n", None);
        }
        self.images = Some(images);
    }
}

/// jxl-oxide's JPEG XL decoder, saying its pixels need no turning: it hands them upright
/// already, by the orientation in the file's header. Rune reads the orientation from the Exif,
/// and a file whose Exif says it again would be turned twice.
struct Jxl<R>(jxl_oxide::integration::JxlDecoder<R>);

/// The memory jxl-oxide may take a pixel, when that's more than Rune's budget. Rune's is for the
/// decoded picture alone (256 MiB, less the picture), and jxl-oxide counts its working planes in
/// it too: a 12 MP photo needs about 26 bytes a pixel, 30 with transparency, so with Rune's it
/// fails. Never past [`JXL_MOST`]: a photo of up to about 44 MP decodes, a larger one (or a
/// file claiming to be) says it couldn't be read instead of taking gigabytes.
const JXL_BYTES_PER_PIXEL: u64 = 36;
/// The most memory jxl-oxide may take for one image: 1.5 GiB.
const JXL_MOST: u64 = 3 << 29;

impl<R: Read> image::ImageDecoder for Jxl<R> {
    fn dimensions(&self) -> (u32, u32) {
        self.0.dimensions()
    }
    fn color_type(&self) -> image::ColorType {
        self.0.color_type()
    }
    fn icc_profile(&mut self) -> image::ImageResult<Option<Vec<u8>>> {
        self.0.icc_profile()
    }
    fn orientation(&mut self) -> image::ImageResult<image::metadata::Orientation> {
        Ok(image::metadata::Orientation::NoTransforms)
    }
    fn set_limits(&mut self, mut limits: image::Limits) -> image::ImageResult<()> {
        let (w, h) = self.0.dimensions();
        if let Some(most) = &mut limits.max_alloc {
            let need = u64::from(w).saturating_mul(u64::from(h)).saturating_mul(JXL_BYTES_PER_PIXEL);
            *most = (*most).max(need.min(JXL_MOST));
        }
        self.0.set_limits(limits)
    }
    fn read_image(self, buf: &mut [u8]) -> image::ImageResult<()> {
        self.0.read_image(buf)
    }
    fn read_image_boxed(self: Box<Self>, buf: &mut [u8]) -> image::ImageResult<()> {
        self.0.read_image(buf)
    }
}

/// The preview open: the pane it was opened from and the images it steps through.
pub struct Lightbox {
    pane: usize,
    /// Where the pane was as it opened, which every image here is in.
    loc: Location,
    items: Vec<Entry>,
    at: usize,
    /// The number the image shown was asked under (see [`Previews::latest`]).
    seq: u64,
    /// The pane's moves as it opened (`Pane::moves`): once it moves on, the preview closes, so
    /// Abrir never acts in another folder.
    moves: u64,
    /// Steps go through the selection, moving only the cursor: a click would collapse it.
    selection: bool,
    shown: Shown,
    /// The image had decoded at the last `poll`.
    landed: bool,
    /// Windows was asked for this image's thumbnail: it isn't asked twice.
    asked_shell: bool,
}

enum Shown {
    /// Its bytes are on their way (or nothing reads them here: the simulated drive).
    Loading,
    /// Windows' thumbnail of a file here is on its way; if it has none, why there's no picture.
    Shell(String),
    /// Decoding, or decoded.
    Image(Image),
    /// No picture, and why.
    Failed(String),
}

/// The formats this build decodes. Other images (HEIC, RAW) show why there's no preview, and
/// nothing is downloaded for them; on Windows, one here shows Windows' thumbnail. RAW files stay
/// away from the decoder even when shaped like a TIFF (NEF, ARW, DNG): it would show the small
/// picture inside, or the sensor's data, as if it were the photo.
fn decodes(e: &Entry) -> bool {
    matches!(e.ext().as_deref(), Some("jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "ico" | "svg" | "tif" | "tiff" | "avif" | "jxl"))
}

fn too_large() -> String {
    tr!("preview.too_large", size = CAP >> 20)
}

/// Rune decodes no image wider or taller than this (rune-image's `MAX_SIDE`): a photo of a
/// 100 MP camera or a panorama is fine, just too large to show.
const MAX_SIDE: usize = 8192;

/// Why an image that didn't decode has no preview, from the size its header gives: too many
/// pixels, or unreadable.
fn undecoded(size: imagesize::ImageResult<imagesize::ImageSize>) -> String {
    if too_wide(&size) { tr!("preview.too_many_pixels", side = MAX_SIDE) } else { t!("preview.couldnt_read_this_image").into() }
}

fn too_wide(size: &imagesize::ImageResult<imagesize::ImageSize>) -> bool {
    size.as_ref().is_ok_and(|s| s.width > MAX_SIDE || s.height > MAX_SIDE)
}

/// Whether a read for image `seq` goes on with `bytes` read: not once a newer image was asked
/// for (or the preview closed), nor past [`CAP`].
fn keep_going(latest: &AtomicU64, seq: u64, bytes: u64) -> bool {
    latest.load(Ordering::Relaxed) == seq && bytes <= CAP
}

/// Why a read stopped: too large, or nothing to say when it is no longer wanted.
fn stopped(latest: &AtomicU64, seq: u64) -> String {
    if latest.load(Ordering::Relaxed) == seq { too_large() } else { String::new() }
}

/// Space on pane `p`: the preview of the image its cursor is on. False when the cursor isn't on
/// an image, and in Procurar pasta's pane, which has no room for it.
pub fn open(s: &mut State, p: usize) -> bool {
    if p == PICKER_PANE {
        return false;
    }
    let pane = &s.panes[p];
    let Some(cursor) = pane.cursor.as_deref() else { return false };
    // The cursor in a selection of several: the selection's images. Else all the pane's, in
    // the order it shows them. The cursor not on an image (a folder, a text) isn't among them.
    let selection = pane.selected.len() >= 2 && pane.selected.contains(cursor);
    let items: Vec<Entry> = pane.entries.iter().filter(|e| e.kind() == Kind::Image && (!selection || pane.selected.contains(&e.id))).cloned().collect();
    let Some(at) = items.iter().position(|e| e.id == cursor) else { return false };
    let lightbox = Lightbox { pane: p, loc: pane.loc.clone(), items, at, seq: 0, moves: pane.moves, selection, shown: Shown::Loading, landed: false, asked_shell: false };
    s.preview = Some(lightbox);
    s.preview_zoom.reset();
    start(s);
    true
}

/// Asks for the image the preview is on: from its path on this computer, read from its cloud or
/// server elsewhere. Before `setup` there's no decoder yet (a scene): it waits, and `setup` asks
/// again.
pub fn start(s: &mut State) {
    let seq = s.previews.latest.fetch_add(1, Ordering::Relaxed) + 1;
    let Some(lb) = &mut s.preview else { return };
    lb.seq = seq;
    lb.landed = false;
    let e = lb.items[lb.at].clone();
    let loc = lb.loc.clone();
    let here = matches!(loc, Location::Local(_) | Location::Found(_));
    lb.shown = if !decodes(&e) {
        let why = t!("preview.no_preview_for_this_format").into();
        if cfg!(windows) && here { Shown::Shell(why) } else { Shown::Failed(why) }
    } else if e.size.is_some_and(|n| n > CAP) {
        if cfg!(windows) && here { Shown::Shell(too_large()) } else { Shown::Failed(too_large()) }
    } else {
        Shown::Loading
    };
    lb.asked_shell = matches!(lb.shown, Shown::Shell(_));
    if !matches!(lb.shown, Shown::Loading | Shown::Shell(_)) {
        return;
    }
    let Some(images) = &s.previews.images else { return };
    match &loc {
        Location::Local(_) | Location::Found(_) => {
            if let Some(path) = loc.local_path(&e) {
                if lb.asked_shell {
                    from_shell(s, path, seq);
                } else {
                    let (side, scale) = VIEWPORT.with(Cell::get);
                    lb.shown = Shown::Image(images.file(path, side, scale));
                }
            }
        }
        Location::Drive { .. } | Location::DriveSearch(_) => {
            let Some(email) = crate::actions::item_account(&loc, &e).map(str::to_string) else { return };
            let (file, latest) = (crate::actions::drive_file(&e), s.previews.latest.clone());
            let work = move |d: &openexplorer_gdrive::Drive| read_drive(d, &file, &latest, seq);
            crate::drive_task(s, &email, t!("preview.read_the_image"), work, move |result| Msg::Preview { seq, result });
        }
        Location::Server { server, .. } => {
            let Some(path) = crate::servers::path_of(&loc, &e) else { return };
            let (pool, server, latest) = (s.servers.pool.clone(), (**server).clone(), s.previews.latest.clone());
            crate::background(s, move |emit| {
                let result = crate::catch_panic(t!("preview.read_the_image"), || read_server(&pool, &server, &path, &latest, seq));
                emit(Msg::Preview { seq, result });
            });
        }
        Location::Mock(_) | Location::Computer => {}
    }
}

/// A Drive file's bytes, in 64 KB reads, until a newer image is wanted or it passes [`CAP`].
fn read_drive(d: &openexplorer_gdrive::Drive, file: &openexplorer_gdrive::DriveFile, latest: &AtomicU64, seq: u64) -> Result<Vec<u8>, String> {
    if !keep_going(latest, seq, 0) {
        return Err(String::new());
    }
    let mut r = d.open_media(file, 0)?;
    let mut out = Vec::new();
    let mut buf = vec![0; 64 << 10];
    loop {
        let n = r.read(&mut buf).map_err(|e| format!("{}: {e}", file.name))?;
        if n == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&buf[..n]);
        if !keep_going(latest, seq, out.len() as u64) {
            return Err(stopped(latest, seq));
        }
    }
}

/// A server's or cloud account's file, as [`read_drive`] reads one of Drive.
fn read_server(pool: &openexplorer_remote::Pool, server: &openexplorer_remote::Server, path: &str, latest: &AtomicU64, seq: u64) -> Result<Vec<u8>, String> {
    crate::servers::with(pool, server, |c| {
        // Taking a connection waits while the server's are all busy: a newer image may be
        // wanted by now.
        if !keep_going(latest, seq, 0) {
            return Err(String::new());
        }
        let mut out = Vec::new();
        let got = c.download(path, &mut out, &mut |n| keep_going(latest, seq, n));
        match got {
            _ if !keep_going(latest, seq, out.len() as u64) => Err(stopped(latest, seq)),
            Ok(()) => Ok(out),
            Err(e) => Err(e),
        }
    })
}

/// What a read on a thread brought for image `seq`: decoded, or why not. One for an image left
/// behind is dropped.
pub fn arrived(s: &mut State, seq: u64, result: Result<Vec<u8>, String>) {
    let Some(lb) = &mut s.preview else { return };
    if lb.seq != seq {
        return;
    }
    if let Shown::Shell(why) = &lb.shown {
        let Some(images) = &s.previews.images else { return };
        lb.shown = match result.ok().and_then(unpack) {
            Some((w, h, px)) => Shown::Image(images.rgba(w, h, px)),
            None => Shown::Failed(why.clone()),
        };
        // `tick` sees it decoded, as it saw the image Rune refused.
        lb.landed = false;
        return;
    }
    lb.shown = match result {
        Ok(bytes) => match (&s.previews.images, imagesize::blob_size(&bytes)) {
            // Too many pixels to decode: said before trying, from the header.
            (Some(_), size) if too_wide(&size) => Shown::Failed(undecoded(size)),
            (Some(images), _) => Shown::Image(images.load(bytes)),
            (None, _) => return,
        },
        Err(e) => Shown::Failed(e),
    };
}

/// The longest side Windows' thumbnail is asked for: a 4K screen's.
#[cfg(windows)]
const SHELL_SIDE: i32 = 3840;

/// Asks Windows, on a thread, for its thumbnail of file `path` as image `seq`. What comes back
/// is its RGBA pixels with their width and height after them (see [`unpack`]).
fn from_shell(s: &State, path: PathBuf, seq: u64) {
    let latest = s.previews.latest.clone();
    crate::background(s, move |emit| {
        let result = crate::catch_panic(t!("preview.read_the_image"), || {
            let (w, h, mut px) = shell_thumbnail(&path, || keep_going(&latest, seq, 0))?;
            px.extend(w.to_le_bytes());
            px.extend(h.to_le_bytes());
            Ok(px)
        });
        emit(Msg::Preview { seq, result });
    });
}

/// The pixels [`from_shell`] packed: RGBA, then the width and the height. `None` when the sizes
/// don't add up.
fn unpack(mut px: Vec<u8>) -> Option<(u32, u32, Vec<u8>)> {
    let at = px.len().checked_sub(8)?;
    let w = u32::from_le_bytes(px[at..at + 4].try_into().ok()?);
    let h = u32::from_le_bytes(px[at + 4..].try_into().ok()?);
    px.truncate(at);
    (w > 0 && h > 0 && (w as usize).checked_mul(h as usize)?.checked_mul(4)? == at).then_some((w, h, px))
}

/// Windows' large thumbnail of file `path`, at most [`SHELL_SIDE`] a side, as straight-alpha RGBA:
/// the one Explorer shows, from the codecs installed (Microsoft's HEIF and Raw Image Extensions).
/// Stops before making it once `wanted` says no.
#[cfg(windows)]
fn shell_thumbnail(path: &Path, wanted: impl Fn() -> bool) -> Result<(u32, u32, Vec<u8>), String> {
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ};
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY};
    use windows::core::HSTRING;
    // One thumbnail at a time: arrows held through a folder of RAW photos would otherwise
    // decode them all at once. One left behind while it waited is skipped below.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: COM for this thread, undone below when this call set it up.
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let result = (|| {
        // SAFETY: a NUL-terminated path; the factory is released before COM is undone.
        let factory: IShellItemImageFactory = unsafe { SHCreateItemFromParsingName(&HSTRING::from(path), None) }.map_err(|e| e.to_string())?;
        if !wanted() {
            return Err(String::new());
        }
        let size = SIZE { cx: SHELL_SIDE, cy: SHELL_SIDE };
        // SAFETY: the bitmap handed over is ours, deleted below.
        let bitmap = unsafe { factory.GetImage(size, SIIGBF_RESIZETOFIT | SIIGBF_THUMBNAILONLY) }.map_err(|e| e.to_string())?;
        let rgba = crate::sysicons::bitmap_rgba(bitmap.0, MAX_SIDE as i32);
        // SAFETY: as above.
        let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
        let (w, h, mut px) = rgba.ok_or_else(String::new)?;
        // A picture without transparency comes with its alpha all zero.
        if px.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
            for p in px.as_chunks_mut::<4>().0 {
                p[3] = 255;
            }
        }
        Ok((w, h, px))
    })();
    if init.is_ok() {
        // SAFETY: this call's own COM set-up.
        unsafe { CoUninitialize() };
    }
    result
}

#[cfg(not(windows))]
fn shell_thumbnail(_: &Path, _: impl Fn() -> bool) -> Result<(u32, u32, Vec<u8>), String> {
    Err(String::new())
}

/// Steps `by` images, coming round at either end, and moves the pane's cursor along.
fn step(s: &mut State, by: isize) {
    let Some(lb) = &mut s.preview else { return };
    let n = lb.items.len();
    if n < 2 {
        return;
    }
    lb.at = (lb.at as isize + by).rem_euclid(n as isize) as usize;
    let (p, id, selection) = (lb.pane, lb.items[lb.at].id.clone(), lb.selection);
    if selection {
        s.panes[p].cursor = Some(id);
    } else {
        crate::click(s, p, &id, Mods::default());
    }
    s.preview_zoom.reset();
    start(s);
}

/// Closes the preview, stopping a read still on its way, and gives the keys back to its pane
/// with the cursor's item in view.
pub fn close(s: &mut State, tx: &mut Tx) {
    let Some(lb) = s.preview.take() else { return };
    s.previews.latest.fetch_add(1, Ordering::Relaxed);
    let p = lb.pane;
    if s.panes[p].moves == lb.moves
        && let Some(id) = s.panes[p].cursor.clone()
        && let Some(i) = s.panes[p].index_of(&id)
    {
        crate::reveal(s, p, i, &id, tx);
    }
    tx.focus(crate::pane_key(p), false);
}

/// Abrir and Enter: the file in its program, as the pane's Abrir does, and the preview closes.
fn open_in_app(s: &mut State, tx: &mut Tx) {
    let Some(lb) = &s.preview else { return };
    let (p, e) = (lb.pane, lb.items[lb.at].clone());
    // `open_file` acts where the pane is now: only while that's still where the preview opened.
    if s.panes[p].moves == lb.moves {
        crate::actions::open_file(s, p, &e);
    }
    close(s, tx);
}

/// The preview's keys, before its own (zoom and Esc): Space closes, Enter opens, Left and Right
/// step.
fn key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let m = ev.mods;
    if m.cmd || m.ctrl || m.alt || m.logo {
        return false;
    }
    match &ev.key {
        Key::Text(t) if t == " " => close(s, tx),
        Key::Enter => open_in_app(s, tx),
        Key::Left => step(s, -1),
        Key::Right => step(s, 1),
        _ => return false,
    }
    true
}

/// What `poll` does for the preview: closes it once its pane moved to another folder, and sees a
/// decode land or a zoom glide step. Whether the view must be built again.
pub fn tick(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let Some(lb) = &mut s.preview else { return false };
    if s.panes[lb.pane].moves != lb.moves {
        close(s, tx);
        return true;
    }
    let mut changed = false;
    if let Shown::Image(image) = &lb.shown
        && !lb.landed
        && image.is_ready()
    {
        lb.landed = true;
        changed = true;
        // A file here that didn't decode: its header says whether it's too large or unreadable
        // (just read by the decoder, so this read comes from the system's cache). Too large, on
        // Windows, it shows Windows' thumbnail when there's one.
        if image.error().is_some()
            && let Some(path) = lb.loc.local_path(&lb.items[lb.at])
        {
            let size = imagesize::size(&path);
            if cfg!(windows) && !lb.asked_shell && too_wide(&size) {
                lb.shown = Shown::Shell(undecoded(size));
                lb.asked_shell = true;
                let seq = lb.seq;
                from_shell(s, path, seq);
            } else {
                lb.shown = Shown::Failed(undecoded(size));
            }
        }
    }
    if s.preview_zoom.gliding() {
        changed |= s.preview_zoom.poll(now, tx);
    }
    changed
}

/// Whether a headless `--settle` capture can be taken: no image is still decoding, nor Windows'
/// thumbnail on its way.
pub fn settled(s: &State) -> bool {
    match &s.preview {
        Some(Lightbox { shown: Shown::Image(image), .. }) => image.is_ready(),
        Some(Lightbox { shown: Shown::Shell(_), .. }) => false,
        _ => true,
    }
}

fn zoom_of(s: &mut State) -> &mut ImageZoom {
    &mut s.preview_zoom
}

/// "6,5 MB · 01/12/2026", with the type first when `kind` ("Arquivo HEIC · …").
fn facts(e: &Entry, kind: bool) -> String {
    let kind = kind.then(|| e.kind_label());
    kind.into_iter().chain(e.size.map(format_size)).chain(e.modified.map(format_date)).collect::<Vec<_>>().join(" · ")
}

/// The preview over everything else in the main window, on the dialogs' scrim, in a window of
/// `window` points drawn at `scale` pixels a point.
pub fn layer(s: &State, k: &Kit, window: [f32; 2], scale: f32, layer: &mut Vec<El>) {
    let Some(lb) = &s.preview else { return };
    VIEWPORT.with(|v| v.set((window[0].max(window[1]), scale)));
    let e = &lb.items[lb.at];
    layer.push(el().key("image-preview-scrim").absolute(0.0, 0.0).w_full().h_full().fill(k.c.scrim).token_motion(k.motion.overlay).a11y_hidden());
    let ready = match &lb.shown {
        Shown::Image(image) if image.is_ready() && image.error().is_none() => image.intrinsic_size().map(|natural| (image, natural)),
        _ => None,
    };
    let many = lb.items.len() >= 2;
    let mut body = if let Some((image, natural)) = ready {
        // The zoom bar on the header's white: only its fill changes, as the kit's radius
        // rounds the picture too.
        let mut bar = k.clone();
        bar.c.layer_01 = ui::popup_fill(k);
        let picture = el().key("image-preview-picture").pixels(image.pixels());
        let mut preview = Preview::new(zoom_of, natural, picture)
            .on_close(close)
            .on_key(key)
            .build(&s.preview_zoom, &bar, window, !s.settings.zoom_animated())
            .child(header(s, k, lb, e));
        if many {
            preview = preview.child(counter(k, lb, window));
        }
        preview
    } else {
        let card = match &lb.shown {
            Shown::Image(image) if image.is_ready() => fallback(k, e, t!("preview.couldnt_read_this_image")),
            Shown::Loading | Shown::Shell(_) | Shown::Image(_) => loading(k, e),
            Shown::Failed(why) => fallback(k, e, why),
        };
        waiting_root().child(card)
    };
    if many {
        body = body.child(arrow(k, true, window)).child(arrow(k, false, window));
    }
    layer.push(body);
}

/// The root while there's no picture to zoom (loading, or no preview): what Rune's preview root
/// does, with the same key, so the keys and focus work alike.
fn waiting_root() -> El {
    el().key(image_zoom::KEY)
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .modal_tx(false, close)
        // A press on the backdrop closes it; the cards keep theirs.
        .on_background_press_tx(close)
        .focusable(true)
        .no_focus_ring()
        .on_wheel(|_: &mut State, _, _: &mut Tx| true)
        .on_key(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if key(s, ev, tx) {
                return true;
            }
            if ev.key == Key::Escape {
                close(s, tx);
                return true;
            }
            false
        })
}

/// The file's name and facts and Abrir, on a pop-up surface centred at the top.
#[allow(deprecated)]
fn header(s: &State, k: &Kit, lb: &Lightbox, e: &Entry) -> El {
    let words = row()
        .gap(8.0)
        .pr(6.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .child(ui::entry_icon(s, &lb.loc, e, 16.0))
        .child(text(shown(&e.name)).font(k.ty.text_small_medium).color(k.c.text_base).truncate().shrink().min_w(0.0).max_w(320.0))
        .child(text(facts(e, false)).font(k.ty.text_xsmall).color(k.c.text_muted));
    // The size Rune's zoom bar gives its own buttons: 24 pt high, close sides.
    let open = Button::new(t!("common.open")).icon(&icons::EXTERNAL_LINK).variant(ButtonVariant::Neutral).size(rune_kit::ButtonSize::Small).on_press_tx(open_in_app).build(k).key("image-preview-open");
    let bar = row()
        .key("image-preview-header")
        .h(28.0)
        .pl(8.0)
        .pr(2.0)
        .gap(2.0)
        .center_y()
        .min_w(0.0)
        .on_background_press(|_: &mut State| {})
        .child(words)
        .child(el().size(1.0, 16.0).mx(2.0).fill(k.c.border_base))
        .child(open);
    row().key("image-preview-top").pin(Some(EDGE), Some(EDGE), Some(EDGE), None).justify_center().child(ui::popup_surface(k, bar))
}

/// "3 of 12", left of the zoom bar and level with it.
fn counter(k: &Kit, lb: &Lightbox, window: [f32; 2]) -> El {
    let words = tr!("preview.position", at = lb.at + 1, total = lb.items.len());
    let chip = row()
        .key("image-preview-count")
        .h(28.0)
        .px(12.0)
        .center_y()
        .on_background_press(|_: &mut State| {})
        .child(text(words).font(k.ty.text_small.features("'tnum' 1")).color(k.c.text_muted));
    let right = window[0] / 2.0 + ZOOM_BAR_W / 2.0 + 8.0;
    row().key("image-preview-count-row").pin(Some(0.0), None, Some(right), Some(EDGE)).justify_end().child(ui::popup_surface(k, chip))
}

/// The previous (`back`) or next image, on a chip at the window's side.
fn arrow(k: &Kit, back: bool, window: [f32; 2]) -> El {
    let (key, glyph, label, by) =
        if back { ("image-preview-previous", &icons::CHEVRON_LEFT, t!("preview.previous_image"), -1) } else { ("image-preview-next", &icons::CHEVRON, t!("preview.next_image"), 1) };
    let button = crate::rules_ui::icon_btn(k, key.into(), glyph, label, true, false, move |s: &mut State| step(s, by));
    let x = if back { 4.0 } else { window[0] - 4.0 - CHIP };
    let chip = row().key(format!("{key}-chip")).size(CHIP, CHIP).center().on_background_press(|_: &mut State| {}).child(button);
    ui::popup_surface(k, chip).absolute(x, ((window[1] - CHIP) / 2.0).max(0.0))
}

/// The name beside a spinner while the image comes.
fn loading(k: &Kit, e: &Entry) -> El {
    let card = row()
        .key("image-preview-loading")
        .h(44.0)
        .pl(16.0)
        .pr(18.0)
        .gap(10.0)
        .center_y()
        .min_w(0.0)
        .on_background_press(|_: &mut State| {})
        .child(Spinner::new().size(16.0).color(k.c.text_base).build(k))
        .child(text(shown(&e.name)).font(k.ty.text_small).color(k.c.text_base).truncate().shrink().min_w(0.0).max_w(480.0));
    col().key("image-preview-loading-area").pin(Some(EDGE), Some(44.0), Some(EDGE), Some(44.0)).center().child(ui::popup_surface(k, card))
}

/// No picture: the file, `why`, and a way to open it in its program.
fn fallback(k: &Kit, e: &Entry, why: &str) -> El {
    let small = |words: String| text(words).font(k.ty.text_xsmall).color(k.c.text_muted).align(Align::Center).wrap().w_full().min_w(0.0);
    let open = Button::new(t!("preview.open_in_default_app")).variant(ButtonVariant::Neutral).control_size(ControlSize::Regular).on_press_tx(open_in_app).build(k).key("image-preview-open");
    let card = col()
        .key("image-preview-fallback")
        .w(340.0)
        .px(24.0)
        .pt(24.0)
        .pb(20.0)
        .items_center()
        .on_background_press(|_: &mut State| {})
        .child(icon(&icons::PICTURE, 32.0).color(k.c.icon_muted))
        .child(text(shown(&e.name)).font(k.ty.text_small_medium).color(k.c.text_base).align(Align::Center).truncate().w_full().min_w(0.0).mt(12.0))
        .child(small(facts(e, true)))
        .child(small(why.to_string()).mt(2.0))
        .child(row().mt(16.0).child(open));
    col().key("image-preview-fallback-area").pin(Some(EDGE), Some(44.0), Some(EDGE), Some(44.0)).center().child(ui::popup_surface(k, card))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Pane;
    use crate::{init, pane_key};

    fn entry(name: &str) -> Entry {
        let is_dir = !name.contains('.');
        Entry { id: name.to_string(), name: name.to_string(), is_dir, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None }
    }

    /// A state whose pane `p` lists `list` in the simulated drive, the cursor on `cursor`.
    fn state_on(p: usize, list: &[&str], cursor: &str) -> State {
        let mut s = init();
        s.panes[p] = Pane::new(Location::Mock(Vec::new()));
        s.panes[p].set_entries(Ok(list.iter().map(|n| entry(n)).collect()));
        s.panes[p].cursor = Some(cursor.into());
        s.panes[p].selected = [cursor.to_string()].into();
        s
    }

    fn press(s: &mut State, p: usize, k: Key) -> bool {
        crate::key(s, p, &KeyEvent { key: k, mods: Mods::default() }, &mut Tx::default())
    }

    fn space() -> Key {
        Key::Text(" ".into())
    }

    fn cursor(s: &State) -> &str {
        s.panes[0].cursor.as_deref().unwrap_or_default()
    }

    fn selected(s: &State) -> Vec<&str> {
        let pane = &s.panes[0];
        pane.entries.iter().filter(|e| pane.selected.contains(&e.id)).map(|e| e.id.as_str()).collect()
    }

    /// Space opens the preview on an image, not on a folder or a text file.
    #[test]
    fn space_opens_only_on_an_image() {
        let list = ["Fotos", "a.png", "b.txt"];
        for not in ["Fotos", "b.txt"] {
            let mut s = state_on(0, &list, not);
            press(&mut s, 0, space());
            assert!(s.preview.is_none(), "{not} isn't an image");
        }
        let mut s = state_on(0, &list, "a.png");
        let shift = KeyEvent { key: space(), mods: Mods { shift: true, ..Mods::default() } };
        crate::key(&mut s, 0, &shift, &mut Tx::default());
        assert!(s.preview.is_none(), "Shift+Space doesn't open it");
        assert!(press(&mut s, 0, space()));
        assert!(s.preview.is_some(), "a.png opens");
    }

    /// The start of a PNG: its signature and the header chunk giving its size.
    fn png_head(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b.extend([8, 6, 0, 0, 0]);
        b
    }

    /// An image with more pixels a side than Rune decodes says it's too large, not unreadable;
    /// one within the limit goes to the decoder.
    #[test]
    fn too_many_pixels_says_so() {
        let mut s = state_on(0, &["big.png", "ok.png"], "big.png");
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0));
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, seq, Ok(png_head(9000, 6000)));
        let too_many = tr!("preview.too_many_pixels", side = MAX_SIDE);
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == too_many));
        arrived(&mut s, seq, Ok(png_head(4000, 3000)));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Image(_)));
        assert_eq!(undecoded(imagesize::blob_size(b"not an image")), t!("preview.couldnt_read_this_image"));
    }

    /// A state whose left pane lists folder `dir` here, the preview open on `name` with a decoder.
    fn opened_here(dir: PathBuf, name: &str) -> State {
        let mut s = init();
        s.panes[0] = Pane::new(Location::Local(dir));
        crate::load(&mut s, 0);
        s.panes[0].cursor = Some(name.into());
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0), "Space opens on {name}");
        s
    }

    /// Runs `poll` until the preview has its answer: a picture decoded and seen by `tick`, or
    /// why there's none. Up to a minute: Windows' thumbnail of a large file takes a while, more
    /// with the other tests running.
    fn pump(s: &mut State) {
        for _ in 0..6000 {
            crate::poll(s, 0.0, &mut Tx::default());
            match &s.preview.as_ref().unwrap() {
                Lightbox { shown: Shown::Failed(_), .. } => return,
                Lightbox { shown: Shown::Image(_), landed: true, .. } => return,
                _ => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
        panic!("the preview never got its answer");
    }

    /// A file here with too many pixels: the decoder refuses it, and the preview then says why
    /// from its header (on Windows, once Windows has no thumbnail of it either: this one is only
    /// a header).
    #[test]
    fn a_file_here_with_too_many_pixels_says_so() {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-big");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("big.png"), png_head(9000, 6000)).unwrap();
        let mut s = opened_here(dir, "big.png");
        pump(&mut s);
        let too_many = tr!("preview.too_many_pixels", side = MAX_SIDE);
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == too_many));
        assert_eq!(s.preview.as_ref().unwrap().asked_shell, cfg!(windows));
    }

    /// A real 9000×6000 PNG here, too large for Rune: on Windows it shows Windows' thumbnail,
    /// upright and in its colours (red on top, blue below), at most [`SHELL_SIDE`] a side.
    #[cfg(windows)]
    #[test]
    fn a_huge_png_here_shows_windows_thumbnail() {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-huge");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("huge.png");
        let picture = image::RgbImage::from_fn(9000, 6000, |_, y| image::Rgb(if y < 3000 { [255, 0, 0] } else { [0, 0, 255] }));
        picture.save_with_format(&path, image::ImageFormat::Png).unwrap();

        // Once straight, timed: a new file (just written), so Windows makes its thumbnail.
        let started = std::time::Instant::now();
        let (w, h, _) = shell_thumbnail(&path, || true).expect("Windows has a thumbnail of a PNG");
        eprintln!("Windows' thumbnail of 9000×6000: {w}×{h} in {:?}", started.elapsed());

        let mut s = opened_here(dir, "huge.png");
        pump(&mut s);
        let Some(Lightbox { shown: Shown::Image(image), asked_shell: true, .. }) = &s.preview else { panic!("no thumbnail shown") };
        assert!(image.error().is_none());
        let (tw, th, rgba) = image.to_rgba().expect("decoded");
        assert_eq!((tw, th), (w, h), "the preview shows what Windows made");
        assert_eq!(tw.max(th), 3840, "the long side asked for");
        assert_eq!(tw * 2, th * 3, "3:2 as the file");
        let at = |x: u32, y: u32| &rgba[((y * tw + x) * 4) as usize..][..4];
        assert_eq!(at(tw / 2, th / 8), [255, 0, 0, 255], "red on top");
        assert_eq!(at(tw / 2, th * 7 / 8), [0, 0, 255, 255], "blue below");
    }

    /// Windows' thumbnail comes as RGBA with its width and height after: those that add up come
    /// back whole, the rest not at all.
    #[test]
    fn a_thumbnail_unpacks_only_when_its_sizes_add_up() {
        let packed = |w: u32, h: u32, px: usize| {
            let mut b: Vec<u8> = (0..px).map(|i| i as u8).collect();
            b.extend(w.to_le_bytes());
            b.extend(h.to_le_bytes());
            b
        };
        let (w, h, px) = unpack(packed(3, 2, 24)).expect("3×2 is 24 bytes");
        assert_eq!((w, h), (3, 2));
        assert_eq!(px, (0..24u8).collect::<Vec<_>>());
        assert!(unpack(packed(2, 3, 20)).is_none(), "too few pixels");
        assert!(unpack(packed(0, 3, 0)).is_none(), "no width");
        assert!(unpack(packed(u32::MAX, u32::MAX, 4)).is_none(), "sizes that overflow");
        assert!(unpack(vec![1, 2, 3]).is_none(), "shorter than the sizes");
    }

    /// A file here that only claims to be a HEIC (noise, the same each run): no thumbnail from
    /// Windows either, so the preview says the format has none.
    #[test]
    fn a_broken_heic_here_has_no_preview() {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-heic");
        let _ = std::fs::create_dir_all(&dir);
        let noise: Vec<u8> = (0..4096u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        std::fs::write(dir.join("broken.heic"), noise).unwrap();
        let mut s = opened_here(dir, "broken.heic");
        pump(&mut s);
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if why == t!("preview.no_preview_for_this_format")));
    }

    /// A camera RAW shaped like a TIFF (as NEF and DNG are) never reaches Rune's decoder, which
    /// would read it as one: on Windows it goes to Windows, elsewhere it has no preview.
    #[test]
    fn a_raw_shaped_like_a_tiff_skips_the_decoder() {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-raw");
        let _ = std::fs::create_dir_all(&dir);
        let mut tiff = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(4, 2, image::Rgb([255, 0, 0])).write_to(&mut tiff, image::ImageFormat::Tiff).unwrap();
        for name in ["photo.nef", "photo.dng"] {
            std::fs::write(dir.join(name), tiff.get_ref()).unwrap();
            assert!(!decodes(&entry(name)), "{name}");
            let s = opened_here(dir.clone(), name);
            let shown = &s.preview.as_ref().unwrap().shown;
            if cfg!(windows) {
                assert!(matches!(shown, Shown::Shell(why) if why == t!("preview.no_preview_for_this_format")), "{name}");
            } else {
                assert!(matches!(shown, Shown::Failed(why) if why == t!("preview.no_preview_for_this_format")), "{name}");
            }
        }
    }

    /// A space while a name is being typed is part of the name: "a c" reaches "a c.png" past
    /// "a b.png", which the "a" had reached.
    #[test]
    fn a_space_in_a_typed_name_stays_in_it() {
        let mut s = state_on(0, &["a b.png", "a c.png"], "a b.png");
        s.panes[0].cursor = None;
        s.now = 10.0;
        press(&mut s, 0, Key::Text("a".into()));
        assert_eq!(cursor(&s), "a b.png");
        s.now = 10.2;
        press(&mut s, 0, space());
        assert!(s.preview.is_none(), "the space went to the name");
        s.now = 10.4;
        press(&mut s, 0, Key::Text("c".into()));
        assert_eq!(cursor(&s), "a c.png");
        // After the pause, Space opens it.
        s.now = 12.0;
        press(&mut s, 0, space());
        assert!(s.preview.is_some());
    }

    /// Procurar pasta's pane has no preview; the same list in the left pane has.
    #[test]
    fn procurar_pastas_pane_has_no_preview() {
        let mut s = state_on(PICKER_PANE, &["a.png"], "a.png");
        assert!(!open(&mut s, PICKER_PANE));
        assert!(s.preview.is_none());
        let mut s = state_on(0, &["a.png"], "a.png");
        assert!(open(&mut s, 0));
    }

    /// Without a selection the steps go through all the pane's images, in its order, coming
    /// round, and select each; in a selection of several only through the selected images,
    /// which stay selected.
    #[test]
    fn steps_follow_the_images_or_the_selection() {
        let list = ["a.png", "b.txt", "c.png", "d.jpg", "e.png"];
        let mut s = state_on(0, &list, "c.png");
        assert!(open(&mut s, 0));
        let mut tx = Tx::default();
        let mut go = |s: &mut State, k: Key| assert!(key(s, &KeyEvent { key: k, mods: Mods::default() }, &mut tx));
        go(&mut s, Key::Right);
        assert_eq!((cursor(&s), selected(&s)), ("d.jpg", vec!["d.jpg"]));
        go(&mut s, Key::Right);
        go(&mut s, Key::Right);
        assert_eq!((cursor(&s), selected(&s)), ("a.png", vec!["a.png"]), "round to the first");
        go(&mut s, Key::Right);
        assert_eq!(cursor(&s), "c.png", "b.txt isn't an image");
        go(&mut s, Key::Left);
        go(&mut s, Key::Left);
        assert_eq!(cursor(&s), "e.png");

        let mut s = state_on(0, &list, "d.jpg");
        s.panes[0].selected = ["a.png", "d.jpg", "e.png"].map(String::from).into();
        assert!(open(&mut s, 0));
        go(&mut s, Key::Right);
        assert_eq!(cursor(&s), "e.png");
        go(&mut s, Key::Right);
        assert_eq!(cursor(&s), "a.png", "c.png isn't selected");
        assert_eq!(selected(&s), ["a.png", "d.jpg", "e.png"], "the selection stays");

        // The cursor outside the selection: all the images again.
        let mut s = state_on(0, &list, "c.png");
        s.panes[0].selected = ["a.png", "d.jpg"].map(String::from).into();
        assert!(open(&mut s, 0));
        go(&mut s, Key::Right);
        assert_eq!(cursor(&s), "d.jpg");
        go(&mut s, Key::Right);
        assert_eq!(cursor(&s), "e.png");
    }

    /// An answer for an image left behind is dropped; the one for the image shown lands.
    #[test]
    fn a_stale_answer_is_dropped() {
        let mut s = state_on(0, &["a.png", "b.png"], "a.png");
        assert!(open(&mut s, 0));
        let old = s.preview.as_ref().unwrap().seq;
        step(&mut s, 1);
        let seq = s.preview.as_ref().unwrap().seq;
        assert_ne!(old, seq);
        let failed = |s: &State| match &s.preview.as_ref().unwrap().shown {
            Shown::Failed(why) => Some(why.clone()),
            _ => None,
        };
        s.outbox.send(Msg::Preview { seq: old, result: Err("old".into()) }).unwrap();
        crate::poll(&mut s, 0.0, &mut Tx::default());
        assert_eq!(failed(&s), None);
        s.outbox.send(Msg::Preview { seq, result: Err("now".into()) }).unwrap();
        crate::poll(&mut s, 0.0, &mut Tx::default());
        assert_eq!(failed(&s).as_deref(), Some("now"));
    }

    /// A read goes on while its image is the latest and within the cap; a newer one, or one
    /// byte past the cap, stops it, and closing counts as newer.
    #[test]
    fn a_read_stops_when_newer_or_too_large() {
        let latest = AtomicU64::new(5);
        assert!(keep_going(&latest, 5, 0));
        assert!(keep_going(&latest, 5, CAP));
        assert!(!keep_going(&latest, 5, CAP + 1));
        assert_eq!(stopped(&latest, 5), too_large());
        latest.store(6, Ordering::Relaxed);
        assert!(!keep_going(&latest, 5, 10));
        assert_eq!(stopped(&latest, 5), "");
        let mut s = state_on(0, &["a.png"], "a.png");
        assert!(open(&mut s, 0));
        let seq = s.preview.as_ref().unwrap().seq;
        assert!(keep_going(&s.previews.latest, seq, 10));
        close(&mut s, &mut Tx::default());
        assert!(!keep_going(&s.previews.latest, seq, 10), "closed: the read stops");
    }

    /// Once its pane goes to another folder, the preview closes: Abrir would act there.
    #[test]
    fn it_closes_when_the_pane_moves_on() {
        let mut s = state_on(0, &["a.png"], "a.png");
        assert!(open(&mut s, 0));
        assert!(!tick(&mut s, 0.0, &mut Tx::default()));
        assert!(s.preview.is_some(), "still there");
        s.panes[0].go(Location::Mock(vec!["Fotos".into()]));
        assert!(tick(&mut s, 0.0, &mut Tx::default()));
        assert!(s.preview.is_none());
    }

    /// Formats this build can't decode go straight to why, nothing read.
    #[test]
    fn heic_has_no_preview() {
        let mut s = state_on(0, &["IMG_2041.HEIC", "b.png"], "IMG_2041.HEIC");
        assert!(open(&mut s, 0));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if why == t!("preview.no_preview_for_this_format")));
    }

    /// `bytes` as Space previews them, decoded: as file `name` in a folder here, and as the
    /// bytes of one in a cloud. The two come out alike.
    fn previewed(name: &str, bytes: &[u8]) -> Image {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-formats");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join(name), bytes).unwrap();
        let mut s = init();
        s.panes[0] = Pane::new(Location::Local(dir));
        crate::load(&mut s, 0);
        s.panes[0].cursor = Some(name.into());
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0), "Space opens on {name}");
        let Some(Lightbox { shown: Shown::Image(here), .. }) = &s.preview else { panic!("{name} isn't decoding") };
        let here = here.clone();
        here.wait().unwrap_or_else(|e| panic!("{name} here: {e:?}"));

        let mut s = state_on(0, &[name], name);
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0));
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, seq, Ok(bytes.to_vec()));
        let Some(Lightbox { shown: Shown::Image(cloud), .. }) = &s.preview else { panic!("{name} isn't decoding") };
        cloud.wait().unwrap_or_else(|e| panic!("{name} from a cloud: {e:?}"));
        assert_eq!(here.to_rgba(), cloud.to_rgba(), "{name}");
        here
    }

    /// The colours of a decoded image's rows, a letter a pixel: R, G, B or W(hite).
    fn colours(image: &Image) -> Vec<String> {
        let (w, _, rgba) = image.to_rgba().expect("decoded");
        let letter = |p: &[u8]| match (p[0] > 128, p[1] > 128, p[2] > 128) {
            (true, false, false) => 'R',
            (false, true, false) => 'G',
            (false, false, true) => 'B',
            (true, true, true) => 'W',
            _ => '?',
        };
        rgba.chunks(w as usize * 4).map(|row| row.chunks(4).map(letter).collect()).collect()
    }

    /// The 4×2 picture the JPEG XL and TIFF tests use, its top half red and green, its bottom
    /// half blue and white.
    const FOUR_BY_TWO: [&str; 2] = ["RRGG", "BBWW"];

    /// A TIFF decodes (Rune's own `image` reads only PNG, JPEG, GIF, WebP, BMP and ICO).
    #[test]
    fn a_tiff_decodes() {
        let pixels = |x: u32, y: u32| image::Rgb(match (x < 2, y == 0) {
            (true, true) => [255, 0, 0],
            (false, true) => [0, 255, 0],
            (true, false) => [0, 0, 255],
            (false, false) => [255, 255, 255],
        });
        let mut tiff = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_fn(4, 2, pixels).write_to(&mut tiff, image::ImageFormat::Tiff).unwrap();
        let image = previewed("a.tif", tiff.get_ref());
        assert_eq!(image.intrinsic_size(), Some([4.0, 2.0]));
        assert_eq!(colours(&image), FOUR_BY_TWO);
    }

    /// An AVIF decodes (the file is Rune's, MIT: `tests/data/README.md`).
    #[test]
    fn an_avif_decodes() {
        let image = previewed("hello.avif", include_bytes!("../tests/data/hello-320.avif"));
        assert_eq!(image.intrinsic_size(), Some([320.0, 200.0]));
    }

    /// A JPEG XL decodes.
    #[test]
    fn a_jpeg_xl_decodes() {
        let image = previewed("a.jxl", include_bytes!("../tests/data/4x2.jxl"));
        assert_eq!(image.intrinsic_size(), Some([4.0, 2.0]));
        assert_eq!(colours(&image), FOUR_BY_TWO);
    }

    /// A JPEG XL on its side (orientation 6, in its header and again in its Exif) is turned
    /// upright once: a quarter turn clockwise, not a half turn.
    #[test]
    fn a_turned_jpeg_xl_is_turned_upright_once() {
        let image = previewed("turned.jxl", include_bytes!("../tests/data/4x2-orientation-6.jxl"));
        assert_eq!(image.intrinsic_size(), Some([2.0, 4.0]));
        assert_eq!(colours(&image), ["BR", "BR", "WG", "WG"]);
    }

    /// A phone-sized JPEG XL decodes: 4000×3000, one colour (so the file is small).
    #[test]
    fn a_12_mp_jpeg_xl_decodes() {
        let image = previewed("12mp.jxl", include_bytes!("../tests/data/4000x3000.jxl"));
        assert_eq!(image.intrinsic_size(), Some([4000.0, 3000.0]));
    }

    // In a window: presses and keys.

    type Rt = rune::Runtime<State>;

    /// The left pane on a folder of three SVG images and a text file, the keys in it, the
    /// decoder made as `setup` makes it.
    fn window() -> Rt {
        // One folder for every run, its files the same each time, so runs don't leave folders.
        let dir = std::env::temp_dir().join("openexplorer-preview-test");
        let _ = std::fs::create_dir_all(&dir);
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="300"><rect width="400" height="300" fill="#4a8"/></svg>"##;
        for name in ["a.svg", "b.svg", "c.svg"] {
            std::fs::write(dir.join(name), svg).unwrap();
        }
        std::fs::write(dir.join("d.txt"), "d").unwrap();
        let mut s = init();
        s.panes[0] = Pane::new(Location::Local(dir));
        crate::load(&mut s, 0);
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        frames(&mut rt);
        rt.update(|s, tx| {
            crate::click(s, 0, "a.svg", Mods::default());
            tx.focus(pane_key(0), false);
        });
        frames(&mut rt);
        rt
    }

    fn frames(rt: &mut Rt) {
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn hit(rt: &mut Rt, k: Key) {
        rt.key(KeyEvent { key: k, mods: Mods::default() });
        frames(rt);
    }

    /// Space, and the image decoded.
    fn opened(rt: &mut Rt) {
        hit(rt, space());
        rt.update(|s, _| {
            if let Some(Lightbox { shown: Shown::Image(image), .. }) = &s.preview {
                image.wait().expect("the image decodes");
            }
        });
        frames(rt);
        rt.update(|s, tx| {
            tick(s, 0.0, tx);
        });
        frames(rt);
    }

    fn is_open(rt: &mut Rt) -> bool {
        let mut open = false;
        rt.update(|s, _| open = s.preview.is_some());
        open
    }

    fn click_at(rt: &mut Rt, x: f32, y: f32) {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        frames(rt);
    }

    /// Where `key` is laid out (not where a transition draws it now).
    fn rect(rt: &Rt, key: &str) -> [f32; 4] {
        rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key} shows")).target
    }

    /// A press on the header (not on Abrir) leaves the preview open; one on the backdrop closes it.
    #[test]
    fn a_press_on_the_header_stays_one_on_the_backdrop_closes() {
        let mut rt = window();
        opened(&mut rt);
        assert!(is_open(&mut rt));
        let r = rect(&rt, "image-preview-header");
        click_at(&mut rt, r[0] + 4.0, r[1] + r[3] / 2.0);
        assert!(is_open(&mut rt), "the header keeps it");
        let r = rect(&rt, "image-preview-count");
        click_at(&mut rt, r[0] + 3.0, r[1] + r[3] / 2.0);
        assert!(is_open(&mut rt), "the counter keeps it");
        click_at(&mut rt, 8.0, 6.0);
        assert!(!is_open(&mut rt), "the backdrop closes it");
    }

    /// The keys stay with the preview after a press on an arrow: Space closes it then.
    #[test]
    fn space_closes_after_pressing_next() {
        let mut rt = window();
        opened(&mut rt);
        let (x, y) = rt.find("image-preview-next").expect("the next arrow");
        click_at(&mut rt, x, y);
        let mut at = String::new();
        rt.update(|s, _| at = s.panes[0].cursor.clone().unwrap_or_default());
        assert_eq!(at, "b.svg");
        assert!(is_open(&mut rt));
        hit(&mut rt, space());
        assert!(!is_open(&mut rt));
    }

    /// Esc closes it and gives the keys back to the list: Down then moves the cursor.
    #[test]
    fn after_esc_the_list_has_the_keys() {
        let mut rt = window();
        opened(&mut rt);
        hit(&mut rt, Key::Escape);
        assert!(!is_open(&mut rt));
        hit(&mut rt, Key::Down);
        let mut at = String::new();
        rt.update(|s, _| at = s.panes[0].cursor.clone().unwrap_or_default());
        assert_eq!(at, "b.svg");
    }

    /// The counter's right edge sits 8 pt left of Rune's zoom bar, as wide as [`ZOOM_BAR_W`]
    /// says, and level with it; the counter reads "1 de 3".
    #[test]
    fn the_counter_sits_beside_the_zoom_bar() {
        let mut rt = window();
        opened(&mut rt);
        let bar = rect(&rt, "image-preview-controls");
        assert_eq!(bar[2], ZOOM_BAR_W, "Rune's zoom bar changed width");
        let count = rect(&rt, "image-preview-count");
        assert!((count[0] + count[2] - (bar[0] - 8.0)).abs() < 0.5, "{count:?} beside {bar:?}");
        assert!((count[1] + count[3] - (bar[1] + bar[3])).abs() < 0.5, "{count:?} level with {bar:?}");
        let words: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(words.iter().any(|w| w == "1 de 3"), "{words:?}");
    }
}
