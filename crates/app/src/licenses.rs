//! Opções › Geral › Sobre › Licenças de terceiros: the licenses of the libraries Open Explorer
//! is built from, on the quick preview's text sheet (see [`crate::preview_text`]) over Opções,
//! with the preview's zoom bar under it. Esc, its × and a press beside the sheet close it alone,
//! and Opções takes the keyboard back.
//!
//! The text is `THIRD-PARTY-NOTICES.txt`, which `tools/third_party_notices.py` writes, built
//! into the program (every platform ships only the executable) and made ready the first time it
//! shows. It stays in English.

use std::sync::OnceLock;

use openexplorer_i18n::t;
use rune::{El, Key, KeyEvent, Tx, el, icon, row, text};
use rune_kit::{Kit, image_zoom};

use crate::preview_text::{self, Doc};
use crate::{State, icons, ui};

/// The notices, as the script writes them.
const NOTICES: &str = include_str!("../THIRD-PARTY-NOTICES.txt");
/// The sheet's width: the 80 columns the script keeps its own lines to, at 100%, with room to
/// spare for a monospace font a little wider than Windows'.
const WIDTH: f32 = 672.0;
/// The key of Opções' Ver, which takes the keyboard back when the viewer closes.
pub const BUTTON: &str = "opt-view-licenses";

/// The viewer, open.
pub struct Licenses {
    /// The number its sheet goes by (see [`crate::preview::Previews`]): a new one each time it
    /// opens, so it opens at the top.
    seq: u64,
    /// The text's size, an index of [`preview_text::LEVELS`], for as long as it stays open.
    level: usize,
}

/// The notices, ready to show, made the first time they show.
static DOC: OnceLock<Doc> = OnceLock::new();

fn doc(_: &State) -> Option<&Doc> {
    Some(DOC.get_or_init(|| preview_text::reading(NOTICES, WIDTH)))
}

/// Ver: the notices over Opções, with the keyboard.
pub fn open(s: &mut State, tx: &mut Tx) {
    show(s);
    tx.focus(image_zoom::KEY, false);
}

/// The notices over Opções, at their top and at 100%.
pub fn show(s: &mut State) {
    let seq = s.previews.number();
    s.licenses = Some(Licenses { seq, level: preview_text::NORMAL });
}

/// Closes the viewer, and gives the keyboard back to Opções' Ver.
pub fn close(s: &mut State, tx: &mut Tx) {
    if s.licenses.take().is_some() {
        tx.focus(BUTTON, false);
    }
}

/// The text's size a step up (`by` 1), down (-1), or back to 100% (0).
fn zoom(s: &mut State, by: i32) {
    if let Some(v) = &mut s.licenses {
        v.level = preview_text::step(v.level, by);
    }
}

/// The sheet's keys (scrolling and the text's size), then Esc and Space, which close it as they
/// close the preview. Enter does nothing (on the root, it would press it).
fn key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(seq) = s.licenses.as_ref().map(|v| v.seq) else { return false };
    if preview_text::key(s, ev, seq, zoom, tx) {
        return true;
    }
    match &ev.key {
        Key::Escape => close(s, tx),
        Key::Text(t) if t == " " => close(s, tx),
        Key::Enter => {}
        _ => return false,
    }
    true
}

/// The viewer over everything else in the main window (Opções under it), on the dialogs' scrim,
/// in a window of `window` points.
pub fn layer(s: &State, k: &Kit, window: [f32; 2], layer: &mut Vec<El>) {
    let Some(v) = &s.licenses else { return };
    layer.push(el().key("licenses-scrim").absolute(0.0, 0.0).w_full().h_full().fill(k.c.scrim).token_motion(k.motion.overlay).a11y_hidden());
    let level = format!("{}%", preview_text::LEVELS[v.level]);
    // The preview's root, with its key, so the keys and focus work alike.
    let root = el()
        .key(image_zoom::KEY)
        .label(t!("ui.third_party_licenses"))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .modal_tx(false, close)
        // A press beside the sheet closes it; the sheet and the bars keep theirs.
        .on_background_press_tx(close)
        .focusable(true)
        .no_focus_ring()
        .on_key(key)
        .wheel_scrolls(preview_text::scroll_key(v.seq))
        .child(preview_text::sheet(s, k, doc, v.seq, v.level, false, window))
        .child(title(k))
        .child(preview_text::zoom_bar(k, level, zoom, close));
    layer.push(root);
}

/// "Licenças de terceiros" by a document's icon, on a pop-up surface centred at the top, where
/// the preview's header sits.
fn title(k: &Kit) -> El {
    let bar = row()
        .key("licenses-title")
        .h(28.0)
        .pl(8.0)
        .pr(12.0)
        .gap(8.0)
        .center_y()
        .on_background_press(|_: &mut State| {})
        .child(icon(&icons::FILE_TEXT, 16.0).color(k.c.icon_muted))
        .child(text(t!("ui.third_party_licenses")).font(k.ty.text_small_medium).color(k.c.text_base));
    let edge = crate::preview::EDGE;
    row().key("licenses-top").pin(Some(edge), Some(edge), Some(edge), None).justify_center().child(ui::popup_surface(k, bar))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{actions, init, settings};
    use std::collections::BTreeSet;

    /// The names of the packages the notices list: the unindented `name version  (licence)`
    /// lines of their "Packages (N)" section, as `tools/third_party_notices.py --check` reads
    /// them.
    fn listed(notices: &str) -> BTreeSet<String> {
        let mut lines = notices.lines().skip_while(|l| !l.starts_with("Packages (")).skip(1);
        // The rule under the heading, then a blank line.
        lines.by_ref().take_while(|l| !l.is_empty()).for_each(drop);
        lines
            .take_while(|l| !l.is_empty())
            .filter(|l| !l.starts_with(' '))
            .filter_map(|l| {
                let (name, rest) = l.split_once(' ')?;
                let version = rest.split("  (").next()?;
                let ok = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "_.+-".contains(c)) && !version.is_empty() && !version.contains(' ');
                ok.then(|| name.to_string())
            })
            .collect()
    }

    /// The names of the packages the app is built from, on every platform: its normal and
    /// build dependencies and theirs (never dev ones), less the workspace's own crates. As the
    /// script finds them, from `cargo metadata`.
    fn built_from() -> BTreeSet<String> {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let out = std::process::Command::new(&cargo)
            .args(["metadata", "--format-version", "1", "--locked"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .expect("cargo runs");
        assert!(out.status.success(), "cargo metadata failed:\n{}", String::from_utf8_lossy(&out.stderr));
        let meta: serde_json::Value = serde_json::from_slice(&out.stdout).expect("cargo metadata's JSON");
        let members: BTreeSet<&str> = meta["workspace_members"].as_array().unwrap().iter().filter_map(|m| m.as_str()).collect();
        let packages: std::collections::HashMap<&str, &serde_json::Value> = meta["packages"].as_array().unwrap().iter().map(|p| (p["id"].as_str().unwrap(), p)).collect();
        let nodes: std::collections::HashMap<&str, &serde_json::Value> = meta["resolve"]["nodes"].as_array().unwrap().iter().map(|n| (n["id"].as_str().unwrap(), n)).collect();
        let app = members.iter().copied().find(|id| packages[id]["name"] == "openexplorer").expect("the app's package");
        let (mut seen, mut stack) = (BTreeSet::new(), vec![app]);
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            for dep in nodes[id]["deps"].as_array().unwrap() {
                // Through the workspace's crates too: the cloud crates' libraries are the app's.
                if dep["dep_kinds"].as_array().unwrap().iter().any(|k| k["kind"].is_null() || k["kind"] == "build") {
                    stack.push(dep["pkg"].as_str().unwrap());
                }
            }
        }
        seen.into_iter().filter(|id| !members.contains(id)).map(|id| packages[id]["name"].as_str().unwrap().to_string()).collect()
    }

    /// The notices list exactly the packages the app is built from (by name: a new version of
    /// one keeps its licence). A dependency added or dropped without running the script fails
    /// here.
    #[test]
    fn the_notices_list_the_packages_the_app_is_built_from() {
        let (listed, built) = (listed(NOTICES), built_from());
        assert!(!listed.is_empty() && !built.is_empty(), "no packages: listed {}, built from {}", listed.len(), built.len());
        if listed != built {
            let missing: Vec<_> = built.difference(&listed).collect();
            let gone: Vec<_> = listed.difference(&built).collect();
            panic!("crates/app/THIRD-PARTY-NOTICES.txt is out of date: run python tools/third_party_notices.py\n  missing: {missing:?}\n  no longer used: {gone:?}");
        }
    }

    /// The notices show as their lines, without numbers, wrapped.
    #[test]
    fn the_notices_read_as_text() {
        let doc = preview_text::reading(NOTICES, WIDTH);
        assert!(doc.rows() > 9000, "{} rows", doc.rows());
        assert_eq!(doc.row(0).0, "Open Explorer uses the following open-source software. Their licenses follow.");
        assert!(!doc.numbered(), "no line numbers");
    }

    /// Opções open on Geral, in a window tall enough for its last group, the keyboard on Ver.
    fn options() -> rune::Runtime<State> {
        let mut s = init();
        s.settings = settings::Settings::default();
        s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::General, &s.settings))));
        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        rt.frame(1.0 / 60.0);
        // Sobre is the page's last group, under the fold.
        rt.update(|_, tx| tx.scroll_to_y("opt-main-scroll", f32::MAX));
        frames(&mut rt);
        rt
    }

    fn frames(rt: &mut rune::Runtime<State>) {
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn click(rt: &mut rune::Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key}"));
        press(rt, x, y);
    }

    fn press(rt: &mut rune::Runtime<State>, x: f32, y: f32) {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        frames(rt);
    }

    /// (the viewer open, Opções open)
    fn shown(rt: &mut rune::Runtime<State>) -> (bool, bool) {
        let mut out = (false, false);
        rt.update(|s, _| out = (s.licenses.is_some(), matches!(s.dialog, Some(actions::Dialog::Options(_)))));
        out
    }

    /// Opções › Geral's Ver opens the notices over Opções; Esc, the zoom bar's × and a press
    /// beside the sheet (over Opções or past it) close them alone, Opções staying open with the
    /// keyboard back on Ver; so does Space, as it closes the preview. Enter does nothing.
    #[test]
    fn ver_opens_the_notices_and_esc_closes_only_them() {
        let mut rt = options();
        assert_eq!(shown(&mut rt), (false, true));
        click(&mut rt, BUTTON);
        assert_eq!(shown(&mut rt), (true, true), "Ver opens the notices over Opções");
        assert!(rt.find("preview-doc-rows").is_some(), "on the sheet");
        assert!(rt.find("licenses-title").is_some(), "under their title");

        rt.key(KeyEvent::from(Key::Escape));
        frames(&mut rt);
        assert_eq!(shown(&mut rt), (false, true), "Esc closes the notices, not Opções");
        assert_eq!(rt.presented_focus_key(), Some(BUTTON), "the keyboard back on Ver");

        click(&mut rt, BUTTON);
        assert_eq!(shown(&mut rt), (true, true));
        rt.key(KeyEvent::from(Key::Enter));
        frames(&mut rt);
        assert_eq!(shown(&mut rt), (true, true), "Enter closes nothing");
        rt.key(KeyEvent::from(Key::Text(" ".into())));
        frames(&mut rt);
        assert_eq!(shown(&mut rt), (false, true), "Space closes the notices alone");

        click(&mut rt, BUTTON);
        click(&mut rt, image_zoom::CLOSE_KEY);
        assert_eq!(shown(&mut rt), (false, true), "× closes the notices alone");

        // Beside the sheet (672 pt wide, centred): over Opções' sections, then past Opções (840).
        for (x, y) in [(260.0, 400.0), (100.0, 400.0)] {
            click(&mut rt, BUTTON);
            assert_eq!(shown(&mut rt), (true, true));
            press(&mut rt, x, y);
            assert_eq!(shown(&mut rt), (false, true), "a press at {x},{y} closes the notices alone");
        }

        // With the notices closed, Esc closes Opções as before.
        rt.key(KeyEvent::from(Key::Escape));
        frames(&mut rt);
        assert_eq!(shown(&mut rt), (false, false));
    }
}
