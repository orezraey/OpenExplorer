//! The quick look at a text file (see [`crate::preview`]): Space on a text, code or Markdown
//! file shows it on a sheet over the window, between the preview's header and its zoom bar,
//! whose level is the text's size.
//!
//! A file is read whole (at most [`CAP`]) and made ready on the thread that read it: decoded
//! (a byte-order mark first, else UTF-8, else Windows-1252), told from a binary file, its tabs
//! set out as spaces, cut into rows and its code coloured. The window then builds only the
//! rows in view, so a file of 100,000 lines opens as fast as one of ten.
//!
//! Markdown up to [`MARKDOWN_CAP`] shows formatted, at reading width. Code shows coloured, line
//! by line, full width and never wrapped: a line longer than the sheet scrolls sideways. Plain
//! text (and Markdown too long to format) shows as lines with their numbers, wrapped at the
//! sheet's width, coloured as Markdown in that case. A line over [`SPLIT`] characters goes on
//! over several rows (one without a number for each [`SPLIT`] more), so a one-line 4 MB file
//! can't hold the window up; a file of over [`MAX_ROWS`] rows has no preview.

use std::borrow::Cow;
use std::cell::Cell;
use std::io::Read;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use openexplorer_i18n::t;
use rune::{Align, El, GrowthSpec, Key, KeyEvent, ScrollSpec, TextStyle, Tx, col, el, rich, row, text};
use rune_kit::syntax::{Highlight, Syntax, SyntaxTheme};
use rune_kit::{Button, ButtonVariant, IconButton, IconButtonVariant, Kit, Markdown, MarkdownStyle};

use crate::model::{Entry, Kind};
use crate::scrollbars::GUTTER;
use crate::{State, ui};

/// The most bytes of a text file the preview reads: past it, it says it's too large.
pub const CAP: u64 = 4 << 20;
/// The longest Markdown shown formatted, which lays out whole: a longer one shows as its lines.
/// Measured in an optimised build, the frame that first shows it grows with its length (1 MB
/// held the window over a second, 256 KB 0.2 s); 64 KB takes about 90 to 105 ms.
pub const MARKDOWN_CAP: usize = 64 << 10;
/// The most characters on one row: a longer line goes on over the next rows.
pub const SPLIT: usize = 1000;
/// The most rows a file shows as: the frame that first shows the rows grows with their number
/// in an optimised build (a million, about 150 to 165 ms; a 4 MB file of empty lines, 4
/// million, over half a second), so a longer one says it's too long instead.
pub const MAX_ROWS: usize = 1_000_000;
/// Columns between tab stops.
const TAB: usize = 4;

/// The text sizes the zoom bar steps through, in percent (a browser's page zoom levels).
pub const LEVELS: [u32; 13] = [50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300];
/// [`LEVELS`]' 100%.
pub const NORMAL: usize = 5;

/// The sheet's reading width, in points.
const READING_W: f32 = 640.0;
/// From the window's sides to the full-width sheet: past the arrows' chips (4 pt in, 30 wide)
/// and 10 pt more.
const SIDE: f32 = 44.0;
/// From the window's top to the sheet (under the header), and from its bottom (over the zoom bar).
const TOP: f32 = 56.0;
/// A code row's height and font size at 100%.
const ROW_H: f32 = 20.0;
const FONT: f32 = 13.0;
/// Code's padding inside the sheet, and the room between the line numbers and the code.
const CODE_PAD: f32 = 12.0;
const NUMBER_GAP: f32 = 16.0;

thread_local! {
    /// How far down document number `seq` is scrolled, for the arrow keys: (seq, offset).
    static SCROLLED: Cell<(u64, f32)> = const { Cell::new((0, 0.0)) };
}

/// What a text file is, by its name: what decides how it shows and how wide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Markdown,
    Code,
    Plain,
}

impl Form {
    /// Whether it opens at full width rather than at reading width: code does.
    pub fn wide(self) -> bool {
        self == Form::Code
    }
}

/// What a file shows as in the preview, when it's text: its type's, or Markdown's and CSV's.
/// Google's own documents aren't files to read.
pub fn form(e: &Entry) -> Option<Form> {
    if e.is_dir || e.mime.as_deref().is_some_and(|m| m.starts_with("application/vnd.google-apps.")) {
        return None;
    }
    match e.ext().as_deref() {
        Some("md" | "markdown") => return Some(Form::Markdown),
        Some("csv") => return Some(Form::Plain),
        _ => {}
    }
    match e.kind() {
        Kind::Code => Some(Form::Code),
        Kind::Text => Some(Form::Plain),
        _ => None,
    }
}

/// The language a code file is coloured as, from its name.
pub fn language(e: &Entry) -> Option<&'static str> {
    rune_kit::syntax::lang_for_path(&e.name).or_else(|| rune_kit::syntax::lang_for_path(&e.name.to_lowercase()))
}

/// A text file ready to show.
pub struct Doc {
    text: String,
    view: View,
    /// A document to read rather than a file (see [`reading`]): its sheet this many points wide.
    width: Option<f32>,
}

enum View {
    /// Formatted, from `text` as it is.
    Markdown,
    /// Rows of `text`, which has its tabs set out and no carriage returns.
    Lines(Lines),
}

struct Lines {
    rows: Vec<Row>,
    /// The code's colours, by byte range of the text, in order (its first 128 KiB: see
    /// `rune_kit::syntax`).
    highlights: Vec<Highlight>,
    /// The most columns on a row, a wide character counting two.
    widest: usize,
    /// The last line's number.
    last: u32,
    /// Text wraps at the sheet's width; code scrolls sideways.
    wrap: bool,
    /// The lines' numbers show beside them.
    numbers: bool,
}

/// A row: its bytes in the text, and its line's number on the line's first row (0 on the rows
/// that go on with a long line).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    start: u32,
    end: u32,
    number: u32,
}

impl Doc {
    /// Whether its lines show their numbers.
    #[cfg(test)]
    pub fn numbered(&self) -> bool {
        matches!(&self.view, View::Lines(l) if l.numbers)
    }

    /// Whether it shows formatted.
    #[cfg(test)]
    pub fn formatted(&self) -> bool {
        matches!(self.view, View::Markdown)
    }

    /// How many rows it shows as (none when formatted).
    #[cfg(test)]
    pub fn rows(&self) -> usize {
        match &self.view {
            View::Markdown => 0,
            View::Lines(l) => l.rows.len(),
        }
    }

    /// The text on row `i`.
    #[cfg(test)]
    pub fn row(&self, i: usize) -> (&str, u32) {
        let View::Lines(l) = &self.view else { return ("", 0) };
        let r = l.rows[i];
        (&self.text[r.start as usize..r.end as usize], r.number)
    }

    /// The colours the code has.
    #[cfg(test)]
    pub fn coloured(&self) -> bool {
        matches!(&self.view, View::Lines(l) if !l.highlights.is_empty())
    }
}

/// File `path`'s bytes for document `seq`: at most [`CAP`], and none once another file is
/// wanted (`latest` moved on).
pub fn read_file(path: &Path, latest: &AtomicU64, seq: u64) -> Result<Vec<u8>, String> {
    read_capped(path, latest, seq, CAP)
}

/// File `path`'s bytes for file `seq`, as [`read_file`] reads them, at most `cap`.
pub fn read_capped(path: &Path, latest: &AtomicU64, seq: u64, cap: u64) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|_| t!("preview.couldnt_read_this_file").to_string())?;
    let mut out = Vec::new();
    file.take(cap + 1).read_to_end(&mut out).map_err(|_| t!("preview.couldnt_read_this_file").to_string())?;
    if latest.load(Ordering::Relaxed) != seq {
        return Err(String::new());
    }
    if out.len() as u64 > cap {
        return Err(crate::preview::too_large(cap));
    }
    Ok(out)
}

/// A file's bytes made ready to show as `form`, coloured as `lang`: or why not, when they
/// aren't text. Runs on the thread that read them.
pub fn prepare(bytes: Vec<u8>, form: Form, lang: Option<&str>) -> Result<Doc, String> {
    let text = decode(bytes).ok_or_else(|| t!("preview.this_file_isnt_text").to_string())?;
    if form == Form::Markdown && text.len() <= MARKDOWN_CAP {
        return Ok(Doc { text, view: View::Markdown, width: None });
    }
    let (text, rows, widest) = index(&text);
    if rows.len() > MAX_ROWS {
        return Err(t!("preview.too_many_lines").to_string());
    }
    let last = rows.iter().map(|r| r.number).max().unwrap_or(1);
    let highlights = if form == Form::Plain { Vec::new() } else { rune_kit::syntax::Highlighter::builtin().highlight(lang, &text).to_vec() };
    // Only code keeps its lines whole; text, and Markdown too long to format, wrap.
    Ok(Doc { text, view: View::Lines(Lines { rows, highlights, widest, last, wrap: form != Form::Code, numbers: true }), width: None })
}

/// `text` as a document to read rather than a file (the app's own, such as its licenses): its
/// lines wrapped, without numbers, on a sheet `width` points wide.
pub fn reading(text: &str, width: f32) -> Doc {
    let (text, rows, widest) = index(text);
    let last = rows.iter().map(|r| r.number).max().unwrap_or(1);
    Doc { text, view: View::Lines(Lines { rows, highlights: Vec::new(), widest, last, wrap: true, numbers: false }), width: Some(width) }
}

/// `bytes` as text: by their byte-order mark (UTF-8, UTF-16), else as UTF-8, else as
/// Windows-1252. `None` when it isn't text: a NUL in it, or many control characters.
pub fn decode(bytes: Vec<u8>) -> Option<String> {
    let text = if let Some((encoding, bom)) = encoding_rs::Encoding::for_bom(&bytes) {
        encoding.decode_without_bom_handling(&bytes[bom..]).0.into_owned()
    } else {
        match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(e) => encoding_rs::WINDOWS_1252.decode_without_bom_handling(e.as_bytes()).0.into_owned(),
        }
    };
    (!binary(&text)).then_some(text)
}

/// Whether decoded text is really a binary file's: a NUL, or more than one character in ten a
/// control character other than tab, line ends, form feed and escape.
fn binary(text: &str) -> bool {
    let controls = text.bytes().filter(|&b| b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0c | 0x1b)).count();
    text.contains('\0') || controls * 10 > text.len()
}

/// `text` as it shows, and its rows: lines ended by `\n`, `\r\n` or a lone `\r` (an old
/// Mac's), tabs set out as spaces to the next stop, a line over [`SPLIT`] characters cut into
/// rows of that many. With the most columns a row has. A last line end starts no row of its own.
fn index(text: &str) -> (String, Vec<Row>, usize) {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    let mut rows = Vec::new();
    let mut widest = 0;
    let lines = text.split('\n').flat_map(|piece| piece.strip_suffix('\r').unwrap_or(piece).split('\r'));
    for (n, line) in lines.enumerate() {
        let (mut start, mut number, mut cols, mut chars) = (out.len(), n as u32 + 1, 0, 0);
        for ch in line.chars() {
            if chars == SPLIT {
                rows.push(Row { start: start as u32, end: out.len() as u32, number });
                widest = widest.max(cols);
                (start, number, cols, chars) = (out.len(), 0, 0, 0);
            }
            if ch == '\t' {
                let to = TAB - cols % TAB;
                out.extend(std::iter::repeat_n(' ', to));
                cols += to;
            } else {
                out.push(ch);
                cols += if wide(ch) { 2 } else { 1 };
            }
            chars += 1;
        }
        rows.push(Row { start: start as u32, end: out.len() as u32, number });
        widest = widest.max(cols);
        out.push('\n');
    }
    (out, rows, widest)
}

/// Whether `ch` takes two columns in a monospace font: East Asian scripts and emoji.
fn wide(ch: char) -> bool {
    matches!(ch as u32, 0x1100..=0x115f | 0x2e80..=0xa4cf | 0xac00..=0xd7a3 | 0xf900..=0xfaff | 0xfe30..=0xfe4f | 0xff00..=0xff60 | 0xffe0..=0xffe6 | 0x1f300..=0x1f64f | 0x1f900..=0x1f9ff | 0x20000..=0x3fffd)
}

/// The colours of the bytes `start..end` of the text, as spans of that row.
fn spans(highlights: &[Highlight], start: usize, end: usize, theme: &SyntaxTheme) -> Vec<rune::Span> {
    let from = highlights.partition_point(|(r, _)| r.end <= start);
    highlights[from..]
        .iter()
        .take_while(|(r, _)| r.start < end)
        .map(|(r, paint)| {
            let at: Range<usize> = r.start.max(start) - start..r.end.min(end) - start;
            theme.spans(&[(at, *paint)], 0).remove(0)
        })
        .collect()
}

/// Zoom level `level` a step up (`by` 1), down (-1), or back to 100% (0).
pub fn step(level: usize, by: i32) -> usize {
    if by == 0 { NORMAL } else { level.saturating_add_signed(by as isize).min(LEVELS.len() - 1) }
}

/// The text's size at zoom level `level` (an index of [`LEVELS`]), as a factor.
pub fn scale(level: usize) -> f32 {
    LEVELS[level.min(LEVELS.len() - 1)] as f32 / 100.0
}

/// The key of document `seq`'s scroll view: a new file scrolls from its top.
pub fn scroll_key(seq: u64) -> String {
    format!("preview-doc-{seq}")
}

/// The sheet document `seq` shows on, which `doc` finds in the state: as wide as `wide` says
/// (or as its own width, a document to read), its text at zoom level `level`.
pub fn sheet(s: &State, k: &Kit, doc: fn(&State) -> Option<&Doc>, seq: u64, level: usize, wide: bool, window: [f32; 2]) -> El {
    let Some(shown) = doc(s) else { return el() };
    let full = (window[0] - 2.0 * SIDE).max(0.0);
    let w = match shown.width {
        Some(w) => full.min(w),
        None if wide => full,
        None => full.min(READING_W),
    };
    let h = (window[1] - 2.0 * TOP).max(0.0);
    let key = scroll_key(seq);
    let inner = match &shown.view {
        View::Markdown => markdown(k, shown, seq, level, if wide { 48.0 } else { 40.0 }, &key),
        View::Lines(lines) => rows(s, k, lines, doc, seq, level, &key),
    };
    let body = col().key("preview-doc-sheet").size(w, h).clip_rounded(10.0).on_background_press(|_: &mut State| {}).child(inner);
    ui::popup_surface(k, body).absolute(((window[0] - w) / 2.0).max(0.0), TOP)
}

/// Follows document `seq`'s scroll view, for the arrow keys.
fn track(viewport: El, seq: u64) -> El {
    viewport.on_scroll_offset(move |at: rune::ScrollPos| SCROLLED.with(|s| s.set((seq, at.offset[1]))))
}

/// How far down document `seq` is scrolled: from its top until it has scrolled.
fn scrolled(seq: u64) -> f32 {
    match SCROLLED.with(Cell::get) {
        (at, y) if at == seq => y,
        _ => 0.0,
    }
}

/// Markdown, formatted, `pad` points in from the sheet's sides.
fn markdown(k: &Kit, doc: &Doc, seq: u64, level: usize, pad: f32, key: &str) -> El {
    // Built again only for another file, size, width or theme: a long one costs.
    let md = rune::memo(format!("preview-md-{seq}"), (level, pad.to_bits(), k.dark), || {
        Markdown::new(doc.text.clone())
            .style(markdown_style(k, scale(level)))
            .selectable(true)
            .on_link_tx(|_: &mut State, url: &str, tx: &mut Tx| {
                if web_link(url) {
                    let _ = tx.open_url(url);
                }
            })
            .build(k)
            .w_full()
            .min_w(0.0)
    });
    // The right gutter holds the scroll bar inside the padding.
    let page = col().w_full().pl(pad).pr((pad - GUTTER).max(0.0)).pt(32.0).pb(32.0).child(md);
    let viewport = track(col().key(key.to_string()).w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(page), seq);
    crate::scrollbars::v_bar(k, key, viewport).w_full().h_full()
}

/// Whether a file's link opens: only a web page's, never a file, another file beside it or
/// another app's scheme (`mailto:`, `ms-settings:`).
fn web_link(url: &str) -> bool {
    let scheme = |s: &str| url.get(..s.len()).is_some_and(|start| start.eq_ignore_ascii_case(s));
    scheme("https://") || scheme("http://")
}

/// Rune's Markdown look with its text `z` times its size and plain words in the text's colour,
/// its tables full width with a bold header, and faint lines around code and tables.
fn markdown_style(k: &Kit, z: f32) -> MarkdownStyle {
    let line = k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.08 });
    let body = TextStyle { size: k.ty.body.size * z, line_height: 22.4 * z, ..k.ty.body };
    let heading = |size: f32, lh: f32| TextStyle { size: size * z, weight: 600.0, line_height: lh * z, ..body };
    MarkdownStyle::from_kit(k)
        .body_font(body)
        .heading_font(1, heading(17.0, 24.0))
        .heading_font(2, heading(15.0, 24.0))
        .heading_font(3, heading(13.0, 20.0))
        .code_block_font(TextStyle { size: FONT * z, line_height: ROW_H * z, ..k.ty.mono })
        .syntax(Syntax::Variable, k.c.text_base)
        .syntax(Syntax::Property, k.c.text_base)
        .code_block(k.c.layer_01, line)
        // Tables across the page, as a README's on the web.
        .table_full_width(true)
        .table_header_weight(600.0)
        .table_rules(line)
        .table_outline(Some(line))
}

/// Lines, with their numbers unless a document to read, which `doc` finds in the state: only
/// the rows in view are built.
fn rows(s: &State, k: &Kit, lines: &Lines, doc: fn(&State) -> Option<&Doc>, seq: u64, level: usize, key: &str) -> El {
    let z = scale(level);
    let font = TextStyle { size: FONT * z, line_height: ROW_H * z, ..k.ty.mono };
    let row_h = ROW_H * z;
    // One column of the monospace font.
    let column = rune::text::advance("0000000000", font) / 10.0;
    let digits = lines.last.max(1).ilog10() as f32 + 1.0;
    let number_w = (28.0 * z).max(digits * column).ceil();
    // Plain words (names, keys) in the text's colour: Rune's theme greys them.
    let theme = SyntaxTheme::from_kit(k).with(Syntax::Variable, k.c.text_base).with(Syntax::Property, k.c.text_base);
    let (faint, ink, wrap, numbers) = (k.c.text_faint, k.c.text_base, lines.wrap, lines.numbers);
    let build = move |s: &State, i: usize| {
        let Some(doc) = doc(s) else { return el() };
        let View::Lines(lines) = &doc.view else { return el() };
        let Some(r) = lines.rows.get(i) else { return el() };
        let (start, end) = (r.start as usize, r.end as usize);
        let line = rich(&doc.text[start..end], spans(&lines.highlights, start, end, &theme)).font(font).color(ink);
        let line = if wrap { line.grow(1.0).w(0.0).min_w(0.0) } else { line.nowrap() };
        let row = if numbers {
            let number = if r.number > 0 { r.number.to_string() } else { String::new() };
            row().gap(NUMBER_GAP).child(text(number).font(font).color(faint).align(Align::End).w(number_w).min_w(number_w)).child(line)
        } else {
            row().child(line)
        };
        if wrap { row.w_full().items_start().min_h(row_h) } else { row.h(row_h) }
    };
    // The level in the keys, so rows measured at another size aren't taken as they were.
    let mut rows = col()
        .key("preview-doc-rows")
        .w_full()
        .padding(CODE_PAD)
        .growth(GrowthSpec::default())
        .virtual_rows(lines.rows.len(), row_h, move |_: &State, i| Cow::Owned(format!("{level}:{i}")), build)
        // The theme too: the rows' colours are the kit's.
        .virtual_rows_version((seq, level, k.dark));
    let viewport = col().key(key.to_string()).w_full().h_full();
    if wrap {
        let viewport = track(viewport.scroll(ScrollSpec { stick_bottom: false }).child(rows), seq);
        return crate::scrollbars::v_bar(k, key, viewport).w_full().h_full();
    }
    // Only the rows in view are laid out: the widest one sets the width, so the sideways bar
    // holds still while it scrolls.
    rows = rows.min_w(2.0 * CODE_PAD + number_w + NUMBER_GAP + lines.widest as f32 * column + 2.0);
    let viewport = track(viewport.scroll_xy().child(rows), seq);
    crate::scrollbars::xy_bars(k, key, viewport, 0.0, row_h, s.waker.clone()).w_full().h_full()
}

/// The zoom bar under a document, as Rune's under an image (`image_zoom`'s, which is its own):
/// −, the level (back to 100%), +, a divider and close, with the same keys and sizes, so it
/// sits where Rune's does. The level reads `words`; `zoom` takes a step up (1), down (-1) or
/// back to 100% (0); `close` closes what it's under.
#[allow(deprecated)]
pub fn zoom_bar(k: &Kit, words: String, zoom: fn(&mut State, i32), close: fn(&mut State, &mut Tx)) -> El {
    let tnum = k.ty.ui.features("'tnum' 1");
    let normal = t!("preview.normal_size");
    let level = Button::new(normal)
        .variant(ButtonVariant::GhostMuted)
        .size(rune_kit::ButtonSize::Small)
        .help(normal)
        .label_with(move |_, ink| text(words).font(tnum).color(ink))
        .on_press(move |s: &mut State, _: &mut Tx| zoom(s, 0))
        .build(k)
        .key("image-preview-zoom-level")
        .min_w(68.0);
    let button = |glyph, label: rune::Label, key: &'static str, by: i32| {
        IconButton::new(glyph)
            .variant(IconButtonVariant::Ghost)
            .label(rune::labels::label(label))
            .on_press(move |s: &mut State, _: &mut Tx| zoom(s, by))
            .build(k)
            .key(key)
    };
    let close = IconButton::new(k.glyph.close).variant(IconButtonVariant::Ghost).label(rune::labels::label(rune::Label::Close)).on_press(close).build(k).key(rune_kit::image_zoom::CLOSE_KEY);
    let bar = row()
        .key("image-preview-controls")
        .gap(2.0)
        .padding(2.0)
        .center_y()
        .radius(8.0)
        .fill(ui::popup_fill(k))
        .on_background_press(|_: &mut State| {})
        .child(button(k.glyph.dash, rune::Label::ZoomOut, "image-preview-zoom-out", -1))
        .child(level)
        .child(button(&rune_kit::glyphs::PLUS, rune::Label::ZoomIn, "image-preview-zoom-in", 1))
        .child(el().key("image-preview-divider").size(1.0, 16.0).mx(2.0).fill(k.c.border_base))
        .child(close);
    row().pin(Some(0.0), None, Some(0.0), Some(12.0)).justify_center().child(k.elevate(bar, &k.elevation.floating))
}

/// Document `seq`'s own keys: the arrows up and down, Page Up and Page Down, Home and End
/// scroll it; +, − and 0 (with Ctrl or not) size its text by `zoom` (see [`keys`]).
pub fn key(s: &mut State, ev: &KeyEvent, seq: u64, zoom: fn(&mut State, i32), tx: &mut Tx) -> bool {
    keys(s, ev, scroll_key(seq), scrolled(seq), zoom, tx)
}

/// The keys of a view keyed `scroll`, scrolled `y` down: the arrows up and down, Page Up and
/// Page Down, Home and End scroll it; +, − and 0 (with Ctrl or not) zoom it by `zoom`, which
/// takes a step up (1), down (-1) or back to 100% (0).
pub fn keys(s: &mut State, ev: &KeyEvent, scroll: String, y: f32, zoom: fn(&mut State, i32), tx: &mut Tx) -> bool {
    let m = ev.mods;
    if m.alt || m.logo {
        return false;
    }
    let size = match &ev.key {
        Key::Text(t) if !m.cmd && !m.ctrl => t.as_str(),
        Key::Command(c) => match c {
            '=' | '+' => "+",
            '-' | '_' => "-",
            '0' => "0",
            _ => return false,
        },
        Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Home | Key::End if m.cmd || m.ctrl => return false,
        Key::Up => {
            tx.scroll_to_y(scroll, (y - 40.0).max(0.0));
            return true;
        }
        Key::Down => {
            tx.scroll_to_y(scroll, y + 40.0);
            return true;
        }
        Key::PageUp => {
            tx.scroll_page(scroll, -1);
            return true;
        }
        Key::PageDown => {
            tx.scroll_page(scroll, 1);
            return true;
        }
        Key::Home => {
            tx.scroll_to_y(scroll, 0.0);
            return true;
        }
        Key::End => {
            tx.scroll_to_y(scroll, f32::MAX);
            return true;
        }
        _ => return false,
    };
    let by = match size {
        "+" | "=" => 1,
        "-" | "_" => -1,
        "0" => 0,
        _ => return false,
    };
    zoom(s, by);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows_of(doc: &Doc) -> Vec<(&str, u32)> {
        (0..doc.rows()).map(|i| doc.row(i)).collect()
    }

    /// UTF-8, with a byte-order mark or without; UTF-16 by its mark; Windows-1252 when it isn't
    /// UTF-8. A binary file isn't text.
    #[test]
    fn text_decodes_by_its_mark_or_its_bytes() {
        assert_eq!(decode("ação\n".as_bytes().to_vec()).as_deref(), Some("ação\n"));
        assert_eq!(decode(b"\xef\xbb\xbfa\xc3\xa7\xc3\xa3o".to_vec()).as_deref(), Some("ação"));
        let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain("ação".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(decode(utf16).as_deref(), Some("ação"));
        let utf16be: Vec<u8> = [0xfe, 0xff].into_iter().chain("ação".encode_utf16().flat_map(u16::to_be_bytes)).collect();
        assert_eq!(decode(utf16be).as_deref(), Some("ação"));
        assert_eq!(decode(b"a\xe7\xe3o".to_vec()).as_deref(), Some("ação"), "Windows-1252");
        assert_eq!(decode(b"MZ\x90\0\x03\0\0\0".to_vec()), None, "an exe");
        assert_eq!(decode(b"\x01\x02\x03\x04abcdef".to_vec()), None, "control characters");
        assert_eq!(decode(b"col1\tcol2\r\n\x1b[1mbold\x1b[0m\x0c".to_vec()).as_deref(), Some("col1\tcol2\r\n\x1b[1mbold\x1b[0m\x0c"), "tabs, escapes and form feeds are text");
    }

    /// A binary file has no preview, and says why.
    #[test]
    fn a_binary_file_isnt_text() {
        let Err(why) = prepare(vec![0, 1, 2, 3, 0, 0, 0], Form::Plain, None) else { panic!("binary shown") };
        assert_eq!(why, t!("preview.this_file_isnt_text"));
    }

    /// Rows: one a line, numbered; tabs to the next stop of four; no carriage returns; no row
    /// after the last line end.
    #[test]
    fn lines_become_numbered_rows() {
        let doc = prepare(b"fn a() {\r\n\tb();\r\n  \tc\r\n\r\n}\r\n".to_vec(), Form::Code, Some("rust")).unwrap();
        assert_eq!(rows_of(&doc), [("fn a() {", 1), ("    b();", 2), ("    c", 3), ("", 4), ("}", 5)]);
        assert!(doc.coloured(), "Rust is coloured");
        let plain = prepare(b"fn a() {}".to_vec(), Form::Plain, Some("rust")).unwrap();
        assert!(!plain.coloured(), "plain text isn't");
        assert_eq!(rows_of(&prepare(Vec::new(), Form::Plain, None).unwrap()), [("", 1)], "an empty file is one empty line");
        let old_mac = prepare(b"one\rtwo\r\rfour\r".to_vec(), Form::Plain, None).unwrap();
        assert_eq!(rows_of(&old_mac), [("one", 1), ("two", 2), ("", 3), ("four", 4)], "a lone carriage return ends a line");
        let mixed = prepare(b"a\r\nb\rc\nd".to_vec(), Form::Plain, None).unwrap();
        assert_eq!(rows_of(&mixed), [("a", 1), ("b", 2), ("c", 3), ("d", 4)]);
    }

    /// A Markdown file's links open only when they're web pages.
    #[test]
    fn only_web_links_open() {
        for yes in ["https://example.com/notes", "http://example.com", "HTTPS://example.com", "Http://example.com"] {
            assert!(web_link(yes), "{yes}");
        }
        for no in ["mailto:someone@example.com", "file:///C:/Windows/System32/calc.exe", "other.md", "./docs/other.md", "tel:+5511999999999", "ms-settings:privacy", "javascript:alert(1)", ""] {
            assert!(!web_link(no), "{no}");
        }
    }

    /// The arrow keys scroll from where this file is, not from where the one before it was.
    #[test]
    fn another_files_scroll_doesnt_carry_over() {
        SCROLLED.with(|s| s.set((7, 6000.0)));
        assert_eq!(scrolled(7), 6000.0);
        assert_eq!(scrolled(8), 0.0, "the next file starts at its top");
    }

    /// A line longer than [`SPLIT`] characters goes on over rows without a number, cut between
    /// characters, never inside one.
    #[test]
    fn a_long_line_goes_on_over_rows() {
        let long = "é".repeat(SPLIT * 2 + 5);
        let doc = prepare(format!("{long}\nend").into_bytes(), Form::Code, Some("json")).unwrap();
        let rows = rows_of(&doc);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows.iter().map(|(t, n)| (t.chars().count(), *n)).collect::<Vec<_>>(), [(SPLIT, 1), (SPLIT, 0), (5, 0), (3, 2)]);
        let View::Lines(lines) = &doc.view else { panic!("not lines") };
        assert_eq!(lines.widest, SPLIT);
        // A 4 MB minified file is a few thousand rows, not one.
        let one_line = "{\"a\":1},".repeat((CAP as usize) / 8);
        let doc = prepare(one_line.into_bytes(), Form::Code, Some("json")).unwrap();
        assert_eq!(doc.rows(), (CAP as usize).div_ceil(SPLIT));
    }

    /// Up to [`MAX_ROWS`] rows show; a file of more says it's too long.
    #[test]
    fn too_many_lines_have_no_preview() {
        assert_eq!(prepare("\n".repeat(MAX_ROWS).into_bytes(), Form::Plain, None).map(|d| d.rows()), Ok(MAX_ROWS));
        let Err(why) = prepare("\n".repeat(MAX_ROWS + 1).into_bytes(), Form::Plain, None) else { panic!("shown") };
        assert_eq!(why, t!("preview.too_many_lines"));
    }

    /// Markdown shows formatted up to [`MARKDOWN_CAP`]; longer, as its lines, wrapped as text
    /// is (only code keeps its lines whole).
    #[test]
    fn long_markdown_shows_as_lines() {
        let short = prepare(b"# Title\n\nText.".to_vec(), Form::Markdown, Some("markdown")).unwrap();
        assert!(short.formatted());
        let mut long = "# Title\n\n".to_string();
        while long.len() <= MARKDOWN_CAP {
            long.push_str("A paragraph of text that goes on and on.\n\n");
        }
        let long = prepare(long.into_bytes(), Form::Markdown, Some("markdown")).unwrap();
        assert!(!long.formatted());
        assert_eq!(long.row(0), ("# Title", 1));
        assert!(matches!(&long.view, View::Lines(l) if l.wrap), "wrapped");
        assert!(long.coloured(), "coloured as Markdown");
        let code = prepare(b"fn a() {}".to_vec(), Form::Code, Some("rust")).unwrap();
        assert!(matches!(&code.view, View::Lines(l) if !l.wrap), "code isn't wrapped");
    }

    /// Colours cut at a row's edges: a comment over two lines colours each row's part of it.
    #[test]
    fn colours_cut_at_the_rows() {
        let doc = prepare(b"/* one\ntwo */ x".to_vec(), Form::Code, Some("rust")).unwrap();
        let View::Lines(lines) = &doc.view else { panic!("not lines") };
        let theme = SyntaxTheme::neutral(false);
        let first = spans(&lines.highlights, lines.rows[0].start as usize, lines.rows[0].end as usize, &theme);
        assert_eq!((first[0].start, first[0].end), (0, 6), "the comment to the row's end: {first:?}");
        let second = spans(&lines.highlights, lines.rows[1].start as usize, lines.rows[1].end as usize, &theme);
        assert_eq!(second[0].start, 0, "{second:?}");
    }

    /// Which files are text: code, text, Markdown and CSV; not folders, archives, programs,
    /// images or Google's documents.
    #[test]
    fn which_files_are_text() {
        let e = |name: &str| Entry { id: name.into(), name: name.into(), is_dir: !name.contains('.'), size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        assert_eq!(form(&e("a.rs")), Some(Form::Code));
        assert_eq!(form(&e("a.json")), Some(Form::Code));
        assert_eq!(form(&e("a.txt")), Some(Form::Plain));
        assert_eq!(form(&e("a.log")), Some(Form::Plain));
        assert_eq!(form(&e("a.csv")), Some(Form::Plain));
        assert_eq!(form(&e("README.md")), Some(Form::Markdown));
        assert_eq!(form(&e("notes.MARKDOWN")), Some(Form::Markdown));
        for not in ["Fotos", "a.zip", "a.exe", "a.png", "a.pdf", "a.docx"] {
            assert_eq!(form(&e(not)), None, "{not}");
        }
        let sheet = Entry { mime: Some("application/vnd.google-apps.spreadsheet".into()), ..e("Budget.csv") };
        assert_eq!(form(&sheet), None);
        assert_eq!(language(&e("a.rs")), Some("rust"));
        assert_eq!(language(&e("README.MD")), Some("markdown"));
        assert_eq!(language(&e("a.txt")), None);
    }
}
