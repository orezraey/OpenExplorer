//! The app's scroll bars: `rune-kit`'s Windows 11 bar ([`ScrollBarStyle::windows`]), each in a
//! gutter of its own beside what it scrolls, so it never covers a row or a column. The kit draws
//! the arrows, the thumb and the track, and steers a thumb drag over evenly spaced rows
//! ([`ScrollBarStyle::row_pitch`]): every step moves whole rows plus a quarter, so over rows that
//! look alike it reads as a short move the way the thumb went, never as no move or a move back.
//! A nudge after the thumb rests moves exactly as far as the thumb did, as Windows' own bars do.
//!
//! This module keeps only the room the bars sit in. The vertical gutter is always kept on the
//! right: shown or not, its room stays, so content never reflows as a list grows past the window.
//! The horizontal one along the bottom is laid out only while the content is wider than the
//! viewport: when that changes, the view runs again ([`take_stale`]). The kit's bar is told its
//! strip ends a gutter past the viewport's edge (`track_offset`), which puts it in that gutter.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::{Color, El, Live, ScrollPos, Waker, col, el};
use rune_kit::{Kit, ScrollBar, ScrollBarStyle};

/// How thick a gutter is: the kit's Windows strip (17 px at 100%, as Windows 11 draws its own).
pub(crate) const GUTTER: f32 = 17.0;
/// The shortest thumb the kit's Windows bar draws: with less track than that between the arrows,
/// it shows no bar.
const MIN_THUMB: f32 = 17.0;
/// The most viewports kept between views; past it they're all dropped and each comes back on its
/// next build.
const KEPT: usize = 64;

thread_local! {
    static BARS: RefCell<HashMap<(u64, String), Rc<Gutters>>> = RefCell::new(HashMap::new());
    /// A viewport's content became wider or narrower than it: the view should run again to lay
    /// out its bottom gutter, or take it away.
    static STALE: Cell<bool> = const { Cell::new(false) };
}

/// Whether a horizontal gutter came or went since the last call: `poll` runs the view again.
pub(crate) fn take_stale() -> bool {
    STALE.with(|s| s.replace(false))
}

/// What one viewport's gutters keep across rebuilds: where it stands, and whether its bottom
/// gutter is laid out.
struct Gutters {
    pos: Cell<ScrollPos>,
    /// How far down the vertical bar starts, below a header.
    top: Cell<f32>,
    /// Whether this viewport has a horizontal bar at all, and whether the view last built laid
    /// out its gutter.
    sideways: Cell<bool>,
    built_x: Cell<bool>,
    /// Wakes `poll` when the gutter should come or go.
    waker: RefCell<Option<Waker>>,
    /// 1 while the vertical bar shows, 0 while the content fits: the right gutter's fill.
    v_on: Live<f32>,
}

fn kept(key: &str) -> Rc<Gutters> {
    let id = (rune::current_runtime_id(), key.to_owned());
    BARS.with(|bars| {
        let mut bars = bars.borrow_mut();
        if bars.len() >= KEPT && !bars.contains_key(&id) {
            bars.clear();
        }
        bars.entry(id)
            .or_insert_with(|| {
                Rc::new(Gutters {
                    pos: Cell::new(ScrollPos::default()),
                    top: Cell::new(0.0),
                    sideways: Cell::new(false),
                    built_x: Cell::new(false),
                    waker: RefCell::new(None),
                    v_on: Live::new(0.0),
                })
            })
            .clone()
    })
}

/// Whether a viewport at `at` scrolls sideways, and is wide enough for a thumb between the
/// arrows (as the kit decides for its own bar).
fn h_shows(at: ScrollPos) -> bool {
    at.max[0] > 0.5 && at.viewport[0] - 2.0 * GUTTER >= MIN_THUMB
}

impl Gutters {
    /// Whether the vertical bar shows: the content is taller than the viewport, and the track
    /// between the arrows is long enough for a thumb.
    fn v_shows(&self, at: ScrollPos) -> bool {
        at.max[1] > 0.5 && at.viewport[1] - self.top.get() - 2.0 * GUTTER >= MIN_THUMB
    }

    /// The viewport scrolled or changed size.
    fn follow(&self, mut at: ScrollPos) {
        at.viewport = at.drawn;
        self.pos.set(at);
        self.v_on.set(if self.v_shows(at) { 1.0 } else { 0.0 });
        if self.sideways.get()
            && h_shows(at) != self.built_x.get()
            && !STALE.with(|s| s.replace(true))
            && let Some(wake) = self.waker.borrow().as_ref()
        {
            wake();
        }
    }
}

/// The gutters' own fill, a shade off what they sit beside.
fn trough(k: &Kit) -> Color {
    k.alpha(k.c.text_base, if k.dark { 0.05 } else { 0.035 })
}

/// The kit's Windows bar in the app's colours, its strip `gap` points past the viewport's end
/// edge, a gutter thick. Its track is clear: the gutter under it has the app's own fill
/// ([`trough`]).
fn style(k: &Kit, top: f32, pitch: f32, gap: f32) -> ScrollBarStyle {
    ScrollBarStyle::windows(k)
        .thumb(k.alpha(k.c.text_base, 0.3))
        .thumb_hover(k.alpha(k.c.text_base, 0.5))
        .track(Color::TRANSPARENT)
        .track_offset(top, -GUTTER - gap)
        .row_pitch(pitch)
}

/// A vertical scroll viewport keyed `key` with its bar in a gutter on the right. Size what this
/// returns as the viewport would be sized; the viewport fills it.
pub(crate) fn v_bar(k: &Kit, key: &str, viewport: El) -> El {
    build(k, key, viewport, 0.0, 0.0, None, None)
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
/// apart its rows are (0 when they aren't evenly spaced), for the kit's thumb steering.
pub(crate) fn xy_bars(k: &Kit, key: &str, viewport: El, top: f32, pitch: f32, waker: Option<Waker>) -> El {
    build(k, key, viewport, top, pitch, Some(waker), None)
}

/// [`xy_bars`] with no fill in its gutters, for bars on strips of their own (a PDF's pages on
/// the preview's scrim), each bar `gap` points off the viewport's edge.
pub(crate) fn xy_bars_clear(k: &Kit, key: &str, viewport: El, gap: f32, waker: Option<Waker>) -> El {
    build(k, key, viewport, 0.0, 0.0, Some(waker), Some(gap))
}

/// The bars of [`v_bar`] or [`xy_bars`] (`sideways`); `clear` is the gap of [`xy_bars_clear`].
fn build(k: &Kit, key: &str, viewport: El, top: f32, pitch: f32, sideways: Option<Option<Waker>>, clear: Option<f32>) -> El {
    let gutters = kept(key);
    let xy = sideways.is_some();
    gutters.top.set(top);
    gutters.sideways.set(xy);
    let shows_x = xy && h_shows(gutters.pos.get());
    gutters.built_x.set(shows_x);
    if let Some(waker) = sideways {
        *gutters.waker.borrow_mut() = waker;
    }
    gutters.follow(gutters.pos.get());

    let watch = gutters.clone();
    let gap = clear.unwrap_or(0.0);
    let bottom = if shows_x { GUTTER + gap } else { 0.0 };
    let viewport = viewport.chain_scroll_offset(move |at| watch.follow(at)).w_full().h_full();
    // The gutters are the padding of the kit's scroll area, outside what scrolls: padding on the
    // viewport itself would be scrolled content, which runs under the bars.
    let area = if xy { viewport.scroll_bars_xy_styled(style(k, top, pitch, gap), style(k, 0.0, 0.0, gap)) } else { viewport.scroll_bar_styled(style(k, top, pitch, gap)) };
    let area = area.w_full().h_full().min_w(0.0).min_h(0.0).pr(GUTTER + gap).pb(bottom);
    let trough = if clear.is_some() { Color::TRANSPARENT } else { trough(k) };
    let mut wrap = col()
        .key(format!("bars-{key}"))
        .min_w(0.0)
        .min_h(0.0)
        .child(el().key("v-gutter").pin(None, Some(top), Some(0.0), Some(bottom)).w(GUTTER).fill(trough).live_opacity(&gutters.v_on).wheel_scrolls(key));
    if shows_x {
        wrap = wrap.child(el().key("h-gutter").pin(Some(0.0), None, Some(0.0), Some(0.0)).h(GUTTER).fill(trough).wheel_scrolls(key));
    }
    wrap = wrap.child(area);
    // The header runs on over the gutter, its rule with it.
    if top > 0.0 {
        wrap = wrap.child(el().key("v-head").pin(None, Some(0.0), Some(0.0), None).size(GUTTER, top).fill(k.c.bg_base).border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak).wheel_scrolls(key));
    }
    wrap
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
    fn the_right_gutter_fills_only_while_the_bar_shows() {
        let bars = kept("test-fill");
        bars.follow(at([0.0, 0.0], [0.0, 400.0], [300.0, 200.0]));
        assert_eq!(bars.v_on.get(), 1.0);
        bars.follow(at([0.0, 0.0], [0.0, 0.0], [300.0, 200.0]));
        assert_eq!(bars.v_on.get(), 0.0);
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
