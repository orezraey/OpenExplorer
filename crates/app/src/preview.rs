//! The quick look at an image, a text file, a PDF, a video or an audio file: Space on an image
//! in a pane shows it over the whole window, as large as it fits, with Rune's zoom bar under it;
//! on a text, code or Markdown file, it shows the file on a sheet (see [`crate::preview_text`]);
//! on a PDF, its pages (see [`crate::preview_pdf`]); on a video, the video playing; on an audio
//! file, its name, playing. Left and Right, and the arrows at the sides, step through the
//! pane's files that have a preview (only the selected ones when the cursor is in a selection of
//! several); Space and Esc close it, Enter and Abrir open the file in its program.
//!
//! An image on this computer decodes on Rune's worker straight from its path. One in a cloud or
//! on a server is read into memory on a thread first, then decodes from there. A text file is
//! read and made ready on a thread wherever it is; a PDF is read on a thread wherever it is, then
//! drawn on a thread of its own. The newest file asked for wins: a read for one left behind
//! stops, and what it brings is dropped.
//!
//! On Windows, an image on this computer Rune can't show (HEIC, camera RAW, over 8192 pixels a
//! side) shows the large thumbnail Windows makes of it instead, when Windows can make one.
//!
//! A video or an audio file plays with Rune's player (Media Foundation on Windows, AVFoundation
//! on macOS, GStreamer on Linux), with sound, as it opens: one on this computer from its path,
//! one in a cloud or on a server read into memory first, up to [`CAP`]. Closing the preview or
//! stepping away stops it.

use std::cell::Cell;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use openexplorer_i18n::{t, tr};
use rune::{Align, Cursor, El, Image, ImageCache, ImageLimits, Key, KeyEvent, MediaStream, Mods, Player, PlayerState, SurfaceFit, Tx, Waker, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, ImageZoom, Kit, Preview, Slider, Spinner, image_zoom};

use crate::layout::PICKER_PANE;
use crate::model::{Entry, Kind, Location, format_date, format_size, shown};
use crate::preview_pdf::{self, Zoom};
use crate::preview_text::{self, Doc, Form};
use crate::{Msg, State, icons, ui};

/// The most bytes read of an image in a cloud or on a server (or a file here this big), or of a
/// PDF anywhere: past it, the preview says it's too large instead. A text file's is
/// [`preview_text::CAP`].
pub const CAP: u64 = 64 << 20;

/// Width of Rune's zoom bar under the image (`image_zoom::Preview`), which it centres on its own:
/// 2 pt of padding each side, three 24 pt icon buttons (−, +, close), the level's 68 pt, a 1 pt
/// divider with 2 pt each side and four 2 pt gaps between its five parts:
/// 4 + 72 + 68 + 5 + 8 = 157. The counter sits left of it.
const ZOOM_BAR_W: f32 = 157.0;
/// Width of the video and audio control bar under the preview, which sits centred like Rune's
/// zoom bar: play/pause, elapsed time, seek slider, duration, divider, mute, volume slider,
/// divider and close. The counter sits left of it.
const MEDIA_BAR_W: f32 = 460.0;
/// From the window's top to the header, and from the bottom to the counter (Rune's zoom bar sits
/// as far up from the bottom).
pub(crate) const EDGE: f32 = 12.0;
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
        self.images = Some(images);
    }

    /// A new number for a document shown on the text sheet without a file (see
    /// [`crate::licenses`]): a read on its way for a file stops.
    pub fn number(&self) -> u64 {
        self.latest.fetch_add(1, Ordering::Relaxed) + 1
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
    /// Rune was asked for this image scaled down to [`MAX_SIDE`] (see [`BIG`]): it isn't asked
    /// twice.
    scaled: bool,
    /// A text file's read is on its way (not on the simulated drive, which reads none).
    reading: bool,
    /// Whether text files show full width, once the header's button chose; until then, as
    /// their type opens ([`Form::wide`]). For as long as the preview stays open.
    wide: Option<bool>,
    /// The text's size, an index of [`preview_text::LEVELS`], for as long as it stays open.
    level: usize,
    /// How large a PDF's pages show, for as long as it stays open.
    pdf_zoom: Zoom,
    /// Every file it steps through is an image: the arrows say image, as before text files had
    /// a preview.
    images: bool,
    /// Sound level chosen in the media bar (`0.0..=1.0`), kept while stepping through files.
    volume: f32,
    /// Whether sound was muted in the media bar, kept while stepping through files.
    muted: bool,
    /// Last playing state, quantized position (1/30 s), duration (1/10 s) and sound presence drawn.
    media_stamp: (bool, i64, Option<i64>, Option<bool>),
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
    /// A PDF, opening on its thread or open.
    Pdf(Box<preview_pdf::Doc>),
    /// A video or an audio file, opening or playing (`is_audio` tells which).
    Media(Player),
    /// No picture, and why.
    Failed(String),
}

/// Whether Space previews `e`: an image, a text file, a PDF, a video or an audio file.
fn previewable(e: &Entry) -> bool {
    e.kind() == Kind::Image || preview_text::form(e).is_some() || preview_pdf::is_pdf(e) || is_media(e)
}

/// Whether `e` is a video or an audio file.
fn is_media(e: &Entry) -> bool {
    matches!(e.kind(), Kind::Video | Kind::Audio)
}

/// The video and audio formats this system's player is tried on: others show why there's no
/// preview, and nothing is downloaded for them. On macOS, only the formats AVFoundation is known
/// to read (Rune refuses Ogg, WebM and Matroska there; AVI, Windows Media and MPEG files aren't
/// AVFoundation's either); on Windows, Media Foundation opens all but Flash video; on Linux,
/// GStreamer opens what its plugins installed do, and says so when it can't.
fn plays(e: &Entry) -> bool {
    if !is_media(e) {
        return false;
    }
    let ext = e.ext();
    let ext = ext.as_deref();
    if cfg!(target_os = "macos") {
        matches!(ext, Some("mp4" | "m4v" | "mov" | "mp3" | "m4a" | "aac" | "wav" | "flac"))
    } else if cfg!(windows) {
        ext != Some("flv")
    } else {
        true
    }
}

/// The MIME type of a video or audio file named with `ext`, which the player is handed with
/// the bytes read into memory.
fn media_mime(ext: &str) -> &'static str {
    match ext {
        "mp4" => "video/mp4",
        "m4v" => "video/x-m4v",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "wmv" => "video/x-ms-wmv",
        "flv" => "video/x-flv",
        "mpg" | "mpeg" => "video/mpeg",
        "m2ts" => "video/mp2t",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "aac" => "audio/aac",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "opus" => "audio/opus",
        "wma" => "audio/x-ms-wma",
        _ => "application/octet-stream",
    }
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

/// Rune decodes no image wider or taller than this whole (rune-image's `MAX_SIDE`): a larger one
/// it scales down to it as it decodes (see [`BIG`]).
const MAX_SIDE: usize = 8192;

/// Why an image that didn't decode has no preview, from the size its header gives: too many
/// pixels, or unreadable.
fn undecoded(size: imagesize::ImageResult<imagesize::ImageSize>) -> String {
    if too_wide(&size) { t!("preview.too_many_pixels").into() } else { t!("preview.couldnt_read_this_image").into() }
}

fn too_wide(size: &imagesize::ImageResult<imagesize::ImageSize>) -> bool {
    size.as_ref().is_ok_and(|s| s.width > MAX_SIDE || s.height > MAX_SIDE)
}

/// What Rune may read of an image too wide for it, to show it scaled down to [`MAX_SIDE`]: a JPEG
/// or a PNG of up to 1 GP, which it scales as it decodes; the formats it decodes whole first
/// (WebP, AVIF, BMP, interlaced PNG) stay within its 256 MiB, 64 MP. Only files up to [`CAP`]
/// get here. Larger still: Windows' thumbnail, or why not. Scaled, an animation shows its first
/// frame, so only an image too wide comes here.
const BIG: ImageLimits = ImageLimits::new().with_max_source_side(1 << 20).with_max_source_pixels(1 << 30);

/// Whether a read for file `seq` goes on with `bytes` read: not once a newer file was asked
/// for (or the preview closed), nor past `cap`.
fn keep_going(latest: &AtomicU64, seq: u64, bytes: u64, cap: u64) -> bool {
    latest.load(Ordering::Relaxed) == seq && bytes <= cap
}

/// Why a read stopped: over `cap`, or nothing to say when it is no longer wanted.
fn stopped(latest: &AtomicU64, seq: u64, cap: u64) -> String {
    if latest.load(Ordering::Relaxed) == seq { too_large(cap) } else { String::new() }
}

/// Space on pane `p`: the preview of the image, text file, PDF, video or audio file its cursor is
/// on. False when the cursor isn't on one, and in Procurar pasta's pane, which has no room for it.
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
        scaled: false,
        reading: false,
        wide: None,
        level: preview_text::NORMAL,
        pdf_zoom: Zoom::Open,
        images,
        volume: 1.0,
        muted: false,
        media_stamp: (false, 0, None, None),
    };
    s.preview = Some(lightbox);
    s.preview_zoom.reset();
    start(s);
    true
}

/// Asks for the file the preview is on: an image from its path on this computer, read from its
/// cloud or server elsewhere; a text file or a PDF read wherever it is; a video or an audio file
/// played. Before `setup` there's no decoder yet, nor a waker for a read's answer (a scene): it
/// waits, and `setup` asks again.
pub fn start(s: &mut State) {
    let seq = s.previews.latest.fetch_add(1, Ordering::Relaxed) + 1;
    let Some(lb) = &mut s.preview else { return };
    // The sound of the file left behind stops at once, whatever still holds its player.
    if let Shown::Media(player) = &lb.shown {
        player.pause();
    }
    lb.seq = seq;
    lb.landed = false;
    lb.reading = false;
    lb.scaled = false;
    lb.media_stamp = (false, 0, None, None);
    let e = lb.items[lb.at].clone();
    let loc = lb.loc.clone();
    if let Some(form) = preview_text::form(&e) {
        return start_text(s, e, form, loc, seq);
    }
    if preview_pdf::is_pdf(&e) {
        return start_pdf(s, e, loc, seq);
    }
    if is_media(&e) {
        return start_media(s, e, loc, seq);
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

/// Reads PDF `e` in `loc` on a thread, at most [`CAP`]: its bytes come as [`Msg::Preview`], and
/// [`arrived`] opens them. Never Windows' thumbnail.
fn start_pdf(s: &mut State, e: Entry, loc: Location, seq: u64) {
    let Some(lb) = &mut s.preview else { return };
    if e.size.is_some_and(|n| n > CAP) {
        lb.shown = Shown::Failed(too_large(CAP));
        return;
    }
    lb.shown = Shown::Loading;
    if s.previews.images.is_none() {
        return;
    }
    let (latest, doing) = (s.previews.latest.clone(), t!("preview.read_the_file"));
    match &loc {
        Location::Local(_) | Location::Found(_) => {
            let Some(path) = loc.local_path(&e) else { return };
            crate::background(s, move |emit| {
                let result = crate::catch_panic(doing, || preview_text::read_capped(&path, &latest, seq, CAP));
                emit(Msg::Preview { seq, result });
            });
        }
        Location::Drive { .. } | Location::DriveSearch(_) => {
            let Some(email) = crate::actions::item_account(&loc, &e).map(str::to_string) else { return };
            let file = crate::actions::drive_file(&e);
            let work = move |d: &openexplorer_gdrive::Drive| read_drive(d, &file, &latest, seq, CAP);
            crate::drive_task(s, &email, doing, work, move |result| Msg::Preview { seq, result });
        }
        Location::Server { server, .. } => {
            let Some(path) = crate::servers::path_of(&loc, &e) else { return };
            let (pool, server) = (s.servers.pool.clone(), (**server).clone());
            crate::background(s, move |emit| {
                let result = crate::catch_panic(doing, || read_server(&pool, &server, &path, &latest, seq, CAP));
                emit(Msg::Preview { seq, result });
            });
        }
        Location::Mock(_) | Location::Computer => return,
    }
    if let Some(lb) = &mut s.preview {
        lb.reading = true;
    }
}

/// Plays video or audio file `e` in `loc`: one here from its path, whatever its size; one in a
/// cloud or on a server once read into memory on a thread, at most [`CAP`] (its bytes come as
/// [`Msg::PreviewMedia`], and [`arrived_media`] plays them). A format the system's player
/// doesn't open, or one elsewhere over the cap, says why at once, nothing read.
fn start_media(s: &mut State, e: Entry, loc: Location, seq: u64) {
    let Some(lb) = &mut s.preview else { return };
    let here = matches!(loc, Location::Local(_) | Location::Found(_));
    lb.shown = if !plays(&e) {
        Shown::Failed(t!("preview.no_preview_for_this_format").into())
    } else if !here && e.size.is_some_and(|n| n > CAP) {
        Shown::Failed(too_large(CAP))
    } else {
        Shown::Loading
    };
    if !matches!(lb.shown, Shown::Loading) || s.previews.images.is_none() {
        return;
    }
    let Some(waker) = s.waker.clone() else { return };
    let (latest, doing, volume, muted) = (s.previews.latest.clone(), t!("preview.read_the_file"), lb.volume, lb.muted);
    match &loc {
        Location::Local(_) | Location::Found(_) => {
            let Some(path) = loc.local_path(&e) else { return };
            let player = if e.kind() == Kind::Audio { Player::audio(path) } else { Player::file(path) };
            lb.shown = Shown::Media(play(player, waker, volume, muted));
            return;
        }
        // The bytes go to the window's thread ready for the player: a copy of up to 64 MB
        // made here, not there.
        Location::Drive { .. } | Location::DriveSearch(_) => {
            let Some(email) = crate::actions::item_account(&loc, &e).map(str::to_string) else { return };
            let file = crate::actions::drive_file(&e);
            let work = move |d: &openexplorer_gdrive::Drive| read_drive(d, &file, &latest, seq, CAP).map(Arc::<[u8]>::from);
            crate::drive_task(s, &email, doing, work, move |result| Msg::PreviewMedia { seq, result });
        }
        Location::Server { server, .. } => {
            let Some(path) = crate::servers::path_of(&loc, &e) else { return };
            let (pool, server) = (s.servers.pool.clone(), (**server).clone());
            crate::background(s, move |emit| {
                let result = crate::catch_panic(doing, || read_server(&pool, &server, &path, &latest, seq, CAP).map(Arc::<[u8]>::from));
                emit(Msg::PreviewMedia { seq, result });
            });
        }
        Location::Mock(_) | Location::Computer => return,
    }
    if let Some(lb) = &mut s.preview {
        lb.reading = true;
    }
}

/// `player` started, at `volume` and `muted` (a video otherwise starts muted), telling `waker`
/// when it loads, ends or fails.
fn play(player: Player, waker: Waker, volume: f32, muted: bool) -> Player {
    player.set_volume(volume);
    player.set_muted(muted);
    player.set_waker(waker);
    player.play();
    player
}

/// What a read on a thread brought for video or audio file `seq`: its bytes, played from
/// memory, or why not. One for a file left behind is dropped.
pub fn arrived_media(s: &mut State, seq: u64, result: Result<Arc<[u8]>, String>) {
    let Some(lb) = &mut s.preview else { return };
    if lb.seq != seq {
        return;
    }
    let Some(waker) = s.waker.clone() else { return };
    lb.reading = false;
    let e = &lb.items[lb.at];
    let (volume, muted) = (lb.volume, lb.muted);
    lb.shown = match result {
        Ok(bytes) => {
            let ext = e.ext().unwrap_or_default();
            let stream = MediaStream::from_bytes(bytes, media_mime(&ext), ext);
            let player = if e.kind() == Kind::Audio { Player::audio_stream(stream) } else { Player::stream(stream) };
            Shown::Media(play(player, waker, volume, muted))
        }
        Err(why) => Shown::Failed(why),
    };
}

/// The video or audio file the preview shows.
fn player(s: &State) -> Option<&Player> {
    match &s.preview {
        Some(Lightbox { shown: Shown::Media(player), .. }) => Some(player),
        _ => None,
    }
}

/// Play, or pause: a press on the video, the audio file's card, or the bar's play button.
pub(crate) fn toggle_play(s: &mut State) {
    if let Some(player) = player(s) {
        if player.is_playing() { player.pause() } else { player.play() }
    }
}

/// To `seconds` in: to the nearest keyframe while a scrub bar is dragged, to the exact frame
/// once `done`.
pub(crate) fn seek(s: &mut State, seconds: f64, done: bool) {
    if let Some(player) = player(s) {
        if done { player.seek(seconds) } else { player.seek_fast(seconds) }
    }
}

/// Sound off, or back on at [`Lightbox::volume`].
pub(crate) fn toggle_mute(s: &mut State) {
    let Some(lb) = &mut s.preview else { return };
    lb.muted = !lb.muted;
    if !lb.muted && lb.volume <= 0.001 {
        lb.volume = 1.0;
    }
    if let Shown::Media(player) = &lb.shown {
        player.set_muted(lb.muted);
        if !lb.muted {
            player.set_volume(lb.volume);
        }
    }
}

/// Sound level from `0.0` (muted) to `1.0` (full).
pub(crate) fn set_volume(s: &mut State, volume: f32) {
    let Some(lb) = &mut s.preview else { return };
    let v = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { return };
    lb.muted = v <= 0.001;
    if !lb.muted {
        lb.volume = v;
    }
    if let Shown::Media(player) = &lb.shown {
        player.set_volume(v);
        player.set_muted(lb.muted);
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

/// The PDF the preview shows, opening or open.
pub(crate) fn pdf(s: &State) -> Option<&preview_pdf::Doc> {
    match &s.preview {
        Some(Lightbox { shown: Shown::Pdf(doc), .. }) => Some(doc),
        _ => None,
    }
}

/// PDF `seq`, while the preview shows it.
pub(crate) fn pdf_mut(s: &mut State, seq: u64) -> Option<&mut preview_pdf::Doc> {
    match &mut s.preview {
        Some(Lightbox { shown: Shown::Pdf(doc), seq: at, .. }) if *at == seq => Some(doc),
        _ => None,
    }
}

/// What PDF `seq`'s thread brought: its pages, or one drawn; or why it can't show. What comes
/// for a file left behind is dropped.
pub fn arrived_pdf(s: &mut State, seq: u64, got: preview_pdf::Got) {
    let Some(lb) = &mut s.preview else { return };
    let Some(images) = &s.previews.images else { return };
    if lb.seq != seq {
        return;
    }
    let Shown::Pdf(doc) = &mut lb.shown else { return };
    if let Err(why) = doc.arrived(got, images) {
        lb.shown = Shown::Failed(why);
    }
}

/// PDF `seq`'s pages in view are now `pages`: what they lack is asked for.
pub(crate) fn pdf_visible(s: &mut State, seq: u64, pages: std::ops::Range<usize>) {
    if let Some(lb) = &mut s.preview
        && lb.seq == seq
        && let Shown::Pdf(doc) = &mut lb.shown
    {
        doc.visible(pages, lb.pdf_zoom);
    }
}

/// The PDF's pages a step larger (`by` 1), smaller (-1), or at 100% (0).
pub(crate) fn zoom_pdf(s: &mut State, by: i32) {
    let Some(lb) = &mut s.preview else { return };
    let Shown::Pdf(doc) = &mut lb.shown else { return };
    let to = if by == 0 { Some(100) } else { preview_pdf::step(doc.percent(lb.pdf_zoom), by) };
    let Some(to) = to else { return };
    doc.zooming(lb.pdf_zoom);
    lb.pdf_zoom = Zoom::Percent(to);
}

/// For a scene: the PDF in the preview shows at `percent`, scrolled sideways to its right end.
pub(crate) fn pdf_scene_zoom(s: &mut State, percent: u32) {
    if let Some(lb) = &mut s.preview {
        lb.pdf_zoom = Zoom::Percent(percent);
    }
    preview_pdf::scroll_sideways_once(100_000.0);
}

/// The text's size a step up (`by` 1), down (-1), or back to 100% (0).
pub(crate) fn zoom_text(s: &mut State, by: i32) {
    let Some(lb) = &mut s.preview else { return };
    lb.level = preview_text::step(lb.level, by);
}

/// Whether the file the preview is on shows full width: as chosen, else as its type opens.
fn wide(lb: &Lightbox) -> bool {
    lb.wide.unwrap_or_else(|| preview_text::form(&lb.items[lb.at]).is_some_and(Form::wide))
}

/// The header's button: text files the other width, from now until the preview closes; a
/// PDF's pages as wide as there's room for, or back as they opened.
pub(crate) fn toggle_width(s: &mut State) {
    let Some(lb) = &mut s.preview else { return };
    if preview_pdf::is_pdf(&lb.items[lb.at]) {
        if let Shown::Pdf(doc) = &mut lb.shown {
            doc.zooming(lb.pdf_zoom);
        }
        lb.pdf_zoom = if lb.pdf_zoom == Zoom::Width { Zoom::Open } else { Zoom::Width };
        return;
    }
    lb.wide = Some(!wide(lb));
}

/// What a read on a thread brought for image `seq`: decoded, or why not. One for an image left
/// behind is dropped.
pub fn arrived(s: &mut State, seq: u64, result: Result<Vec<u8>, String>) {
    let Some(lb) = &mut s.preview else { return };
    if lb.seq != seq {
        return;
    }
    // A PDF's bytes: its own thread opens them and draws its pages.
    if preview_pdf::is_pdf(&lb.items[lb.at]) {
        let shown = match result {
            Ok(bytes) => Shown::Pdf(Box::new(preview_pdf::open(s, seq, bytes))),
            Err(e) => Shown::Failed(e),
        };
        if let Some(lb) = &mut s.preview {
            lb.reading = false;
            lb.shown = shown;
        }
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
            // Too many pixels to decode whole, from the header: scaled down instead.
            (Some(images), size) if too_wide(&size) => {
                lb.scaled = true;
                Shown::Image(images.load_scaled_with_limits(bytes, MAX_SIDE as f32, 1.0, BIG))
            }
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

/// Closes the preview, stopping a read still on its way and the sound of what plays, and gives
/// the keys back to its pane with the cursor's item in view.
pub fn close(s: &mut State, tx: &mut Tx) {
    let Some(lb) = s.preview.take() else { return };
    if let Shown::Media(player) = &lb.shown {
        player.pause();
    }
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

/// Ends the preview where no keys go back to a pane: the window hiding in the tray, or the app
/// ending. What plays stops at once, since the last frame drawn may still hold the video, and a
/// read on its way stops.
pub fn end(s: &mut State) {
    let Some(lb) = s.preview.take() else { return };
    if let Shown::Media(player) = &lb.shown {
        player.pause();
    }
    s.previews.latest.fetch_add(1, Ordering::Relaxed);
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

/// The keys while there's no picture to zoom: the preview's, then a text file's or a PDF's own
/// (scrolling and their size), then Esc.
fn waiting_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if key(s, ev, tx) {
        return true;
    }
    if let Some(lb) = &s.preview
        && preview_text::form(&lb.items[lb.at]).is_some()
    {
        let seq = lb.seq;
        if preview_text::key(s, ev, seq, zoom_text, tx) {
            return true;
        }
    }
    if let Some(Lightbox { shown: Shown::Pdf(doc), seq, .. }) = &s.preview
        && doc.opened()
    {
        let seq = *seq;
        if preview_text::keys(s, ev, preview_pdf::scroll_key(seq), preview_pdf::scrolled(seq), zoom_pdf, tx) {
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
        // (just read by the decoder, so this read comes from the system's cache). Too large, Rune
        // scales it down; failing that, on Windows, it shows Windows' thumbnail when there's one.
        // A thumbnail asked for first (a file over CAP, a format Rune doesn't read) isn't followed
        // by Rune reading the file.
        if image.error().is_some()
            && let Some(path) = lb.loc.local_path(&lb.items[lb.at])
        {
            let size = imagesize::size(&path);
            if !lb.scaled
                && !lb.asked_shell
                && too_wide(&size)
                && let Some(images) = &s.previews.images
            {
                lb.scaled = true;
                lb.landed = false;
                lb.shown = Shown::Image(images.file_scaled_with_limits(path, MAX_SIDE as f32, 1.0, BIG));
            } else if cfg!(windows) && !lb.asked_shell && too_wide(&size) {
                lb.shown = Shown::Shell(undecoded(size));
                lb.asked_shell = true;
                let seq = lb.seq;
                from_shell(s, path, seq);
            } else {
                lb.shown = Shown::Failed(undecoded(size));
            }
        } else if image.error().is_some() && lb.scaled {
            // Read from elsewhere: scaled down because it's too wide.
            lb.shown = Shown::Failed(t!("preview.too_many_pixels").into());
        }
    }
    // A PDF asks for what its pages lack at the zoom shown (it changed, or the window did),
    // and keeps its place through a zoom.
    if let Some(lb) = &mut s.preview
        && let Shown::Pdf(doc) = &mut lb.shown
    {
        doc.want(lb.pdf_zoom);
        doc.follow_zoom(lb.pdf_zoom, tx);
        doc.scroll_sideways(tx);
    }
    // A video or audio file the player can't open shows why, in our words (the player's are
    // English and technical). While it plays or seeks, `poll` comes back about 30 times a
    // second, as the time it has played moves on; the view is built again when the clock,
    // duration, sound availability or playing state moves.
    if let Some(lb) = &mut s.preview
        && let Shown::Media(player) = &lb.shown
    {
        if matches!(player.state(), PlayerState::Failed(_)) {
            lb.shown = Shown::Failed(t!("preview.couldnt_play").into());
            changed = true;
        } else {
            let playing = player.is_playing();
            if playing || player.is_seeking() {
                tx.wake_after(Duration::from_millis(33));
            }
            let tick_pos = (player.time().max(0.0) * 30.0).floor() as i64;
            let dur_tenths = player.duration().filter(|d| d.is_finite() && *d >= 0.0).map(|d| (d * 10.0).round() as i64);
            let stamp = (playing, tick_pos, dur_tenths, player.has_sound());
            changed |= stamp != lb.media_stamp;
            lb.media_stamp = stamp;
        }
    }
    if s.preview_zoom.gliding() {
        changed |= s.preview_zoom.poll(now, tx);
    }
    changed
}

/// Whether a headless `--settle` capture can be taken: no image is still decoding, nor Windows'
/// thumbnail or a text file on its way, a PDF's pages in view are drawn, and a video or audio
/// file has opened (a video once a frame drew it), or `tick` has shown why it can't.
pub fn settled(s: &State) -> bool {
    match &s.preview {
        Some(Lightbox { shown: Shown::Image(image), .. }) => image.is_ready(),
        Some(Lightbox { shown: Shown::Pdf(doc), pdf_zoom, .. }) => doc.settled(*pdf_zoom),
        Some(Lightbox { shown: Shown::Media(player), .. }) => !matches!(player.state(), PlayerState::Loading | PlayerState::Failed(_)),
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
            preview = preview.child(counter(k, lb, window, None, ZOOM_BAR_W));
        }
        preview
    } else if matches!(lb.shown, Shown::Doc(_)) {
        let level = format!("{}%", preview_text::LEVELS[lb.level.min(preview_text::LEVELS.len() - 1)]);
        let mut root = waiting_root(Some(preview_text::scroll_key(lb.seq)))
            .child(preview_text::sheet(s, k, doc, lb.seq, lb.level, wide(lb), window))
            .child(header(s, k, lb, e))
            .child(preview_text::zoom_bar(k, level, zoom_text, close));
        if many {
            root = root.child(counter(k, lb, window, None, ZOOM_BAR_W));
        }
        root
    } else if let Shown::Pdf(doc) = &lb.shown
        && doc.opened()
    {
        // The zoom's percent in this window, not the one the pages were last laid out in.
        preview_pdf::shown_in(window, scale);
        let level = format!("{}%", doc.percent(lb.pdf_zoom).round());
        let page = (doc.pages() >= 2).then(|| preview_pdf::page_chip(k, doc));
        let mut root = waiting_root(Some(preview_pdf::scroll_key(lb.seq)))
            .child(preview_pdf::pages(k, doc, lb.pdf_zoom, window, scale, s.waker.clone()))
            .child(header(s, k, lb, e))
            .child(preview_text::zoom_bar(k, level, zoom_pdf, close));
        if many || page.is_some() {
            root = root.child(counter(k, lb, window, page, ZOOM_BAR_W));
        }
        root
    } else if let Shown::Media(player) = &lb.shown {
        // A video draws even while it opens: it only opens once a frame draws it.
        let shown = if player.is_audio() { audio_card(k, e, player) } else { video(player) };
        let mut root = waiting_root(None).child(shown).child(header(s, k, lb, e)).child(media_bar(k, lb, player));
        if many {
            root = root.child(counter(k, lb, window, None, MEDIA_BAR_W));
        }
        root
    } else {
        let card = match &lb.shown {
            Shown::Image(image) if image.is_ready() => fallback(k, e, t!("preview.couldnt_read_this_image")),
            Shown::Loading | Shown::Shell(_) | Shown::Image(_) | Shown::Doc(_) | Shown::Pdf(_) | Shown::Media(_) => loading(k, e),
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
        .on_background_press(close)
        .focusable(true)
        .no_focus_ring()
        .on_key(waiting_key);
    match scroll {
        Some(key) => root.wheel_scrolls(key),
        None => root.on_wheel(|_: &mut State, _, _: &mut Tx| true),
    }
}

/// The file's name and facts and Abrir, on a pop-up surface centred at the top; for a text
/// file or a PDF, the button for its width before Abrir.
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
    let open = Button::new(t!("common.open")).icon(&icons::EXTERNAL_LINK).variant(ButtonVariant::Neutral).size(rune_kit::ButtonSize::Small).on_press(open_in_app).build(k).key("image-preview-open");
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
    let bar = if preview_text::form(e).is_some() || preview_pdf::is_pdf(e) {
        let wide = if preview_pdf::is_pdf(e) { lb.pdf_zoom == Zoom::Width } else { wide(lb) };
        let (glyph, label) = if wide { (&icons::FOLD_HORIZONTAL, t!("preview.reading_width")) } else { (&icons::UNFOLD_HORIZONTAL, t!("preview.full_width")) };
        bar.child(crate::rules_ui::icon_btn(k, "image-preview-width".into(), glyph, label, true, false, toggle_width).size(24.0, 24.0))
    } else {
        bar
    };
    let bar = bar.child(open);
    row().key("image-preview-top").pin(Some(EDGE), Some(EDGE), Some(EDGE), None).justify_center().child(ui::popup_surface(k, bar))
}

/// "3 of 12", left of the bottom bar of `bar_w` points and level with it (when there are
/// several files); then `page`, a PDF's page chip, when there's one.
fn counter(k: &Kit, lb: &Lightbox, window: [f32; 2], page: Option<El>, bar_w: f32) -> El {
    let right = window[0] / 2.0 + bar_w / 2.0 + 8.0;
    let mut chips = row().key("image-preview-count-row").pin(Some(0.0), None, Some(right), Some(EDGE)).justify_end().gap(8.0);
    if lb.items.len() >= 2 {
        let words = tr!("preview.position", at = lb.at + 1, total = lb.items.len());
        let chip = row()
            .key("image-preview-count")
            .h(28.0)
            .px(12.0)
            .center_y()
            .on_background_press(|_: &mut State| {})
            .child(text(words).font(k.ty.text_small.features("'tnum' 1")).color(k.c.text_muted));
        chips = chips.child(ui::popup_surface(k, chip));
    }
    chips.children(page)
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

/// `m:ss` (or `h:mm:ss` past an hour), rounded down to whole seconds.
fn format_media_time(seconds: f64) -> String {
    let total = if seconds.is_finite() { seconds.max(0.0).floor() as u64 } else { 0 };
    let hours = total / 3600;
    let mins = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 { format!("{hours}:{mins:02}:{secs:02}") } else { format!("{mins}:{secs:02}") }
}

/// What a press on the video or the audio file's card says it does: play, or pause.
fn play_label(player: &Player) -> &'static str {
    if player.is_playing() { t!("preview.pause") } else { t!("preview.play") }
}

/// The video, as large as it fits between the header and the bottom, and the arrows (where a
/// text file's sheet sits). A press on it plays or pauses.
fn video(player: &Player) -> El {
    el().key("preview-media-video")
        .pin(Some(44.0), Some(56.0), Some(44.0), Some(56.0))
        .video(player, SurfaceFit::Fit)
        .role("button")
        .label(play_label(player))
        .on_press(toggle_play)
}

/// Floating bottom bar shared by video and audio: play/pause, position scrub slider with tabular
/// timestamps, mute button, volume slider and close.
fn media_bar(k: &Kit, lb: &Lightbox, player: &Player) -> El {
    let playing = player.is_playing();
    let play_glyph = if playing { &icons::MEDIA_PAUSE } else { &icons::MEDIA_PLAY };
    let play_words = play_label(player);
    let play_btn = IconButton::new(play_glyph).variant(IconButtonVariant::Ghost).label(play_words).help(play_words).on_press(toggle_play).build(k).key("preview-media-play");

    let dur = player.duration().filter(|d| d.is_finite() && *d > 0.0);
    let pos = dur.map_or(0.0, |d| player.time().clamp(0.0, d));
    let elapsed_txt = format_media_time(pos);
    let total_txt = dur.map(format_media_time).unwrap_or_else(|| "--:--".into());
    let tnum = k.ty.text_xsmall.features("'tnum' 1");
    let elapsed = text(elapsed_txt.clone()).font(tnum).color(k.c.text_muted).px(4.0);
    let total = text(total_txt).font(tnum).color(k.c.text_muted).px(4.0);

    let scrub = Slider::new("preview-media-seek", pos as f32)
        .range(0.0..=dur.unwrap_or(1.0) as f32)
        .control_size(ControlSize::Small)
        .fill()
        .label(t!("preview.seek"))
        .hide_label()
        .value_text(elapsed_txt)
        .keyboard_step(5.0)
        .disabled(dur.is_none())
        .on_change(|s: &mut State, v, done| seek(s, f64::from(v), done))
        .build(k);
    let scrub_wrap = row().grow(1.0).min_w(80.0).center_y().child(scrub);

    let has_sound = player.has_sound().unwrap_or(true);
    let effective_vol = if !has_sound || lb.muted { 0.0 } else { lb.volume };
    let vol_glyph = if effective_vol <= 0.001 {
        &icons::VOLUME_OFF
    } else if effective_vol <= 0.5 {
        &icons::VOLUME_LOW
    } else {
        &icons::VOLUME_HIGH
    };
    let vol_label = if lb.muted { t!("preview.unmute") } else { t!("preview.mute") };
    let mute_btn = IconButton::new(vol_glyph)
        .variant(IconButtonVariant::Ghost)
        .label(vol_label)
        .help(vol_label)
        .disabled(!has_sound)
        .on_press(toggle_mute)
        .build(k)
        .key("preview-media-mute");
    let vol_slider = Slider::new("preview-media-volume", effective_vol)
        .range(0.0..=1.0)
        .control_size(ControlSize::Mini)
        .width(64.0)
        .label(t!("preview.volume"))
        .hide_label()
        .value_text(format!("{}%", (effective_vol * 100.0).round() as u32))
        .keyboard_step(0.1)
        .disabled(!has_sound)
        .on_change(|s: &mut State, v, _| set_volume(s, v))
        .build(k)
        .mr(2.0);

    let close_btn = IconButton::new(k.glyph.close).variant(IconButtonVariant::Ghost).label(rune::labels::label(rune::Label::Close)).on_press(close).build(k).key(rune_kit::image_zoom::CLOSE_KEY);

    let divider = |key: &'static str| el().key(key).size(1.0, 16.0).mx(2.0).fill(k.c.border_base);
    let bar = row()
        .key("image-preview-controls")
        .w(MEDIA_BAR_W)
        .h(28.0)
        .padding(2.0)
        .gap(2.0)
        .center_y()
        .radius(8.0)
        .fill(ui::popup_fill(k))
        .on_background_press(|_: &mut State| {})
        .child(play_btn)
        .child(elapsed)
        .child(scrub_wrap)
        .child(total)
        .child(divider("preview-media-divider-1"))
        .child(mute_btn)
        .child(vol_slider)
        .child(divider("image-preview-divider"))
        .child(close_btn);
    row().pin(Some(0.0), None, Some(0.0), Some(EDGE)).justify_center().child(k.elevate(bar, &k.elevation.floating))
}

/// Clean card for an audio file, paired with the shared bottom [`media_bar`]. A press on the card
/// plays or pauses.
fn audio_card(k: &Kit, e: &Entry, player: &Player) -> El {
    let (_, badge_fill, badge_ink) = crate::ui::tone(k, crate::ui::Tone::Orange);
    let playing = player.is_playing();
    let status = if playing { t!("preview.playing") } else { t!("preview.paused") };
    let dur = player.duration().filter(|d| d.is_finite() && *d > 0.0);
    let pill_text = if let Some(d) = dur {
        format!("{status} · {} / {}", format_media_time(player.time().clamp(0.0, d)), format_media_time(d))
    } else {
        status.to_string()
    };
    let pill = row()
        .h(22.0)
        .px(10.0)
        .center()
        .radius(11.0)
        .fill(if playing { badge_fill } else { k.c.layer_02 })
        .child(text(pill_text).font(k.ty.text_xsmall.features("'tnum' 1")).color(if playing { badge_ink } else { k.c.text_muted }));
    let badge = row().size(56.0, 56.0).center().radius(28.0).fill(badge_fill).child(icon(&icons::MUSIC, 26.0).color(badge_ink));
    let meta = facts(e, false);
    let mut card = col()
        .key("preview-media-audio")
        .w(320.0)
        .px(24.0)
        .py(24.0)
        .gap(10.0)
        .items_center()
        .role("button")
        .label(play_label(player))
        .cursor(Cursor::Pointer)
        .on_press(toggle_play)
        .child(badge)
        .child(text(shown(&e.name)).font(k.ty.text_small_medium).color(k.c.text_base).align(Align::Center).truncate().w_full().min_w(0.0));
    if !meta.is_empty() {
        card = card.child(text(meta).font(k.ty.text_xsmall).color(k.c.text_muted).align(Align::Center).truncate().w_full().min_w(0.0));
    }
    card = card.child(pill);
    col().key("preview-media-audio-area").pin(Some(EDGE), Some(56.0), Some(EDGE), Some(56.0)).center().child(ui::popup_surface(k, card))
}

/// No picture: the file, `why`, and a way to open it in its program.
fn fallback(k: &Kit, e: &Entry, why: &str) -> El {
    let small = |words: String| text(words).font(k.ty.text_xsmall).color(k.c.text_muted).align(Align::Center).wrap().w_full().min_w(0.0);
    let open = Button::new(t!("preview.open_in_default_app")).variant(ButtonVariant::Neutral).control_size(ControlSize::Regular).on_press(open_in_app).build(k).key("image-preview-open");
    let glyph = if e.kind() == Kind::Audio {
        &icons::MUSIC
    } else if e.kind() == Kind::Video {
        &icons::FILM
    } else if preview_text::form(e).is_some() || preview_pdf::is_pdf(e) {
        &icons::FILE_TEXT
    } else {
        &icons::PICTURE
    };
    let card = col()
        .key("image-preview-fallback")
        .w(340.0)
        .px(24.0)
        .pt(24.0)
        .pb(20.0)
        .items_center()
        .on_background_press(|_: &mut State| {})
        .child(icon(glyph, 32.0).color(k.c.icon_muted))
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

    /// An image with more pixels a side than Rune decodes whole goes to it to be scaled down;
    /// when that fails too, it says it's too large, not unreadable. One within the limit goes to
    /// the decoder as it is.
    #[test]
    fn too_many_pixels_says_so() {
        let mut s = state_on(0, &["big.png", "ok.png"], "big.png");
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0));
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, seq, Ok(png_head(9000, 6000)));
        assert!(matches!(s.preview.as_ref().unwrap(), Lightbox { shown: Shown::Image(_), scaled: true, .. }));
        pump(&mut s);
        let too_many: String = t!("preview.too_many_pixels").into();
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == too_many));
        // Opened again, one within the limit is decoded whole.
        start(&mut s);
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, seq, Ok(png_head(4000, 3000)));
        assert!(matches!(s.preview.as_ref().unwrap(), Lightbox { shown: Shown::Image(_), scaled: false, .. }));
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

    /// A file here with too many pixels: the decoder refuses it whole and scaled down, and the
    /// preview then says why from its header (on Windows, once Windows has no thumbnail of it
    /// either: this one is only a header).
    #[test]
    fn a_file_here_with_too_many_pixels_says_so() {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-big");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("big.png"), png_head(9000, 6000)).unwrap();
        let mut s = opened_here(dir, "big.png");
        pump(&mut s);
        let too_many: String = t!("preview.too_many_pixels").into();
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == too_many));
        let lb = s.preview.as_ref().unwrap();
        assert!(lb.scaled, "Rune was asked to scale it down first");
        assert_eq!(lb.asked_shell, cfg!(windows));
    }

    /// A real 9000×6000 PNG, red on top and blue below: more pixels a side than Rune decodes whole.
    fn huge_png() -> Vec<u8> {
        let picture = image::RgbImage::from_fn(9000, 6000, |_, y| image::Rgb(if y < 3000 { [255, 0, 0] } else { [0, 0, 255] }));
        let mut png = Vec::new();
        picture.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        png
    }

    /// The preview shows [`huge_png`] scaled down by Rune to [`MAX_SIDE`] its long side, 3:2 as
    /// the file, upright and in its colours, without asking Windows.
    fn shows_huge_png_scaled(s: &State) {
        let Some(Lightbox { shown: Shown::Image(image), scaled: true, asked_shell: false, .. }) = &s.preview else { panic!("not scaled down by Rune") };
        assert!(image.error().is_none(), "{:?}", image.error());
        let (w, h, rgba) = image.to_rgba().expect("decoded");
        assert_eq!(w, MAX_SIDE as u32, "the long side, as wide as Rune draws");
        assert!(h.abs_diff(w * 2 / 3) <= 1, "3:2 as the file: {w}×{h}");
        let at = |x: u32, y: u32| &rgba[((y * w + x) * 4) as usize..][..4];
        assert_eq!(at(w / 2, h / 8), [255, 0, 0, 255], "red on top");
        assert_eq!(at(w / 2, h * 7 / 8), [0, 0, 255, 255], "blue below");
    }

    /// A GIF of two frames, 1×1 px: black, then white.
    fn two_frame_gif() -> Vec<u8> {
        let mut gif = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff".to_vec();
        gif.extend(b"\x21\xff\x0bNETSCAPE2.0\x03\x01\0\0\0");
        for pixel in [0x44, 0x4c] {
            gif.extend(b"\x21\xf9\x04\0\x0a\0\0\0\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02");
            gif.extend([pixel, 0x01, 0x00]);
        }
        gif.push(0x3b);
        gif
    }

    /// A small animation here or read from elsewhere decodes as it is, every frame: it isn't
    /// scaled down, which keeps only the first.
    #[test]
    fn a_small_animation_stays_animated() {
        let shows_animated = |s: &State| {
            let Some(Lightbox { shown: Shown::Image(image), scaled: false, .. }) = &s.preview else { panic!("not decoded as it is") };
            assert!(image.error().is_none(), "{:?}", image.error());
            assert!(image.is_animated(), "both frames");
        };
        let mut s = state_on(0, &["a.gif"], "a.gif");
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0));
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, seq, Ok(two_frame_gif()));
        pump(&mut s);
        shows_animated(&s);

        let dir = std::env::temp_dir().join("openexplorer-preview-test-gif");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("a.gif"), two_frame_gif()).unwrap();
        let mut s = opened_here(dir, "a.gif");
        pump(&mut s);
        shows_animated(&s);
    }

    /// A 9000×6000 PNG here shows, scaled down.
    #[test]
    fn a_huge_png_here_shows_scaled_down() {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-huge");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("huge.png"), huge_png()).unwrap();
        let mut s = opened_here(dir, "huge.png");
        pump(&mut s);
        shows_huge_png_scaled(&s);
    }

    /// A file here that Windows' thumbnail was asked for first (over CAP, or a format Rune doesn't
    /// read): a thumbnail Rune refuses says why, and Rune doesn't read the file after it.
    #[test]
    fn a_refused_thumbnail_isnt_followed_by_reading_the_file() {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-refused-thumbnail");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("huge.png"), huge_png()).unwrap();
        let mut s = opened_here(dir, "huge.png");
        let images = s.previews.images.as_ref().unwrap();
        let lb = s.preview.as_mut().unwrap();
        lb.asked_shell = true;
        lb.landed = false;
        lb.shown = Shown::Image(images.load(b"not an image".to_vec()));
        pump(&mut s);
        let too_many: String = t!("preview.too_many_pixels").into();
        let lb = s.preview.as_ref().unwrap();
        assert!(!lb.scaled, "Rune read the file after the thumbnail");
        assert!(matches!(&lb.shown, Shown::Failed(why) if *why == too_many));
    }

    /// A 9000×6000 PNG read from a cloud or a server shows, scaled down.
    #[test]
    fn a_huge_png_from_elsewhere_shows_scaled_down() {
        let mut s = state_on(0, &["huge.png"], "huge.png");
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0));
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, seq, Ok(huge_png()));
        pump(&mut s);
        shows_huge_png_scaled(&s);
    }

    /// Windows' thumbnail of a huge PNG, what shows when Rune can't scale an image down: upright
    /// and in its colours, at most [`SHELL_SIDE`] a side.
    #[cfg(windows)]
    #[test]
    fn windows_thumbnail_of_a_huge_png_is_upright() {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-shell");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("huge.png");
        std::fs::write(&path, huge_png()).unwrap();
        let started = std::time::Instant::now();
        let (w, h, rgba) = shell_thumbnail(&path, || true).expect("Windows has a thumbnail of a PNG");
        eprintln!("Windows' thumbnail of 9000×6000: {w}×{h} in {:?}", started.elapsed());
        assert_eq!(w.max(h), 3840, "the long side asked for");
        assert_eq!(w * 2, h * 3, "3:2 as the file");
        let at = |x: u32, y: u32| &rgba[((y * w + x) * 4) as usize..][..4];
        assert_eq!(at(w / 2, h / 8), [255, 0, 0, 255], "red on top");
        assert_eq!(at(w / 2, h * 7 / 8), [0, 0, 255, 255], "blue below");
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
        windowed_at(dir, at, 1.0)
    }

    /// [`windowed`], in a window drawn at `scale` pixels a point.
    fn windowed_at(dir: PathBuf, at: &str, scale: f32) -> Rt {
        let mut s = init();
        s.panes[0] = Pane::new(Location::Local(dir));
        crate::load(&mut s, 0);
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, scale));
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

    // PDFs.

    /// The test PDF: three pages (A4, US Letter, A4 turned), each with a black shape.
    const THREE_PAGES: &[u8] = include_bytes!("../tests/data/3-pages.pdf");

    /// Space opens the preview on a PDF, not on a Google document named as one.
    #[test]
    fn space_opens_on_a_pdf() {
        let mut s = state_on(0, &["a.pdf", "Fotos", "b.zip"], "a.pdf");
        assert!(press(&mut s, 0, space()));
        assert_eq!(s.preview.as_ref().map(|lb| lb.items.len()), Some(1));
        let google = Entry { mime: Some("application/vnd.google-apps.form".into()), ..entry("Form.pdf") };
        assert!(!previewable(&google));
    }

    /// Runs `poll` until the PDF shown opened, or has no preview.
    fn pump_pdf(s: &mut State) {
        for _ in 0..3000 {
            crate::poll(s, 0.0, &mut Tx::default());
            match &s.preview.as_ref().unwrap().shown {
                Shown::Failed(_) => return,
                Shown::Pdf(doc) if doc.opened() => return,
                _ => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
        panic!("the PDF never came");
    }

    /// A folder here of the test PDF, the same cut short, one that needs a password and one
    /// over the cap (only its size: it's never read).
    fn pdf_folder() -> PathBuf {
        let locked = include_bytes!("../tests/data/3-pages-password.pdf").to_vec();
        let files = [("a.pdf", THREE_PAGES.to_vec()), ("damaged.pdf", THREE_PAGES[..300].to_vec()), ("locked.pdf", locked)];
        let dir = std::env::temp_dir().join("openexplorer-preview-test-pdf");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, bytes) in files {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        let big = std::fs::File::create(dir.join("big.pdf")).unwrap();
        big.set_len(CAP + 1).unwrap();
        dir
    }

    /// A PDF here is read and opened on threads, never sent to Windows' thumbnail: three
    /// pages, and the pages in view and one past them drawn once the window says which are in
    /// view. A capture waits for them.
    #[test]
    fn a_pdf_here_opens_and_draws_its_pages_in_view() {
        let mut s = opened_here(pdf_folder(), "a.pdf");
        assert!(!settled(&s), "a capture waits for the read");
        pump_pdf(&mut s);
        let lb = s.preview.as_ref().unwrap();
        assert!(!lb.asked_shell);
        let Shown::Pdf(doc) = &lb.shown else { panic!("a.pdf isn't shown") };
        assert_eq!(doc.pages(), 3);
        assert!(!settled(&s), "no page is drawn before the window lays them out");
        let seq = lb.seq;
        pdf_visible(&mut s, seq, 0..1);
        for _ in 0..3000 {
            crate::poll(&mut s, 0.0, &mut Tx::default());
            if settled(&s) && pdf(&s).unwrap().drawn(1).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(settled(&s), "page 1 never drawn");
        let doc = pdf(&s).unwrap();
        // As it opens, the widest page (the A4 turned, 842 points) shows 720 points wide; so the
        // A4 upright shows 595/842 of that, at 100% scale.
        let (w, h) = doc.drawn(0).unwrap();
        assert!((507..=509).contains(&w) && (718..=720).contains(&h), "{w}×{h}");
        assert!(doc.drawn(1).is_some(), "the page after the view, drawn ahead");
        assert!(doc.drawn(2).is_none(), "not the one after it");
    }

    /// A damaged PDF says it couldn't be read; one that needs a password says so; one over the
    /// cap that it's too large, without reading it.
    #[test]
    fn a_pdf_without_a_preview_says_why() {
        let dir = pdf_folder();
        for (name, why) in [("damaged.pdf", t!("preview.couldnt_read_this_pdf")), ("locked.pdf", t!("preview.this_pdf_needs_a_password"))] {
            let mut s = opened_here(dir.clone(), name);
            pump_pdf(&mut s);
            assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(w) if w == why), "{name}");
        }
        let s = opened_here(dir, "big.pdf");
        let lb = s.preview.as_ref().unwrap();
        assert!(matches!(&lb.shown, Shown::Failed(why) if *why == too_large(CAP)), "said at once");
        assert!(!lb.reading && !lb.asked_shell);
    }

    /// What comes for a PDF left behind is dropped: its bytes, and its thread's pages.
    #[test]
    fn a_pdf_left_behind_is_dropped() {
        let mut s = state_on(0, &["a.pdf", "b.pdf"], "a.pdf");
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0));
        let old = s.preview.as_ref().unwrap().seq;
        step(&mut s, 1);
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, old, Ok(THREE_PAGES.to_vec()));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Loading), "a.pdf's bytes, late, show nothing");
        arrived(&mut s, seq, Ok(THREE_PAGES.to_vec()));
        pump_pdf(&mut s);
        assert_eq!(pdf(&s).map(preview_pdf::Doc::pages), Some(3));
        // A page of the PDF left behind, however late, changes nothing.
        let page = preview_pdf::Got::Page { page: 0, scale: 1.0, w: 1, h: 1, rgba: Arc::from(vec![0u8; 4]) };
        arrived_pdf(&mut s, old, page);
        assert_eq!(pdf(&s).unwrap().drawn(0), None);
        arrived_pdf(&mut s, old, preview_pdf::Got::Opened(Err("old".into())));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Pdf(_)));
    }

    /// The left pane on a folder of the 12-page manual and the test PDF, the manual in the
    /// preview, opened and its pages in view drawn.
    fn pdf_window(name: &str) -> Rt {
        let dir = folder(&format!("openexplorer-preview-test-pdf-{name}"), &[]);
        std::fs::write(dir.join("a.pdf"), THREE_PAGES).unwrap();
        std::fs::write(dir.join("manual.pdf"), include_bytes!("../tests/data/manual.pdf")).unwrap();
        let mut rt = windowed(dir, "manual.pdf");
        hit(&mut rt, space());
        pdf_settled(&mut rt);
        rt
    }

    /// Runs the window until the PDF shown has its pages in view drawn.
    fn pdf_settled(rt: &mut Rt) {
        for _ in 0..1000 {
            let mut done = false;
            rt.update(|s, tx| {
                crate::poll(s, 0.0, tx);
                done = settled(s) && pdf(s).is_some_and(preview_pdf::Doc::opened);
            });
            frames(rt);
            if done {
                settle(rt);
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the PDF's pages never came");
    }

    /// Key `k`, then `poll` as the app runs it after a handler (the test window has none).
    fn hit_polled(rt: &mut Rt, k: Key) {
        hit(rt, k);
        rt.update(|s, tx| {
            crate::poll(s, 0.0, tx);
        });
        frames(rt);
    }

    fn pdf_of(rt: &mut Rt, f: impl FnOnce(&preview_pdf::Doc, Zoom) -> String) -> String {
        let mut out = String::new();
        rt.update(|s, _| out = f(pdf(s).unwrap(), s.preview.as_ref().unwrap().pdf_zoom));
        out
    }

    /// An A4 manual opens at 91%, its pages 720 points wide, centred under the header, its
    /// scroll bar 4 points right of them; the chips read "2 de 2" and "Página 1 de 12", and the
    /// zoom bar "91%".
    #[test]
    fn a_pdf_shows_its_pages_centred_at_91_percent() {
        let mut rt = pdf_window("centred");
        let page = rect(&rt, "pdf-page-0");
        assert_eq!(page[..3], [280.0, 56.0, 720.0]);
        let words: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(words.iter().any(|w| w == "91%"), "{words:?}");
        assert!(words.iter().any(|w| w == "2 de 2"), "{words:?}");
        assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), "Página 1 de 12");
        let bar = rect(&rt, "preview-pdf-page");
        let count = rect(&rt, "image-preview-count");
        let zoom = rect(&rt, "image-preview-controls");
        assert!((count[0] + count[2] + 8.0 - bar[0]).abs() < 0.5 && (bar[0] + bar[2] + 8.0 - zoom[0]).abs() < 0.5, "{count:?} {bar:?} {zoom:?}");
        let area = rect(&rt, "preview-pdf");
        assert!((area[0] + area[2] - (280.0 + 720.0 + 4.0 + crate::scrollbars::GUTTER)).abs() < 0.5, "the bar right of the pages: {area:?}");
    }

    /// Page Down and End scroll the pages and the chip follows; + zooms a step from 91% to 100%
    /// and keeps the same page in view; 0 is 100% too; the header's button fits the pages to
    /// the width, and − afterwards takes it back off.
    #[test]
    fn a_pdf_scrolls_and_zooms() {
        let mut rt = pdf_window("zooms");
        for _ in 0..4 {
            hit(&mut rt, Key::PageDown);
            settle(&mut rt);
        }
        let at = pdf_of(&mut rt, |d, _| d.at().to_string());
        assert_ne!(at, "0", "Page Down moved on");
        assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), format!("Página {} de 12", at.parse::<usize>().unwrap() + 1));
        hit_polled(&mut rt, Key::Text("+".into()));
        pdf_settled(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, z| format!("{z:?} {}", d.percent(z).round())), "Percent(100) 100");
        assert_eq!(pdf_of(&mut rt, |d, _| d.at().to_string()), at, "the same page in view");
        assert_eq!(rect(&rt, &format!("pdf-page-{at}"))[2].round(), 793.0, "595 PDF points at 100%: 793 points wide");
        hit_polled(&mut rt, Key::Text("-".into()));
        hit_polled(&mut rt, Key::Text("-".into()));
        assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "80");
        hit_polled(&mut rt, Key::Text("0".into()));
        assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "100");

        let (x, y) = rt.find("image-preview-width").expect("the width button");
        click_at(&mut rt, x, y);
        rt.update(|s, tx| {
            crate::poll(s, 0.0, tx);
        });
        pdf_settled(&mut rt);
        assert_eq!(pdf_of(&mut rt, |_, z| format!("{z:?}")), "Width");
        assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "148");
        assert!(is_open(&mut rt));
        hit_polled(&mut rt, Key::Text("-".into()));
        assert_eq!(pdf_of(&mut rt, |_, z| format!("{z:?}")), "Percent(125)", "− takes it off the width");

        hit(&mut rt, Key::End);
        pdf_settled(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), "Página 12 de 12");
        hit(&mut rt, Key::Home);
        pdf_settled(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), "Página 1 de 12");
        // Left and Right still step through the files.
        hit(&mut rt, Key::Left);
        let mut at = String::new();
        rt.update(|s, _| at = s.panes[0].cursor.clone().unwrap_or_default());
        assert_eq!(at, "a.pdf");
    }

    /// A press on a page or on the scroll bar's strip keeps the preview open; the wheel over a
    /// page scrolls the pages, never the list behind; a press beside the pages closes it.
    #[test]
    fn a_pdf_keeps_presses_and_the_wheel() {
        let mut rt = pdf_window("presses");
        let page = rect(&rt, "pdf-page-0");
        click_at(&mut rt, page[0] + page[2] / 2.0, page[1] + 300.0);
        assert!(is_open(&mut rt), "a press on a page keeps it");
        let area = rect(&rt, "preview-pdf");
        click_at(&mut rt, area[0] + area[2] - 8.0, area[1] + area[3] / 2.0);
        assert!(is_open(&mut rt), "a press on the bar's strip keeps it");
        click_at(&mut rt, page[0] + page[2] + 6.0, page[1] + 300.0);
        assert!(is_open(&mut rt), "a press between the page and its bar keeps it");
        let row = crate::row_key("a.pdf");
        let before = row_at(&rt, &row);
        for _ in 0..6 {
            rt.wheel(640.0, 400.0, -360.0);
            settle(&mut rt);
        }
        assert_ne!(pdf_of(&mut rt, |d, _| d.page_said()), "Página 1 de 12", "the wheel scrolls the pages");
        assert_eq!(row_at(&rt, &row), before, "the list stays");
        click_at(&mut rt, 120.0, 400.0);
        assert!(!is_open(&mut rt), "a press beside the pages closes it");
    }

    /// This process's memory in MB, working set and private, as Windows counts it (none elsewhere).
    fn memory_mb() -> (f64, f64) {
        let ask = format!("$p = Get-Process -Id {}; \"$($p.WorkingSet64) $($p.PrivateMemorySize64)\"", std::process::id());
        let out = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &ask]).output().ok();
        let words = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        let mut n = words.split(' ').map(|w| w.parse::<f64>().unwrap_or(0.0) / 1_048_576.0);
        (n.next().unwrap_or(0.0), n.next().unwrap_or(0.0))
    }

    /// How a long PDF does, for the record: the time to open it and to show its first pages,
    /// what a Page Down costs the window's thread and how long its new pages take to come, and
    /// the memory before and after paging through it all. Run in an optimised build, alone, the
    /// PDF's path in `OPENEXPLORER_PDF`:
    /// `cargo test --release -p openexplorer -- --ignored preview::tests::pdf_preview_timings --nocapture`
    #[test]
    #[ignore]
    fn pdf_preview_timings() {
        use std::time::{Duration, Instant};
        let Ok(path) = std::env::var("OPENEXPLORER_PDF") else { panic!("OPENEXPLORER_PDF names no PDF") };
        let path = PathBuf::from(path);
        let dir = folder("openexplorer-preview-pdf-timings", &[]);
        std::fs::copy(&path, dir.join("long.pdf")).unwrap();
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        for round in 0..3 {
            let mut rt = windowed(dir.clone(), "long.pdf");
            let before = memory_mb();
            let started = Instant::now();
            rt.key(KeyEvent { key: space(), mods: Mods::default() });
            let (mut opened, mut shown) = (None, None);
            while shown.is_none() && started.elapsed() < Duration::from_secs(60) {
                let (mut open, mut done) = (false, false);
                rt.update(|s, tx| {
                    crate::poll(s, 0.0, tx);
                    open = pdf(s).is_some_and(preview_pdf::Doc::opened);
                    done = open && settled(s);
                });
                rt.frame(1.0 / 60.0);
                if open && opened.is_none() {
                    opened = Some(started.elapsed());
                }
                if done {
                    shown = Some(started.elapsed());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let (opened, shown) = (opened.expect("opened"), shown.expect("first pages shown"));
            let pages = pdf_of(&mut rt, |d, _| d.pages().to_string());
            let last = format!("Página {pages} de {pages}");
            // Page Down to the end: the frame each one takes, and the time until its pages are
            // drawn and ready.
            let (mut frames, mut waits, mut steps, mut along) = (Vec::new(), Vec::new(), 0, Vec::new());
            while pdf_of(&mut rt, |d, _| d.page_said()) != last && steps < 2000 {
                rt.key(KeyEvent { key: Key::PageDown, mods: Mods::default() });
                let at = Instant::now();
                rt.frame(1.0 / 60.0);
                frames.push(ms(at.elapsed()));
                loop {
                    let mut done = false;
                    rt.update(|s, tx| {
                        crate::poll(s, 0.0, tx);
                        done = settled(s);
                    });
                    rt.frame(1.0 / 60.0);
                    if done || at.elapsed() > Duration::from_secs(10) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                waits.push(ms(at.elapsed()));
                steps += 1;
                if steps % 100 == 0 {
                    along.push(format!("{steps}: {:.0}", memory_mb().1));
                }
            }
            let after = memory_mb();
            let stats = |v: &mut Vec<f64>| {
                v.sort_by(f64::total_cmp);
                (v[v.len() / 2], v[v.len() * 95 / 100], v[v.len() - 1])
            };
            let (f50, f95, fmax) = stats(&mut frames);
            let (w50, w95, wmax) = stats(&mut waits);
            eprintln!(
                "round {round}: {pages} pages; opened {:.0} ms, first pages shown {:.0} ms; {steps} Page Downs: frame p50 {f50:.1} p95 {f95:.1} max {fmax:.1} ms, pages ready p50 {w50:.0} p95 {w95:.0} max {wmax:.0} ms; memory before {:.0}/{:.0} MB (working set/private), after {:.0}/{:.0} MB; private MB along the way {along:?}",
                ms(opened),
                ms(shown),
                before.0,
                before.1,
                after.0,
                after.1
            );
        }
    }

    /// The memory of the worst case, for the record: a long PDF at the top zoom (300%) on a
    /// screen at 200%, paged through 20 Page Downs. Private memory after opening, after
    /// zooming, at the most along the way and at the end. Run in an optimised build, alone, the
    /// PDF's path in `OPENEXPLORER_PDF`:
    /// `cargo test --release -p openexplorer -- --ignored --exact preview::tests::pdf_top_zoom_memory --nocapture`
    #[test]
    #[ignore]
    fn pdf_top_zoom_memory() {
        use std::time::{Duration, Instant};
        let Ok(path) = std::env::var("OPENEXPLORER_PDF") else { panic!("OPENEXPLORER_PDF names no PDF") };
        let dir = folder("openexplorer-preview-pdf-memory", &[]);
        std::fs::copy(PathBuf::from(path), dir.join("long.pdf")).unwrap();
        let wait = |rt: &mut Rt| {
            let at = Instant::now();
            loop {
                let mut done = false;
                rt.update(|s, tx| {
                    crate::poll(s, 0.0, tx);
                    done = settled(s) && pdf(s).is_some_and(preview_pdf::Doc::opened);
                });
                rt.frame(1.0 / 60.0);
                if done || at.elapsed() > Duration::from_secs(30) {
                    return at.elapsed();
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let mut rt = windowed_at(dir, "long.pdf", 2.0);
        let before = memory_mb().1;
        hit(&mut rt, space());
        wait(&mut rt);
        let opened = memory_mb().1;
        for _ in 0..12 {
            hit_polled(&mut rt, Key::Text("+".into()));
        }
        let zoom = wait(&mut rt);
        let zoomed = memory_mb().1;
        let percent = pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round()));
        let drawn = pdf_of(&mut rt, |d, _| format!("{:?}", d.drawn(0)));
        let (mut most, mut slowest) = (zoomed, Duration::ZERO);
        for _ in 0..20 {
            hit(&mut rt, Key::PageDown);
            slowest = slowest.max(wait(&mut rt));
            most = most.max(memory_mb().1);
        }
        let end = memory_mb().1;
        eprintln!("{percent}% at scale 2, page 1 drawn {drawn} (in {:.0} ms); private MB: before {before:.0}, opened {opened:.0}, zoomed {zoomed:.0}, most over 20 Page Downs {most:.0}, end {end:.0}; slowest Page Down until drawn {:.0} ms", zoom.as_secs_f64() * 1e3, slowest.as_secs_f64() * 1e3);
    }

    /// Zoomed wider than the window, the pages scroll sideways too, and no page is drawn over
    /// Rune's 8192 pixels a side.
    #[test]
    fn a_pdf_zoomed_past_the_window_scrolls_sideways() {
        let mut rt = pdf_window("sideways");
        for _ in 0..12 {
            hit_polled(&mut rt, Key::Text("+".into()));
        }
        pdf_settled(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "300");
        let area = rect(&rt, "preview-pdf");
        assert!(area[0] >= 44.0 - 8.0 && area[0] + area[2] <= 1280.0 - 44.0 + 0.5, "{area:?}");
        let page = rect(&rt, "pdf-page-0");
        assert!(page[2] > area[2], "wider than the view: {page:?}");
        // The pages' view starts at the arrows' room, and its bars sit 4 points off it, right
        // and below.
        let mut seq = 0;
        rt.update(|s, _| seq = s.preview.as_ref().unwrap().seq);
        let view = rect(&rt, &preview_pdf::scroll_key(seq));
        let gutter = crate::scrollbars::GUTTER;
        assert_eq!(view, [44.0, 56.0, 1280.0 - 88.0 - 4.0 - gutter, 800.0 - 112.0 - 4.0 - gutter]);
        assert_eq!(area, [44.0, 56.0, 1280.0 - 88.0, 800.0 - 112.0]);
        // A4 at 300%: 2381 × 3368 points, as many pixels.
        let drawn = pdf_of(&mut rt, |d, _| format!("{:?}", d.drawn(0)));
        assert!(["Some((2380, 3368))", "Some((2381, 3368))"].contains(&drawn.as_str()), "{drawn}");
    }

    /// The preview on the 40-page PDF whose first page is A4 turned and the rest A4 upright,
    /// opened and its pages in view drawn.
    fn mixed_window(name: &str) -> Rt {
        let dir = folder(&format!("openexplorer-preview-test-pdf-{name}"), &[]);
        std::fs::write(dir.join("mixed.pdf"), include_bytes!("../tests/data/mixed-sizes.pdf")).unwrap();
        let mut rt = windowed(dir, "mixed.pdf");
        hit(&mut rt, space());
        pdf_settled(&mut rt);
        rt
    }

    /// The pages showing in the PDF's view as the window laid them out: each page and how many
    /// points of it show, from the top down.
    fn pages_in_view(rt: &mut Rt) -> Vec<(usize, f32)> {
        let mut seq = 0;
        rt.update(|s, _| seq = s.preview.as_ref().unwrap().seq);
        let view = rect(rt, &preview_pdf::scroll_key(seq));
        // The pages' rects are in the view's content, before its scroll.
        let y = preview_pdf::scrolled(seq);
        let mut shown: Vec<(usize, f32)> = rt
            .elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .filter_map(|e| {
                let i = e.key.as_deref()?.strip_prefix("pdf-page-")?.parse().ok()?;
                let r = [e.target[0], e.target[1] - y, e.target[2], e.target[3]];
                let shown = (r[1] + r[3]).min(view[1] + view[3]) - r[1].max(view[1]);
                (shown > 0.5).then_some((i, shown))
            })
            .collect();
        shown.sort_by_key(|&(i, _)| i);
        shown
    }

    /// The page most of the view shows, from 1, as the window laid them out.
    fn most_shown(rt: &mut Rt) -> usize {
        let shown = pages_in_view(rt);
        let most = shown.iter().fold((0, 0.0), |best, &(i, h)| if h > best.1 + 0.5 { (i, h) } else { best });
        most.0 + 1
    }

    /// The page at the view's top, from 1, and how far down it the view starts (0 to 1).
    fn page_at_top(rt: &mut Rt) -> (usize, f32) {
        let mut seq = 0;
        rt.update(|s, _| seq = s.preview.as_ref().unwrap().seq);
        let top = rect(rt, &preview_pdf::scroll_key(seq))[1];
        let i = pages_in_view(rt)[0].0;
        let page = rect(rt, &format!("pdf-page-{i}"));
        (i + 1, (top + preview_pdf::scrolled(seq) - page[1]).max(0.0) / page[3])
    }

    /// Pages of mixed sizes: after End, the chip names the page the view shows most of, not one
    /// a guess at the pages' heights would put there.
    #[test]
    fn a_pdf_of_mixed_pages_names_the_page_in_view_at_its_end() {
        let mut rt = mixed_window("mixed-end");
        hit(&mut rt, Key::End);
        pdf_settled(&mut rt);
        let shown = pages_in_view(&mut rt);
        assert!(shown.iter().any(|&(i, _)| i == 39), "the last page shows: {shown:?}");
        let most = most_shown(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), format!("Página {most} de 40"), "{shown:?}");
    }

    /// A page in view not drawn yet shows a spinner amid the part of it the view can show; drawn,
    /// it shows none.
    #[test]
    fn a_page_not_drawn_yet_shows_a_spinner() {
        let mut rt = mixed_window("mixed-spinner");
        let spinners = |rt: &Rt| rt.elements().into_iter().filter(|e| !e.exiting && e.role == "progressbar" && e.path.contains("pdf-page-39")).map(|e| e.target).collect::<Vec<_>>();
        assert!(spinners(&rt).is_empty(), "the last page isn't laid out yet");
        // End, and the window not told yet that the page came.
        hit(&mut rt, Key::End);
        let spinner = spinners(&rt);
        assert_eq!(spinner.len(), 1, "{spinner:?}");
        let page = rect(&rt, "pdf-page-39");
        let tall = page[3].min(800.0 - 112.0);
        assert!((spinner[0][1] + spinner[0][3] / 2.0 - (page[1] + tall / 2.0)).abs() < 1.0, "amid the part in view: {spinner:?} {page:?}");
        pdf_settled(&mut rt);
        assert!(spinners(&rt).is_empty(), "drawn");
    }

    /// Pages of mixed sizes: from the start, with only the first pages laid out, the pages' list
    /// is as tall as all of them, so the scroll bar's thumb is already its right size.
    #[test]
    fn a_pdf_of_mixed_pages_is_as_tall_as_its_pages_from_the_start() {
        let mut rt = mixed_window("mixed-height");
        let total: f32 = pdf_of(&mut rt, |d, z| d.total_height(z).to_string()).parse().unwrap();
        let shown = pages_in_view(&mut rt);
        assert!(shown.iter().all(|&(i, _)| i < 10), "only the first pages are laid out: {shown:?}");
        let list = rect(&rt, "preview-pdf-pages");
        assert!((list[3] - total).abs() < 1.0, "the list is {} tall, the pages {total}", list[3]);
    }

    /// Fitted to the width, a window made narrower keeps the same page at the top of the view,
    /// though every page grows shorter, near the same place on it: Rune keeps the scroll's share
    /// of the way down, within 5 % of a page here (without it, the next page came up).
    #[test]
    fn a_pdf_keeps_its_place_when_the_window_narrows() {
        let mut rt = pdf_window("narrows");
        let (x, y) = rt.find("image-preview-width").expect("the width button");
        click_at(&mut rt, x, y);
        rt.update(|s, tx| {
            crate::poll(s, 0.0, tx);
        });
        pdf_settled(&mut rt);
        for _ in 0..9 {
            hit(&mut rt, Key::PageDown);
        }
        settle(&mut rt);
        pdf_settled(&mut rt);
        let (page, into) = page_at_top(&mut rt);
        assert!(page > 3 && into > 0.05, "Page Down went down into a page: page {page} {into:.3}");
        let wide = rect(&rt, &format!("pdf-page-{}", page - 1))[2];
        rt.set_viewport((1000.0, 800.0), 1.0);
        frames(&mut rt);
        pdf_settled(&mut rt);
        assert!(rect(&rt, &format!("pdf-page-{}", page - 1))[2] < wide - 100.0, "the pages narrowed with the window");
        let (now, now_into) = page_at_top(&mut rt);
        assert!(now == page && (now_into - into).abs() < 0.05, "page {page} {into:.3} at the top before, page {now} {now_into:.3} after");
    }

    /// At a set zoom, a window made shorter leaves the pages where they were: the place at the
    /// top of the view doesn't move.
    #[test]
    fn a_pdf_at_a_set_zoom_stays_put_when_the_window_shortens() {
        let mut rt = pdf_window("shortens");
        for _ in 0..9 {
            hit(&mut rt, Key::PageDown);
        }
        settle(&mut rt);
        pdf_settled(&mut rt);
        let (page, into) = page_at_top(&mut rt);
        assert!(page > 3, "Page Down went down: page {page}");
        rt.set_viewport((1280.0, 640.0), 1.0);
        frames(&mut rt);
        pdf_settled(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "91");
        let (now, now_into) = page_at_top(&mut rt);
        assert!(now == page && (now_into - into).abs() < 0.005, "page {page} {into:.3} at the top before, page {now} {now_into:.3} after");
    }

    /// Pages of mixed sizes: + keeps the page at the top of the view there, the same way down
    /// it, and the chip names the page the view shows most of.
    #[test]
    fn a_pdf_of_mixed_pages_keeps_its_place_through_a_zoom() {
        let mut rt = mixed_window("mixed-zoom");
        for _ in 0..30 {
            hit(&mut rt, Key::PageDown);
        }
        settle(&mut rt);
        pdf_settled(&mut rt);
        let (page, into) = page_at_top(&mut rt);
        assert!(page > 20, "Page Down went far down: page {page}");
        hit_polled(&mut rt, Key::Text("+".into()));
        pdf_settled(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "67", "a step up from 64%, where the turned page is 720 points wide");
        let (now, now_into) = page_at_top(&mut rt);
        assert!(now == page && (now_into - into).abs() < 0.02, "page {page} {into:.3} at the top before, page {now} {now_into:.3} after: {:?}", pages_in_view(&mut rt));
        let most = most_shown(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), format!("Página {most} de 40"));
    }

    // Video and audio. Nothing here waits for a player to open: a plain test run draws no
    // frame, and a headless audio clip opens its file the first time its state is read.

    /// A folder here named `name` of the test clip (`a.mp4`), a second of tone (`b.wav`), a
    /// picture and a text file, made afresh.
    fn media_folder(name: &str) -> PathBuf {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"/>"##;
        let dir = folder(name, &[("c.svg".into(), svg.into()), ("d.txt".into(), "notes\n".into())]);
        std::fs::write(dir.join("a.mp4"), include_bytes!("../tests/data/clip.mp4")).unwrap();
        std::fs::write(dir.join("b.wav"), crate::tone_wav(1)).unwrap();
        dir
    }

    /// A state whose left pane lists folder `dir` here, the cursor on `name`, with the decoder
    /// and the waker `setup` gives.
    fn set_up_here(dir: PathBuf, name: &str) -> State {
        let mut s = init();
        s.panes[0] = Pane::new(Location::Local(dir));
        crate::load(&mut s, 0);
        s.panes[0].cursor = Some(name.into());
        s.panes[0].selected = [name.to_string()].into();
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        s.waker = Some(Arc::new(|| {}));
        s
    }

    /// The video or audio file the preview shows: whether it's audio, or `None` when it shows
    /// something else.
    fn media(s: &State) -> Option<bool> {
        player(s).map(Player::is_audio)
    }

    /// Space opens the preview on a video and on an audio file here, playing each from its path,
    /// nothing read on a thread nor asked of Windows; the arrows reach the picture and the text
    /// file too.
    #[test]
    fn space_opens_on_a_video_and_an_audio_file() {
        let dir = media_folder("openexplorer-preview-test-media");
        for (name, audio) in [("a.mp4", false), ("b.wav", true)] {
            let mut s = set_up_here(dir.clone(), name);
            assert!(press(&mut s, 0, space()), "Space opens on {name}");
            assert_eq!(media(&s), Some(audio), "{name}");
            let lb = s.preview.as_ref().unwrap();
            assert_eq!(lb.items.len(), 4);
            assert!(!lb.reading && !lb.asked_shell && !lb.images, "{name}");
            assert!(player(&s).unwrap().is_playing(), "{name} plays as it opens");
            assert!(!player(&s).unwrap().muted(), "{name} plays with sound");
        }
        // Opened before `setup` (a scene): it waits for the waker, and `setup` plays it.
        let mut s = set_up_here(dir, "a.mp4");
        s.waker = None;
        assert!(open(&mut s, 0));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Loading));
        s.waker = Some(Arc::new(|| {}));
        start(&mut s);
        assert_eq!(media(&s), Some(false));
    }

    /// The steps go through images, videos, audio files, text files and PDFs alike, in the pane's
    /// order; the arrows then say file, not image. Each video or audio file plays in turn, and
    /// the one left behind stops.
    #[test]
    fn steps_pass_through_videos_and_audio_files() {
        let mut s = state_on(0, &["a.png", "b.mp4", "c.zip", "d.mp3", "e.txt", "f.pdf"], "a.png");
        assert!(open(&mut s, 0));
        assert!(!s.preview.as_ref().unwrap().images);
        let mut at = Vec::new();
        for _ in 0..5 {
            step(&mut s, 1);
            at.push(cursor(&s).to_string());
        }
        assert_eq!(at, ["b.mp4", "d.mp3", "e.txt", "f.pdf", "a.png"]);

        let mut s = set_up_here(media_folder("openexplorer-preview-test-media-steps"), "a.mp4");
        assert!(open(&mut s, 0));
        let video = player(&s).unwrap().clone();
        step(&mut s, 1);
        assert_eq!((cursor(&s), media(&s)), ("b.wav", Some(true)));
        assert!(!video.is_playing(), "the video left behind stopped");
        let audio = player(&s).unwrap().clone();
        step(&mut s, 1);
        assert_eq!(cursor(&s), "c.svg");
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Image(_)));
        assert!(!audio.is_playing(), "the audio file left behind stopped");
        step(&mut s, 1);
        assert_eq!(cursor(&s), "d.txt");
        assert!(s.preview.as_ref().unwrap().reading, "the text file is read");
        step(&mut s, 1);
        assert_eq!((cursor(&s), media(&s)), ("a.mp4", Some(false)));
        step(&mut s, -1);
        assert_eq!(cursor(&s), "d.txt", "and back");
    }

    /// With a video playing, the keys keep their meaning: Space closes the preview, Enter opens
    /// the file in its program (the simulated drive says it can't), Right steps to the next file;
    /// each stops the video.
    #[test]
    fn the_keys_keep_their_meaning_over_a_video() {
        let clip = media_folder("openexplorer-preview-test-media-keys").join("a.mp4");
        for k in [space(), Key::Enter, Key::Right] {
            let mut s = state_on(0, &["a.mp4", "b.wav"], "a.mp4");
            assert!(open(&mut s, 0));
            let video = Player::file(&clip);
            video.play();
            s.preview.as_mut().unwrap().shown = Shown::Media(video.clone());
            assert!(waiting_key(&mut s, &KeyEvent { key: k.clone(), mods: Mods::default() }, &mut Tx::default()), "{k:?}");
            assert!(!video.is_playing(), "{k:?} stops the video");
            match k {
                Key::Right => assert_eq!((cursor(&s), s.preview.is_some()), ("b.wav", true)),
                Key::Enter => {
                    assert!(s.preview.is_none());
                    assert_eq!(s.status, t!("actions.the_simulated_drive_is_only"), "Enter asked to open it");
                }
                _ => assert!(s.preview.is_none() && s.status.is_empty(), "Space closes it, and only that"),
            }
        }
    }

    /// The window hiding in the tray or the app ending: the preview goes, and what it played stops
    /// though the last frame drawn may still hold the video.
    #[test]
    fn ending_the_preview_stops_what_plays() {
        let clip = media_folder("openexplorer-preview-test-media-end").join("a.mp4");
        let mut s = state_on(0, &["a.mp4", "b.wav"], "a.mp4");
        assert!(open(&mut s, 0));
        let video = Player::file(&clip);
        video.play();
        s.preview.as_mut().unwrap().shown = Shown::Media(video.clone());
        let before = s.previews.latest.load(Ordering::Relaxed);
        end(&mut s);
        assert!(s.preview.is_none());
        assert!(!video.is_playing(), "the video stops");
        assert!(s.previews.latest.load(Ordering::Relaxed) > before, "a read on its way stops");
    }

    /// A video or audio file in a cloud over the cap says it's too large, nothing read; one here
    /// as large plays from its path.
    #[test]
    fn a_cloud_video_over_the_cap_isnt_read() {
        let mut s = state_on(0, &["big.mp4"], "big.mp4");
        s.panes[0].set_entries(Ok(vec![Entry { size: Some(CAP + 1), ..entry("big.mp4") }, Entry { size: Some(CAP + 1), ..entry("big.wav") }]));
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        s.waker = Some(Arc::new(|| {}));
        assert!(open(&mut s, 0));
        for name in ["big.mp4", "big.wav"] {
            let lb = s.preview.as_ref().unwrap();
            assert_eq!(cursor(&s), name);
            assert!(matches!(&lb.shown, Shown::Failed(why) if *why == too_large(CAP)), "{name}");
            assert!(!lb.reading, "{name}");
            step(&mut s, 1);
        }

        let dir = media_folder("openexplorer-preview-test-media-big");
        std::fs::File::create(dir.join("big.mp4")).unwrap().set_len(CAP + 1).unwrap();
        let mut s = set_up_here(dir, "big.mp4");
        assert!(open(&mut s, 0));
        assert_eq!(media(&s), Some(false), "here, it plays");
    }

    /// The bytes read of a video or an audio file elsewhere play from memory, the video's as a
    /// video and the audio file's as audio; what comes for a file left behind is dropped, and a
    /// read that failed says why.
    #[test]
    fn bytes_from_a_cloud_play_from_memory() {
        let clip: Arc<[u8]> = Arc::from(&include_bytes!("../tests/data/clip.mp4")[..]);
        let tone: Arc<[u8]> = Arc::from(crate::tone_wav(1));
        let mut s = state_on(0, &["a.mp4", "b.wav"], "a.mp4");
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        s.waker = Some(Arc::new(|| {}));
        assert!(open(&mut s, 0));
        let video = s.preview.as_ref().unwrap().seq;
        arrived_media(&mut s, video, Ok(clip.clone()));
        assert_eq!(media(&s), Some(false));
        assert!(player(&s).unwrap().is_playing() && !player(&s).unwrap().muted());
        step(&mut s, 1);
        let audio = s.preview.as_ref().unwrap().seq;
        arrived_media(&mut s, video, Ok(clip));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Loading), "a.mp4's bytes, late, show nothing");
        arrived_media(&mut s, audio, Ok(tone));
        assert_eq!(media(&s), Some(true));
        start(&mut s);
        let again = s.preview.as_ref().unwrap().seq;
        arrived_media(&mut s, again, Err("the server said no".into()));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if why == "the server said no"));
    }

    /// A video or audio format this system's player doesn't open says so, nothing read or played:
    /// Flash video everywhere but Linux; on macOS, WebM, Windows Media and Ogg too.
    #[test]
    fn a_format_the_player_doesnt_open_says_so() {
        let names = ["a.flv", "a.webm", "a.wma", "a.ogg"];
        let rejected: Vec<&str> = names.into_iter().filter(|n| !plays(&entry(n))).collect();
        let expected: &[&str] = if cfg!(target_os = "macos") {
            &names
        } else if cfg!(windows) {
            &["a.flv"]
        } else {
            &[]
        };
        assert_eq!(rejected, expected);
        assert!(plays(&entry("a.mp4")) && plays(&entry("a.mp3")) && !plays(&entry("a.png")) && !plays(&entry("a.zip")));
        let dir = media_folder("openexplorer-preview-test-media-formats");
        for name in rejected {
            std::fs::write(dir.join(name), "not played").unwrap();
            let mut s = set_up_here(dir.clone(), name);
            assert!(press(&mut s, 0, space()), "Space opens on {name}");
            let lb = s.preview.as_ref().unwrap();
            assert!(matches!(&lb.shown, Shown::Failed(why) if why == t!("preview.no_preview_for_this_format")), "{name}");
            assert!(!lb.reading && !lb.asked_shell, "{name}");
        }
    }

    /// A press on the video plays or pauses it and keeps the preview, and the keys stay with it:
    /// Space then closes it.
    #[test]
    fn a_press_on_the_video_keeps_the_keys() {
        let mut rt = windowed(media_folder("openexplorer-preview-test-media-press"), "a.mp4");
        rt.update(|s, _| s.waker = Some(Arc::new(|| {})));
        hit(&mut rt, space());
        let state = |rt: &mut Rt| {
            let mut out = (false, false);
            rt.update(|s, _| out = player(s).map(|p| (p.is_playing(), matches!(p.state(), PlayerState::Failed(_)))).expect("the video shows"));
            out
        };
        let (before, _) = state(&mut rt);
        let (x, y) = rt.find("preview-media-video").expect("the video shows");
        click_at(&mut rt, x, y);
        assert!(is_open(&mut rt), "a press on the video keeps it");
        let (after, failed) = state(&mut rt);
        // Elsewhere the test machine may lack the system's player (GStreamer in WSL): the clip
        // then can't open, and play or pause changes nothing.
        assert!(before != after || (failed && !cfg!(windows)), "the press plays or pauses it (failed: {failed})");
        hit(&mut rt, space());
        assert!(!is_open(&mut rt), "Space closes it");
    }

    #[test]
    fn media_time_formats_cleanly() {
        assert_eq!(format_media_time(0.0), "0:00");
        assert_eq!(format_media_time(2.9), "0:02");
        assert_eq!(format_media_time(65.0), "1:05");
        assert_eq!(format_media_time(3661.0), "1:01:01");
        assert_eq!(format_media_time(-5.0), "0:00");
        assert_eq!(format_media_time(f64::NAN), "0:00");
    }

    /// Volume and mute act on the player right away and carry across arrow steps.
    #[test]
    fn volume_and_mute_controls_and_carry_across_steps() {
        let dir = media_folder("openexplorer-preview-test-volume");
        let mut s = set_up_here(dir, "a.mp4");
        assert!(press(&mut s, 0, space()));
        let p = player(&s).unwrap();
        assert!((p.volume() - 1.0).abs() < 1e-4 && !p.muted());

        set_volume(&mut s, 0.35);
        assert!((player(&s).unwrap().volume() - 0.35).abs() < 1e-4);
        assert!(!player(&s).unwrap().muted());

        toggle_mute(&mut s);
        assert!(player(&s).unwrap().muted());

        toggle_mute(&mut s);
        assert!(!player(&s).unwrap().muted());
        assert!((player(&s).unwrap().volume() - 0.35).abs() < 1e-4);

        set_volume(&mut s, 0.0);
        assert!(player(&s).unwrap().muted(), "sliding to 0 mutes");

        toggle_mute(&mut s);
        assert!(!player(&s).unwrap().muted() && player(&s).unwrap().volume() > 0.0, "unmuting from 0 restores sound");

        set_volume(&mut s, 0.6);
        step(&mut s, 1);
        assert_eq!(cursor(&s), "b.wav");
        let audio = player(&s).unwrap();
        assert!((audio.volume() - 0.6).abs() < 1e-4 && !audio.muted(), "volume carries to next file");
    }

    /// An audio file opens on its clean card with the bottom bar (play, seek, mute, volume, close),
    /// and its mute and close buttons work without dismissing unexpectedly.
    #[test]
    fn media_bar_and_audio_card_controls_work() {
        let mut rt = windowed(media_folder("openexplorer-preview-test-audio-bar"), "b.wav");
        rt.update(|s, _| s.waker = Some(Arc::new(|| {})));
        hit(&mut rt, space());
        frames(&mut rt);
        for key in ["preview-media-audio", "preview-media-play", "preview-media-seek", "preview-media-mute", "preview-media-volume", rune_kit::image_zoom::CLOSE_KEY] {
            assert!(rt.find(key).is_some(), "missing media bar / card element {key}");
        }
        let (mx, my) = rt.find("preview-media-mute").unwrap();
        click_at(&mut rt, mx, my);
        assert!(is_open(&mut rt));
        let mut muted = false;
        rt.update(|s, _| muted = player(s).unwrap().muted());
        assert!(muted, "mute button mutes the player");
        click_at(&mut rt, mx, my);
        rt.update(|s, _| muted = player(s).unwrap().muted());
        assert!(!muted, "mute button unmutes the player");

        let (cx, cy) = rt.find(rune_kit::image_zoom::CLOSE_KEY).unwrap();
        click_at(&mut rt, cx, cy);
        assert!(!is_open(&mut rt), "close button closes preview");
    }
}
