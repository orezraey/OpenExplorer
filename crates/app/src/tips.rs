//! Tips behind an (i) icon: the instructions of a form, out of the way until asked for.
//!
//! Resting the pointer on the icon shows the tip a moment later; it goes again a moment after
//! the pointer leaves both the icon and the tip, so a pointer that slips off for an instant, or
//! crosses from the icon to the tip, keeps it. Pressing the icon pins the tip: it then stays,
//! whatever the pointer does, until its X, the icon again, or Esc closes it. One tip at a time.
//!
//! The hover handlers only say what happened ([`on`]); the window's poll keeps time ([`tick`]),
//! as it alone has the clock.

use std::time::Duration;

use openexplorer_i18n::t;
use rune::{Cursor, El, Tx, col, icon, row, text};
use rune_kit::{Kit, Placement};

use crate::State;
use crate::icons;

/// How long the pointer rests on the icon before its tip shows.
pub const OPEN_DELAY: f64 = 0.25;
/// How long the tip waits, once the pointer has left it and its icon, before going.
pub const GRACE: f64 = 0.35;
/// How long a name copied from a tip shows its check.
pub const COPIED: f64 = 1.5;
/// The tip's width.
const WIDTH: f32 = 300.0;
/// A [`Body::wide`] tip's width.
const WIDE: f32 = 380.0;
/// The band, above and below the tip, that still counts as on it: the way from the icon in.
const BRIDGE: f32 = 8.0;

/// The open (or about to open) tip of a window.
#[derive(Clone, Debug, PartialEq)]
pub struct Tip {
    pub key: &'static str,
    /// Drawn; false while the pointer rests on the icon before [`OPEN_DELAY`] is up.
    pub shown: bool,
    /// Pressed open: it stays until closed.
    pub pinned: bool,
    over_icon: bool,
    over_tip: bool,
    /// Something to do once a delay is up, and when (stamped by [`tick`]).
    due: Option<(Due, Option<f64>)>,
    /// The name just copied from the tip, which shows a check until [`COPIED`] is up (stamped
    /// by [`tick`]).
    pub copied: Option<(String, Option<f64>)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Due {
    Open,
    Close,
}

/// What the pointer or the keyboard did to a tip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    EnterIcon,
    LeaveIcon,
    EnterTip,
    LeaveTip,
    /// The icon pressed (or Enter or Space on it).
    Press,
    /// The X, or Esc.
    Close,
}

impl Tip {
    fn new(key: &'static str) -> Tip {
        Tip { key, shown: false, pinned: false, over_icon: false, over_tip: false, due: None, copied: None }
    }

    /// The tip of `key` shown under the pointer, for the window's scenes.
    pub fn hovered(key: &'static str) -> Tip {
        Tip { shown: true, over_icon: true, ..Tip::new(key) }
    }

    /// The tip of `key` pressed open, for the window's scenes.
    pub fn pinned(key: &'static str) -> Tip {
        Tip { pinned: true, ..Tip::hovered(key) }
    }
}

/// Applies `ev`, on the tip of `key`, to a window's tip.
pub fn on(tip: &mut Option<Tip>, key: &'static str, ev: Event) {
    if ev == Event::Close {
        *tip = None;
        return;
    }
    if ev == Event::Press {
        *tip = match tip.take() {
            Some(t) if t.key == key && t.pinned => None,
            _ => Some(Tip { shown: true, pinned: true, over_icon: true, ..Tip::new(key) }),
        };
        return;
    }
    // Another tip, pinned, stays; one only hovered gives way to this icon's.
    if tip.as_ref().is_some_and(|t| t.key != key) {
        if ev != Event::EnterIcon || tip.as_ref().is_some_and(|t| t.pinned) {
            return;
        }
        *tip = None;
    }
    let Some(t) = tip else {
        if ev == Event::EnterIcon {
            *tip = Some(Tip { over_icon: true, due: Some((Due::Open, None)), ..Tip::new(key) });
        }
        return;
    };
    match ev {
        Event::EnterIcon => t.over_icon = true,
        Event::LeaveIcon => t.over_icon = false,
        Event::EnterTip => t.over_tip = true,
        Event::LeaveTip => t.over_tip = false,
        Event::Press | Event::Close => {}
    }
    if t.pinned {
        return;
    }
    if !t.shown {
        // Left before it showed: nothing shows.
        if !t.over_icon {
            *tip = None;
        }
        return;
    }
    let over = t.over_icon || t.over_tip;
    match (over, t.due) {
        (true, Some((Due::Close, _))) => t.due = None,
        (false, None) => t.due = Some((Due::Close, None)),
        _ => {}
    }
}

/// Keeps a window's tip's time at `now` (in seconds): stamps what's due, does what's due by
/// now. Returns whether the tip changed, and how long until the next thing is due.
pub fn tick(tip: &mut Option<Tip>, now: f64) -> (bool, Option<f64>) {
    let Some(t) = tip else {
        return (false, None);
    };
    let mut changed = false;
    let mut wake: Option<f64> = None;
    if let Some((_, at)) = &mut t.copied {
        let at = *at.get_or_insert(now + COPIED);
        if now >= at {
            t.copied = None;
            changed = true;
        } else {
            wake = Some(at - now);
        }
    }
    let Some((what, at)) = t.due else {
        return (changed, wake);
    };
    let at = match at {
        Some(at) => at,
        None => {
            let at = now + if what == Due::Open { OPEN_DELAY } else { GRACE };
            t.due = Some((what, Some(at)));
            at
        }
    };
    if now < at {
        let left = at - now;
        return (changed, Some(wake.map_or(left, |w| w.min(left))));
    }
    match what {
        Due::Open => {
            t.shown = true;
            t.due = None;
            if !t.over_icon && !t.over_tip {
                t.due = Some((Due::Close, None));
            }
        }
        Due::Close => *tip = None,
    }
    (true, wake.filter(|_| tip.is_some()))
}

/// [`tick`], asking the window to wake when the next thing is due.
pub fn poll(tip: &mut Option<Tip>, now: f64, tx: &mut Tx) -> bool {
    let (changed, wake) = tick(tip, now);
    if let Some(after) = wake {
        tx.wake_after(Duration::from_secs_f64(after.max(0.0)));
    }
    changed
}

/// What a tip says: a title, then a paragraph, numbered steps, or both, and a link.
pub struct Body {
    pub title: String,
    pub about: Option<String>,
    pub steps: Vec<Step>,
    /// A button to the page the steps happen on: its words and address.
    pub link: Option<(String, String)>,
    /// Wider than most, for long steps.
    pub wide: bool,
}

impl Body {
    pub fn new(title: impl Into<String>) -> Body {
        Body { title: title.into(), about: None, steps: Vec::new(), link: None, wide: false }
    }
    /// Wider than most, for long steps.
    pub fn wide(mut self) -> Body {
        self.wide = true;
        self
    }
    pub fn about(mut self, words: impl Into<String>) -> Body {
        self.about = Some(words.into());
        self
    }
    pub fn step(mut self, words: impl Into<String>) -> Body {
        self.steps.push(Step { words: words.into(), codes: Vec::new() });
        self
    }
    /// Names to type or tick somewhere else exactly (permissions, addresses), under the last
    /// step, in monospace; a press copies one.
    pub fn codes<I: Into<String>>(mut self, codes: impl IntoIterator<Item = I>) -> Body {
        if let Some(step) = self.steps.last_mut() {
            step.codes.extend(codes.into_iter().map(Into::into));
        }
        self
    }
    pub fn link(mut self, label: impl Into<String>, url: impl Into<String>) -> Body {
        self.link = Some((label.into(), url.into()));
        self
    }
}

/// A step of a tip: what to do, and the names it needs typed exactly.
pub struct Step {
    pub words: String,
    pub codes: Vec<String>,
}

/// Where a window keeps its tip.
pub type Slot = fn(&mut State) -> Option<&mut Option<Tip>>;

/// Copies a name from the tip `key`, which shows a check by it for a moment; should the system
/// refuse the copy, the check goes and the status bar says so.
fn copy(s: &mut State, tx: &mut Tx, slot: Slot, key: &'static str, code: String) {
    if let Some(Some(t)) = slot(s).map(|t| t.as_mut()).filter(|t| t.as_ref().is_some_and(|t| t.key == key)) {
        t.copied = Some((code.clone(), None));
    }
    tx.copy_then(code, move |s: &mut State, result: Result<(), rune::CopyError>, _: &mut Tx| {
        if let Err(rune::CopyError::Superseded) | Ok(()) = result {
            return;
        }
        if let Some(Some(t)) = slot(s).map(|t| t.as_mut()) {
            t.copied = None;
        }
        s.status = t("Não foi possível copiar: outro programa está usando a área de transferência. Tente de novo.", "Couldn't copy: another program is using the clipboard. Try again.").into();
    });
}

fn act(s: &mut State, slot: Slot, key: &'static str, ev: Event) {
    if let Some(tip) = slot(s) {
        on(tip, key, ev);
    }
}

/// The (i) icon of the tip `key`, keyed `tip-{key}`; with the tip itself, when shown, in
/// `layer`, under the icon.
pub fn tip(k: &Kit, open: Option<&Tip>, slot: Slot, key: &'static str, body: Body, layer: &mut Vec<El>) -> El {
    let anchor = format!("tip-{key}");
    let mine = open.filter(|t| t.key == key);
    let lit = mine.is_some_and(|t| t.shown);
    let trigger = row()
        .key(anchor.clone())
        .role("button")
        .label(body.title.clone())
        .checked(mine.is_some_and(|t| t.pinned))
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .size(20.0, 20.0)
        .center()
        .radius(10.0)
        .hover(k.c.hover)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| act(s, slot, key, Event::Press))
        .on_hover_change(move |s: &mut State, over, _: &mut Tx| act(s, slot, key, if over { Event::EnterIcon } else { Event::LeaveIcon }))
        .child(icon(&icons::INFO, 15.0).color(if lit { k.c.text_accent } else { k.c.icon_muted }));
    let Some(open) = mine.filter(|t| t.shown) else {
        return trigger;
    };

    // All of it in the page's small type, 12 points: the title in medium, the steps in the body's
    // colour, their numbers and the paragraph muted, the link in the accent.
    let title = body.title.clone();
    let width = if body.wide { WIDE } else { WIDTH };
    let mut head = row().w_full().h(20.0).px(14.0).mt(10.0).gap(8.0).center_y().child(text(body.title).font(k.ty.text_xsmall_medium).color(k.c.text_base).truncate().grow(1.0).min_w(0.0));
    if open.pinned {
        head = head.child(
            row()
                .key(format!("tip-{key}-close"))
                .role("button")
                .label(t("Fechar", "Close"))
                .focusable(true)
                .focus_ring(2.0, 1.0, k.c.border_focus)
                .size(20.0, 20.0)
                .center()
                .radius(6.0)
                .hover(k.c.hover)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State| act(s, slot, key, Event::Close))
                .child(icon(k.glyph.close, 11.0).color(k.c.icon_muted)),
        );
    }
    // What it says scrolls under the title when the window is too short for all of it.
    let mut card = col().w_full().px(14.0).pt(8.0).pb(12.0).gap(8.0);
    if let Some(about) = body.about {
        card = card.child(text(about).font(k.ty.text_xsmall).color(k.c.text_muted).wrap().w_full().min_w(0.0));
    }
    if !body.steps.is_empty() {
        let mono = rune::TextStyle { size: 11.5, line_height: 16.0, ..k.ty.mono };
        let mut steps = col().w_full().gap(6.0);
        for (i, step) in body.steps.into_iter().enumerate() {
            let mut words = col().grow(1.0).w(0.0).min_w(0.0).gap(5.0).child(text(step.words).font(k.ty.text_xsmall).color(k.c.text_base).wrap().w_full().min_w(0.0));
            if !step.codes.is_empty() {
                let mut codes = row().w_full().flex_wrap().gap(4.0);
                for (j, code) in step.codes.into_iter().enumerate() {
                    let done = open.copied.as_ref().is_some_and(|(c, _)| *c == code);
                    let what = code.clone();
                    codes = codes.child(
                        row()
                            .key(format!("tip-{key}-code-{i}-{j}"))
                            .role("button")
                            .label(openexplorer_i18n::tr!("Copiar {code}", "Copy {code}"))
                            .help(if done { t("Copiado", "Copied") } else { t("Clique para copiar", "Click to copy") })
                            .focusable(true)
                            .focus_ring(2.0, 1.0, k.c.border_focus)
                            .h(20.0)
                            .mb(4.0)
                            .px(6.0)
                            .gap(4.0)
                            .center_y()
                            .radius(5.0)
                            .fill(k.alpha(k.c.text_base, if k.dark { 0.08 } else { 0.055 }))
                            .hover_fill(k.alpha(k.c.text_base, if k.dark { 0.14 } else { 0.10 }))
                            .cursor(Cursor::Pointer)
                            .on_press_tx(move |s: &mut State, tx: &mut Tx| copy(s, tx, slot, key, what.clone()))
                            .child(text(code).font(mono).color(k.c.text_base))
                            .children(done.then(|| icon(k.glyph.check_small, 12.0).color(k.c.success.fg))),
                    );
                }
                words = words.child(codes);
            }
            steps = steps.child(
                row()
                    .w_full()
                    .gap(4.0)
                    .child(text(format!("{}.", i + 1)).font(k.ty.text_xsmall).color(k.c.text_muted).w(14.0))
                    .child(words),
            );
        }
        card = card.child(steps);
    }
    if let Some((label, url)) = body.link {
        card = card.child(
            row()
                .key(format!("tip-{key}-link"))
                .role("link")
                .label(label.clone())
                .focusable(true)
                .focus_ring(2.0, 1.0, k.c.border_focus)
                .mt(2.0)
                .gap(5.0)
                .center_y()
                .radius(4.0)
                .cursor(Cursor::Pointer)
                .on_press_tx(move |s: &mut State, tx: &mut Tx| {
                    if let Err(e) = tx.open_url(&url) {
                        crate::fail(s, openexplorer_i18n::tr!("Não consegui abrir o navegador: {e:?}", "Couldn't open the browser: {e:?}"));
                    }
                })
                .child(text(label).font(k.ty.text_xsmall_medium).color(k.c.text_accent))
                .child(icon(&icons::EXTERNAL_LINK, 12.0).color(k.c.text_accent)),
        );
    }
    // The tip on the window, drawn as Opções' menus are, with a clear band over and under it that
    // still counts as on it, so the way in from the icon (and a slip off its edge) doesn't close it.
    let bridge = col()
        .key(format!("tip-{key}-card"))
        .role("dialog")
        .label(title)
        .py(BRIDGE)
        .min_h(0.0)
        .on_hover_change(move |s: &mut State, over, _: &mut Tx| act(s, slot, key, if over { Event::EnterTip } else { Event::LeaveTip }))
        .child(crate::ui::popup_surface(k, col().w(width).shrink().min_h(0.0).child(head).child(rune_kit::popover::fit_scroll(card))));
    layer.push(rune_kit::popover::anchored(k, bridge, &anchor, Placement::BottomStart, 0.0));
    trigger
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(key: &'static str) -> Option<Tip> {
        let mut tip = None;
        on(&mut tip, key, Event::EnterIcon);
        tick(&mut tip, 0.0);
        tick(&mut tip, OPEN_DELAY);
        assert!(tip.as_ref().is_some_and(|t| t.shown));
        tip
    }

    #[test]
    fn resting_on_the_icon_shows_the_tip_after_a_moment() {
        let mut tip = None;
        on(&mut tip, "a", Event::EnterIcon);
        assert_eq!(tick(&mut tip, 10.0), (false, Some(OPEN_DELAY)));
        assert!(!tip.as_ref().unwrap().shown);
        assert_eq!(tick(&mut tip, 10.0 + OPEN_DELAY / 2.0).0, false);
        assert!(tick(&mut tip, 10.0 + OPEN_DELAY).0);
        assert!(tip.as_ref().unwrap().shown);
    }

    #[test]
    fn passing_over_the_icon_shows_nothing() {
        let mut tip = None;
        on(&mut tip, "a", Event::EnterIcon);
        tick(&mut tip, 0.0);
        on(&mut tip, "a", Event::LeaveIcon);
        assert_eq!(tip, None);
    }

    #[test]
    fn leaving_closes_only_after_the_grace() {
        let mut tip = shown("a");
        on(&mut tip, "a", Event::LeaveIcon);
        let (changed, wake) = tick(&mut tip, 5.0);
        assert!(!changed && wake.is_some_and(|w| (w - GRACE).abs() < 1e-9));
        assert!(tip.is_some());
        assert!(tick(&mut tip, 5.0 + GRACE).0);
        assert_eq!(tip, None);
    }

    #[test]
    fn coming_back_within_the_grace_keeps_it() {
        let mut tip = shown("a");
        on(&mut tip, "a", Event::LeaveIcon);
        tick(&mut tip, 5.0);
        on(&mut tip, "a", Event::EnterIcon);
        assert_eq!(tick(&mut tip, 5.0 + GRACE), (false, None));
        assert!(tip.as_ref().is_some_and(|t| t.shown));
    }

    #[test]
    fn crossing_from_the_icon_to_the_tip_keeps_it() {
        let mut tip = shown("a");
        on(&mut tip, "a", Event::LeaveIcon);
        tick(&mut tip, 5.0);
        on(&mut tip, "a", Event::EnterTip);
        tick(&mut tip, 6.0);
        assert!(tip.is_some());
        // And leaving the tip starts the grace again.
        on(&mut tip, "a", Event::LeaveTip);
        tick(&mut tip, 7.0);
        assert!(tip.is_some());
        tick(&mut tip, 7.0 + GRACE);
        assert_eq!(tip, None);
    }

    #[test]
    fn a_pressed_tip_stays_until_closed() {
        let mut tip = shown("a");
        on(&mut tip, "a", Event::Press);
        assert!(tip.as_ref().is_some_and(|t| t.pinned && t.shown));
        on(&mut tip, "a", Event::LeaveIcon);
        on(&mut tip, "a", Event::LeaveTip);
        assert_eq!(tick(&mut tip, 100.0), (false, None));
        assert!(tip.is_some());
        on(&mut tip, "a", Event::Close);
        assert_eq!(tip, None);
    }

    #[test]
    fn a_copied_name_shows_its_check_for_a_moment() {
        let mut tip = None;
        on(&mut tip, "a", Event::Press);
        tip.as_mut().unwrap().copied = Some(("User.Read".into(), None));
        let (changed, wake) = tick(&mut tip, 3.0);
        assert!(!changed && wake.is_some_and(|w| (w - COPIED).abs() < 1e-9));
        assert!(tick(&mut tip, 3.0 + COPIED).0);
        assert_eq!(tip.as_ref().unwrap().copied, None);
        assert!(tip.as_ref().unwrap().pinned, "the tip itself stays");
    }

    #[test]
    fn pressing_shows_at_once_and_pressing_again_closes() {
        let mut tip = None;
        on(&mut tip, "a", Event::Press);
        assert!(tip.as_ref().is_some_and(|t| t.pinned && t.shown));
        on(&mut tip, "a", Event::Press);
        assert_eq!(tip, None);
    }

    #[test]
    fn a_pinned_tip_keeps_its_place_against_another_icon_hovered() {
        let mut tip = None;
        on(&mut tip, "a", Event::Press);
        on(&mut tip, "b", Event::EnterIcon);
        assert_eq!(tip.as_ref().map(|t| t.key), Some("a"));
        // Pressed, the other icon takes over.
        on(&mut tip, "b", Event::Press);
        assert!(tip.as_ref().is_some_and(|t| t.key == "b" && t.pinned));
    }

    #[test]
    fn a_hovered_tip_gives_way_to_another_icon() {
        let mut tip = shown("a");
        on(&mut tip, "b", Event::EnterIcon);
        assert!(tip.as_ref().is_some_and(|t| t.key == "b" && !t.shown));
        // The old tip's leave, arriving late, changes nothing.
        on(&mut tip, "a", Event::LeaveTip);
        assert!(tip.as_ref().is_some_and(|t| t.key == "b"));
    }

    /// The tip in the account window, under a real pointer: shown after resting on the (i),
    /// kept on the way down into it and past the grace while on it, gone after the grace once
    /// the pointer is away; pressed, it stays wherever the pointer goes, until its X.
    #[test]
    fn the_tip_follows_the_pointer_in_the_account_window() {
        let mut s = crate::init();
        s.open_account_form(crate::servers::Form::for_provider(crate::servers::Provider::Telegram));
        let mut rt = rune::Runtime::new(s, crate::ui::account_window_view, (980.0, 640.0), rune::Env::new(false, 1.0));
        rt.frame(0.016);
        let rect = |rt: &rune::Runtime<State>, key: &str| rt.elements().iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect);
        let at = |rt: &mut rune::Runtime<State>, now: f64| {
            rt.update(move |s, _| {
                tick(&mut s.account_form.as_mut().expect("the form").tip, now);
            });
            rt.frame(0.016);
        };
        let tip = |rt: &mut rune::Runtime<State>| {
            let mut out = None;
            rt.update(|s, _| out = s.account_form.as_ref().and_then(|f| f.tip.clone()));
            out
        };

        let icon = rect(&rt, "tip-tg-app").expect("the (i) of Seu app do Telegram");
        let (x, y) = (icon[0] + icon[2] / 2.0, icon[1] + icon[3] / 2.0);
        rt.pointer_move(x, y);
        rt.frame(0.016);
        at(&mut rt, 0.0);
        assert!(rect(&rt, "tip-tg-app-card").is_none(), "not at once");
        at(&mut rt, OPEN_DELAY);
        let card = rect(&rt, "tip-tg-app-card").expect("shown after the delay");

        // Down from the icon, across the band, into the tip, and a while on it.
        for py in [icon[1] + icon[3] + 1.0, card[1] + 2.0, card[1] + BRIDGE + 30.0] {
            rt.pointer_move(x, py);
            rt.frame(0.016);
        }
        at(&mut rt, 1.0);
        at(&mut rt, 1.0 + GRACE + 1.0);
        assert!(tip(&mut rt).is_some_and(|t| t.shown), "kept while the pointer is on it");

        // Away: gone once the grace is up, not before.
        rt.pointer_move(900.0, 600.0);
        rt.frame(0.016);
        at(&mut rt, 5.0);
        assert!(tip(&mut rt).is_some());
        at(&mut rt, 5.0 + GRACE);
        assert_eq!(tip(&mut rt), None);
        rt.frame(1.0);
        assert!(rect(&rt, "tip-tg-app-card").is_none(), "gone once faded");

        // Pressed: open at once, and staying with the pointer away.
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert!(tip(&mut rt).is_some_and(|t| t.pinned && t.shown));
        rt.pointer_move(900.0, 600.0);
        rt.frame(0.016);
        at(&mut rt, 10.0);
        at(&mut rt, 20.0);
        assert!(rect(&rt, "tip-tg-app-card").is_some(), "a pinned tip stays");

        // Its X closes it.
        let close = rect(&rt, "tip-tg-app-close").expect("the X of a pinned tip");
        let (cx, cy) = (close[0] + close[2] / 2.0, close[1] + close[3] / 2.0);
        rt.pointer_move(cx, cy);
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(0.016);
        assert_eq!(tip(&mut rt), None);
    }

    /// A permission's name in a tip, pressed, goes to the clipboard and shows its check.
    #[test]
    fn a_name_in_a_tip_copies_when_pressed() {
        let mut s = crate::init();
        let mut f = crate::servers::Form::for_provider(crate::servers::Provider::Dropbox);
        f.custom_oauth = true;
        f.tip = Some(Tip::pinned("dropbox-app"));
        s.open_account_form(f);
        let board = rune::clipboard::memory();
        let mut rt = rune::Runtime::new(s, crate::ui::account_window_view, (980.0, 640.0), rune::Env::new(false, 1.0));
        rt.use_clipboard(&board);
        rt.frame(0.016);
        let name = rt.elements().iter().find(|e| e.key.as_deref() == Some("tip-dropbox-app-code-1-0")).map(|e| e.rect).expect("files.metadata.read");
        let (x, y) = (name[0] + name[2] / 2.0, name[1] + name[3] / 2.0);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        rt.frame(0.016);
        assert_eq!(board.text().as_deref().map(|t| t.as_str()), Some("files.metadata.read"));
        let mut copied = None;
        rt.update(|s, _| copied = s.account_form.as_ref().and_then(|f| f.tip.as_ref()).and_then(|t| t.copied.clone()).map(|(c, _)| c));
        assert_eq!(copied.as_deref(), Some("files.metadata.read"));
    }
}
