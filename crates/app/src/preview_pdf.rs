//! The quick look at a PDF (see [`crate::preview`]): Space on a PDF shows its pages one under
//! the other, white on the window's scrim, a scroll bar beside them and the zoom bar under them.
//!
//! The file is read whole (at most [`crate::preview::CAP`]) wherever it is. A thread of its own
//! then opens it with hayro (in Rust, on every platform), says how many pages it has and how
//! large each is, and draws pages as the window asks: the pages in view and one either side, at
//! the window's pixels for the zoom shown. The window asks again as the view scrolls or zooms,
//! and the thread drops what an older ask still had left. A page drawn at another zoom shows
//! stretched until it's drawn again; pages far from the view let their pictures go. The thread
//! ends once the preview closes or steps to another file.
//!
//! 100% is a page's real size (a PDF point is 1/72 inch, a window point 1/96). A PDF opens with
//! its widest page [`OPEN_W`] points wide, less in a narrower window; the header's button fits
//! it to the room between the arrows instead, until − or + picks a size.

use std::cell::Cell;
use std::ops::Range;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::{DecryptionError, LoadPdfError, Pdf};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::peniko::ImageAlphaType;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use openexplorer_i18n::{t, tr};
use rune::{Color, El, GrowthSpec, ImageCache, LiveText, Pixels, ScrollPos, col, el, row, text};
use rune_kit::{Kit, Spinner};

use crate::model::{Entry, Kind};
use crate::preview_text::LEVELS;
use crate::scrollbars::GUTTER;
use crate::{Msg, State, ui};

/// Window points to a PDF point at 100%.
const PT: f32 = 96.0 / 72.0;
/// The widest page's width as a PDF opens, in window points (the mockup's, 91% for A4).
const OPEN_W: f32 = 720.0;
/// Between pages.
const GAP: f32 = 12.0;
/// From the pages to their scroll bar.
const BAR_GAP: f32 = 4.0;
/// Room left of the pages for their shadow.
const SHADOW: f32 = 8.0;
/// From the window's sides to what shows: past the arrows' chips, as the text's sheet.
const SIDE: f32 = 44.0;
/// From the window's top to the pages (under the header), and from its bottom (over the zoom bar).
const TOP: f32 = 56.0;
/// Rune draws no picture wider or taller than this: a page is drawn at most this large, and
/// shows stretched past it.
const MAX_SIDE: f32 = 8192.0;
/// The most pixels a page is drawn with (16 Mi): past it, it's drawn smaller and shows
/// stretched, a little softer. Paging through a US Letter manual at 300% on a screen at 200%
/// (31 million pixels a page) took 1036 MB without it, 578 MB with it. 16 Mi still draws an A4
/// or Letter page sharp up to 200% on such a screen, and at every zoom on a screen at 100%.
const MAX_PIXELS: f32 = 16.0 * 1024.0 * 1024.0;

thread_local! {
    /// The window's size in points and its scale, as the preview last showed in it.
    static VIEW: Cell<([f32; 2], f32)> = const { Cell::new(([1280.0, 800.0], 1.0)) };
    /// How far down PDF number `seq` is scrolled: (seq, offset).
    static SCROLLED: Cell<(u64, f32)> = const { Cell::new((0, 0.0)) };
    /// A scene's sideways scroll, taken once the pages are laid out.
    static SIDEWAYS: Cell<Option<f32>> = const { Cell::new(None) };
}

/// For a scene: the next PDF shown scrolls `x` points sideways once its pages are laid out.
pub fn scroll_sideways_once(x: f32) {
    SIDEWAYS.with(|s| s.set(Some(x)));
}

/// Whether Space previews `e` as a PDF. Google's own documents aren't files to read.
pub fn is_pdf(e: &Entry) -> bool {
    e.kind() == Kind::Pdf && !e.mime.as_deref().is_some_and(|m| m.starts_with("application/vnd.google-apps."))
}

/// How large the pages show.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Zoom {
    /// The widest page [`OPEN_W`] points wide, or as wide as the window has room for.
    Open,
    /// The widest page as wide as the room between the arrows.
    Width,
    /// This percent of the real size.
    Percent(u32),
}

/// What the window asks the thread for: these pages, drawn at `scale` pixels a PDF point.
pub struct Ask {
    scale: f32,
    pages: Vec<usize>,
}

/// What the thread brings.
pub enum Got {
    /// The PDF opened: each page's width and height in PDF points. Or why it didn't.
    Opened(Result<Vec<[f32; 2]>, String>),
    /// Page `page` drawn for an ask at `scale`: straight RGBA, `w` × `h`. None (0 × 0) when it
    /// couldn't be drawn.
    Page { page: usize, scale: f32, w: u32, h: u32, rgba: Arc<[u8]> },
}

/// A page's picture and the scale of the ask it was drawn for.
struct Shot {
    pixels: Pixels,
    scale: f32,
    /// Its size in pixels, which `pixels` takes once Rune has made it ready to draw.
    size: (u32, u32),
    /// It couldn't be drawn: it stays white.
    failed: bool,
}

/// A PDF in the preview.
pub struct Doc {
    seq: u64,
    /// To the thread; dropping it ends the thread.
    ask: Sender<Ask>,
    /// Each page's width and height in PDF points; empty until it opened.
    sizes: Vec<[f32; 2]>,
    /// The widest page's width, in PDF points.
    widest: f32,
    shots: Vec<Option<Shot>>,
    /// The pages in view, once the window laid them out.
    visible: Option<Range<usize>>,
    /// The last ask sent, while it may still be drawing.
    asked: Option<(f32, Vec<usize>)>,
    /// "Page 3 of 12", following the scroll.
    page_words: LiveText,
    /// The page most in view, as the window last laid the pages out.
    at: usize,
    /// Each page's top in the window and its height, as the window last laid it out: Rune
    /// places a page it hasn't laid out yet by a guess at its height, so only its layout says
    /// where the pages are.
    placed: Vec<Option<[f32; 2]>>,
    /// The view's top in the window and its height, as last laid out.
    view: [f32; 2],
    /// While the scroll should follow the last zoom: the zoom (as a factor) before it, the page
    /// then at the view's top, and how far down that page the view started (0 to 1).
    anchor: Option<(f32, usize, f32)>,
}

/// Starts PDF `seq` from its bytes: a thread opens it and draws its pages from then on, its
/// answers coming as [`Msg::PreviewPdf`].
pub fn open(s: &State, seq: u64, bytes: Vec<u8>) -> Doc {
    let (ask, asks) = channel();
    crate::background(s, move |emit| serve(bytes, seq, asks, emit));
    Doc { seq, ask, sizes: Vec::new(), widest: 0.0, shots: Vec::new(), visible: None, asked: None, page_words: LiveText::new(""), at: 0, placed: Vec::new(), view: [0.0; 2], anchor: None }
}

/// The thread of one PDF: opens it, then draws what the newest ask wants, one page at a time,
/// until the window lets go of its end of the channel.
fn serve(bytes: Vec<u8>, seq: u64, asks: Receiver<Ask>, emit: &dyn Fn(Msg)) {
    let doing = t!("preview.read_the_file");
    let send = |got| emit(Msg::PreviewPdf { seq, got });
    let pdf = match crate::catch_panic(doing, || load(bytes)) {
        Ok(pdf) => pdf,
        Err(why) => return send(Got::Opened(Err(why))),
    };
    let sizes = crate::catch_panic(doing, || sizes(&pdf));
    let ok = sizes.is_ok();
    send(Got::Opened(sizes));
    if !ok {
        return;
    }
    let pages = pdf.pages();
    let settings = InterpreterSettings::default();
    let mut cache = RenderCache::new();
    let mut next: Option<Ask> = None;
    loop {
        let mut ask = match next.take() {
            Some(ask) => ask,
            None => match asks.recv() {
                Ok(ask) => ask,
                Err(_) => return,
            },
        };
        loop {
            match asks.try_recv() {
                Ok(newer) => ask = newer,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        for &i in &ask.pages {
            match asks.try_recv() {
                Ok(newer) => {
                    next = Some(newer);
                    break;
                }
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {}
            }
            let Some(page) = pages.get(i) else { continue };
            let (w, h, rgba) = match crate::catch_panic(doing, || Ok(draw(page, &cache, &settings, ask.scale))) {
                Ok(drawn) => drawn,
                Err(_) => {
                    // A panic may have left the cache half-filled.
                    cache = RenderCache::new();
                    (0, 0, Arc::from(Vec::new()))
                }
            };
            send(Got::Page { page: i, scale: ask.scale, w, h, rgba });
        }
    }
}

/// The PDF in `bytes`, or why it can't be read.
fn load(bytes: Vec<u8>) -> Result<Pdf, String> {
    Pdf::new(bytes).map_err(|e| match e {
        LoadPdfError::Decryption(DecryptionError::PasswordProtected) => t!("preview.this_pdf_needs_a_password").to_string(),
        _ => t!("preview.couldnt_read_this_pdf").to_string(),
    })
}

/// Each page's width and height in PDF points, turned as it shows; why not when it has none.
fn sizes(pdf: &Pdf) -> Result<Vec<[f32; 2]>, String> {
    let sizes: Vec<[f32; 2]> = pdf.pages().iter().map(|p| p.render_dimensions().into()).collect();
    if sizes.is_empty() { Err(t!("preview.couldnt_read_this_pdf").to_string()) } else { Ok(sizes) }
}

/// The scale a page of `size` PDF points is drawn at when `scale` is asked: no side over
/// [`MAX_SIDE`] pixels, nor under one, and no more than [`MAX_PIXELS`] in all.
fn capped(size: [f32; 2], scale: f32) -> f32 {
    let (small, large) = (size[0].min(size[1]).max(1.0), size[0].max(size[1]).max(1.0));
    scale.min((MAX_PIXELS / (small * large)).sqrt()).max(1.0 / small).min(MAX_SIDE / large)
}

/// Page `page` drawn on white at `scale` pixels a PDF point (see [`capped`]): its width, height
/// and straight RGBA.
fn draw<'a>(page: &'a hayro::hayro_syntax::page::Page<'a>, cache: &RenderCache<'a>, settings: &InterpreterSettings, scale: f32) -> (u32, u32, Arc<[u8]>) {
    let (w, h) = page.render_dimensions();
    let scale = capped([w, h], scale);
    let pixmap = hayro::render(page, cache, settings, &RenderSettings::default(), &PixmapSettings { x_scale: scale, y_scale: scale, bg_color: WHITE });
    let (w, h) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
    (w, h, Arc::from(pixmap.take_rgba8(ImageAlphaType::Alpha)))
}

impl Doc {
    /// Whether it opened: its pages are known.
    pub fn opened(&self) -> bool {
        !self.sizes.is_empty()
    }

    /// How many pages it has (0 until it opened).
    pub fn pages(&self) -> usize {
        self.sizes.len()
    }

    /// What the thread brought: the pages' sizes, or a page drawn. Why it can't be shown, when
    /// it didn't open.
    pub fn arrived(&mut self, got: Got, images: &ImageCache) -> Result<(), String> {
        match got {
            Got::Opened(sizes) => {
                self.sizes = sizes?;
                self.widest = self.sizes.iter().map(|s| s[0]).fold(1.0, f32::max);
                self.shots = (0..self.sizes.len()).map(|_| None).collect();
                self.placed = vec![None; self.sizes.len()];
                self.page_words = LiveText::new(tr!("preview.page_of", at = 1, total = self.sizes.len()));
            }
            Got::Page { page, scale, w, h, rgba } => {
                let Some(slot) = self.shots.get_mut(page) else { return Ok(()) };
                let pixels = slot.take().map(|shot| shot.pixels).unwrap_or_default();
                let failed = w == 0 || h == 0;
                if !failed {
                    images.rgba_into(&pixels, w, h, rgba);
                }
                *slot = Some(Shot { pixels, scale, size: (w, h), failed });
            }
        }
        Ok(())
    }

    /// The zoom as a factor of the real size, in a window `window_w` points wide.
    fn factor(&self, zoom: Zoom, window_w: f32) -> f32 {
        let room = room(window_w);
        let widest = self.widest.max(1.0) * PT;
        match zoom {
            Zoom::Open => room.min(OPEN_W) / widest,
            Zoom::Width => room / widest,
            Zoom::Percent(p) => p as f32 / 100.0,
        }
        .max(0.01)
    }

    /// The zoom in percent, as the window last showed it.
    pub fn percent(&self, zoom: Zoom) -> f32 {
        self.factor(zoom, VIEW.with(Cell::get).0[0]) * 100.0
    }

    /// The pixels a PDF point is drawn at for `zoom`, in the window last shown.
    fn scale(&self, zoom: Zoom) -> f32 {
        let (window, scale) = VIEW.with(Cell::get);
        self.factor(zoom, window[0]) * PT * scale
    }

    /// The pages in view changed: ask for what they lack, and say the page most in view.
    pub fn visible(&mut self, pages: Range<usize>, zoom: Zoom) {
        self.visible = Some(pages);
        self.want(zoom);
        self.say();
    }

    /// The window laid page `i` out with its top `top` points down the window, `height` tall.
    pub fn placed(&mut self, i: usize, top: f32, height: f32) {
        if let Some(at) = self.placed.get_mut(i) {
            *at = Some([top, height]);
            self.say();
        }
    }

    /// The window laid the pages' view out `top` points down the window, `height` tall.
    pub fn viewed(&mut self, top: f32, height: f32) {
        self.view = [top, height];
        self.say();
    }

    /// The pages in view as the window laid them out: each one's index, top and height.
    fn laid_out(&self) -> Vec<(usize, f32, f32)> {
        let Some(visible) = self.visible.clone() else { return Vec::new() };
        visible.filter_map(|i| self.placed.get(i).copied().flatten().map(|[top, h]| (i, top, h))).collect()
    }

    /// The chip names the page most in view.
    fn say(&mut self) {
        let pages = self.laid_out();
        if pages.is_empty() {
            return;
        }
        let tops: Vec<f32> = pages.iter().map(|p| p.1).collect();
        let heights: Vec<f32> = pages.iter().map(|p| p.2).collect();
        let page = pages[most_in_view(&tops, &heights, self.view[0], self.view[1])].0;
        if self.at != page {
            self.at = page;
            self.page_words.set(tr!("preview.page_of", at = page + 1, total = self.sizes.len()));
        }
    }

    /// Asks the thread for the pages in view and one either side that aren't drawn at `zoom`
    /// yet, unless it's already drawing them; lets go of pictures more than two pages away.
    pub fn want(&mut self, zoom: Zoom) {
        let Some(visible) = self.visible.clone() else { return };
        let n = self.shots.len();
        if n == 0 {
            return;
        }
        let scale = self.scale(zoom);
        let near = visible.start.saturating_sub(1)..(visible.end + 1).min(n);
        let keep = visible.start.saturating_sub(2)..(visible.end + 2).min(n);
        for (i, shot) in self.shots.iter_mut().enumerate() {
            if !keep.contains(&i) {
                *shot = None;
            }
        }
        // The pages in view first, then the one after them, then the one before.
        let order = visible.clone().chain(visible.end..near.end).chain(near.start..visible.start);
        let pages: Vec<usize> = order.filter(|&i| !self.shots[i].as_ref().is_some_and(|s| s.scale == scale)).collect();
        if pages.is_empty() {
            self.asked = None;
            return;
        }
        if self.asked.as_ref().is_some_and(|(at, asked)| *at == scale && pages.iter().all(|p| asked.contains(p))) {
            return;
        }
        let _ = self.ask.send(Ask { scale, pages: pages.clone() });
        self.asked = Some((scale, pages));
    }

    /// Whether the pages in view are drawn at `zoom` and their pictures ready to show.
    pub fn settled(&self, zoom: Zoom) -> bool {
        let Some(visible) = self.visible.clone() else { return false };
        let scale = self.scale(zoom);
        visible.into_iter().all(|i| self.shots.get(i).is_some_and(|s| s.as_ref().is_some_and(|s| s.scale == scale && (s.failed || s.pixels.size() == s.size))))
    }

    /// The zoom is about to change from `zoom`: the scroll keeps the same place in view. Unless
    /// the view is at its top, notes the page at the top as the window laid it out, and how far
    /// down it.
    pub fn zooming(&mut self, zoom: Zoom) {
        if self.anchor.is_some() || !self.opened() || scrolled(self.seq) <= 0.0 {
            return;
        }
        let top = self.view[0];
        let pages = self.laid_out();
        let Some(&(i, at, height)) = pages.iter().rev().find(|p| p.1 <= top + 0.5).or(pages.first()) else { return };
        self.anchor = Some((self.factor(zoom, VIEW.with(Cell::get).0[0]), i, (top - at).max(0.0) / height.max(1.0)));
    }

    /// The scroll after a zoom: the same place on the same page at the top of the view. Rune
    /// places the page there from its own layout, even one it hasn't laid out yet.
    pub fn follow_zoom(&mut self, zoom: Zoom, tx: &mut rune::Tx) {
        let Some((before, i, into)) = self.anchor.take() else { return };
        let now = self.factor(zoom, VIEW.with(Cell::get).0[0]);
        if before != now {
            tx.scroll_key_to(row_key(now, i), -into * self.sizes[i][1] * PT * now);
        }
    }

    /// A scene's sideways scroll ([`scroll_sideways_once`]), once the pages are laid out.
    pub fn scroll_sideways(&self, tx: &mut rune::Tx) {
        if self.visible.is_some()
            && let Some(x) = SIDEWAYS.with(Cell::take)
        {
            tx.scroll_to_x(scroll_key(self.seq), x);
        }
    }

    /// The page most in view, from 0.
    #[cfg(test)]
    pub fn at(&self) -> usize {
        self.at
    }

    /// What the page chip says.
    #[cfg(test)]
    pub fn page_said(&self) -> String {
        self.page_words.get().to_string()
    }

    /// Page `i`'s picture's size in pixels, once there's one.
    #[cfg(test)]
    pub fn drawn(&self, i: usize) -> Option<(u32, u32)> {
        self.shots.get(i)?.as_ref().map(|s| s.pixels.size()).filter(|&size| size != (0, 0))
    }
}

/// The room between the arrows for the pages: the window less its sides, and the scroll bar.
fn room(window_w: f32) -> f32 {
    (window_w - 2.0 * SIDE - BAR_GAP - GUTTER).max(1.0)
}

/// The key of PDF `seq`'s scroll view: a new file scrolls from its top.
pub fn scroll_key(seq: u64) -> String {
    format!("preview-pdf-{seq}")
}

/// The key of page `i`'s row at zoom factor `z`: a new zoom lays every page out afresh.
fn row_key(z: f32, i: usize) -> String {
    format!("{}:{i}", (z * 10_000.0).round() as u32)
}

/// How far down PDF `seq` is scrolled: from its top until it has scrolled.
pub fn scrolled(seq: u64) -> f32 {
    match SCROLLED.with(Cell::get) {
        (at, y) if at == seq => y,
        _ => 0.0,
    }
}

/// The zoom a step up (`by` 1) or down (-1) from `percent`: the next of the text's levels, or
/// none past the last.
pub fn step(percent: f32, by: i32) -> Option<u32> {
    if by > 0 { LEVELS.iter().copied().find(|&l| l as f32 > percent + 0.5) } else { LEVELS.iter().rev().copied().find(|&l| (l as f32) < percent - 0.5) }
}

/// The page most in view of pages starting at `tops`, `heights` tall, in a view from `y` down
/// `h` points.
fn most_in_view(tops: &[f32], heights: &[f32], y: f32, h: f32) -> usize {
    let first = tops.partition_point(|&top| top <= y).saturating_sub(1);
    let mut best = (first, f32::MIN);
    for i in first..tops.len() {
        if tops[i] >= y + h {
            break;
        }
        let shown = (tops[i] + heights[i]).min(y + h) - tops[i].max(y);
        if shown > best.1 + 0.5 {
            best = (i, shown);
        }
    }
    best.0
}

/// PDF `doc`'s pages at `zoom` in a window of `window` points drawn at `scale` pixels a point:
/// the pages one under the other, centred, with their scroll bar on a strip beside them.
pub fn pages(k: &Kit, doc: &Doc, zoom: Zoom, window: [f32; 2], scale: f32, waker: Option<rune::Waker>) -> El {
    VIEW.with(|v| v.set((window, scale)));
    let z = doc.factor(zoom, window[0]);
    let (seq, n) = (doc.seq, doc.sizes.len());
    let widest = doc.widest * PT * z;
    let room = room(window[0]);
    let shown = widest.min(room);
    // Centred, unless the bar would pass the room's right end.
    let x = ((window[0] - shown) / 2.0).min(window[0] - SIDE - GUTTER - BAR_GAP - shown).max(SIDE);
    let h = (window[1] - 2.0 * TOP).max(0.0);
    let key = scroll_key(seq);
    // Wider than the room, the pages scroll sideways from the view's edge, their bars 4 points
    // off it; else the view keeps room for the pages' shadow left of them and the gap right.
    let sideways = widest > room + 0.5;
    let (left, right, gap) = if sideways { (0.0, 0.0, BAR_GAP) } else { (SHADOW, BAR_GAP, 0.0) };
    // The view's height, over the bottom bar when there's one.
    let view_h = if sideways { h - GUTTER - BAR_GAP } else { h };

    let heights: Vec<f32> = doc.sizes.iter().map(|s| s[1] * PT * z).collect();
    let total = heights.iter().sum::<f32>() + GAP * n.saturating_sub(1) as f32;
    let follow = move |pos: ScrollPos| SCROLLED.with(|s| s.set((seq, pos.offset[1])));
    let zkey = (z * 10_000.0).round() as u32;
    let last = n.saturating_sub(1);
    let shade = k.dark_a(0.22);
    let kit = k.clone();
    let build = move |s: &State, i: usize| {
        let Some(doc) = crate::preview::pdf(s) else { return el() };
        let Some(size) = doc.sizes.get(i) else { return el() };
        let (pw, ph) = (size[0] * PT * z, size[1] * PT * z);
        let mut page = col().key(format!("pdf-page-{i}")).size(pw, ph).fill(Color::WHITE).box_shadow(rune::Shadow { y: 2.0, blur: 10.0, color: shade, ..Default::default() });
        match doc.shots.get(i) {
            Some(Some(shot)) if !shot.failed => page = page.pixels(&shot.pixels),
            // Not drawn yet: a spinner amid the part of it the view can show.
            Some(None) => page = page.child(col().w_full().h(ph.min(view_h)).center().child(Spinner::new().size(16.0).color(kit.c.icon_muted).build(&kit))),
            _ => {}
        }
        let gap = if i < last { GAP } else { 0.0 };
        // Where the window lays each page out says the page in view, and keeps it through a zoom.
        row().w_full().h(ph + gap).justify_center().items_start().child(page).on_layout_tx(move |s: &mut State, r: [f32; 4], tx: &mut rune::Tx| {
            if let Some(doc) = crate::preview::pdf_mut(s, seq) {
                doc.placed(i, r[1], ph);
            }
            tx.live_only();
        })
    };
    let rows = col()
        .key("preview-pdf-pages")
        .w_full()
        .min_w(left + widest + right)
        .pl(left)
        .pr(right)
        .growth(GrowthSpec::default())
        .virtual_rows(n, heights.first().copied().unwrap_or(0.0) + GAP, move |_: &State, i| row_key(z, i).into(), build)
        .virtual_rows_version((seq, zkey))
        .on_visible_rows(move |s: &mut State, pages| {
            crate::preview::pdf_visible(s, seq, pages);
            false
        });
    let viewport = col().key(key.clone()).w_full().h_full().scroll_xy().on_scroll_offset(follow).child(rows).on_layout_tx(move |s: &mut State, r: [f32; 4], tx: &mut rune::Tx| {
        if let Some(doc) = crate::preview::pdf_mut(s, seq) {
            doc.viewed(r[1], r[3]);
        }
        tx.live_only();
    });
    let bars = crate::scrollbars::xy_bars_clear(k, &key, viewport, gap, waker).w_full().h_full();
    // The bars' own strips sit on the scrim: a surface under each, as the header's.
    let strip = |w: f32, h: f32| ui::popup_surface(k, el()).radius(8.0).size(w, h);
    // A press on the pages or their bar keeps the preview open, as one on the header does.
    let wide = left + shown + right;
    let mut area = el().key("preview-pdf").absolute(x - left, TOP).size(wide + gap + GUTTER, h).on_background_press(|_: &mut State| {});
    if total > view_h + 0.5 {
        // Over the bottom bar's strip, it ends with the pages' view, the corner left empty.
        area = area.child(strip(GUTTER, view_h).absolute(wide + gap, 0.0));
    }
    if sideways {
        area = area.child(strip(wide, GUTTER).absolute(0.0, h - GUTTER));
    }
    area.child(bars)
}

/// "Page 3 of 12", following the scroll, on a chip as the file counter's.
pub fn page_chip(k: &Kit, doc: &Doc) -> El {
    // The widest it can say, so the chip holds still as the page's number grows.
    let n = doc.sizes.len();
    let widest = tr!("preview.page_of", at = n, total = n);
    let words = text(widest).font(k.ty.text_small.features("'tnum' 1")).color(k.c.text_muted).align(rune::Align::Center).live_text(&doc.page_words);
    let chip = row().key("preview-pdf-page").h(28.0).px(12.0).center_y().on_background_press(|_: &mut State| {}).child(words);
    ui::popup_surface(k, chip)
}

#[cfg(test)]
mod tests {
    use super::*;

    const THREE: &[u8] = include_bytes!("../tests/data/3-pages.pdf");

    /// Opens `bytes` and draws `page` at `scale`, as the thread does.
    fn drawn(bytes: &[u8], page: usize, scale: f32) -> (u32, u32, Arc<[u8]>) {
        let pdf = load(bytes.to_vec()).expect("opens");
        let pages = pdf.pages();
        draw(&pages[page], &RenderCache::new(), &InterpreterSettings::default(), scale)
    }

    /// The test file opens with its three pages at their sizes: A4, US Letter, and A4 turned a
    /// quarter (its width and height swapped).
    #[test]
    fn three_pages_open_with_their_sizes() {
        let pdf = load(THREE.to_vec()).expect("opens");
        let sizes: Vec<(f32, f32)> = pdf.pages().iter().map(|p| p.render_dimensions()).collect();
        assert_eq!(sizes, [(595.0, 842.0), (612.0, 792.0), (842.0, 595.0)]);
    }

    /// A page draws on white: its black square is black, its corner white, at its size.
    #[test]
    fn a_page_draws() {
        let (w, h, rgba) = drawn(THREE, 0, 1.0);
        assert_eq!((w, h), (595, 842));
        let at = |x: u32, y: u32| &rgba[((y * w + x) * 4) as usize..][..4];
        assert_eq!(at(150, 150), [0, 0, 0, 255], "the square, 100 pt in from the top left");
        assert_eq!(at(20, 20), [255, 255, 255, 255], "white around it");
        let (w2, h2, _) = drawn(THREE, 0, 2.0);
        assert_eq!((w2, h2), (1190, 1684), "twice as large at twice the scale");
    }

    /// A damaged file says it couldn't be read (one cut short still shows the pages it has);
    /// one that needs a password says so.
    #[test]
    fn damaged_and_locked_files_say_why() {
        let opened = |bytes: &[u8]| load(bytes.to_vec()).and_then(|pdf| sizes(&pdf)).map(|s| s.len());
        let unreadable = Err(t!("preview.couldnt_read_this_pdf").to_string());
        assert_eq!(opened(&THREE[..300]), unreadable, "no page left");
        assert_eq!(opened(b"not a pdf"), unreadable);
        assert_eq!(opened(b""), unreadable);
        assert_eq!(opened(THREE), Ok(3));
        let locked = include_bytes!("../tests/data/3-pages-password.pdf");
        assert_eq!(load(locked.to_vec()).err(), Some(t!("preview.this_pdf_needs_a_password").to_string()));
        assert!(Pdf::new_with_password(locked.to_vec(), "secret").is_ok(), "the file's own password opens it");
    }

    /// No page is drawn over Rune's 8192 pixels a side nor over [`MAX_PIXELS`], however far
    /// it's zoomed: it's drawn at most that large.
    #[test]
    fn a_page_is_drawn_at_most_8192_pixels_a_side_and_16_mi_in_all() {
        assert_eq!(capped([595.0, 842.0], 2.0), 2.0);
        assert_eq!(capped([595.0, 842.0], 5.33), 5.33, "A4 at 200% on a screen at 200%: as asked");
        let (w, h, rgba) = drawn(THREE, 0, 40.0);
        assert!(w as f32 * h as f32 <= MAX_PIXELS && w < 8192 && h < 8192, "{w}×{h}");
        assert!(w as f32 * h as f32 > MAX_PIXELS * 0.99, "as large as allowed: {w}×{h}");
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        // A banner: its long side is what stops it.
        assert!(20_000.0 * capped([20_000.0, 300.0], 2.0) <= MAX_SIDE);
        // A sliver of a page (hayro makes none under a point) still has a pixel.
        assert!(capped([1.0, 600.0], 0.1) >= 1.0);
    }

    /// The zoom steps through the text's levels from wherever it is, and stops at either end.
    #[test]
    fn the_zoom_steps_from_where_it_is() {
        assert_eq!(step(90.7, 1), Some(100));
        assert_eq!(step(90.7, -1), Some(90));
        assert_eq!(step(100.0, 1), Some(110));
        assert_eq!(step(100.0, -1), Some(90));
        assert_eq!(step(300.0, 1), None);
        assert_eq!(step(50.0, -1), None);
        assert_eq!(step(420.0, -1), Some(300));
    }

    /// The page most in view: the one taking most of the view, the first on a tie.
    #[test]
    fn the_page_most_in_view() {
        let tops = [0.0, 1012.0, 2024.0];
        let heights = [1000.0; 3];
        assert_eq!(most_in_view(&tops, &heights, 0.0, 700.0), 0);
        assert_eq!(most_in_view(&tops, &heights, 600.0, 700.0), 0, "400 of page 1, 288 of page 2");
        assert_eq!(most_in_view(&tops, &heights, 700.0, 700.0), 1);
        assert_eq!(most_in_view(&tops, &heights, 2500.0, 700.0), 2);
    }

    /// At 1280 points wide, a PDF of A4 pages opens at 91% (720 points) and fits the room
    /// between the arrows at 148%.
    #[test]
    fn an_a4_pdf_opens_at_91_percent() {
        let doc = Doc { sizes: vec![[595.28, 841.89]], widest: 595.28, ..open_doc() };
        assert_eq!((doc.factor(Zoom::Open, 1280.0) * 100.0).round(), 91.0);
        assert_eq!((doc.factor(Zoom::Width, 1280.0) * 100.0).round(), 148.0);
        assert_eq!(doc.factor(Zoom::Percent(125), 1280.0), 1.25);
        // A narrow window: as wide as there's room for.
        assert!(doc.factor(Zoom::Open, 600.0) < doc.factor(Zoom::Open, 1280.0));
    }

    fn open_doc() -> Doc {
        let (ask, _) = channel();
        Doc { seq: 1, ask, sizes: Vec::new(), widest: 0.0, shots: Vec::new(), visible: None, asked: None, page_words: LiveText::new(""), at: 0, placed: Vec::new(), view: [0.0; 2], anchor: None }
    }
}
