//! The interface's words in every language Open Explorer speaks.
//!
//! Each language is one JSON file in `locales/app/` (`en.json`, `pt-BR.json`): a flat object of
//! key to message. `locales/locales.json` lists the languages. English is the source: it has
//! every key, and a message another language lacks shows in English. The build turns the files
//! into tables inside the program (Rune's `rune-i18n`), so a lookup costs an index and a key
//! missing from `en.json` fails the build:
//!
//! ```
//! use openexplorer_i18n::{t, tn, tr};
//! openexplorer_i18n::set_locale("en");
//! assert_eq!(t!("common.cancel"), "Cancel");
//! let name = "Fotos";
//! assert_eq!(tr!("common.renamed_to_name", name), "Renamed to \"Fotos\".");
//! assert_eq!(tn!("common.items", 1), "1 item");
//! assert_eq!(tn!("common.items", 3), "3 items");
//! ```
//!
//! - **Placeholders** are `{{name}}`, filled by name: `tr!("key", name)` passes the variable
//!   `name`, `tr!("key", size = format_size(b))` any value that implements `Display`. The build
//!   fails when a call passes other names than the message's placeholders (in any language), or
//!   when `t!` or `key!` name a message that has some; `cargo test -p openexplorer-i18n` checks
//!   that every language uses only the names its English message has.
//!
//! ```compile_fail,E0080
//! let nome = "Fotos";
//! openexplorer_i18n::tr!("common.renamed_to_name", nome); // the placeholder is {{name}}
//! ```
//!
//! ```compile_fail,E0080
//! openexplorer_i18n::t!("common.renamed_to_name"); // a message with a placeholder needs tr!
//! ```
//! - **Plurals**: the keys `base.one` and `base.other` make `base` a plural, read with
//!   `tn!("base", count)`; `{{count}}` is the count. A language adds the forms CLDR gives it
//!   (`base.few`, `base.many`, ...); one it lacks falls back to its own `other`. Zero reads
//!   `base.zero` where a language has one ("No files"), else `base.other` ("0 files").
//! - **Numbers**: [`decimal`] and [`grouped`] write the current language's separators.
//!
//! # Adding a language
//!
//! 1. Copy `locales/app/en.json` to `locales/app/<tag>.json` (`de.json`, `es.json`, `zh-Hans.json`)
//!    and translate the values; keep every `{{name}}` as it is.
//! 2. Add it to `locales/locales.json`: `id` (the file's name), `tag` (BCP 47), `label` (its name in
//!    its own words, as Options lists it) and `"rtl": true` for a right-to-left script.
//! 3. Add it to `[Languages]` in `installer/openexplorer.iss` when Inno Setup has it.
//!
//! `cargo test -p openexplorer-i18n -- --nocapture` prints how many messages each language still
//! lacks.
//!
//! Tests start in Portuguese (feature `test-portuguese`, which every crate turns on for its tests),
//! so they read the Portuguese words; a program starts in English until [`set_locale`].

use core::fmt::Display;
use std::sync::atomic::{AtomicU32, Ordering};

use rune_i18n::I18n;
pub use rune_i18n::{Key, LocaleInfo, PluralKey};

mod catalog {
    include!(concat!(env!("OUT_DIR"), "/i18n.rs"));
}

mod args {
    include!(concat!(env!("OUT_DIR"), "/args.rs"));
}

#[doc(hidden)]
pub use catalog::{KEYS, PLURALS};

/// Fails the build when a call to `key` passes other names than its messages' placeholders
/// (`count` aside, which `tn!` passes itself): a placeholder not passed would read as nothing.
#[doc(hidden)]
pub const fn check_args(key: &str, passed: &[&str]) {
    let used: &[&str] = match rune_i18n::find(args::ARG_KEYS, key) {
        Some(i) => args::ARG_NAMES[i],
        None => &[],
    };
    let mut i = 0;
    while i < used.len() {
        if !has(passed, used[i]) {
            panic!("this message has a placeholder the call doesn't pass");
        }
        i += 1;
    }
    let mut i = 0;
    while i < passed.len() {
        if !has(used, passed[i]) {
            panic!("the call passes a name that isn't a placeholder of this message");
        }
        i += 1;
    }
}

const fn has(names: &[&str], name: &str) -> bool {
    let mut i = 0;
    while i < names.len() {
        let (a, b) = (names[i].as_bytes(), name.as_bytes());
        if a.len() == b.len() {
            let mut j = 0;
            while j < a.len() && a[j] == b[j] {
                j += 1;
            }
            if j == a.len() {
                return true;
            }
        }
        i += 1;
    }
    false
}

static I18N: I18n = I18n::new(&catalog::CATALOG);

/// The source language: every key has a message in it.
pub const ENGLISH: &str = "en";
/// The language tests start in.
pub const PORTUGUESE: &str = "pt-BR";

/// The decimal point and the thousands separator of the current language.
static DECIMAL: AtomicU32 = AtomicU32::new('.' as u32);
static GROUP: AtomicU32 = AtomicU32::new(',' as u32);

/// The translator, started in Portuguese the first time under tests.
#[inline]
fn i18n() -> &'static I18n {
    #[cfg(any(test, feature = "test-portuguese"))]
    {
        static START: std::sync::Once = std::sync::Once::new();
        START.call_once(|| switch(I18N.find_locale(PORTUGUESE).unwrap_or(0)));
    }
    &I18N
}

fn switch(locale: usize) {
    I18N.set_locale(locale);
    let tag = I18N.locales().get(locale).map_or(ENGLISH, LocaleInfo::tag);
    let formats = rune_i18n::LocaleFormats::new(tag);
    let separator = |text: String, default: char| text.chars().find(|c| !c.is_numeric()).unwrap_or(default);
    DECIMAL.store(separator(formats.decimal(1.5, 1), '.') as u32, Ordering::Relaxed);
    GROUP.store(separator(formats.integer(1_234_567), ',') as u32, Ordering::Relaxed);
}

/// Speaks the language whose id is `id` (`"en"`, `"pt-BR"`) from now on. Returns `false`, and
/// changes nothing, for a language the program doesn't have.
pub fn set_locale(id: &str) -> bool {
    let Some(locale) = i18n().find_locale(id) else { return false };
    switch(locale);
    true
}

/// The current language.
pub fn locale() -> LocaleInfo {
    i18n().info()
}

/// Whether the current language is English, the source the others translate.
pub fn source() -> bool {
    i18n().locale() == 0
}

/// Every language the program has, English first.
pub fn locales() -> &'static [LocaleInfo] {
    I18N.locales()
}

/// The language that best matches the system's preferred languages, else English.
pub fn system_locale() -> &'static str {
    let preferred = rune_i18n::system_languages();
    let locale = I18N.negotiate(preferred.iter().map(String::as_str));
    I18N.locales().get(locale).map_or(ENGLISH, LocaleInfo::id)
}

/// The message for `key` in the current language. [`t!`] for a key known where it's written;
/// this for one kept in a table ([`key!`]).
pub fn text(key: Key) -> &'static str {
    i18n().text(key)
}

/// The message for `key` in the language whose id is `id`, whatever the current one is; in
/// English for a language the program doesn't have.
pub fn text_in(id: &str, key: Key) -> &'static str {
    let i18n = i18n();
    i18n.text_in(i18n.find_locale(id).unwrap_or(0), key)
}

/// The message for `key` in every language, English first: for reading back a name the user may
/// type in any of them.
pub fn texts(key: Key) -> impl Iterator<Item = &'static str> {
    (0..I18N.locales().len()).map(move |locale| I18N.text_in(locale, key))
}

#[doc(hidden)]
pub fn format(key: Key, args: &[(&str, &dyn Display)]) -> String {
    i18n().format(key, args)
}

#[doc(hidden)]
pub fn plural(key: PluralKey, count: u64, args: &[(&str, &dyn Display)]) -> String {
    let i18n = i18n();
    // Zero reads `base.zero` where a language has one, else `base.other` ("0 items", "0 itens"),
    // whichever form CLDR puts 0 in (Portuguese's and French's `one`).
    let template = if count == 0 { i18n.plural_form(key, rune_i18n::PluralCategory::Zero) } else { i18n.plural(key, count) };
    let mut all: Vec<(&str, &dyn Display)> = Vec::with_capacity(args.len() + 1);
    all.extend_from_slice(args);
    all.push(("count", &count));
    rune_i18n::render(template, &all)
}

/// The key called `name`, for a message without placeholders, checked when the program builds:
/// a name missing from `en.json`, or a message with placeholders, fails the build. Usable in a
/// `const` or `static`, for tables that keep keys.
#[macro_export]
macro_rules! key {
    ($key:literal) => {{
        const _: () = $crate::check_args($key, &[]);
        $crate::__key!($key)
    }};
}

#[doc(hidden)]
#[macro_export]
macro_rules! __key {
    ($key:literal) => {{
        const KEY: $crate::Key = $crate::Key::named($crate::KEYS, $key);
        KEY
    }};
}

/// The message for a key without placeholders, as a `&'static str`.
#[macro_export]
macro_rules! t {
    ($key:literal) => {
        $crate::text($crate::key!($key))
    };
}

/// The message for a key with its `{{name}}` placeholders filled, as a `String`: `tr!("key", n)`
/// passes the variable `n` as `{{n}}`, `tr!("key", size = format_size(b))` a value. The names
/// passed must be the message's placeholders, or the build fails.
#[macro_export]
macro_rules! tr {
    ($key:literal $(, $name:ident $(= $value:expr)?)* $(,)?) => {{
        const _: () = $crate::check_args($key, &[$(::core::stringify!($name)),*]);
        $crate::format($crate::__key!($key), &[$((::core::stringify!($name), &$crate::__arg!($name $(= $value)?) as &dyn ::core::fmt::Display)),*])
    }};
}

/// The plural message of `base` for `count` (`base.one`, `base.other`, ...), with `{{count}}` and
/// the other placeholders filled as [`tr!`] fills and checks them.
#[macro_export]
macro_rules! tn {
    ($key:literal, $count:expr $(, $name:ident $(= $value:expr)?)* $(,)?) => {{
        const _: () = $crate::check_args($key, &[$(::core::stringify!($name)),*]);
        const KEY: $crate::PluralKey = $crate::PluralKey::named($crate::PLURALS, $key);
        $crate::plural(KEY, ($count) as u64, &[$((::core::stringify!($name), &$crate::__arg!($name $(= $value)?) as &dyn ::core::fmt::Display)),*])
    }};
}

#[doc(hidden)]
#[macro_export]
macro_rules! __arg {
    ($name:ident) => {
        $name
    };
    ($name:ident = $value:expr) => {
        $value
    };
}

/// A number written with `.` as its decimal point (as `format!` writes it), with the current
/// language's decimal point instead: "1.45 GB" in English, "1,45 GB" in Portuguese.
pub fn decimal(text: String) -> String {
    i18n();
    match char::from_u32(DECIMAL.load(Ordering::Relaxed)) {
        Some('.') | None => text,
        Some(point) => text.replace('.', point.encode_utf8(&mut [0; 4])),
    }
}

/// `n` with its thousands grouped by the current language's separator: 1,553,451,055 in English,
/// 1.553.451.055 in Portuguese.
pub fn grouped(n: u64) -> String {
    i18n();
    let sep = char::from_u32(GROUP.load(Ordering::Relaxed)).unwrap_or(',');
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 * sep.len_utf8());
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests;
