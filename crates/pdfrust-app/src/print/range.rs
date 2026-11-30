//! Which pages to print: all, the current one, or ranges such as "1-3, 7".
//!
//! The Windows print dialog parses what the user types itself and hands over
//! ranges; this parser is for the command line (`--print-test --pages`) and
//! turns both into the same list of pages.

use super::text;

/// Pages chosen for printing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageSel {
    All,
    /// The page in view (0-based).
    Current(usize),
    /// 1-based inclusive ranges in the order given; `from > to` prints the
    /// range backwards.
    Ranges(Vec<(u32, u32)>),
}

impl PageSel {
    /// The 0-based pages in print order. Fails for pages the document does
    /// not have and for an empty selection.
    pub fn pages(&self, count: usize) -> Result<Vec<usize>, String> {
        if count == 0 {
            return Err(crate::l10n::Text::get(text::T::ErrNoPages).to_owned());
        }
        let out: Vec<usize> = match self {
            PageSel::All => (0..count).collect(),
            PageSel::Current(p) => vec![(*p).min(count - 1)],
            PageSel::Ranges(r) => {
                let mut out = Vec::new();
                for &(a, b) in r {
                    for p in [a, b] {
                        if p == 0 || p as usize > count {
                            return Err(crate::l10n::Plural::count(text::N::NoSuchPage, count as u64, &[&p]));
                        }
                    }
                    if a <= b {
                        out.extend((a..=b).map(|p| p as usize - 1));
                    } else {
                        out.extend((b..=a).rev().map(|p| p as usize - 1));
                    }
                }
                out
            }
        };
        if out.is_empty() {
            return Err(crate::l10n::Text::get(text::T::ErrNoPages).to_owned());
        }
        Ok(out)
    }
}

/// Parse "all", "current" (needs `current`, 0-based) or a list of pages and
/// ranges separated by commas or semicolons: "1-3, 7", "5-", "-2", "9-7".
/// An open end runs to the last page (`count`) or from the first.
pub fn parse(s: &str, count: usize, current: usize) -> Result<PageSel, String> {
    let t = s.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("all") {
        return Ok(PageSel::All);
    }
    if t.eq_ignore_ascii_case("current") {
        return Ok(PageSel::Current(current));
    }
    let bad = || crate::l10n::Text::fill(text::T::ErrBadRange, &[&t]);
    let num = |p: &str| -> Result<u32, String> { p.trim().parse::<u32>().map_err(|_| bad()) };
    let last = count.max(1) as u32;
    let mut ranges = Vec::new();
    for part in t.split([',', ';']) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        // En dash too, as typed by word processors.
        let r = match part.split_once(['-', '\u{2013}']) {
            None => {
                let n = num(part)?;
                (n, n)
            }
            Some((a, b)) if a.trim().is_empty() && b.trim().is_empty() => return Err(bad()),
            Some((a, b)) => {
                let a = if a.trim().is_empty() { 1 } else { num(a)? };
                let b = if b.trim().is_empty() { last } else { num(b)? };
                (a, b)
            }
        };
        ranges.push(r);
    }
    if ranges.is_empty() {
        return Err(bad());
    }
    Ok(PageSel::Ranges(ranges))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pages(s: &str, count: usize) -> Result<Vec<usize>, String> {
        parse(s, count, 4)?.pages(count)
    }

    #[test]
    fn page_ranges_parse() {
        assert_eq!(pages("1-3, 7", 10).unwrap(), vec![0, 1, 2, 6]);
        assert_eq!(pages(" 2 ;5", 10).unwrap(), vec![1, 4]);
        assert_eq!(pages("all", 3).unwrap(), vec![0, 1, 2]);
        assert_eq!(pages("", 3).unwrap(), vec![0, 1, 2]);
        assert_eq!(pages("current", 10).unwrap(), vec![4]);
        assert_eq!(pages("current", 2).unwrap(), vec![1], "the current page is clamped to the document");
        assert_eq!(pages("8-", 10).unwrap(), vec![7, 8, 9]);
        assert_eq!(pages("-2", 10).unwrap(), vec![0, 1]);
        assert_eq!(pages("3-1", 10).unwrap(), vec![2, 1, 0], "a backwards range prints backwards");
        assert_eq!(pages("2\u{2013}3", 10).unwrap(), vec![1, 2]);
        assert_eq!(pages("1,1", 10).unwrap(), vec![0, 0], "pages given twice print twice");
        assert_eq!(pages("1-3,,", 10).unwrap(), vec![0, 1, 2]);
        for bad in ["x", "1-x", "1--3", "2.5", ",", "-", "1-2-3"] {
            assert!(pages(bad, 10).is_err(), "{bad:?} must be rejected");
        }
        assert!(pages("0", 10).is_err());
        assert!(pages("11", 10).is_err());
        assert!(pages("9-12", 10).is_err());
        assert!(pages("all", 0).is_err());
    }
}
