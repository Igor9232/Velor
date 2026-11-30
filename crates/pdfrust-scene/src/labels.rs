//! Page labels (`/PageLabels`): the names pages are shown by ("iii",
//! "A-4", "12"), and the reverse, a typed label to a page.

use hayro_interpret::hayro_syntax::object::String as PdfString;
use hayro_interpret::hayro_syntax::object::{Dict, Name, Object};
use hayro_interpret::hayro_syntax::Pdf;

use crate::nav::{text_string, tree_entries, TreeKey, TreeKind};

/// Label ranges read at most.
const MAX_RANGES: usize = 100_000;
/// Numbers above this are written in decimal whatever the style (a roman
/// or letter label of a huge number would be a huge string).
const MAX_STYLED: u32 = 100_000;
/// Characters kept of a prefix.
const MAX_PREFIX: usize = 200;

/// The numbering style of a range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LabelStyle {
    /// `/D`: 1, 2, 3.
    Decimal,
    /// `/R`: I, II, III.
    RomanUpper,
    /// `/r`: i, ii, iii.
    RomanLower,
    /// `/A`: A..Z, AA..ZZ, AAA...
    LettersUpper,
    /// `/a`.
    LettersLower,
    /// No `/S`: the prefix alone.
    None,
}

/// One range of the page label number tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelRange {
    /// First page (0-based) of the range.
    pub start_page: usize,
    pub style: LabelStyle,
    pub prefix: String,
    /// `/St`: the number of its first page (at least 1).
    pub first: u32,
}

/// The page labels of a document. Without `/PageLabels` every page is its
/// 1-based number.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageLabels {
    ranges: Vec<LabelRange>,
    page_count: usize,
}

impl PageLabels {
    /// Labels from `ranges` (sorted, the first must start at page 0 to
    /// count: pages before the first range have no label and show their
    /// number).
    pub fn new(mut ranges: Vec<LabelRange>, page_count: usize) -> Self {
        ranges.retain(|r| r.start_page < page_count.max(1));
        ranges.sort_by_key(|r| r.start_page);
        ranges.dedup_by_key(|r| r.start_page);
        Self { ranges, page_count }
    }

    pub fn ranges(&self) -> &[LabelRange] {
        &self.ranges
    }

    /// Whether the document defines labels at all.
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn page_count(&self) -> usize {
        self.page_count
    }

    /// The range of `page` and the end (exclusive) of that range.
    fn range_of(&self, page: usize) -> Option<(&LabelRange, usize)> {
        let i = self.ranges.partition_point(|r| r.start_page <= page).checked_sub(1)?;
        let end = self.ranges.get(i + 1).map_or(self.page_count, |r| r.start_page);
        Some((&self.ranges[i], end))
    }

    /// The label of `page` (0-based); its 1-based number where no range
    /// applies.
    pub fn label(&self, page: usize) -> String {
        match self.range_of(page) {
            Some((r, _)) => {
                let n = r.first as u64 + (page - r.start_page) as u64;
                let n = u32::try_from(n).unwrap_or(u32::MAX);
                format!("{}{}", r.prefix, number(r.style, n))
            }
            None => (page + 1).to_string(),
        }
    }

    /// Whether the label of `page` is something other than its number
    /// (the page box then shows "label (n / total)").
    pub fn differs_from_number(&self, page: usize) -> bool {
        self.label(page) != (page + 1).to_string()
    }

    /// The page a typed label stands for: a label, exactly (then ignoring
    /// case), else a 1-based page number. Surrounding space is ignored.
    pub fn find(&self, typed: &str) -> Option<usize> {
        let t = typed.trim();
        if t.is_empty() {
            return None;
        }
        if let Some(p) = self.find_label(t, false).or_else(|| self.find_label(t, true)) {
            return Some(p);
        }
        let n: usize = t.parse().ok()?;
        (1..=self.page_count).contains(&n).then(|| n - 1)
    }

    fn find_label(&self, t: &str, fold: bool) -> Option<usize> {
        for (i, r) in self.ranges.iter().enumerate() {
            let end = self.ranges.get(i + 1).map_or(self.page_count, |n| n.start_page);
            let rest = if fold {
                let lower = t.to_lowercase();
                let prefix = r.prefix.to_lowercase();
                lower.strip_prefix(prefix.as_str()).map(|s| s.to_owned())
            } else {
                t.strip_prefix(r.prefix.as_str()).map(|s| s.to_owned())
            };
            let Some(rest) = rest else { continue };
            let n = match r.style {
                LabelStyle::None => {
                    if rest.is_empty() && end > r.start_page {
                        return Some(r.start_page);
                    }
                    continue;
                }
                style => match parse_number(style, &rest, fold) {
                    Some(n) => n,
                    None => continue,
                },
            };
            if n < r.first as u64 || n > u32::MAX as u64 {
                continue;
            }
            let page = r.start_page as u64 + (n - r.first as u64);
            if page >= end as u64 {
                continue;
            }
            // Only the label as it is written ("03" is not "3").
            let canonical = number(r.style, n as u32);
            if if fold { canonical.to_lowercase() == rest.to_lowercase() } else { canonical == rest } {
                return Some(page as usize);
            }
        }
        None
    }
}

/// `n` in `style`.
fn number(style: LabelStyle, n: u32) -> String {
    if n > MAX_STYLED && style != LabelStyle::None {
        return n.to_string();
    }
    match style {
        LabelStyle::Decimal => n.to_string(),
        LabelStyle::RomanUpper => roman(n),
        LabelStyle::RomanLower => roman(n).to_lowercase(),
        LabelStyle::LettersUpper => letters(n),
        LabelStyle::LettersLower => letters(n).to_lowercase(),
        LabelStyle::None => String::new(),
    }
}

fn roman(mut n: u32) -> String {
    if n == 0 {
        return "0".to_owned();
    }
    const T: [(u32, &str); 13] =
        [(1000, "M"), (900, "CM"), (500, "D"), (400, "CD"), (100, "C"), (90, "XC"), (50, "L"), (40, "XL"), (10, "X"), (9, "IX"), (5, "V"), (4, "IV"), (1, "I")];
    let mut s = String::new();
    for (v, r) in T {
        while n >= v {
            s.push_str(r);
            n -= v;
        }
    }
    s
}

/// A, B, ..., Z, AA, BB, ..., ZZ, AAA, ... (ISO 32000-1, 12.4.2).
fn letters(n: u32) -> String {
    if n == 0 {
        return "0".to_owned();
    }
    let ch = (b'A' + ((n - 1) % 26) as u8) as char;
    std::iter::repeat_n(ch, ((n - 1) / 26 + 1) as usize).collect()
}

/// The number a label body stands for in `style` (`fold`: any case).
fn parse_number(style: LabelStyle, s: &str, fold: bool) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    // Decimal overflow and huge numbers: written in decimal by `number`.
    if style != LabelStyle::Decimal && s.bytes().all(|b| b.is_ascii_digit()) {
        let n: u64 = s.parse().ok()?;
        return (n > MAX_STYLED as u64).then_some(n);
    }
    match style {
        LabelStyle::Decimal => s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse().ok()).flatten(),
        LabelStyle::RomanUpper | LabelStyle::RomanLower => {
            let ok_case = fold || if style == LabelStyle::RomanUpper { s.chars().all(|c| c.is_ascii_uppercase()) } else { s.chars().all(|c| c.is_ascii_lowercase()) };
            if !ok_case || s.len() > 64 {
                return None;
            }
            let u = s.to_ascii_uppercase();
            let mut total = 0u64;
            let mut prev = 0u64;
            for c in u.chars().rev() {
                let v = match c {
                    'I' => 1,
                    'V' => 5,
                    'X' => 10,
                    'L' => 50,
                    'C' => 100,
                    'D' => 500,
                    'M' => 1000,
                    _ => return None,
                };
                if v < prev {
                    total = total.checked_sub(v)?;
                } else {
                    total += v;
                    prev = v;
                }
            }
            // Only the canonical spelling.
            (roman(total as u32) == u).then_some(total)
        }
        LabelStyle::LettersUpper | LabelStyle::LettersLower => {
            let first = s.chars().next()?;
            let ok_case = fold || if style == LabelStyle::LettersUpper { first.is_ascii_uppercase() } else { first.is_ascii_lowercase() };
            if !ok_case || !first.is_ascii_alphabetic() || !s.chars().all(|c| c == first) {
                return None;
            }
            let k = (first.to_ascii_uppercase() as u8 - b'A') as u64;
            Some((s.chars().count() as u64 - 1) * 26 + k + 1)
        }
        LabelStyle::None => None,
    }
}

pub(crate) fn read(pdf: &Pdf) -> PageLabels {
    let xref = pdf.xref();
    let page_count = pdf.pages().len();
    let Some(tree) = xref.get::<Dict<'_>>(xref.root_id()).and_then(|c| c.get::<Dict<'_>>(b"PageLabels")) else {
        return PageLabels { ranges: Vec::new(), page_count };
    };
    let mut ranges = Vec::new();
    for (k, v) in tree_entries(xref, &tree, TreeKind::Numbers, MAX_RANGES) {
        let (TreeKey::Num(start), Object::Dict(d)) = (k, v) else { continue };
        if start < 0 {
            continue;
        }
        let style = match d.get::<Name<'_>>(b"S").as_deref() {
            Some(b"D") => LabelStyle::Decimal,
            Some(b"R") => LabelStyle::RomanUpper,
            Some(b"r") => LabelStyle::RomanLower,
            Some(b"A") => LabelStyle::LettersUpper,
            Some(b"a") => LabelStyle::LettersLower,
            _ => LabelStyle::None,
        };
        let prefix: String = d
            .get::<PdfString<'_>>(b"P")
            .map(|p| text_string(&p).chars().filter(|c| !c.is_control()).take(MAX_PREFIX).collect())
            .unwrap_or_default();
        let first = d.get::<i64>(b"St").filter(|s| *s >= 1).map_or(1, |s| s.min(u32::MAX as i64) as u32);
        ranges.push(LabelRange { start_page: usize::try_from(start).unwrap_or(usize::MAX), style, prefix, first });
    }
    PageLabels::new(ranges, page_count)
}

impl crate::Document {
    /// The page labels (read once, then kept).
    pub fn page_labels(&self) -> &PageLabels {
        self.nav.labels.get_or_init(|| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(&self.pdf))).unwrap_or_default())
    }

    /// The label of page `index` (its 1-based number without labels).
    pub fn page_label(&self, index: usize) -> String {
        self.page_labels().label(index)
    }

    /// The page a typed label or page number stands for (see
    /// [`PageLabels::find`]).
    pub fn find_page_label(&self, typed: &str) -> Option<usize> {
        self.page_labels().find(typed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Document;
    use crate::testpdf::{V, simple};
    use std::sync::Arc;

    fn r(start: usize, style: LabelStyle, prefix: &str, first: u32) -> LabelRange {
        LabelRange { start_page: start, style, prefix: prefix.into(), first }
    }

    #[test]
    fn writes_every_style() {
        assert_eq!(roman(1994), "MCMXCIV");
        assert_eq!(letters(1), "A");
        assert_eq!(letters(26), "Z");
        assert_eq!(letters(27), "AA");
        assert_eq!(letters(53), "AAA");
        assert_eq!(number(LabelStyle::RomanLower, 4), "iv");
        assert_eq!(number(LabelStyle::RomanUpper, 200_000), "200000");
        assert_eq!(parse_number(LabelStyle::RomanUpper, "XIV", false), Some(14));
        assert_eq!(parse_number(LabelStyle::RomanUpper, "IIII", false), None);
        assert_eq!(parse_number(LabelStyle::RomanUpper, "xiv", false), None);
        assert_eq!(parse_number(LabelStyle::RomanUpper, "xiv", true), Some(14));
        assert_eq!(parse_number(LabelStyle::LettersLower, "bb", false), Some(28));
        assert_eq!(parse_number(LabelStyle::LettersLower, "ab", false), None);
    }

    #[test]
    fn labels_and_finds_pages() {
        // i, ii, iii | 1..5 | A-1, A-2 | Cover (prefix only)
        let l = PageLabels::new(
            vec![
                r(0, LabelStyle::RomanLower, "", 1),
                r(3, LabelStyle::Decimal, "", 1),
                r(8, LabelStyle::Decimal, "A-", 1),
                r(10, LabelStyle::None, "Cover", 1),
            ],
            11,
        );
        let all: Vec<String> = (0..11).map(|p| l.label(p)).collect();
        assert_eq!(all, ["i", "ii", "iii", "1", "2", "3", "4", "5", "A-1", "A-2", "Cover"]);
        assert_eq!(l.find("iii"), Some(2));
        assert_eq!(l.find("III"), Some(2), "case is ignored when nothing matches exactly");
        assert_eq!(l.find("3"), Some(5), "a label wins over the page number");
        assert_eq!(l.find(" A-2 "), Some(9));
        assert_eq!(l.find("a-1"), Some(8));
        assert_eq!(l.find("Cover"), Some(10));
        assert_eq!(l.find("6"), Some(5), "no label 6: page number 6");
        assert_eq!(l.find("iv"), None, "past the end of its range");
        assert_eq!(l.find("A-3"), None);
        assert_eq!(l.find("12"), None);
        assert_eq!(l.find(""), None);
        assert!(l.differs_from_number(0) && l.differs_from_number(3));
        assert!(!PageLabels::new(Vec::new(), 3).differs_from_number(0));
        // No labels: numbers.
        let none = PageLabels::new(Vec::new(), 3);
        assert_eq!(none.label(0), "1");
        assert_eq!(none.find("3"), Some(2));
        assert_eq!(none.find("0"), None);
        // A first range starting later: the pages before show their number.
        let late = PageLabels::new(vec![r(2, LabelStyle::LettersUpper, "", 1)], 4);
        assert_eq!((0..4).map(|p| late.label(p)).collect::<Vec<_>>(), ["1", "2", "A", "B"]);
    }

    #[test]
    fn reads_the_number_tree() {
        let b = {
            let mut b = simple(6, &[("PageLabels", V::Ref(400))], |_| Vec::new());
            b.add(400, V::dict(&[("Kids", V::Arr(vec![V::Ref(401), V::Ref(402), V::Ref(401)]))]));
            b.add(401, V::dict(&[("Limits", V::Arr(vec![V::Int(0), V::Int(0)])), ("Nums", V::Arr(vec![V::Int(0), V::dict(&[("S", V::name("r"))])]))]));
            b.add(
                402,
                V::dict(&[(
                    "Nums",
                    V::Arr(vec![
                        V::Int(2),
                        V::dict(&[("S", V::name("D")), ("St", V::Int(10)), ("P", V::text("Str. "))]),
                        V::Int(5),
                        V::dict(&[("S", V::name("A")), ("St", V::Int(-3))]),
                        V::Int(99),
                        V::dict(&[("S", V::name("D"))]),
                    ]),
                )]),
            );
            b
        };
        let doc = Document::from_bytes(Arc::new(b.finish(1))).unwrap();
        let labels: Vec<String> = (0..6).map(|p| doc.page_label(p)).collect();
        assert_eq!(labels, ["i", "ii", "Str. 10", "Str. 11", "Str. 12", "A"]);
        assert_eq!(doc.find_page_label("Str. 12"), Some(4));
        assert_eq!(doc.page_labels().ranges().len(), 3, "the range past the last page is dropped");
        let plain = Document::from_bytes(Arc::new(simple(2, &[], |_| Vec::new()).finish(1))).unwrap();
        assert!(plain.page_labels().is_empty());
        assert_eq!(plain.page_label(1), "2");
    }
}
