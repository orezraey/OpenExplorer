//! The quick look at an image or a text file: Space on an image in a pane shows it over the
//! whole window, as large as it fits, with Rune's zoom bar under it; on a text, code or Markdown
//! file, it shows the file on a sheet (see [`crate::preview_text`]). Left and Right, and the
//! arrows at the sides, step through the pane's images and text files (only the selected ones
//! when the cursor is in a selection of several); Space and Esc close it, Enter and Abrir open
//! the file in its program.
//!
//! An image on this computer decodes on Rune's worker straight from its path. One in a cloud or
//! on a server is read into memory on a thread first, then decodes from there. A text file is
//! read and made ready on a thread wherever it is. The newest file asked for wins: a read for
//! one left behind stops, and what it brings is dropped.
//!
//! On Windows, an image on this computer Rune can't show (HEIC, camera RAW, over 8192 pixels a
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
use crate::preview_text::{self, Doc, Form};
use crate::{Msg, State, icons, ui};

/// The most bytes read of an image in a cloud or on a server (or a file here this big): past
/// it, the preview says it's too large instead. A text file's is [`preview_text::CAP`].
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

/// The preview open: the pane it was opened from and the files it steps through.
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
    /// A text file's read is on its way (not on the simulated drive, which reads none).
    reading: bool,
    /// Whether text files show full width, once the header's button chose; until then, as
    /// their type opens ([`Form::wide`]). For as long as the preview stays open.
    wide: Option<bool>,
    /// The text's size, an index of [`preview_text::LEVELS`], for as long as it stays open.
    level: usize,
    /// Every file it steps through is an image: the arrows say image, as before text files had
    /// a preview.
    images: bool,
}

enum Shown {
    /// Its bytes are on their way (or nothing reads them here: the simulated drive).
    Loading,
    /// Windows' thumbnail of a file here is on its way; if it has none, why there's no picture.
    Shell(String),
    /// Decoding, or decoded.
    Image(Image),
    /// A text file, ready.
    Doc(Doc),
    /// No picture, and why.
    Failed(String),
}

/// Whether Space previews `e`: an image, or a text file.
fn previewable(e: &Entry) -> bool {
    e.kind() == Kind::Image || preview_text::form(e).is_some()
}

/// The formats this build decodes. Other images (HEIC, RAW) show why there's no preview, and
/// nothing is downloaded for them; on Windows, one here shows Windows' thumbnail. RAW files stay
/// away from the decoder even when shaped like a TIFF (NEF, ARW, DNG): it would show the small
/// picture inside, or the sensor's data, as if it were the photo.
fn decodes(e: &Entry) -> bool {
    matches!(e.ext().as_deref(), Some("jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "ico" | "svg" | "tif" | "tiff" | "avif" | "jxl"))
}

/// Why a file over `cap` bytes has no preview.
pub(crate) fn too_large(cap: u64) -> String {
    tr!("preview.too_large", size = cap >> 20)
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

/// Whether a read for file `seq` goes on with `bytes` read: not once a newer file was asked
/// for (or the preview closed), nor past `cap`.
fn keep_going(latest: &AtomicU64, seq: u64, bytes: u64, cap: u64) -> bool {
    latest.load(Ordering::Relaxed) == seq && bytes <= cap
}

/// Why a read stopped: over `cap`, or nothing to say when it is no longer wanted.
fn stopped(latest: &AtomicU64, seq: u64, cap: u64) -> String {
    if latest.load(Ordering::Relaxed) == seq { too_large(cap) } else { String::new() }
}

/// Space on pane `p`: the preview of the image or text file its cursor is on. False when the
/// cursor isn't on one, and in Procurar pasta's pane, which has no room for it.
pub fn open(s: &mut State, p: usize) -> bool {
    if p == PICKER_PANE {
        return false;
    }
    let pane = &s.panes[p];
    let Some(cursor) = pane.cursor.as_deref() else { return false };
    // The cursor in a selection of several: the selection's files. Else all the pane's, in the
    // order it shows them. The cursor on what has no preview (a folder, a zip) isn't among them.
    let selection = pane.selected.len() >= 2 && pane.selected.contains(cursor);
    let items: Vec<Entry> = pane.entries.iter().filter(|e| previewable(e) && (!selection || pane.selected.contains(&e.id))).cloned().collect();
    let Some(at) = items.iter().position(|e| e.id == cursor) else { return false };
    let images = items.iter().all(|e| e.kind() == Kind::Image);
    let lightbox = Lightbox {
        pane: p,
        loc: pane.loc.clone(),
        items,
        at,
        seq: 0,
        moves: pane.moves,
        selection,
        shown: Shown::Loading,
        landed: false,
        asked_shell: false,
        reading: false,
        wide: None,
        level: preview_text::NORMAL,
        images,
    };
    s.preview = Some(lightbox);
    s.preview_zoom.reset();
    start(s);
    true
}

/// Asks for the file the preview is on: an image from its path on this computer, read from its
/// cloud or server elsewhere; a text file read wherever it is. Before `setup` there's no
/// decoder yet, nor a waker for a read's answer (a scene): it waits, and `setup` asks again.
pub fn start(s: &mut State) {
    let seq = s.previews.latest.fetch_add(1, Ordering::Relaxed) + 1;
    let Some(lb) = &mut s.preview else { return };
    lb.seq = seq;
    lb.landed = false;
    lb.reading = false;
    let e = lb.items[lb.at].clone();
    let loc = lb.loc.clone();
    if let Some(form) = preview_text::form(&e) {
        return start_text(s, e, form, loc, seq);
    }
    let Some(lb) = &mut s.preview else { return };
    let here = matches!(loc, Location::Local(_) | Location::Found(_));
    lb.shown = if !decodes(&e) {
        let why = t!("preview.no_preview_for_this_format").into();
        if cfg!(windows) && here { Shown::Shell(why) } else { Shown::Failed(why) }
    } else if e.size.is_some_and(|n| n > CAP) {
        if cfg!(windows) && here { Shown::Shell(too_large(CAP)) } else { Shown::Failed(too_large(CAP)) }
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
            let work = move |d: &openexplorer_gdrive::Drive| read_drive(d, &file, &latest, seq, CAP);
            crate::drive_task(s, &email, t!("preview.read_the_image"), work, move |result| Msg::Preview { seq, result });
        }
        Location::Server { server, .. } => {
            let Some(path) = crate::servers::path_of(&loc, &e) else { return };
            let (pool, server, latest) = (s.servers.pool.clone(), (**server).clone(), s.previews.latest.clone());
            crate::background(s, move |emit| {
                let result = crate::catch_panic(t!("preview.read_the_image"), || read_server(&pool, &server, &path, &latest, seq, CAP));
                emit(Msg::Preview { seq, result });
            });
        }
        Location::Mock(_) | Location::Computer => {}
    }
}

/// Reads text file `e` in `loc` on a thread and makes it ready to show as `form` there: the
/// answer comes as [`Msg::PreviewDoc`]. One over [`preview_text::CAP`] isn't read.
fn start_text(s: &mut State, e: Entry, form: Form, loc: Location, seq: u64) {
    let Some(lb) = &mut s.preview else { return };
    if e.size.is_some_and(|n| n > preview_text::CAP) {
        lb.shown = Shown::Failed(too_large(preview_text::CAP));
        return;
    }
    lb.shown = Shown::Loading;
    if s.previews.images.is_none() {
        return;
    }
    let (lang, latest, doing) = (preview_text::language(&e), s.previews.latest.clone(), t!("preview.read_the_file"));
    let ready = move |bytes: Result<Vec<u8>, String>| bytes.and_then(|b| preview_text::prepare(b, form, lang));
    match &loc {
        Location::Local(_) | Location::Found(_) => {
            let Some(path) = loc.local_path(&e) else { return };
            crate::background(s, move |emit| {
                let result = crate::catch_panic(doing, || ready(preview_text::read_file(&path, &latest, seq)));
                emit(Msg::PreviewDoc { seq, result });
            });
        }
        Location::Drive { .. } | Location::DriveSearch(_) => {
            let Some(email) = crate::actions::item_account(&loc, &e).map(str::to_string) else { return };
            let file = crate::actions::drive_file(&e);
            let work = move |d: &openexplorer_gdrive::Drive| ready(read_drive(d, &file, &latest, seq, preview_text::CAP));
            crate::drive_task(s, &email, doing, work, move |result| Msg::PreviewDoc { seq, result });
        }
        Location::Server { server, .. } => {
            let Some(path) = crate::servers::path_of(&loc, &e) else { return };
            let (pool, server) = (s.servers.pool.clone(), (**server).clone());
            crate::background(s, move |emit| {
                let result = crate::catch_panic(doing, || ready(read_server(&pool, &server, &path, &latest, seq, preview_text::CAP)));
                emit(Msg::PreviewDoc { seq, result });
            });
        }
        Location::Mock(_) | Location::Computer => return,
    }
    if let Some(lb) = &mut s.preview {
        lb.reading = true;
    }
}

/// A Drive file's bytes, in 64 KB reads, until a newer file is wanted or it passes `cap`.
fn read_drive(d: &openexplorer_gdrive::Drive, file: &openexplorer_gdrive::DriveFile, latest: &AtomicU64, seq: u64, cap: u64) -> Result<Vec<u8>, String> {
    if !keep_going(latest, seq, 0, cap) {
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
        if !keep_going(latest, seq, out.len() as u64, cap) {
            return Err(stopped(latest, seq, cap));
        }
    }
}

/// A server's or cloud account's file, as [`read_drive`] reads one of Drive.
fn read_server(pool: &openexplorer_remote::Pool, server: &openexplorer_remote::Server, path: &str, latest: &AtomicU64, seq: u64, cap: u64) -> Result<Vec<u8>, String> {
    crate::servers::with(pool, server, |c| {
        // Taking a connection waits while the server's are all busy: a newer file may be
        // wanted by now.
        if !keep_going(latest, seq, 0, cap) {
            return Err(String::new());
        }
        let mut out = Vec::new();
        let got = c.download(path, &mut out, &mut |n| keep_going(latest, seq, n, cap));
        match got {
            _ if !keep_going(latest, seq, out.len() as u64, cap) => Err(stopped(latest, seq, cap)),
            Ok(()) => Ok(out),
            Err(e) => Err(e),
        }
    })
}

/// What a read on a thread brought for text file `seq`: ready to show, or why not. One for a
/// file left behind is dropped.
pub fn arrived_doc(s: &mut State, seq: u64, result: Result<Doc, String>) {
    let Some(lb) = &mut s.preview else { return };
    if lb.seq != seq {
        return;
    }
    lb.reading = false;
    lb.shown = match result {
        Ok(doc) => Shown::Doc(doc),
        Err(e) => Shown::Failed(e),
    };
}

/// The text file the preview shows, ready.
pub(crate) fn doc(s: &State) -> Option<&Doc> {
    match &s.preview {
        Some(Lightbox { shown: Shown::Doc(doc), .. }) => Some(doc),
        _ => None,
    }
}

/// The text's size a step up (`by` 1), down (-1), or back to 100% (0).
pub(crate) fn zoom_text(s: &mut State, by: i32) {
    let Some(lb) = &mut s.preview else { return };
    lb.level = if by == 0 { preview_text::NORMAL } else { lb.level.saturating_add_signed(by as isize).min(preview_text::LEVELS.len() - 1) };
}

/// Whether the file the preview is on shows full width: as chosen, else as its type opens.
fn wide(lb: &Lightbox) -> bool {
    lb.wide.unwrap_or_else(|| preview_text::form(&lb.items[lb.at]).is_some_and(Form::wide))
}

/// The header's button: text files the other width, from now until the preview closes.
pub(crate) fn toggle_width(s: &mut State) {
    if let Some(lb) = &mut s.preview {
        lb.wide = Some(!wide(lb));
    }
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
            let (w, h, mut px) = shell_thumbnail(&path, || keep_going(&latest, seq, 0, CAP))?;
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

/// Steps `by` files, coming round at either end, and moves the pane's cursor along.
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

/// The keys while there's no picture to zoom: the preview's, then a text file's own (scrolling
/// and its text's size), then Esc.
fn waiting_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if key(s, ev, tx) {
        return true;
    }
    if let Some(lb) = &s.preview
        && preview_text::form(&lb.items[lb.at]).is_some()
    {
        let seq = lb.seq;
        if preview_text::key(s, ev, seq, tx) {
            return true;
        }
    }
    if ev.key == Key::Escape {
        close(s, tx);
        return true;
    }
    false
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
/// thumbnail or a text file on its way.
pub fn settled(s: &State) -> bool {
    match &s.preview {
        Some(Lightbox { shown: Shown::Image(image), .. }) => image.is_ready(),
        Some(Lightbox { shown: Shown::Shell(_), .. }) => false,
        Some(Lightbox { shown: Shown::Loading, reading, .. }) => !reading,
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
    } else if let Shown::Doc(doc) = &lb.shown {
        let mut root = waiting_root(Some(preview_text::scroll_key(lb.seq)))
            .child(preview_text::sheet(s, k, doc, lb.seq, lb.level, wide(lb), window))
            .child(header(s, k, lb, e))
            .child(preview_text::zoom_bar(k, lb.level));
        if many {
            root = root.child(counter(k, lb, window));
        }
        root
    } else {
        let card = match &lb.shown {
            Shown::Image(image) if image.is_ready() => fallback(k, e, t!("preview.couldnt_read_this_image")),
            Shown::Loading | Shown::Shell(_) | Shown::Image(_) | Shown::Doc(_) => loading(k, e),
            Shown::Failed(why) => fallback(k, e, why),
        };
        waiting_root(None).child(card)
    };
    if many {
        body = body.child(arrow(k, true, lb.images, window)).child(arrow(k, false, lb.images, window));
    }
    layer.push(body);
}

/// The root while there's no picture to zoom (a text file, loading, or no preview): what Rune's
/// preview root does, with the same key, so the keys and focus work alike. The wheel anywhere
/// scrolls the text file's view keyed `scroll`, when there's one; else it does nothing.
fn waiting_root(scroll: Option<String>) -> El {
    let root = el()
        .key(image_zoom::KEY)
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .modal_tx(false, close)
        // A press on the backdrop closes it; the cards keep theirs.
        .on_background_press_tx(close)
        .focusable(true)
        .no_focus_ring()
        .on_key(waiting_key);
    match scroll {
        Some(key) => root.wheel_scrolls(key),
        None => root.on_wheel(|_: &mut State, _, _: &mut Tx| true),
    }
}

/// The file's name and facts and Abrir, on a pop-up surface centred at the top; for a text
/// file, the button for its width before Abrir.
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
        .child(el().size(1.0, 16.0).mx(2.0).fill(k.c.border_base));
    let bar = if preview_text::form(e).is_some() {
        let (glyph, label) = if wide(lb) { (&icons::FOLD_HORIZONTAL, t!("preview.reading_width")) } else { (&icons::UNFOLD_HORIZONTAL, t!("preview.full_width")) };
        bar.child(crate::rules_ui::icon_btn(k, "image-preview-width".into(), glyph, label, true, false, toggle_width).size(24.0, 24.0))
    } else {
        bar
    };
    let bar = bar.child(open);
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

/// The previous (`back`) or next file, on a chip at the window's side, named an image's when
/// they're all `images`.
fn arrow(k: &Kit, back: bool, images: bool, window: [f32; 2]) -> El {
    let label = match (back, images) {
        (true, true) => t!("preview.previous_image"),
        (true, false) => t!("preview.previous_file"),
        (false, true) => t!("preview.next_image"),
        (false, false) => t!("preview.next_file"),
    };
    let (key, glyph, by) = if back { ("image-preview-previous", &icons::CHEVRON_LEFT, -1) } else { ("image-preview-next", &icons::CHEVRON, 1) };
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
        .child(icon(if preview_text::form(e).is_some() { &icons::FILE_TEXT } else { &icons::PICTURE }, 32.0).color(k.c.icon_muted))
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

    /// Space opens the preview on an image or a text file (text, code, Markdown, CSV), not on a
    /// folder, an archive or a program.
    #[test]
    fn space_opens_only_on_an_image_or_text() {
        let list = ["Fotos", "a.png", "b.txt", "c.rs", "d.md", "e.csv", "f.zip", "g.exe"];
        for not in ["Fotos", "f.zip", "g.exe"] {
            let mut s = state_on(0, &list, not);
            press(&mut s, 0, space());
            assert!(s.preview.is_none(), "{not} has no preview");
        }
        for yes in ["b.txt", "c.rs", "d.md", "e.csv"] {
            let mut s = state_on(0, &list, yes);
            assert!(press(&mut s, 0, space()));
            assert_eq!(s.preview.as_ref().map(|lb| lb.items.len()), Some(5), "{yes} opens, among the five with a preview");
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
        let list = ["a.png", "b.zip", "c.png", "d.jpg", "e.png"];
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
        assert_eq!(cursor(&s), "c.png", "b.zip has no preview");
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
        assert!(keep_going(&latest, 5, 0, CAP));
        assert!(keep_going(&latest, 5, CAP, CAP));
        assert!(!keep_going(&latest, 5, CAP + 1, CAP));
        assert_eq!(stopped(&latest, 5, CAP), too_large(CAP));
        // A text file's cap is its own, and so is what it says.
        let text = preview_text::CAP;
        assert!(keep_going(&latest, 5, text, text));
        assert!(!keep_going(&latest, 5, text + 1, text));
        assert_eq!(stopped(&latest, 5, text), tr!("preview.too_large", size = 4));
        latest.store(6, Ordering::Relaxed);
        assert!(!keep_going(&latest, 5, 10, CAP));
        assert_eq!(stopped(&latest, 5, CAP), "");
        let mut s = state_on(0, &["a.png"], "a.png");
        assert!(open(&mut s, 0));
        let seq = s.preview.as_ref().unwrap().seq;
        assert!(keep_going(&s.previews.latest, seq, 10, CAP));
        close(&mut s, &mut Tx::default());
        assert!(!keep_going(&s.previews.latest, seq, 10, CAP), "closed: the read stops");
    }

    /// Runs `poll` until the text file shown is ready or has no preview.
    fn pump_doc(s: &mut State) {
        for _ in 0..3000 {
            crate::poll(s, 0.0, &mut Tx::default());
            if matches!(&s.preview.as_ref().unwrap().shown, Shown::Doc(_) | Shown::Failed(_)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the text file never came");
    }

    /// A folder here of a Rust file, a Markdown file, a text in Windows-1252, a binary file
    /// named as text and a text over the cap, made afresh.
    fn text_folder() -> PathBuf {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-text");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "fn main() {\n\tprintln!(\"oi\");\n}\n").unwrap();
        std::fs::write(dir.join("b.md"), "# Title\n\nSome *text*.\n").unwrap();
        std::fs::write(dir.join("c.txt"), b"a\xe7\xe3o\r\n").unwrap();
        std::fs::write(dir.join("d.log"), b"MZ\x90\0\x03\0\0\0\x04\0").unwrap();
        std::fs::write(dir.join("e.txt"), vec![b'a'; preview_text::CAP as usize + 1]).unwrap();
        dir
    }

    /// Text files here are read on a thread and shown: code as lines, Markdown formatted, a
    /// Windows-1252 text decoded; a binary one says it isn't text, and one over 4 MB that it's
    /// too large, without being read. None of them goes to Windows' thumbnail.
    #[test]
    fn text_files_here_open() {
        let dir = text_folder();
        let mut s = opened_here(dir.clone(), "a.rs");
        assert!(!settled(&s), "a capture waits for the read");
        pump_doc(&mut s);
        assert!(settled(&s));
        let lb = s.preview.as_ref().unwrap();
        assert!(!lb.asked_shell);
        let Shown::Doc(doc) = &lb.shown else { panic!("a.rs isn't shown") };
        assert_eq!((doc.rows(), doc.row(1)), (3, ("    println!(\"oi\");", 2)));

        let mut s = opened_here(dir.clone(), "b.md");
        pump_doc(&mut s);
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Doc(d) if d.formatted()));

        let mut s = opened_here(dir.clone(), "c.txt");
        pump_doc(&mut s);
        let Some(Lightbox { shown: Shown::Doc(doc), .. }) = &s.preview else { panic!("c.txt isn't shown") };
        assert_eq!(doc.row(0), ("ação", 1));

        let mut s = opened_here(dir.clone(), "d.log");
        pump_doc(&mut s);
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if why == t!("preview.this_file_isnt_text")));

        let s = opened_here(dir.clone(), "e.txt");
        let lb = s.preview.as_ref().unwrap();
        assert!(matches!(&lb.shown, Shown::Failed(why) if *why == tr!("preview.too_large", size = 4)), "said at once");
        assert!(!lb.reading && !lb.asked_shell, "nothing read, Windows not asked");
        // Read anyway (a file that grew since it was listed), it stops past the cap.
        let latest = AtomicU64::new(1);
        assert_eq!(preview_text::read_file(&dir.join("e.txt"), &latest, 1).err(), Some(tr!("preview.too_large", size = 4)));
        assert_eq!(preview_text::read_file(&dir.join("a.rs"), &latest, 1).map(|b| b.len()), Ok(31));
    }

    /// A step on before a text file's read came: the next file shows once read, never the one
    /// left behind nor an empty card for its read given up. A read for a file no longer wanted
    /// gives up with nothing to say.
    #[test]
    fn a_text_read_left_behind_is_dropped() {
        let files = [("a.rs".to_string(), "fn left_behind() {}\n".to_string()), ("b.md".to_string(), "# Next\n\nShown.\n".to_string())];
        let dir = folder("openexplorer-preview-test-stale", &files);
        let mut s = opened_here(dir.clone(), "a.rs");
        let left = s.preview.as_ref().unwrap().seq;
        step(&mut s, 1);
        assert_eq!(s.preview.as_ref().unwrap().items[s.preview.as_ref().unwrap().at].name, "b.md");
        for _ in 0..3000 {
            crate::poll(&mut s, 0.0, &mut Tx::default());
            match &s.preview.as_ref().unwrap().shown {
                Shown::Failed(why) => panic!("a card instead of b.md: {why:?}"),
                Shown::Doc(d) => assert!(d.formatted(), "a.rs's lines shown in b.md's place"),
                _ => {}
            }
            if settled(&s) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(settled(&s), "b.md never came");
        // a.rs's read, however late it comes back (its lines or its read given up), changes
        // nothing: the threads above may have answered in either order.
        arrived_doc(&mut s, left, preview_text::prepare(b"fn left_behind() {}\n".to_vec(), Form::Code, None));
        arrived_doc(&mut s, left, Err(String::new()));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Doc(d) if d.formatted()));
        assert_eq!(preview_text::read_file(&dir.join("a.rs"), &AtomicU64::new(2), 1), Err(String::new()));
    }

    /// Code opens full width, Markdown and plain text at reading width. The header's button
    /// turns every text file the other way while the preview stays open, stepping included,
    /// and the next preview opens as the types say again.
    #[test]
    fn the_width_follows_the_type_until_chosen() {
        let list = ["a.rs", "b.md", "c.txt", "d.png"];
        let mut s = state_on(0, &list, "a.rs");
        assert!(open(&mut s, 0));
        let is_wide = |s: &State| wide(s.preview.as_ref().unwrap());
        assert!(is_wide(&s), "code opens wide");
        step(&mut s, 1);
        assert!(!is_wide(&s), "Markdown at reading width");
        step(&mut s, 1);
        assert!(!is_wide(&s), "plain text at reading width");
        toggle_width(&mut s);
        assert!(is_wide(&s));
        step(&mut s, -1);
        assert!(is_wide(&s), "Markdown wide too now");
        step(&mut s, -1);
        assert!(is_wide(&s));
        toggle_width(&mut s);
        assert!(!is_wide(&s), "and code narrow");
        close(&mut s, &mut Tx::default());
        s.panes[0].cursor = Some("a.rs".into());
        assert!(open(&mut s, 0));
        assert!(is_wide(&s), "closed and opened again: code wide again");
    }

    /// The text's size steps through the levels and stops at either end; 0 brings back 100%.
    #[test]
    fn the_text_size_steps_and_stops() {
        let mut s = state_on(0, &["a.rs"], "a.rs");
        assert!(open(&mut s, 0));
        let level = |s: &State| preview_text::LEVELS[s.preview.as_ref().unwrap().level];
        assert_eq!(level(&s), 100);
        zoom_text(&mut s, 1);
        assert_eq!(level(&s), 110);
        for _ in 0..20 {
            zoom_text(&mut s, 1);
        }
        assert_eq!(level(&s), 300);
        for _ in 0..20 {
            zoom_text(&mut s, -1);
        }
        assert_eq!(level(&s), 50);
        zoom_text(&mut s, 0);
        assert_eq!(level(&s), 100);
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

    /// The left pane on a folder of three SVG images and an archive, the keys in it, the
    /// decoder made as `setup` makes it.
    fn window() -> Rt {
        // One folder for every run, its files the same each time, so runs don't leave folders.
        let dir = std::env::temp_dir().join("openexplorer-preview-test");
        let _ = std::fs::create_dir_all(&dir);
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="300"><rect width="400" height="300" fill="#4a8"/></svg>"##;
        for name in ["a.svg", "b.svg", "c.svg"] {
            std::fs::write(dir.join(name), svg).unwrap();
        }
        // A text file had no preview when these tests were written: the archive stands in.
        let _ = std::fs::remove_file(dir.join("d.txt"));
        std::fs::write(dir.join("d.zip"), "d").unwrap();
        windowed(dir, "a.svg")
    }

    /// The left pane on folder `dir` here, `at` selected and the keys in it.
    fn windowed(dir: PathBuf, at: &str) -> Rt {
        let mut s = init();
        s.panes[0] = Pane::new(Location::Local(dir));
        crate::load(&mut s, 0);
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        frames(&mut rt);
        rt.update(|s, tx| {
            crate::click(s, 0, at, Mods::default());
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

    // A text file in a window.

    /// A folder here of a 300-line Rust file, a short Markdown file and an image, the cursor on
    /// the Rust file.
    fn docs_window() -> Rt {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-docs");
        let _ = std::fs::create_dir_all(&dir);
        let code: String = (1..=300).map(|n| format!("let line_{n} = {n};\n")).collect();
        std::fs::write(dir.join("long.rs"), code).unwrap();
        std::fs::write(dir.join("notes.md"), "# Notes\n\nA short note.\n").unwrap();
        std::fs::write(dir.join("a.svg"), r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"/>"##).unwrap();
        windowed(dir, "long.rs")
    }

    /// Runs the window until the text file shown is ready.
    fn doc_ready(rt: &mut Rt) {
        for _ in 0..500 {
            let mut ready = false;
            rt.update(|s, tx| {
                crate::poll(s, 0.0, tx);
                ready = doc(s).is_some();
            });
            frames(rt);
            if ready {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the text file never came");
    }

    /// Where row `key` of the text file is drawn, scrolled, if it's built.
    fn row_at(rt: &Rt, key: &str) -> Option<[f32; 4]> {
        rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)).map(|e| e.rect)
    }

    fn scroll_of(rt: &mut Rt) -> String {
        let mut key = String::new();
        rt.update(|s, _| key = preview_text::scroll_key(s.preview.as_ref().unwrap().seq));
        key
    }

    fn settle(rt: &mut Rt) {
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
    }

    /// Code shows full width on a sheet between the header and the zoom bar, which sits where
    /// Rune's does beside the counter. A press on the text keeps the preview; the wheel scrolls
    /// it over the sheet and beside it; Home and End go to its ends.
    #[test]
    fn a_text_file_shows_on_a_sheet_and_scrolls() {
        let mut rt = docs_window();
        hit(&mut rt, space());
        doc_ready(&mut rt);
        let sheet = rect(&rt, "preview-doc-sheet");
        assert_eq!(sheet, [44.0, 56.0, 1280.0 - 88.0, 800.0 - 112.0], "code full width");
        let bar = rect(&rt, "image-preview-controls");
        assert_eq!(bar[2], ZOOM_BAR_W);
        assert!((bar[0] + bar[2] / 2.0 - 640.0).abs() < 0.5 && (bar[1] + bar[3] - (800.0 - 12.0)).abs() < 0.5, "{bar:?} where Rune's is");
        let count = rect(&rt, "image-preview-count");
        assert!((count[0] + count[2] - (bar[0] - 8.0)).abs() < 0.5, "{count:?} beside {bar:?}");

        let first = row_at(&rt, "5:0").expect("the first row shows");
        click_at(&mut rt, sheet[0] + 300.0, first[1] + first[3] / 2.0);
        assert!(is_open(&mut rt), "a press on the text keeps it");

        rt.wheel(640.0, 400.0, -120.0);
        settle(&mut rt);
        let moved = row_at(&rt, "5:0").map(|r| r[1]);
        assert!(moved.is_none_or(|y| y < first[1] - 20.0), "the wheel over the sheet scrolls it: {moved:?} from {first:?}");
        let before = row_at(&rt, "5:20").map(|r| r[1]);
        rt.wheel(20.0, 200.0, -120.0);
        settle(&mut rt);
        assert_ne!(row_at(&rt, "5:20").map(|r| r[1]), before, "the wheel beside it scrolls it too");
        assert!(is_open(&mut rt));

        let scroll = scroll_of(&mut rt);
        hit(&mut rt, Key::End);
        settle(&mut rt);
        assert_eq!(rt.scroll_at_bottom(&scroll), Some(true), "End goes to the end");
        let last = row_at(&rt, "5:299").expect("the last row shows");
        assert!(last[1] + last[3] <= sheet[1] + sheet[3], "{last:?} inside {sheet:?}");
        hit(&mut rt, Key::Home);
        settle(&mut rt);
        assert_eq!(row_at(&rt, "5:0").map(|r| r[1]), Some(first[1]), "Home back to the top");
        hit(&mut rt, Key::Down);
        settle(&mut rt);
        assert!(row_at(&rt, "5:0").is_some_and(|r| r[1] < first[1]), "Down scrolls a little");
    }

    /// Ctrl and + (and + alone) make the text larger, not the window; 0 brings it back. At a
    /// larger size, End still shows the last line whole.
    #[test]
    fn the_zoom_keys_size_the_text() {
        let mut rt = docs_window();
        hit(&mut rt, space());
        doc_ready(&mut rt);
        let ctrl = Mods { ctrl: !cfg!(target_os = "macos"), cmd: cfg!(target_os = "macos"), ..Mods::default() };
        rt.key(KeyEvent { key: Key::Command('='), mods: ctrl });
        frames(&mut rt);
        let level = |rt: &mut Rt| {
            let mut l = 0;
            rt.update(|s, _| l = preview_text::LEVELS[s.preview.as_ref().unwrap().level]);
            l
        };
        assert_eq!(level(&mut rt), 110);
        for _ in 0..20 {
            hit(&mut rt, Key::Text("+".into()));
        }
        assert_eq!(level(&mut rt), 300);
        let words: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(words.iter().any(|w| w == "300%"), "{words:?}");
        let row = row_at(&rt, "12:0").expect("rows at 300%");
        assert_eq!(row[3], 60.0, "three times as tall");
        hit(&mut rt, Key::End);
        settle(&mut rt);
        let sheet = rect(&rt, "preview-doc-sheet");
        let last = row_at(&rt, "12:299").expect("the last row shows");
        assert!(last[1] + last[3] <= sheet[1] + sheet[3], "{last:?} inside {sheet:?}");
        hit(&mut rt, Key::Text("0".into()));
        assert_eq!(level(&mut rt), 100);
    }

    /// How long large text files take, for the record: on the reading thread (read, decode,
    /// rows, colours) and on the window's (the frame that first shows it, the slowest of the
    /// next ones, and End). Run in an optimised build, alone:
    /// `cargo test --release -p openexplorer -- --ignored preview::tests::text_preview_timings --nocapture`
    #[test]
    #[ignore]
    fn text_preview_timings() {
        use std::time::Instant;
        let dir = std::env::temp_dir().join("openexplorer-preview-timings");
        let _ = std::fs::create_dir_all(&dir);
        let section = "## Section\n\nA paragraph with *emphasis*, `code` and a [link](https://example.com), long enough to wrap once or twice at reading width in the preview.\n\n- one item\n- another item\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n";
        let cases: [(&str, String); 4] = [
            ("big.rs", (0..100_000).map(|n| format!("    let v{n} = f({n}) + 1; // note\n")).collect()),
            ("min.json", "{\"a\":1},".repeat((preview_text::CAP / 8) as usize)),
            ("doc.md", section.repeat(preview_text::MARKDOWN_CAP / section.len())),
            // The most rows shown: a million empty lines (a 4 MB file of them has no preview).
            ("blank.txt", "\n".repeat(preview_text::MAX_ROWS)),
        ];
        for (name, body) in &cases {
            std::fs::write(dir.join(name), body).unwrap();
        }
        for round in 0..3 {
            for (name, body) in &cases {
                let mut rt = windowed(dir.clone(), name);
                let (form, lang) = (preview_text::form(&entry(name)).unwrap(), preview_text::language(&entry(name)));
                let started = Instant::now();
                let bytes = preview_text::read_file(&dir.join(name), &AtomicU64::new(0), 0).unwrap();
                let doc = preview_text::prepare(bytes, form, lang).unwrap();
                let thread = started.elapsed();
                let rows = doc.rows();
                rt.update(|s, _| {
                    // No read of its own: the one above is the one timed.
                    s.previews.images = None;
                    assert!(open(s, 0));
                    let seq = s.preview.as_ref().unwrap().seq;
                    arrived_doc(s, seq, Ok(doc));
                });
                let started = Instant::now();
                rt.frame(1.0 / 60.0);
                let first = started.elapsed();
                let mut next = std::time::Duration::ZERO;
                for _ in 0..10 {
                    let started = Instant::now();
                    rt.frame(1.0 / 60.0);
                    next = next.max(started.elapsed());
                }
                rt.key(KeyEvent { key: Key::End, mods: Mods::default() });
                let started = Instant::now();
                rt.frame(1.0 / 60.0);
                let end = started.elapsed();
                eprintln!(
                    "round {round} {name}: {} KB, {rows} rows; thread {:.1} ms; first frame {:.1} ms, next frames at most {:.1} ms, End {:.1} ms",
                    body.len() >> 10,
                    thread.as_secs_f64() * 1e3,
                    first.as_secs_f64() * 1e3,
                    next.as_secs_f64() * 1e3,
                    end.as_secs_f64() * 1e3
                );
            }
        }
    }

    /// A folder here named `name` holding `files` (name and contents), made afresh.
    fn folder(name: &str, files: &[(String, String)]) -> PathBuf {
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, body) in files {
            std::fs::write(dir.join(file), body).unwrap();
        }
        dir
    }

    fn rust_lines(n: usize) -> String {
        (1..=n).map(|n| format!("let line_{n} = {n};\n")).collect()
    }

    /// Where the text file's first row is drawn, at the size it shows at.
    fn first_row(rt: &mut Rt) -> Option<[f32; 4]> {
        let mut level = 0;
        rt.update(|s, _| level = s.preview.as_ref().unwrap().level);
        row_at(rt, &format!("{level}:0"))
    }

    /// The keys stay with a text file's preview after a press on its buttons (the next arrow,
    /// the width button, the zoom bar's +): Down scrolls it, then Space closes it.
    #[test]
    fn the_keys_stay_after_pressing_its_buttons() {
        let dir = folder("openexplorer-preview-test-buttons", &[("long.rs".into(), rust_lines(300)), ("more.rs".into(), rust_lines(300))]);
        for button in ["image-preview-next", "image-preview-width", "image-preview-zoom-in"] {
            let mut rt = windowed(dir.clone(), "long.rs");
            hit(&mut rt, space());
            doc_ready(&mut rt);
            let (x, y) = rt.find(button).unwrap_or_else(|| panic!("{button} shows"));
            click_at(&mut rt, x, y);
            doc_ready(&mut rt);
            settle(&mut rt);
            let top = first_row(&mut rt).unwrap_or_else(|| panic!("after {button}: no first row"));
            hit(&mut rt, Key::Down);
            settle(&mut rt);
            assert!(first_row(&mut rt).is_none_or(|r| r[1] < top[1]), "after {button}: Down scrolls");
            assert!(is_open(&mut rt));
            hit(&mut rt, space());
            assert!(!is_open(&mut rt), "after {button}: Space closes");
        }
    }

    /// The wheel over a text file's preview never reaches the list behind it: not over a short
    /// file with nothing to scroll, nor at a long one's end.
    #[test]
    fn the_wheel_stays_with_the_preview() {
        let mut files: Vec<(String, String)> = (0..300).map(|n| (format!("f{n:03}.bin"), String::new())).collect();
        files.push(("a_long.rs".into(), rust_lines(300)));
        files.push(("a_short.md".into(), "# Short\n\nNothing to scroll.\n".into()));
        let dir = folder("openexplorer-preview-test-wheel", &files);
        for name in ["a_short.md", "a_long.rs"] {
            let mut rt = windowed(dir.clone(), name);
            hit(&mut rt, space());
            doc_ready(&mut rt);
            if name == "a_long.rs" {
                hit(&mut rt, Key::End);
                settle(&mut rt);
            }
            let row = crate::row_key("f010.bin");
            let before = row_at(&rt, &row).expect("the list's row shows");
            // Over the list (the left pane's runs from 237 to 603 pt): under the sheet, beside a
            // narrow one, and under the header.
            for (x, y) in [(337.0, 388.0), (280.0, 388.0), (337.0, 30.0)] {
                rt.wheel(x, y, -360.0);
                settle(&mut rt);
            }
            assert_eq!(row_at(&rt, &row), Some(before), "{name}: the list stays");
            assert!(is_open(&mut rt));
            // Closed, the same wheel scrolls the list: the test can see it move.
            hit(&mut rt, Key::Escape);
            settle(&mut rt);
            rt.wheel(337.0, 388.0, -360.0);
            settle(&mut rt);
            assert_ne!(row_at(&rt, &row), Some(before), "{name}: closed, the list scrolls");
        }
    }

    /// Text wraps at reading width, and End still shows its last line whole.
    #[test]
    fn end_reaches_the_last_wrapped_line() {
        let long: String = (1..=200).map(|n| format!("{n} {}\n", "words that wrap at reading width ".repeat(10))).collect();
        let dir = folder("openexplorer-preview-test-wrap", &[("notes.txt".into(), long)]);
        let mut rt = windowed(dir, "notes.txt");
        hit(&mut rt, space());
        doc_ready(&mut rt);
        let sheet = rect(&rt, "preview-doc-sheet");
        assert_eq!(sheet[2], 640.0, "reading width");
        let first = row_at(&rt, "5:0").expect("the first row");
        assert!(first[3] >= 60.0, "wrapped over lines: {first:?}");
        let scroll = scroll_of(&mut rt);
        hit(&mut rt, Key::End);
        for _ in 0..4 {
            settle(&mut rt);
        }
        assert_eq!(rt.scroll_at_bottom(&scroll), Some(true));
        let last = row_at(&rt, "5:199").expect("the last row shows");
        assert!(last[1] >= sheet[1] && last[1] + last[3] <= sheet[1] + sheet[3] + 0.5, "{last:?} inside {sheet:?}");
    }

    /// Markdown opens at reading width; the header's button widens it, and its words say what
    /// it does next.
    /// A click on a Markdown file's link opens it only when it's a web page's: one to an email
    /// address, a file or another file beside it opens nothing (the test window records what
    /// would open instead of opening it).
    #[test]
    fn only_a_web_link_opens() {
        let links = [("web", "https://example.com/notes"), ("mail", "mailto:someone@example.com"), ("program", "file:///C:/Windows/System32/calc.exe"), ("beside", "other.md")];
        let md: String = links.iter().map(|(name, url)| format!("[{name}]({url})\n\n")).collect();
        let dir = folder("openexplorer-preview-test-links", &[("links.md".to_string(), md)]);
        let mut rt = windowed(dir, "links.md");
        hit(&mut rt, space());
        doc_ready(&mut rt);
        let mut opened = Vec::new();
        for (name, _) in links {
            let at = rt.elements().into_iter().find(|e| !e.exiting && e.text.as_deref() == Some(name)).unwrap_or_else(|| panic!("the {name} link shows")).rect;
            click_at(&mut rt, at[0] + 4.0, at[1] + at[3] / 2.0);
            opened.extend(rt.take_url_requests().into_iter().map(|url| (name, url)));
        }
        assert_eq!(opened, [("web", "https://example.com/notes".to_string())]);
        assert!(is_open(&mut rt));
    }

    #[test]
    fn the_width_button_widens_markdown() {
        let mut rt = docs_window();
        hit(&mut rt, space());
        doc_ready(&mut rt);
        hit(&mut rt, Key::Right);
        doc_ready(&mut rt);
        let mut at = String::new();
        rt.update(|s, _| at = s.panes[0].cursor.clone().unwrap_or_default());
        assert_eq!(at, "notes.md");
        assert_eq!(rect(&rt, "preview-doc-sheet")[2], 640.0, "reading width");
        let labels = |rt: &Rt| rt.elements().into_iter().filter(|e| e.key.as_deref() == Some("image-preview-width")).filter_map(|e| e.label).collect::<Vec<_>>();
        assert_eq!(labels(&rt), ["Largura total"]);
        let (x, y) = rt.find("image-preview-width").expect("the width button");
        click_at(&mut rt, x, y);
        assert_eq!(rect(&rt, "preview-doc-sheet")[2], 1280.0 - 88.0, "full width");
        assert_eq!(labels(&rt), ["Largura de leitura"]);
        assert!(is_open(&mut rt));
    }
}
