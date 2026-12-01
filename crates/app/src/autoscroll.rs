//! Scrolling a pane's file list and tree while files are dragged near their top or bottom edge,
//! so what's out of view can be seen without letting go: faster the nearer the edge, as
//! vercel-labs/ui's `createAutoScroll` does (a band of 48 points, at most 18 points a frame).
//! A drop on a folder of the list or the tree lands in it, elsewhere on the list in the folder
//! the pane shows: scrolling brings the folder to drop in into view. The folder lit is unlit
//! once it scrolls from under the pointer (see `drag_scrolled` in main.rs).
//!
//! Rune scrolls a viewport by itself only for a text selection held at its edge, and its tab
//! strip's drag scroll follows its own pointer drags; a drag of files is an OLE drag the pane
//! hears through `on_drop_move_within` (over the tree's folders too, drop targets of their
//! own), which reports where the drag goes but not a pointer held still. So the pane notes
//! where the drag is, and `poll` steps the scroll each frame while it sits in a band that has
//! more to show, as the tab strip's (`rune_kit` `auto_scroll`) does: the viewport reports where
//! it drew and how far it has scrolled, and each step asks for the new offset with
//! `Tx::scroll_to_y`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use rune::{El, Live, ScrollPos, Tx};

/// How far in from an edge scrolling starts, in points (a third of the viewport at most).
pub const EDGE: f32 = 48.0;
/// The fastest it goes, with the pointer at the edge or past it: 18 points a frame at 60 Hz.
pub const SPEED: f32 = 18.0 * 60.0;
/// The longest step one frame takes, in seconds: a frame that came late doesn't jump the list.
const LONGEST_STEP: f64 = 0.05;
/// One frame at 60 Hz, when the next step is due.
const FRAME: Duration = Duration::from_micros(16_667);

/// How fast to scroll, in points a second, with the pointer at `at` over a viewport running
/// from `start` to `end`: negative toward the start, by how deep into the edge band the pointer
/// is, `speed` at the edge itself and beyond it; 0 between the bands.
pub fn velocity(at: f32, start: f32, end: f32, edge: f32, speed: f32) -> f32 {
    let band = edge.min((end - start) / 3.0);
    if band <= 0.0 {
        0.0
    } else if at < start + band {
        -speed * ((start + band - at) / band).min(1.0)
    } else if at > end - band {
        speed * ((at - (end - band)) / band).min(1.0)
    } else {
        0.0
    }
}

/// Where a step of `dt` seconds at `v` points a second takes an `offset` that can go from 0 to
/// `max`.
pub fn step(offset: f32, max: f32, v: f32, dt: f32) -> f32 {
    (offset + v * dt).clamp(0.0, max.max(0.0))
}

/// Where a scroll viewport drew and how far it has scrolled, as it reports them.
#[derive(Clone)]
pub struct Watch {
    rect: Live<[f32; 4]>,
    pos: Rc<Cell<ScrollPos>>,
}

impl Default for Watch {
    fn default() -> Self {
        Watch { rect: Live::new([0.0; 4]), pos: Rc::new(Cell::new(ScrollPos::default())) }
    }
}

impl Watch {
    /// The viewport's height as last drawn (0 before it was).
    pub fn height(&self) -> f32 {
        self.rect.get()[3]
    }

    /// Has the scroll viewport `scroll` report where it draws and how far it scrolled here.
    pub fn on(&self, scroll: El) -> El {
        let pos = self.pos.clone();
        scroll.drawn_rect_into(&self.rect).chain_scroll_offset(move |at| pos.set(at))
    }

    /// Where `at` (window points) falls in the viewport's content, its scroll counted; `None`
    /// off the viewport.
    pub fn content_at(&self, at: (f32, f32)) -> Option<(f32, f32)> {
        let ([x, y, w, h], pos) = (self.rect.get(), self.pos.get());
        (w > 0.0 && (x..x + w).contains(&at.0) && (y..y + h).contains(&at.1)).then(|| (at.0 - x + pos.offset[0], at.1 - y + pos.offset[1]))
    }

    /// One step of `dt` seconds of the viewport keyed `key` for a drag at `at` (window
    /// points), whose rows start `top` points below the viewport's top (under a header that
    /// stays). Whether the drag sits in a band of an end with more to show, and whether this
    /// step scrolled.
    fn step(&self, key: &str, at: (f32, f32), top: f32, dt: f32, tx: &mut Tx) -> (bool, bool) {
        let ([x, y, w, h], mut pos) = (self.rect.get(), self.pos.get());
        if w <= 0.0 || !(x..=x + w).contains(&at.0) || !(y..=y + h).contains(&at.1) {
            return (false, false);
        }
        let v = velocity(at.1, y + top, y + h, EDGE, SPEED);
        let to = step(pos.offset[1], pos.max[1], v, dt);
        let can = (v < 0.0 && pos.offset[1] > 0.0) || (v > 0.0 && pos.offset[1] < pos.max[1]);
        let moved = to != pos.offset[1];
        if moved {
            // Noted at once, so the next step goes on from here before the viewport reports.
            pos.offset[1] = to;
            self.pos.set(pos);
            tx.scroll_to_y(key, to);
        }
        (can, moved)
    }

    /// The viewport keyed `key` scrolled `by` points (negative toward its start) for a wheel
    /// turned at `at` (window points): whether it scrolled, `None` when `at` isn't over it.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn scroll_by(&self, key: &str, at: (f32, f32), by: f32, tx: &mut Tx) -> Option<bool> {
        let ([x, y, w, h], mut pos) = (self.rect.get(), self.pos.get());
        if w <= 0.0 || !(x..=x + w).contains(&at.0) || !(y..=y + h).contains(&at.1) {
            return None;
        }
        let to = (pos.offset[1] + by).clamp(0.0, pos.max[1].max(0.0));
        let moved = to != pos.offset[1];
        if moved {
            pos.offset[1] = to;
            self.pos.set(pos);
            tx.scroll_to_y(key, to);
        }
        Some(moved)
    }
}

/// The two viewports of a pane that scroll during a drag.
#[derive(Clone, Default)]
pub struct Pane {
    pub list: Watch,
    pub tree: Watch,
}

/// A drag of files over pane `pane`, at `at` in window points; `last` is when it last stepped
/// (app clock, seconds).
pub struct Drag {
    pub pane: usize,
    pub at: (f32, f32),
    last: f64,
}

/// The drag moved to `at` over pane `p`: noted, and the next frame steps it.
pub fn moved(drag: &mut Option<Drag>, p: usize, at: (f32, f32), now: f64, tx: &mut Tx) {
    match drag {
        Some(d) if d.pane == p => d.at = at,
        _ => *drag = Some(Drag { pane: p, at, last: now }),
    }
    tx.wake_after(Duration::ZERO);
}

/// The drag left pane `p`, or dropped there: its scrolling stops.
pub fn left(drag: &mut Option<Drag>, p: usize) {
    if drag.as_ref().is_some_and(|d| d.pane == p) {
        *drag = None;
    }
}

/// A frame's step of the drag's scrolling, from `poll`: the list keyed `list` (rows under a
/// header `header` tall) or the tree keyed `tree`, whichever the drag is over. While the drag
/// stays in a band with more to show it asks for the next frame. Whether it scrolled.
pub fn tick(drag: &mut Option<Drag>, panes: &[Pane], keys: impl Fn(usize) -> (String, String), header: f32, now: f64, tx: &mut Tx) -> bool {
    let Some(d) = drag else { return false };
    let dt = (now - d.last).clamp(0.0, LONGEST_STEP) as f32;
    d.last = now;
    let (list, tree) = keys(d.pane);
    let pane = &panes[d.pane];
    let ((list_going, list_moved), (tree_going, tree_moved)) = (pane.list.step(&list, d.at, header, dt, tx), pane.tree.step(&tree, d.at, 0.0, dt, tx));
    if list_going || tree_going {
        tx.wake_after(FRAME);
    }
    list_moved || tree_moved
}

/// Rows a notch of the wheel scrolls, as Windows' default ("3 lines at a time").
#[cfg_attr(not(windows), allow(dead_code))]
pub const WHEEL_ROWS: f32 = 3.0;

/// The mouse wheel turned during the drag (`dragwheel`), `delta` in Windows' units (120 a notch,
/// positive away from the user): the list or tree under the drag scrolls as the wheel would
/// scroll it, [`WHEEL_ROWS`] rows of `row` points a notch. Whether it scrolled.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn wheel(drag: &Option<Drag>, panes: &[Pane], keys: impl Fn(usize) -> (String, String), delta: i32, row: f32, tx: &mut Tx) -> bool {
    let Some(d) = drag else { return false };
    let (list, tree) = keys(d.pane);
    let by = -(delta as f32 / 120.0) * WHEEL_ROWS * row;
    let pane = &panes[d.pane];
    pane.list.scroll_by(&list, d.at, by, tx).or_else(|| pane.tree.scroll_by(&tree, d.at, by, tx)).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A wheel notch during a drag scrolls the list under it three rows, toward the user
    /// down and away from the user up, never past either end; over nothing it does nothing.
    #[test]
    fn a_wheel_notch_scrolls_the_list_under_the_drag() {
        let pane = Pane::default();
        pane.list.rect.set([0.0, 100.0, 400.0, 300.0]);
        let mut pos = ScrollPos::default();
        pos.offset = [0.0, 100.0];
        pos.max = [0.0, 1000.0];
        pane.list.pos.set(pos);
        let panes = [pane.clone()];
        let keys = |_| ("list".to_string(), "tree".to_string());
        let mut tx = Tx::default();
        let over = Some(Drag { pane: 0, at: (50.0, 200.0), last: 0.0 });
        wheel(&over, &panes, keys, -120, 22.0, &mut tx);
        assert_eq!(pane.list.pos.get().offset[1], 166.0);
        wheel(&over, &panes, keys, 240, 22.0, &mut tx);
        assert_eq!(pane.list.pos.get().offset[1], 34.0);
        wheel(&over, &panes, keys, 1200, 22.0, &mut tx);
        assert_eq!(pane.list.pos.get().offset[1], 0.0);
        let elsewhere = Some(Drag { pane: 0, at: (50.0, 50.0), last: 0.0 });
        wheel(&elsewhere, &panes, keys, -120, 22.0, &mut tx);
        assert_eq!(pane.list.pos.get().offset[1], 0.0);
    }

    #[test]
    fn faster_the_nearer_the_edge() {
        // A viewport from 100 to 500: bands of 48 points at each end.
        let v = |at| velocity(at, 100.0, 500.0, 48.0, 1000.0);
        assert_eq!(v(300.0), 0.0);
        assert_eq!(v(148.0), 0.0);
        assert_eq!(v(452.0), 0.0);
        assert_eq!(v(124.0), -500.0);
        assert_eq!(v(100.0), -1000.0);
        assert_eq!(v(476.0), 500.0);
        assert_eq!(v(500.0), 1000.0);
        // Past an edge (over the list's header, say) it goes no faster.
        assert_eq!(v(80.0), -1000.0);
        assert_eq!(v(520.0), 1000.0);
        assert!(v(110.0) < v(130.0) && v(130.0) < 0.0);
        assert!(v(490.0) > v(470.0) && v(470.0) > 0.0);
    }

    #[test]
    fn a_short_viewport_keeps_a_middle_that_doesnt_scroll() {
        // 60 points tall: bands of 20, not 48, so its middle stays still.
        let v = |at| velocity(at, 0.0, 60.0, 48.0, 1000.0);
        assert_eq!(v(30.0), 0.0);
        assert_eq!(v(10.0), -500.0);
        assert_eq!(v(50.0), 500.0);
        assert_eq!(velocity(5.0, 0.0, 0.0, 48.0, 1000.0), 0.0);
    }

    #[test]
    fn a_step_goes_by_the_time_and_stays_within_the_content() {
        assert_eq!(step(100.0, 1000.0, 600.0, 0.5), 400.0);
        assert_eq!(step(100.0, 1000.0, -600.0, 0.1), 40.0);
        assert_eq!(step(100.0, 1000.0, -600.0, 1.0), 0.0);
        assert_eq!(step(900.0, 1000.0, 600.0, 1.0), 1000.0);
        assert_eq!(step(0.0, 0.0, 600.0, 1.0), 0.0);
    }

    #[test]
    fn the_drag_follows_its_pane_and_stops_when_it_leaves() {
        let mut tx = Tx::default();
        let mut drag = None;
        moved(&mut drag, 1, (10.0, 20.0), 5.0, &mut tx);
        moved(&mut drag, 1, (12.0, 30.0), 6.0, &mut tx);
        let d = drag.as_ref().unwrap();
        // A move keeps the time of the last step, so moving the pointer doesn't slow it.
        assert_eq!((d.pane, d.at, d.last), (1, (12.0, 30.0), 5.0));
        left(&mut drag, 0);
        assert!(drag.is_some());
        left(&mut drag, 1);
        assert!(drag.is_none());
    }
}
