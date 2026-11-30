//! Interface language: English and Croatian.
//!
//! Every user-visible string lives in a compile-time table made with
//! [`texts!`]: an enum of keys, each with its English and its Croatian text,
//! side by side. A missing translation is a compile error (the macro wants
//! both), and `tests::every_text_has_both_languages` checks that no Croatian
//! text is empty and that both texts of a key have the same placeholders.
//!
//! * A lookup ([`Text::get`], [`t`]) is an atomic load and an array index;
//!   it returns a `&'static str`, so static strings never allocate.
//! * Placeholders `{0}`, `{1}`, ... are filled by [`fill`] / [`Text::fill`].
//! * Counts use [`plurals!`] tables: English has one form for 1 and one for
//!   everything else; Croatian three (1, 21, 31 ...: "stranica"; 2-4, 22-24
//!   ...: "stranice"; 0, 5-20, 25-30 ...: "stranica").
//! * Numbers shown to the user go through [`num`], [`percent`], [`bytes`] and
//!   [`date`] (Croatian: decimal comma, "125 %", "21.11.2026.").
//!
//! The language is process-wide ([`set_lang`]); switching it bumps
//! [`crate::theme::generation`], which is part of `UiKey`, so egui runs once
//! more and everything is shown in the new language.

use std::sync::atomic::{AtomicU8, Ordering};

pub mod common;

/// The text tables of the feature modules, checked by
/// `tests::every_text_has_both_languages`.
#[cfg(test)]
pub const TABLE_CHECKS: &[fn()] = &[
    crate::settings::dialog::check_texts,
    crate::password::check_texts,
    crate::nav::check_texts,
    crate::signatures::text::check_texts,
    crate::startup::check_texts,
    crate::install::text::check_texts,
    crate::print::text::check_texts,
    crate::pagetools::text::check_texts,
    crate::prepress::check_texts,
    crate::edit::text::check_texts,
    crate::annot_text::check_texts,
    crate::tabbar::text::check_texts,
    crate::filewatch::check_texts,
    crate::docinfo::check_texts,
    crate::readmode::check_texts,
    crate::layers_panel::check_texts,
    crate::docextras_text::check_texts,
    crate::app::device_check_texts,
    crate::ocr_ui::text::check_texts,
    crate::updater_ui::check_texts,
    crate::session::check_texts,
    crate::recovery::check_texts,
    crate::present::check_texts,
    crate::viewtools::check_texts,
    crate::search_scope::check_texts,
    crate::workflow::check_texts,
    crate::content_tool_ui::check_texts,
];

/// An interface language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum Lang {
    #[default]
    En = 0,
    Hr = 1,
}

impl Lang {
    /// `en` / `hr` (command line, settings file).
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Hr => "hr",
        }
    }

    pub fn from_code(s: &str) -> Option<Lang> {
        match s.trim().to_ascii_lowercase().as_str() {
            "en" | "english" => Some(Lang::En),
            "hr" | "hrvatski" | "croatian" => Some(Lang::Hr),
            _ => None,
        }
    }

    /// The language's own name ("English", "Hrvatski"), the same in every
    /// interface language.
    pub fn native_name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::Hr => "Hrvatski",
        }
    }
}

#[cfg(not(test))]
static LANG: AtomicU8 = AtomicU8::new(Lang::En as u8);

// Tests run in parallel threads: each has its own language.
#[cfg(test)]
thread_local! {
    static LANG: AtomicU8 = const { AtomicU8::new(Lang::En as u8) };
}

#[inline]
fn lang_cell<R>(f: impl FnOnce(&AtomicU8) -> R) -> R {
    #[cfg(test)]
    return LANG.with(f);
    #[cfg(not(test))]
    f(&LANG)
}

/// The interface language.
#[inline]
pub fn lang() -> Lang {
    if lang_cell(|c| c.load(Ordering::Relaxed)) == Lang::Hr as u8 {
        Lang::Hr
    } else {
        Lang::En
    }
}

/// Switch the interface language (takes effect on egui's next run, which
/// the change of [`crate::theme::generation`] causes).
pub fn set_lang(l: Lang) {
    if lang_cell(|c| c.swap(l as u8, Ordering::Relaxed)) != l as u8 {
        crate::theme::bump_generation();
    }
}

/// The Windows user interface language, as far as this program speaks it.
pub fn system_lang() -> Lang {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetUserDefaultUILanguage() -> u16;
        }
        // SAFETY: no arguments, returns a LANGID.
        let id = unsafe { GetUserDefaultUILanguage() };
        lang_of_langid(id)
    }
    #[cfg(not(windows))]
    {
        let v = std::env::var("LC_ALL").or_else(|_| std::env::var("LANG")).unwrap_or_default();
        if v.to_ascii_lowercase().starts_with("hr") {
            Lang::Hr
        } else {
            Lang::En
        }
    }
}

/// Croatian for the LANGIDs of Croatian (Croatia, 0x041A) and Croatian
/// (Bosnia and Herzegovina, 0x101A); English for everything else (primary
/// language 0x1A is shared with Serbian and Bosnian).
pub fn lang_of_langid(id: u16) -> Lang {
    match id {
        0x041A | 0x101A => Lang::Hr,
        _ => Lang::En,
    }
}

/// A table of texts made by [`texts!`].
#[allow(dead_code)]
pub trait Text: Copy + 'static {
    /// Every key, for tests.
    const ALL: &'static [Self];
    /// Name of the table, for test messages.
    const TABLE: &'static str;
    /// `[English, Croatian]`.
    fn pair(self) -> &'static [&'static str; 2];
    fn name(self) -> &'static str;

    /// The text in the interface language.
    #[inline]
    fn get(self) -> &'static str {
        self.pair()[lang() as usize]
    }

    fn get_in(self, l: Lang) -> &'static str {
        self.pair()[l as usize]
    }

    /// The text with `{0}`, `{1}`, ... replaced by `values`.
    fn fill(self, values: &[&dyn std::fmt::Display]) -> String {
        fill(self.get(), values)
    }
}

/// The text of `k` in the interface language.
#[inline]
pub fn t<K: Text>(k: K) -> &'static str {
    k.get()
}

/// Defines a text table: an enum of keys with their English and Croatian
/// texts.
///
/// ```ignore
/// crate::l10n::texts! { pub enum T {
///     Open = "Open…", "Otvori…";
/// } }
/// ```
macro_rules! texts {
    ($vis:vis enum $name:ident { $($key:ident = $en:expr, $hr:expr;)* }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        #[allow(dead_code)]
        $vis enum $name { $($key,)* }

        impl $name {
            const STRINGS: &'static [[&'static str; 2]] = &[$([$en, $hr],)*];
            #[allow(dead_code)]
            const NAMES: &'static [&'static str] = &[$(stringify!($key),)*];
        }

        // A key without its Croatian text, or with other placeholders than
        // the English one, does not compile.
        const _: () = {
            let s = $name::STRINGS;
            let mut i = 0;
            while i < s.len() {
                assert!($crate::l10n::pair_ok(s[i][0], s[i][1]), "a text lacks its translation or its placeholders differ");
                i += 1;
            }
        };

        impl $crate::l10n::Text for $name {
            const ALL: &'static [Self] = &[$($name::$key,)*];
            const TABLE: &'static str = stringify!($name);
            #[inline]
            fn pair(self) -> &'static [&'static str; 2] {
                &Self::STRINGS[self as usize]
            }
            fn name(self) -> &'static str {
                Self::NAMES[self as usize]
            }
        }
    };
}
pub(crate) use texts;

/// A table of counted texts: English one/other, Croatian one/few/many. Each
/// form may contain `{0}` (the count) and further placeholders.
///
/// ```ignore
/// crate::l10n::plurals! { pub enum N {
///     Pages = ["{0} page", "{0} pages"], ["{0} stranica", "{0} stranice", "{0} stranica"];
/// } }
/// ```
macro_rules! plurals {
    ($vis:vis enum $name:ident { $($key:ident = [$en1:expr, $en2:expr], [$hr1:expr, $hr2:expr, $hr5:expr];)* }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        #[allow(dead_code)]
        $vis enum $name { $($key,)* }

        impl $name {
            const FORMS: &'static [([&'static str; 2], [&'static str; 3])] = &[$(([$en1, $en2], [$hr1, $hr2, $hr5]),)*];
            #[allow(dead_code)]
            const NAMES: &'static [&'static str] = &[$(stringify!($key),)*];
        }

        const _: () = {
            let s = $name::FORMS;
            let mut i = 0;
            while i < s.len() {
                let (en, hr) = (s[i].0, s[i].1);
                assert!(
                    $crate::l10n::pair_ok(en[0], en[1]) && $crate::l10n::pair_ok(en[0], hr[0])
                        && $crate::l10n::pair_ok(en[0], hr[1]) && $crate::l10n::pair_ok(en[0], hr[2]),
                    "a counted text lacks a form or its placeholders differ"
                );
                i += 1;
            }
        };

        impl $crate::l10n::Plural for $name {
            const ALL: &'static [Self] = &[$($name::$key,)*];
            const TABLE: &'static str = stringify!($name);
            fn forms(self) -> (&'static [&'static str; 2], &'static [&'static str; 3]) {
                let f = &Self::FORMS[self as usize];
                (&f.0, &f.1)
            }
            fn name(self) -> &'static str {
                Self::NAMES[self as usize]
            }
        }
    };
}
pub(crate) use plurals;

/// A table made by [`plurals!`].
#[allow(dead_code)]
pub trait Plural: Copy + 'static {
    const ALL: &'static [Self];
    const TABLE: &'static str;
    fn forms(self) -> (&'static [&'static str; 2], &'static [&'static str; 3]);
    fn name(self) -> &'static str;

    /// The form for `n` in language `l`.
    fn form_in(self, l: Lang, n: u64) -> &'static str {
        let (en, hr) = self.forms();
        match l {
            Lang::En => en[usize::from(n != 1)],
            Lang::Hr => hr[hr_form(n)],
        }
    }

    /// The form for `n`, `{0}` replaced by `n` and `{1}`... by `more`.
    fn count(self, n: u64, more: &[&dyn std::fmt::Display]) -> String {
        let mut values: Vec<&dyn std::fmt::Display> = Vec::with_capacity(1 + more.len());
        values.push(&n);
        values.extend_from_slice(more);
        fill(self.form_in(lang(), n), &values)
    }
}

/// Bit `i` set for each placeholder `{i}` (i < 32) in `s` (compile time).
pub const fn placeholder_mask(s: &str) -> u32 {
    let b = s.as_bytes();
    let mut mask = 0u32;
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'{' {
            let mut j = i + 1;
            let mut n = 0u32;
            while j < b.len() && b[j].is_ascii_digit() {
                n = n * 10 + (b[j] - b'0') as u32;
                j += 1;
            }
            if j > i + 1 && j < b.len() && b[j] == b'}' && n < 32 {
                mask |= 1 << n;
            }
        }
        i += 1;
    }
    mask
}

const fn is_blank(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_whitespace() {
            return false;
        }
        i += 1;
    }
    true
}

/// Both texts of a key are there and have the same placeholders.
pub const fn pair_ok(en: &str, hr: &str) -> bool {
    !is_blank(en) && !is_blank(hr) && placeholder_mask(en) == placeholder_mask(hr)
}

/// Croatian plural form of `n`: 0 = one (1, 21, 101), 1 = few (2-4, 22-24),
/// 2 = many (0, 5-20, 25-30, 111-114).
pub fn hr_form(n: u64) -> usize {
    let (d, h) = (n % 10, n % 100);
    if d == 1 && h != 11 {
        0
    } else if (2..=4).contains(&d) && !(12..=14).contains(&h) {
        1
    } else {
        2
    }
}

/// `template` with `{0}`, `{1}`, ... replaced by `values` (one pass; a mark
/// without a value stays as it is).
pub fn fill(template: &str, values: &[&dyn std::fmt::Display]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(template.len() + 16 * values.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let close = after.find('}');
        let index = close.and_then(|c| after[..c].parse::<usize>().ok());
        match (close, index.and_then(|i| values.get(i))) {
            (Some(c), Some(v)) => {
                let _ = write!(out, "{v}");
                rest = &after[c + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The placeholder numbers in `s`, sorted (`{0}`, `{1}`, ...).
#[cfg(test)]
pub fn placeholders(s: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        if let Some(c) = after.find('}') {
            if let Ok(i) = after[..c].parse::<usize>() {
                out.push(i);
            }
        }
        rest = after;
    }
    out.sort_unstable();
    out.dedup();
    out
}

// ------------------------------------------------------------------ numbers

/// `v` with `decimals` digits after the decimal separator of the interface
/// language ("1.5" / "1,5").
pub fn num(v: f64, decimals: usize) -> String {
    num_in(lang(), v, decimals)
}

pub fn num_in(l: Lang, v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    match l {
        Lang::En => s,
        Lang::Hr => s.replace('.', ","),
    }
}

/// A percentage: "125%" / "125 %" (no decimals).
pub fn percent(p: f64) -> String {
    percent_in(lang(), p)
}

pub fn percent_in(l: Lang, p: f64) -> String {
    match l {
        Lang::En => format!("{p:.0}%"),
        Lang::Hr => format!("{p:.0}\u{a0}%"),
    }
}

/// Writes a percentage into `out` (no allocation once `out` has room).
pub fn write_percent(out: &mut String, p: f64) {
    use std::fmt::Write;
    let _ = match lang() {
        Lang::En => write!(out, "{p:.0}%"),
        Lang::Hr => write!(out, "{p:.0}\u{a0}%"),
    };
}

plurals! { enum Units {
    Bytes = ["{0} byte", "{0} bytes"], ["{0} bajt", "{0} bajta", "{0} bajtova"];
} }

/// A file size: "512 bytes", "1.5 MB" / "512 bajtova", "1,5 MB".
pub fn bytes(b: u64) -> String {
    bytes_in(lang(), b)
}

pub fn bytes_in(l: Lang, b: u64) -> String {
    const UNITS: [&str; 4] = ["", "KB", "MB", "GB"];
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        fill(Units::Bytes.form_in(l, b), &[&b])
    } else {
        format!("{} {}", num_in(l, v, 1), UNITS[u])
    }
}

/// A calendar date in language `l`: "2026-11-21" / "21.11.2026.".
pub fn date_in(l: Lang, year: i32, month: u32, day: u32) -> String {
    match l {
        Lang::En => format!("{year:04}-{month:02}-{day:02}"),
        Lang::Hr => format!("{day:02}.{month:02}.{year:04}."),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    /// Counts the allocations of the threads that ask for it (tests only).
    struct Counting;

    thread_local! {
        static COUNTING: Cell<bool> = const { Cell::new(false) };
        static COUNT: Cell<usize> = const { Cell::new(0) };
    }

    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if COUNTING.try_with(|c| c.get()).unwrap_or(false) {
                let _ = COUNT.try_with(|n| n.set(n.get() + 1));
            }
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            if COUNTING.try_with(|c| c.get()).unwrap_or(false) {
                let _ = COUNT.try_with(|n| n.set(n.get() + 1));
            }
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }

    #[global_allocator]
    static ALLOCATOR: Counting = Counting;

    /// How many allocations `f` makes on this thread.
    pub fn count_allocations(f: impl FnOnce()) -> usize {
        COUNT.with(|n| n.set(0));
        COUNTING.with(|c| c.set(true));
        f();
        COUNTING.with(|c| c.set(false));
        COUNT.with(|n| n.get())
    }

    /// Checks one table: both texts present, the same placeholders.
    pub fn check_table<K: Text>() {
        for &k in K::ALL {
            let [en, hr] = *k.pair();
            assert!(!en.trim().is_empty(), "{}::{} has no English text", K::TABLE, k.name());
            assert!(!hr.trim().is_empty(), "{}::{} has no Croatian text", K::TABLE, k.name());
            assert_eq!(placeholders(en), placeholders(hr), "{}::{}: placeholders differ: {en:?} / {hr:?}", K::TABLE, k.name());
            assert!(!hr.contains('"') && !hr.contains('\u{201D}'), "{}::{}: Croatian uses „…“ quotes: {hr:?}", K::TABLE, k.name());
        }
    }

    pub fn check_plurals<K: Plural>() {
        for &k in K::ALL {
            let (en, hr) = k.forms();
            let all: Vec<&str> = en.iter().chain(hr.iter()).copied().collect();
            let want = placeholders(all[0]);
            for f in &all {
                assert!(!f.trim().is_empty(), "{}::{} has an empty form", K::TABLE, k.name());
                assert_eq!(placeholders(f), want, "{}::{}: placeholders differ in {f:?}", K::TABLE, k.name());
            }
        }
    }

    /// Every table of the program. (The macros also refuse to compile a
    /// table with a missing text; this names the key.)
    #[test]
    fn every_text_has_both_languages() {
        check_table::<common::T>();
        check_plurals::<common::N>();
        check_plurals::<Units>();
        for check in crate::l10n::TABLE_CHECKS {
            check();
        }
    }

    #[test]
    fn croatian_plural_forms() {
        let f = |n| Units::Bytes.form_in(Lang::Hr, n);
        assert_eq!([f(1), f(2), f(4), f(5), f(11), f(12), f(14), f(21), f(22), f(25), f(0), f(101), f(111), f(112)], [
            "{0} bajt", "{0} bajta", "{0} bajta", "{0} bajtova", "{0} bajtova", "{0} bajtova", "{0} bajtova", "{0} bajt",
            "{0} bajta", "{0} bajtova", "{0} bajtova", "{0} bajt", "{0} bajtova", "{0} bajtova"
        ]);
        assert_eq!(Units::Bytes.form_in(Lang::En, 1), "{0} byte");
        assert_eq!(Units::Bytes.form_in(Lang::En, 0), "{0} bytes");
    }

    #[test]
    fn fill_and_numbers() {
        assert_eq!(fill("a {0} b {1} {0}", &[&"x", &7]), "a x b 7 x");
        assert_eq!(fill("{x} {9} {", &[&1]), "{x} {9} {");
        assert_eq!(placeholders("{1} a {0} {1} {x}"), vec![0, 1]);
        assert_eq!(bytes_in(Lang::En, 512), "512 bytes");
        assert_eq!(bytes_in(Lang::En, 1536), "1.5 KB");
        assert_eq!(bytes_in(Lang::Hr, 1536), "1,5 KB");
        assert_eq!(bytes_in(Lang::Hr, 34_859_340), "33,2 MB");
        assert_eq!(bytes_in(Lang::Hr, 2), "2 bajta");
        assert_eq!(percent_in(Lang::En, 125.0), "125%");
        assert_eq!(percent_in(Lang::Hr, 125.0), "125\u{a0}%");
        assert_eq!(date_in(Lang::Hr, 2026, 3, 7), "07.03.2026.");
        assert_eq!(date_in(Lang::En, 2026, 3, 7), "2026-03-07");
        assert_eq!(lang_of_langid(0x041A), Lang::Hr);
        assert_eq!(lang_of_langid(0x081A), Lang::En, "Serbian (Latin)");
        assert_eq!(lang_of_langid(0x0409), Lang::En);
    }
}
