//! The app's scroll bars, laid out as Windows lays out its own: each in a gutter of its own beside
//! what it scrolls, so it never covers a row or a column, with an arrow at each end. A click on an
//! arrow scrolls a little, again and again while it's held, and the thumb stops against the
//! arrows, so the top and the bottom of a list read alike. An arrow dims when its end is reached.
//!
//! Both bars are drawn here. The vertical one sits in a gutter the wrapper always keeps on the
//! right: shown or not, its room stays, so content never reflows as a list grows past the window.
//! The horizontal one sits in a gutter along the bottom that the view lays out only while the
//! content is wider than the viewport: when that changes, the view runs again ([`take_stale`]).
//!
//! A thumb dragged down a long list moves it hundreds of points a pixel. Over rows or tiles that
//! look alike, what the eye reads of each step is the part of a row it moves past whole rows: a
//! step of 0.97 of a row reads as no move or a small one back, 1.46 as half a row either way. So
//! a thumb drag over a list whose rows are `pitch` apart steps whole rows plus a quarter, the
//! nearest such to where the thumb puts it ([`steer`]): never half a row from there, exact at
//! the ends, and every step reads as a short move the way the thumb went. Paging by the track
//! does the same. A nudge, a step after the thumb rested a moment, is read by what it brings in
//! rather than as motion: it moves exactly as far as the thumb did ([`thumb_step`]), as Windows'
//! own bars do.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use rune::{Color, Cursor, Drag, El, Icon, Live, Phase, ScrollPos, Tx, Waker, col, el, icon};
use rune_kit::Kit;

use crate::icons;

/// How thick a gutter is, and how long each arrow at its ends.
pub(crate) const GUTTER: f32 = 16.0;
/// The thumb's thickness, centred in the gutter, and the rounding of its corners: as Windows 11
/// draws its own scroll bars' (6 px, corners rounded about 2, measured on Air Explorer's list).
const THUMB: f32 = 6.0;
const THUMB_RADIUS: f32 = 2.0;
/// The room around the thumb in its gutter: on both sides, and between it and the arrows.
const GAP: f32 = (GUTTER - THUMB) / 2.0;
/// The shortest a thumb gets: as long as Windows 11 draws its own scroll bars' shortest (17 px
/// at 100%, measured on Air Explorer's file list; Windows counts 8 and draws the rest around
/// them). A long list's thumb is this short, so it reads as long, and leaves the most of the
/// track for the drag.
const MIN_THUMB: f32 = 17.0;
/// How far one arrow step scrolls: about a row.
const STEP: f32 = 24.0;
/// A held arrow waits this long, then steps this often, as a Windows scroll bar's does.
const REPEAT_DELAY: Duration = Duration::from_millis(300);
const REPEAT_EVERY: Duration = Duration::from_millis(40);
/// An arrow at its end of the content.
const DIM: f32 = 0.35;
/// The part of a row past whole rows that a thumb drag's or a page's step moves ([`steer`]).
const LEAD: f32 = 0.25;
/// How much of the rows in view a page moves, before [`steer`] rounds it.
const PAGE: f32 = 0.9;
/// A thumb that rested this long (seconds) since its last step is nudged, not dragged
/// ([`thumb_step`]). A drag's steps come every 8 to 20 ms with a 125 Hz mouse, at most 80.
const NUDGE: f64 = 0.1;
/// The most bars kept between views; past it they're all dropped and each comes back on its next
/// build.
const KEPT: usize = 64;

thread_local! {
    static BARS: RefCell<HashMap<(u64, String), Rc<Bars>>> = RefCell::new(HashMap::new());
    /// A viewport's content became wider or narrower than it: the view should run again to lay
    /// out its bottom gutter, or take it away.
    static STALE: Cell<bool> = const { Cell::new(false) };
}

/// Whether a horizontal gutter came or went since the last call: `poll` runs the view again.
pub(crate) fn take_stale() -> bool {
    STALE.with(|s| s.replace(false))
}

/// What one viewport's bars keep across rebuilds: where it stands, and the live values that
/// follow it, so scrolling and hovering never run the view.
struct Bars {
    pos: Cell<ScrollPos>,
    /// How far down the vertical track starts, below a header.
    top: Cell<f32>,
    /// Whether this viewport has a horizontal bar at all, and whether the view last built laid
    /// out its gutter.
    sideways: Cell<bool>,
    built_x: Cell<bool>,
    /// Wakes `poll` when the gutter should come or go.
    waker: RefCell<Option<Waker>>,
    /// The horizontal thumb under the pointer, and the press holding it: where the press began
    /// and the offset then.
    hover: Cell<bool>,
    drag: Cell<Option<(f32, f32)>>,
    rest: Cell<Color>,
    hot: Cell<Color>,
    h_thumb: Live<[f32; 4]>,
    h_fill: Live<Color>,
    /// 1 while the vertical bar shows, 0 while the content fits.
    v_on: Live<f32>,
    /// The up, down, left and right arrows' opacity: [`DIM`] at their end, 0 with nothing to
    /// scroll.
    ends: [Live<f32>; 4],
    /// The vertical thumb under the pointer, what a press on its track holds, and where it's
    /// drawn.
    v_hover: Cell<bool>,
    v_press: Cell<Option<VPress>>,
    v_thumb: Live<[f32; 4]>,
    v_fill: Live<Color>,
    /// How far apart the content's rows are, 0 when unknown ([`steer`]).
    pitch: Cell<f32>,
}

/// A press held on the vertical track.
#[derive(Clone, Copy, Debug, PartialEq)]
enum VPress {
    /// On the thumb: where the pointer took it, the offset then, the offset last shown, where
    /// the thumb last asked for, and when (app clock).
    Thumb { from: f32, start: f32, shown: f32, last: f32, at: f64 },
    /// Beside it: pages toward the pointer, again while held, until the thumb reaches it.
    Pages { toward: f32 },
}

fn kept(key: &str) -> Rc<Bars> {
    let id = (rune::current_runtime_id(), key.to_owned());
    BARS.with(|bars| {
        let mut bars = bars.borrow_mut();
        if bars.len() >= KEPT && !bars.contains_key(&id) {
            bars.clear();
        }
        bars.entry(id)
            .or_insert_with(|| {
                Rc::new(Bars {
                    pos: Cell::new(ScrollPos::default()),
                    top: Cell::new(0.0),
                    sideways: Cell::new(false),
                    built_x: Cell::new(false),
                    waker: RefCell::new(None),
                    hover: Cell::new(false),
                    drag: Cell::new(None),
                    rest: Cell::new(Color::TRANSPARENT),
                    hot: Cell::new(Color::TRANSPARENT),
                    h_thumb: Live::new([0.0; 4]),
                    h_fill: Live::new(Color::TRANSPARENT),
                    v_on: Live::new(0.0),
                    ends: std::array::from_fn(|_| Live::new(0.0)),
                    v_hover: Cell::new(false),
                    v_press: Cell::new(None),
                    v_thumb: Live::new([0.0; 4]),
                    v_fill: Live::new(Color::TRANSPARENT),
                    pitch: Cell::new(0.0),
                })
            })
            .clone()
    })
}

/// Whether a viewport at `at` scrolls sideways, and is wide enough for a thumb between the
/// arrows.
fn h_shows(at: ScrollPos) -> bool {
    at.max[0] > 0.5 && at.viewport[0] - 2.0 * GUTTER - 2.0 * GAP >= MIN_THUMB
}

/// An arrow's opacity: hidden with nothing to scroll, dimmed at its end.
fn end_opacity(on: bool, stopped: bool) -> f32 {
    if !on {
        0.0
    } else if stopped {
        DIM
    } else {
        1.0
    }
}

/// The horizontal thumb on a track `track` long (its gaps included) for a viewport at `at`: its
/// left and width inside the track, and how far it travels.
fn h_thumb(at: ScrollPos, track: f32) -> (f32, f32, f32) {
    let len = (track - 2.0 * GAP).max(0.0);
    let w = (len * at.viewport[0] / (at.viewport[0] + at.max[0]).max(1.0)).max(MIN_THUMB).min(len);
    let travel = (len - w).max(0.0);
    let x = if at.max[0] > 0.0 { travel * (at.offset[0] / at.max[0]).clamp(0.0, 1.0) } else { 0.0 };
    (GAP + x, w, travel)
}

/// The vertical thumb on a track `track` long (its gaps included) for a viewport at `at` whose
/// rows start `top` down: its top and height inside the track, and how far it travels.
fn v_thumb(at: ScrollPos, track: f32, top: f32) -> (f32, f32, f32) {
    let len = (track - 2.0 * GAP).max(0.0);
    let shown = (at.viewport[1] - top).max(1.0);
    let h = (len * shown / (shown + at.max[1]).max(1.0)).max(MIN_THUMB).min(len);
    let travel = (len - h).max(0.0);
    let y = if at.max[1] > 0.0 { travel * (at.offset[1] / at.max[1]).clamp(0.0, 1.0) } else { 0.0 };
    (GAP + y, h, travel)
}

/// Where a thumb drag shows a list whose rows are `pitch` apart, showing `shown` of `max` when the
/// thumb asks for `to`: whole rows plus [`LEAD`] of one the way it goes, the nearest such to `to`.
/// A step under half a row, the ends, and an unknown pitch go exactly where asked.
pub(crate) fn steer(shown: f32, to: f32, max: f32, pitch: f32) -> f32 {
    let to = to.clamp(0.0, max.max(0.0));
    if pitch <= 0.0 || to <= 0.0 || to >= max || (to - shown).abs() < 0.5 * pitch {
        return to;
    }
    let whole = ((to - shown).abs() / pitch - LEAD).round().max(0.0);
    (shown + (to - shown).signum() * (whole + LEAD) * pitch).clamp(0.0, max)
}

/// Where a thumb step shows the list, showing `shown` of `max`, when the thumb asks for `want`
/// having last asked for `last`: a `nudge` moves exactly as far as the thumb did, keeping the
/// part of a row the drag left it off (under half a row); a step of a running drag goes as
/// [`steer`] puts it. The ends are exact.
pub(crate) fn thumb_step(shown: f32, last: f32, want: f32, max: f32, pitch: f32, nudge: bool) -> f32 {
    if want <= 0.0 || want >= max {
        want.clamp(0.0, max.max(0.0))
    } else if nudge {
        (shown + want - last).clamp(0.0, max)
    } else {
        steer(shown, want, max, pitch)
    }
}

/// How far a page moves `shown` points of rows `pitch` apart: [`PAGE`] of them, as [`steer`]
/// steps it.
fn page_len(shown: f32, pitch: f32) -> f32 {
    let page = shown * PAGE;
    if pitch > 0.0 && page >= pitch { ((page / pitch - LEAD).round().max(0.0) + LEAD) * pitch } else { page }
}

impl Bars {
    /// Whether the vertical bar shows: the content is taller than the viewport, and the track
    /// between the arrows is long enough for a thumb (as `rune-kit` decides for its own thumb).
    fn v_shows(&self, at: ScrollPos) -> bool {
        at.max[1] > 0.5 && at.viewport[1] - self.top.get() - 2.0 * GUTTER >= MIN_THUMB
    }

    /// The horizontal track's length: the viewport's width less an arrow at each end.
    fn h_track_len(&self) -> f32 {
        (self.pos.get().viewport[0] - 2.0 * GUTTER).max(0.0)
    }

    /// The vertical track's length: the viewport's height less the header and an arrow at each
    /// end.
    fn v_track_len(&self) -> f32 {
        (self.pos.get().viewport[1] - self.top.get() - 2.0 * GUTTER).max(0.0)
    }

    fn sync(&self) {
        let at = self.pos.get();
        let (v, h) = (self.v_shows(at), h_shows(at));
        self.v_on.set(if v { 1.0 } else { 0.0 });
        self.ends[0].set(end_opacity(v, at.offset[1] <= 0.5));
        self.ends[1].set(end_opacity(v, at.offset[1] >= at.max[1] - 0.5));
        self.ends[2].set(end_opacity(h, at.offset[0] <= 0.5));
        self.ends[3].set(end_opacity(h, at.offset[0] >= at.max[0] - 0.5));
        let hot = self.hover.get() || self.drag.get().is_some();
        self.h_fill.set(if hot { self.hot.get() } else { self.rest.get() });
        let (x, w, _) = h_thumb(at, self.h_track_len());
        self.h_thumb.set(if h { [x, GAP, w, THUMB] } else { [0.0; 4] });
        let v_hot = self.v_hover.get() || self.v_press.get().is_some();
        self.v_fill.set(if v_hot { self.hot.get() } else { self.rest.get() });
        let (y, len, _) = v_thumb(at, self.v_track_len(), self.top.get());
        self.v_thumb.set(if v { [GAP, y, THUMB, len] } else { [0.0; 4] });
    }

    /// The viewport scrolled or changed size.
    fn follow(&self, mut at: ScrollPos) {
        at.viewport = at.drawn;
        self.pos.set(at);
        self.sync();
        if self.sideways.get()
            && h_shows(at) != self.built_x.get()
            && !STALE.with(|s| s.replace(true))
            && let Some(wake) = self.waker.borrow().as_ref()
        {
            wake();
        }
    }

    /// An arrow pressed, held or let go: it steps `dir` (-1 or 1 on an axis) at the press, then
    /// again while held, pausing while the pointer is off the arrow, as Windows' arrows do.
    fn arrow(&self, target: &str, dir: [f32; 2], d: &Drag, tx: &mut Tx) {
        tx.live_only();
        match d.phase {
            Phase::Down => tx.drag_repeat_after(REPEAT_DELAY),
            Phase::Move if tx.drag_repeat() => {
                tx.drag_repeat_after(REPEAT_EVERY);
                let on = |v: f32| (0.0..=GUTTER).contains(&v);
                if !(on(d.x) && on(d.y)) {
                    return;
                }
            }
            _ => return,
        }
        let at = self.pos.get();
        let x = (at.offset[0] + dir[0] * STEP).clamp(0.0, at.max[0].max(0.0));
        let y = (at.offset[1] + dir[1] * STEP).clamp(0.0, at.max[1].max(0.0));
        if (x - at.offset[0]).abs() > 0.01 || (y - at.offset[1]).abs() > 0.01 {
            tx.scroll_to_instant(target, x, y);
        }
    }

    /// The horizontal track pressed or dragged at `d.x` along it: a press on the thumb grabs it,
    /// one beside it brings the thumb's middle there.
    fn h_drag(&self, target: &str, d: &Drag, tx: &mut Tx) {
        tx.live_only();
        let at = self.pos.get();
        if !h_shows(at) {
            self.drag.set(None);
            return;
        }
        let (x, w, travel) = h_thumb(at, self.h_track_len());
        let to = |from: f32| if travel > 0.0 { (from / travel * at.max[0]).clamp(0.0, at.max[0]) } else { at.offset[0] };
        match d.phase {
            Phase::Down => {
                let start = if (x..=x + w).contains(&d.x) {
                    at.offset[0]
                } else {
                    let next = to(d.x - GAP - w / 2.0);
                    tx.scroll_to_instant(target, next, at.offset[1]);
                    next
                };
                self.drag.set(Some((d.x, start)));
                self.sync();
            }
            Phase::Move => {
                if let Some((from, start)) = self.drag.get()
                    && travel > 0.0
                {
                    let next = (start + (d.x - from) / travel * at.max[0]).clamp(0.0, at.max[0]);
                    tx.scroll_to_instant(target, next, at.offset[1]);
                }
            }
            Phase::Up => {
                self.drag.set(None);
                self.sync();
            }
        }
    }
}

impl Bars {
    /// The vertical track pressed or dragged at `d.y` along it: a press on the thumb grabs it and
    /// drags it ([`steer`]), one beside it pages toward the press, again while held, until the
    /// thumb reaches it (with Shift or Alt, or the system's "jump" setting, it brings the thumb's
    /// middle there instead, as a Shift click on a Windows scroll bar does).
    fn v_drag(&self, target: &str, d: &Drag, tx: &mut Tx) {
        tx.live_only();
        let at = self.pos.get();
        if !self.v_shows(at) {
            self.v_press.set(None);
            self.sync();
            return;
        }
        let (y, h, travel) = v_thumb(at, self.v_track_len(), self.top.get());
        let max = at.max[1];
        match d.phase {
            Phase::Down => {
                let jumps = rune::system_scroller_jumps() != (tx.mods().shift || tx.mods().alt);
                let now = tx.clock();
                let press = if (y..=y + h).contains(&d.y) {
                    VPress::Thumb { from: d.y, start: at.offset[1], shown: at.offset[1], last: at.offset[1], at: now }
                } else if jumps {
                    let next = if travel > 0.0 { ((d.y - GAP - h / 2.0) / travel * max).clamp(0.0, max) } else { at.offset[1] };
                    tx.scroll_bar_to(target, at.offset[0], next);
                    VPress::Thumb { from: d.y, start: next, shown: next, last: next, at: now }
                } else {
                    let toward = if d.y < y { -1.0 } else { 1.0 };
                    self.page(target, toward, tx);
                    tx.drag_repeat_after(REPEAT_DELAY);
                    VPress::Pages { toward }
                };
                self.v_press.set(Some(press));
                self.sync();
            }
            Phase::Move => match self.v_press.get() {
                Some(VPress::Thumb { from, start, shown, last, at: then }) if travel > 0.0 => {
                    let want = (start + (d.y - from) / travel * max).clamp(0.0, max);
                    if want == last {
                        return;
                    }
                    let now = tx.clock();
                    let next = thumb_step(shown, last, want, max, self.pitch.get(), now - then >= NUDGE);
                    if next != shown {
                        tx.scroll_bar_to(target, at.offset[0], next);
                    }
                    self.v_press.set(Some(VPress::Thumb { from, start, shown: next, last: want, at: now }));
                }
                Some(VPress::Pages { toward }) if tx.drag_repeat() => {
                    tx.drag_repeat_after(REPEAT_EVERY);
                    if (toward < 0.0 && d.y < y) || (toward > 0.0 && d.y > y + h) {
                        self.page(target, toward, tx);
                    }
                }
                _ => {}
            },
            Phase::Up => {
                self.v_press.set(None);
                self.sync();
            }
        }
    }

    /// One page `toward` the start (-1) or the end (1).
    fn page(&self, target: &str, toward: f32, tx: &mut Tx) {
        let at = self.pos.get();
        let shown = (at.viewport[1] - self.top.get()).max(0.0);
        let pitch = self.pitch.get();
        let next = (at.offset[1] + toward * page_len(shown, pitch)).clamp(0.0, at.max[1].max(0.0));
        if (next - at.offset[1]).abs() > 0.01 {
            tx.scroll_bar_to(target, at.offset[0], next);
        }
    }
}

/// The gutters' own fill, a shade off what they sit beside.
fn trough(k: &Kit) -> Color {
    k.alpha(k.c.text_base, if k.dark { 0.05 } else { 0.035 })
}

/// An arrow at one end of a bar, stepping its viewport `dir` while pressed.
fn arrow(k: &Kit, name: &str, glyph: &'static Icon, target: &str, bars: &Rc<Bars>, dir: [f32; 2], shown: &Live<f32>) -> El {
    let (bars, target) = (bars.clone(), target.to_owned());
    el().key(format!("arrow-{name}"))
        .size(GUTTER, GUTTER)
        .center()
        .a11y_hidden()
        .hover(k.c.hover)
        .press(k.c.pressed)
        .live_opacity(shown)
        .wheel_scrolls(target.clone())
        .on_drag_any(move |d: &mut Drag, tx: &mut Tx| bars.arrow(&target, dir, d, tx))
        .child(icon(glyph, 10.0).color(k.alpha(k.c.text_base, 0.6)))
}

/// A vertical scroll viewport keyed `key` with its bar in a gutter on the right. Size what this
/// returns as the viewport would be sized; the viewport fills it.
pub(crate) fn v_bar(k: &Kit, key: &str, viewport: El) -> El {
    build(k, key, viewport, 0.0, 0.0, None)
}

/// How much taller the viewport keyed `key` will be after the view now running than it was laid
/// out last: `-GUTTER` while its bottom gutter is coming, `GUTTER` while it's going, else 0. Call
/// it before [`xy_bars`] builds the bars, to size content that fills the viewport's height from
/// its last layout.
pub(crate) fn height_change(key: &str) -> f32 {
    let id = (rune::current_runtime_id(), key.to_owned());
    BARS.with(|bars| match bars.borrow().get(&id) {
        Some(bars) if bars.sideways.get() => match (bars.built_x.get(), h_shows(bars.pos.get())) {
            (false, true) => -GUTTER,
            (true, false) => GUTTER,
            _ => 0.0,
        },
        _ => 0.0,
    })
}

/// A `scroll_xy()` viewport keyed `key` with a vertical bar on the right, starting `top` points
/// down beside a header that tall, and a horizontal bar along the bottom while the content is
/// wider than the viewport. `waker` runs the view again when that changes. `pitch` is how far
/// apart its rows are (0 when they aren't evenly spaced), for [`steer`].
pub(crate) fn xy_bars(k: &Kit, key: &str, viewport: El, top: f32, pitch: f32, waker: Option<Waker>) -> El {
    build(k, key, viewport, top, pitch, Some(waker))
}

fn build(k: &Kit, key: &str, viewport: El, top: f32, pitch: f32, sideways: Option<Option<Waker>>) -> El {
    let bars = kept(key);
    bars.top.set(top);
    bars.pitch.set(pitch);
    bars.sideways.set(sideways.is_some());
    let shows_x = sideways.is_some() && h_shows(bars.pos.get());
    bars.built_x.set(shows_x);
    // A track taken away hears no hover leave or release: start the next one at rest.
    if !shows_x {
        bars.hover.set(false);
        bars.drag.set(None);
    }
    if let Some(waker) = sideways {
        *bars.waker.borrow_mut() = waker;
    }
    bars.rest.set(k.alpha(k.c.text_base, 0.3));
    bars.hot.set(k.alpha(k.c.text_base, 0.5));
    bars.sync();

    let watch = bars.clone();
    let bottom = if shows_x { GUTTER } else { 0.0 };
    // The gutters are the padding of a box around the viewport, outside what scrolls: padding on
    // the viewport itself would be scrolled content, which runs under the bars.
    let viewport = col()
        .key(format!("{key}-area"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .pr(GUTTER)
        .pb(bottom)
        .child(viewport.chain_scroll_offset(move |at| watch.follow(at)).w_full().h_full());
    let trough = trough(k);
    let (hover, press, target) = (bars.clone(), bars.clone(), key.to_owned());
    let v_thumb = el().key("v-thumb").absolute(0.0, 0.0).live_rect(&bars.v_thumb).radius(THUMB_RADIUS).live_fill(&bars.v_fill);
    let v_track = el()
        .key("v-track")
        .pin(None, Some(top + GUTTER), Some(0.0), Some(bottom + GUTTER))
        .w(GUTTER)
        .cursor(Cursor::Default)
        .a11y_hidden()
        .wheel_scrolls(key)
        .on_hover_change_any(move |inside, tx| {
            tx.live_only();
            hover.v_hover.set(inside);
            hover.sync();
        })
        .on_drag_any(move |d: &mut Drag, tx: &mut Tx| press.v_drag(&target, d, tx))
        .child(v_thumb);
    let mut wrap = col()
        .key(format!("bars-{key}"))
        .min_w(0.0)
        .min_h(0.0)
        .child(el().key("v-gutter").pin(None, Some(top), Some(0.0), Some(bottom)).w(GUTTER).fill(trough).live_opacity(&bars.v_on).wheel_scrolls(key))
        .child(viewport)
        .child(v_track)
        .child(arrow(k, "up", &icons::SCROLL_UP, key, &bars, [0.0, -1.0], &bars.ends[0]).pin(None, Some(top), Some(0.0), None))
        .child(arrow(k, "down", &icons::SCROLL_DOWN, key, &bars, [0.0, 1.0], &bars.ends[1]).pin(None, None, Some(0.0), Some(bottom)));
    // The header runs on over the gutter, its rule with it.
    if top > 0.0 {
        wrap = wrap.child(el().key("v-head").pin(None, Some(0.0), Some(0.0), None).size(GUTTER, top).fill(k.c.bg_base).border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak).wheel_scrolls(key));
    }
    if !shows_x {
        return wrap;
    }
    let (hover, drag, target) = (bars.clone(), bars.clone(), key.to_owned());
    let thumb = el().key("h-thumb").absolute(0.0, 0.0).live_rect(&bars.h_thumb).radius(THUMB_RADIUS).live_fill(&bars.h_fill);
    let track = el()
        .key("h-track")
        .pin(Some(GUTTER), None, Some(2.0 * GUTTER), Some(0.0))
        .h(GUTTER)
        .cursor(Cursor::Default)
        .a11y_hidden()
        .wheel_scrolls(key)
        .on_hover_change_any(move |inside, tx| {
            tx.live_only();
            hover.hover.set(inside);
            hover.sync();
        })
        .on_drag_any(move |d: &mut Drag, tx: &mut Tx| drag.h_drag(&target, d, tx))
        .child(thumb);
    wrap.child(el().key("h-gutter").pin(Some(0.0), None, Some(0.0), Some(0.0)).h(GUTTER).fill(trough).wheel_scrolls(key))
        .child(track)
        .child(arrow(k, "left", &icons::SCROLL_LEFT, key, &bars, [-1.0, 0.0], &bars.ends[2]).pin(Some(0.0), None, None, Some(0.0)))
        .child(arrow(k, "right", &icons::SCROLL_RIGHT, key, &bars, [1.0, 0.0], &bars.ends[3]).pin(None, None, Some(GUTTER), Some(0.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(offset: [f32; 2], max: [f32; 2], viewport: [f32; 2]) -> ScrollPos {
        let mut at = ScrollPos::default();
        (at.offset, at.max, at.viewport, at.drawn) = (offset, max, viewport, viewport);
        at
    }

    #[test]
    fn arrows_dim_at_their_ends_and_hide_with_nothing_to_scroll() {
        let bars = kept("test-ends");
        bars.follow(at([0.0, 0.0], [0.0, 400.0], [300.0, 200.0]));
        let ends: Vec<f32> = bars.ends.iter().map(Live::get).collect();
        assert_eq!(ends, [DIM, 1.0, 0.0, 0.0]);
        bars.follow(at([0.0, 400.0], [0.0, 400.0], [300.0, 200.0]));
        assert_eq!(bars.ends[0].get(), 1.0);
        assert_eq!(bars.ends[1].get(), DIM);
        assert_eq!(bars.v_on.get(), 1.0);
        bars.follow(at([0.0, 0.0], [0.0, 0.0], [300.0, 200.0]));
        assert_eq!(bars.v_on.get(), 0.0);
        assert_eq!(bars.ends[0].get(), 0.0);
    }

    /// What the eye reads of a step over rows `pitch` apart: the part of a row it moves past whole
    /// rows, signed, in -0.5..0.5.
    fn reads(step: f32, pitch: f32) -> f32 {
        let f = (step / pitch).rem_euclid(1.0);
        if f > 0.5 { f - 1.0 } else { f }
    }

    /// Every step a thumb drag takes reads as a quarter row the way it went, whatever the thumb's
    /// pixel is worth, never half a row from where the thumb puts the list, and exact at the ends.
    #[test]
    fn thumb_steps_read_the_way_the_thumb_goes() {
        let (pitch, max) = (276.0, 208_391.0);
        // A pixel of thumb was 0.97 of a row (reads as a step back), 1.46 (half a row either
        // way), 3.04 of a Details row; and drags of several pixels a step.
        for per_px in [268.2, 402.0, 0.972 * 276.0 * 2.0, 3.036 * 276.0, 66.8, 1765.0] {
            for dir in [1.0f32, -1.0] {
                let start = if dir > 0.0 { 0.0 } else { max };
                let mut shown = start;
                for px in 1..60 {
                    let want = (start + dir * px as f32 * per_px).clamp(0.0, max);
                    let next = steer(shown, want, max, pitch);
                    assert!((next - want).abs() <= pitch / 2.0 + 0.01, "{per_px} px {px}: {next} for {want}");
                    if want > 0.0 && want < max && (want - shown).abs() >= pitch / 2.0 {
                        let r = reads(next - shown, pitch) * dir;
                        assert!((r - LEAD).abs() < 0.01, "{per_px} px {px}: a step of {} reads {r}", next - shown);
                    }
                    shown = next;
                }
            }
        }
        assert_eq!(steer(300.0, 0.0, 1000.0, 276.0), 0.0);
        assert_eq!(steer(300.0, 1000.0, 1000.0, 276.0), 1000.0);
        // Under half a row reads as it is; with no pitch, exactly where asked.
        assert_eq!(steer(300.0, 400.0, 1000.0, 276.0), 400.0);
        assert_eq!(steer(300.0, 650.0, 1000.0, 0.0), 650.0);
    }

    /// A nudge of the thumb moves the list exactly as far as the thumb went, from wherever the
    /// drag before left it; a running drag's step is steered; the ends are exact.
    #[test]
    fn a_nudge_moves_exactly_as_far_as_the_thumb() {
        let (pitch, max, per_px) = (276.0, 312_719.0, 402.0);
        // A drag left the list 60 points short of where the thumb is.
        let (last, shown) = (40_000.0, 39_940.0);
        assert_eq!(thumb_step(shown, last, last + per_px, max, pitch, true), shown + per_px);
        assert_eq!(thumb_step(shown, last, last - per_px, max, pitch, true), shown - per_px);
        let dragged = thumb_step(shown, last, last + per_px, max, pitch, false);
        assert_eq!(dragged, steer(shown, last + per_px, max, pitch));
        assert_eq!(thumb_step(300.0, 400.0, 0.0, max, pitch, true), 0.0);
        assert_eq!(thumb_step(max - 300.0, max - 400.0, max, max, pitch, true), max);
    }

    /// A page moves the most whole rows and a quarter that fit in [`PAGE`] of the view, and the
    /// view's [`PAGE`] when its rows aren't known.
    #[test]
    fn a_page_steps_whole_rows_and_a_quarter() {
        assert_eq!(page_len(841.0, 276.0), 2.25 * 276.0);
        assert_eq!(page_len(800.0, 22.0), (32.0 + LEAD) * 22.0);
        assert_eq!(page_len(800.0, 0.0), 720.0);
    }

    /// The vertical thumb rests against each arrow, below a header.
    #[test]
    fn the_vertical_thumb_rests_against_each_arrow() {
        let (top, height) = (24.0, 400.0);
        let track = height - top - 2.0 * GUTTER;
        let (y, h, travel) = v_thumb(at([0.0, 0.0], [0.0, 500_000.0], [300.0, height]), track, top);
        assert_eq!((y, h), (GAP, MIN_THUMB));
        let (end, _, _) = v_thumb(at([0.0, 500_000.0], [0.0, 500_000.0], [300.0, height]), track, top);
        assert_eq!(end + h, track - GAP);
        assert_eq!(travel, track - 2.0 * GAP - h);
    }

    #[test]
    fn the_horizontal_thumb_rests_against_each_arrow() {
        let track = 300.0 - 2.0 * GUTTER;
        let (x, w, travel) = h_thumb(at([0.0, 0.0], [600.0, 0.0], [300.0, 200.0]), track);
        assert_eq!(x, GAP);
        let (end, _, _) = h_thumb(at([600.0, 0.0], [600.0, 0.0], [300.0, 200.0]), track);
        assert_eq!(end + w, track - GAP);
        assert_eq!(travel, track - 2.0 * GAP - w);
    }

    #[test]
    fn a_change_in_width_asks_for_the_gutter_once() {
        take_stale();
        let bars = kept("test-stale");
        bars.sideways.set(true);
        bars.built_x.set(false);
        bars.follow(at([0.0, 0.0], [10.0, 0.0], [300.0, 200.0]));
        assert!(take_stale());
        bars.built_x.set(true);
        bars.follow(at([0.0, 0.0], [10.0, 0.0], [300.0, 200.0]));
        assert!(!take_stale());
    }

    #[test]
    fn the_height_change_follows_the_bottom_gutter_coming_and_going() {
        let bars = kept("test-height");
        bars.sideways.set(true);
        bars.built_x.set(false);
        bars.pos.set(at([0.0, 0.0], [10.0, 0.0], [300.0, 200.0]));
        assert_eq!(height_change("test-height"), -GUTTER);
        bars.built_x.set(true);
        assert_eq!(height_change("test-height"), 0.0);
        bars.pos.set(at([0.0, 0.0], [0.0, 0.0], [300.0, 200.0]));
        assert_eq!(height_change("test-height"), GUTTER);
    }
}
