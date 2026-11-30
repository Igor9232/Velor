//! Page ranges as people type them: "1-3, 7", "10-" (to the end), "all".

use std::fmt;

/// Why a page range could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeError {
    /// Nothing was typed.
    Empty,
    /// A part that is not a page number or a range of them.
    Invalid(String),
    /// A page the document does not have (1-based).
    OutOfRange { page: usize, count: usize },
}

impl fmt::Display for RangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RangeError::Empty => f.write_str("Enter the pages, for example 1-3, 7."),
            RangeError::Invalid(part) => write!(f, "\u{201c}{part}\u{201d} is not a page or a range of pages."),
            RangeError::OutOfRange { page, count } => write!(f, "Page {page} does not exist; the document has {count} pages."),
        }
    }
}

impl std::error::Error for RangeError {}

/// Read a page list such as `1-3, 7`, `10-` (page 10 to the last page),
/// `-5` (pages 1 to 5), `5-3` (pages 5, 4, 3) or `all`, for a document of
/// `count` pages. Parts are separated by commas or semicolons. Returns
/// 0-based page indexes in the order given (repeats are kept).
pub fn parse_pages(text: &str, count: usize) -> Result<Vec<usize>, RangeError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(RangeError::Empty);
    }
    let mut out = Vec::new();
    for part in text.split([',', ';']) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let lower = part.to_ascii_lowercase();
        if lower == "all" || lower == "*" {
            out.extend(0..count);
            continue;
        }
        let normalized: String = part.chars().map(|c| if matches!(c, '\u{2013}' | '\u{2014}' | '\u{2212}') { '-' } else { c }).collect();
        let bad = || RangeError::Invalid(part.to_owned());
        let number = |s: &str| -> Result<usize, RangeError> {
            let s = s.trim();
            if s.eq_ignore_ascii_case("end") || s.eq_ignore_ascii_case("last") {
                // A document without pages has no last page.
                if count == 0 {
                    return Err(RangeError::OutOfRange { page: 1, count });
                }
                return Ok(count);
            }
            let n: usize = s.parse().map_err(|_| bad())?;
            if n == 0 {
                return Err(bad());
            }
            if n > count {
                return Err(RangeError::OutOfRange { page: n, count });
            }
            Ok(n)
        };
        match normalized.split_once('-') {
            None => out.push(number(&normalized)? - 1),
            Some((a, b)) => {
                // "-" alone is not a range (it would silently be every page).
                if a.trim().is_empty() && b.trim().is_empty() {
                    return Err(bad());
                }
                if count == 0 {
                    return Err(RangeError::OutOfRange { page: 1, count });
                }
                let a = if a.trim().is_empty() { 1 } else { number(a)? };
                let b = if b.trim().is_empty() { count } else { number(b)? };
                if a == 0 || b == 0 {
                    return Err(bad());
                }
                if a <= b {
                    out.extend(a - 1..b);
                } else {
                    out.extend((b - 1..a).rev());
                }
            }
        }
    }
    if out.is_empty() {
        return Err(RangeError::Empty);
    }
    Ok(out)
}

/// `pages` (0-based) as a short 1-based description: "1-3, 7".
pub fn describe_pages(pages: &[usize]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < pages.len() {
        let start = pages[i];
        let mut end = start;
        while i + 1 < pages.len() && pages[i + 1] == end + 1 {
            i += 1;
            end = pages[i];
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        if end == start {
            out.push_str(&(start + 1).to_string());
        } else {
            out.push_str(&format!("{}-{}", start + 1, end + 1));
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_read_like_people_write_them() {
        assert_eq!(parse_pages("1-3, 7", 10).unwrap(), vec![0, 1, 2, 6]);
        assert_eq!(parse_pages(" 7 ;2", 10).unwrap(), vec![6, 1]);
        assert_eq!(parse_pages("8-", 10).unwrap(), vec![7, 8, 9]);
        assert_eq!(parse_pages("-2", 10).unwrap(), vec![0, 1]);
        assert_eq!(parse_pages("3-1", 10).unwrap(), vec![2, 1, 0]);
        assert_eq!(parse_pages("2\u{2013}3", 10).unwrap(), vec![1, 2]);
        assert_eq!(parse_pages("all", 3).unwrap(), vec![0, 1, 2]);
        assert_eq!(parse_pages("9-end", 10).unwrap(), vec![8, 9]);
        assert_eq!(parse_pages("1,1", 10).unwrap(), vec![0, 0]);
        assert_eq!(parse_pages("", 10), Err(RangeError::Empty));
        assert_eq!(parse_pages(" , ", 10), Err(RangeError::Empty));
        assert_eq!(parse_pages("0", 10), Err(RangeError::Invalid("0".into())));
        assert_eq!(parse_pages("a-b", 10), Err(RangeError::Invalid("a-b".into())));
        assert_eq!(parse_pages("11", 10), Err(RangeError::OutOfRange { page: 11, count: 10 }));
        assert_eq!(parse_pages("5-12", 10), Err(RangeError::OutOfRange { page: 12, count: 10 }));
    }

    #[test]
    fn degenerate_ranges_are_errors_not_panics() {
        // A document without pages has no last page (this underflowed).
        assert_eq!(parse_pages("end", 0), Err(RangeError::OutOfRange { page: 1, count: 0 }));
        assert_eq!(parse_pages("last", 0), Err(RangeError::OutOfRange { page: 1, count: 0 }));
        assert_eq!(parse_pages("1-end", 0), Err(RangeError::OutOfRange { page: 1, count: 0 }));
        assert_eq!(parse_pages("-3", 0), Err(RangeError::OutOfRange { page: 1, count: 0 }));
        assert_eq!(parse_pages("all", 0), Err(RangeError::Empty));
        // "-" alone used to mean every page.
        assert_eq!(parse_pages("-", 10), Err(RangeError::Invalid("-".into())));
        assert_eq!(parse_pages(" - ", 10), Err(RangeError::Invalid("-".into())));
        assert_eq!(parse_pages("1, -", 10), Err(RangeError::Invalid("-".into())));
        assert_eq!(parse_pages("\u{2013}", 10), Err(RangeError::Invalid("\u{2013}".into())));
        assert_eq!(parse_pages("end", 4).unwrap(), vec![3]);
    }

    #[test]
    fn pages_are_described_compactly() {
        assert_eq!(describe_pages(&[0, 1, 2, 6]), "1-3, 7");
        assert_eq!(describe_pages(&[4]), "5");
        assert_eq!(describe_pages(&[3, 2]), "4, 3");
        assert_eq!(describe_pages(&[]), "");
    }
}
