//! The text of a page with the place of every character, for searching.
//!
//! The page is interpreted once more with a device that only looks at glyph
//! runs: each glyph gives its Unicode value (hayro: `ToUnicode`, glyph names,
//! naming conventions) and a box in page space made from its advance width
//! and nominal ascent and descent. Images are never decoded by this pass.
//! Text drawn invisibly (the text layer of a scanned document) is included;
//! text clipped away or placed off the page is not.
//!
//! PDF has no words or lines, only glyphs in drawing order. A space is added
//! where the next glyph starts noticeably after the previous one ended, a
//! line break where it starts on another baseline (another column for
//! vertical text) or before the previous glyph; both carry an empty box.
//!
//! Right-to-left scripts: a line holding Hebrew or Arabic is put in visual
//! order (left to right by position), then reordered to logical order with a
//! simplified Unicode bidirectional algorithm (UAX #9 without explicit
//! embeddings), so the text reads (and is searched and copied) the way it was
//! written, whichever order the producer drew the glyphs in. Every character
//! keeps the box of its own glyph. A combining mark without an advance
//! (accents, niqqud, harakat) belongs to the glyph it stands on and shares
//! its box.

use std::ops::Range;
use std::sync::OnceLock;

use hayro_interpret::font::{Glyph, GlyphRun};
use hayro_interpret::hayro_cmap::{BfString, WritingMode};
use hayro_interpret::{BlendMode, ClipPath, Device, DrawMode, DrawProps, Image, ImageDrawProps, SoftMask};
use pdfrust_core::kurbo::{Affine, BezPath, Point, Rect, Shape, Vec2};
use rustc_hash::FxHashMap;

/// Nominal extent of a line of text above and below the baseline, in glyph
/// units (1/1000 of the font size), used for the character boxes.
const ASCENT: f64 = 800.0;
const DESCENT: f64 = -220.0;
/// Vertical writing: the top of the ideographic em box above the glyph
/// origin (the default `DW2` position vector), and the em box size, which
/// is also taken as the vertical advance (hayro does not report it).
const VERTICAL_TOP: f64 = 880.0;
const VERTICAL_EM: f64 = 1000.0;
/// Advance assumed for a glyph whose font gives none.
const DEFAULT_ADVANCE: f64 = 500.0;
/// A gap wider than this (in font sizes) between two glyphs on a line is a space.
const SPACE_GAP: f64 = 0.2;
/// A baseline further than this (in font sizes) from the previous one is a new line.
const LINE_GAP: f64 = 0.45;
/// Highlight rectangles of one line are split where neighbouring glyphs are
/// further apart than this (in font sizes): a column gutter, not a word space.
const GUTTER_GAP: f64 = 1.5;

/// Per character flag: set in vertical writing mode.
const FLAG_VERTICAL: u8 = 1;

/// Text of one page in drawing order (right-to-left lines in logical order).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageText {
    chars: Vec<char>,
    /// One box per character, page space (points, y down): x0, y0, x1, y1.
    /// Spaces and line breaks added by the extraction have an empty box.
    boxes: Vec<[f32; 4]>,
    /// One set of `FLAG_*` per character.
    flags: Vec<u8>,
}

/// One occurrence of a search text on a page.
#[derive(Debug, Clone, PartialEq)]
pub struct TextMatch {
    /// Character range in [`PageText::chars`].
    pub range: Range<usize>,
    /// Rectangles covering the match in page space, one per line (or column
    /// part) it spans.
    pub rects: Vec<Rect>,
}

/// A search text prepared for [`PageText::find`]: matching ignores case and
/// treats every run of white space (also a line break) as one space; see
/// [`SearchOptions::default`] for the rest. [`Query`] has the other options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Needle(Vec<char>);

/// The form characters are compared in by [`Needle`]: lower case, white
/// space as a space. One character only; the search itself uses full case
/// folding (`ß` = `ss`), which this cannot express.
#[allow(dead_code)] // kept for callers; the search no longer uses it
pub fn fold(c: char) -> char {
    if c.is_whitespace() {
        ' '
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

impl Needle {
    /// `None` for a text without anything to look for.
    pub fn new(text: &str) -> Option<Self> {
        let chars: Vec<char> = text.chars().collect();
        let (mut out, _) = normalize(&chars, SearchOptions::default().normalization());
        while out.last() == Some(&' ') {
            out.pop();
        }
        (!out.is_empty()).then_some(Self(out))
    }

    pub fn chars(&self) -> &[char] {
        &self.0
    }

    /// Whether `folded` (see [`PageText::folded`]) contains the needle.
    pub fn is_in(&self, folded: &str) -> bool {
        let needle: String = self.0.iter().collect();
        folded.contains(&needle)
    }
}

// ---------------------------------------------------------------------------
// Search options

/// How [`Query`] compares text. The default: ignore case, keep diacritics,
/// expand ligatures, join words hyphenated across a line break, plain text.
/// White space (also a line break) always matches as one space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SearchOptions {
    /// Upper and lower case differ.
    pub case_sensitive: bool,
    /// Only matches neither preceded nor followed by a letter or digit
    /// (CJK ideographs and kana count as word boundaries).
    pub whole_word: bool,
    /// `c` finds `č` and `ć`, `d` finds `đ`, `e` finds `é`; also drops
    /// combining marks (Hebrew points, Arabic harakat, tatweel).
    pub ignore_diacritics: bool,
    /// `ﬁ` matches `fi`, `ﬂ` `fl`, `ﬀ` `ff` and so on.
    pub expand_ligatures: bool,
    /// "exam-" at the end of a line followed by "ple" matches "example".
    pub join_hyphenated: bool,
    /// The search text is a regular expression (the `regex` crate syntax),
    /// matched against the normalized text (white space as single spaces).
    /// Case is then handled by the expression engine (simple case folding).
    pub regex: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            case_sensitive: false,
            whole_word: false,
            ignore_diacritics: false,
            expand_ligatures: true,
            join_hyphenated: true,
            regex: false,
        }
    }
}

impl SearchOptions {
    /// The text form searches with these options run on (see
    /// [`PageText::normalized`]); a cache of normalized page texts is keyed
    /// by it.
    pub fn normalization(&self) -> Normalization {
        Normalization {
            fold_case: !self.case_sensitive && !self.regex,
            strip_diacritics: self.ignore_diacritics,
            ligatures: self.expand_ligatures,
            hyphens: self.join_hyphenated,
        }
    }
}

/// The way text is normalized before it is compared (see
/// [`SearchOptions::normalization`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Normalization {
    fold_case: bool,
    strip_diacritics: bool,
    ligatures: bool,
    hyphens: bool,
}

/// Why a search text cannot be searched for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryError {
    /// Nothing to look for (empty or only white space).
    Empty,
    /// The regular expression does not compile (the message says why).
    Regex(String),
}

impl std::fmt::Display for QueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("nothing to look for"),
            Self::Regex(e) => write!(f, "invalid regular expression: {e}"),
        }
    }
}

impl std::error::Error for QueryError {}

/// A search text prepared with its [`SearchOptions`] for [`PageText::search`].
#[derive(Debug, Clone)]
pub struct Query {
    options: SearchOptions,
    kind: QueryKind,
}

#[derive(Debug, Clone)]
enum QueryKind {
    Plain(Vec<char>),
    Regex(regex::Regex),
}

impl Query {
    pub fn new(text: &str, options: SearchOptions) -> Result<Self, QueryError> {
        let kind = if options.regex {
            if text.is_empty() {
                return Err(QueryError::Empty);
            }
            let mut pattern: String = if options.ignore_diacritics {
                let mut s = String::with_capacity(text.len());
                for c in text.chars() {
                    if !is_mark(c) && c != '\u{640}' {
                        s.push(strip_diacritic(c));
                    }
                }
                s
            } else {
                text.to_owned()
            };
            if options.whole_word {
                pattern = format!(r"\b(?:{pattern})\b");
            }
            let re = regex::RegexBuilder::new(&pattern)
                .case_insensitive(!options.case_sensitive)
                .build()
                .map_err(|e| QueryError::Regex(e.to_string()))?;
            QueryKind::Regex(re)
        } else {
            let chars: Vec<char> = text.chars().collect();
            let (mut out, _) = normalize(&chars, options.normalization());
            while out.last() == Some(&' ') {
                out.pop();
            }
            if out.is_empty() {
                return Err(QueryError::Empty);
            }
            QueryKind::Plain(out)
        };
        Ok(Self { options, kind })
    }

    pub fn options(&self) -> SearchOptions {
        self.options
    }

    /// The normalization the page text must be in for [`Query::is_in`].
    pub fn normalization(&self) -> Normalization {
        self.options.normalization()
    }

    /// Whether a page whose [`PageText::normalized`] text (with
    /// [`Query::normalization`]) is `normalized` can hold a match: a cheap
    /// filter, never false when [`PageText::search`] would find something
    /// (it may be true where a whole-word search finds nothing).
    pub fn is_in(&self, normalized: &str) -> bool {
        match &self.kind {
            QueryKind::Plain(n) => {
                let n: String = n.iter().collect();
                normalized.contains(&n)
            }
            QueryKind::Regex(re) => re.find_iter(normalized).any(|m| !m.is_empty()),
        }
    }
}

/// Text around a match for a list of results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snippet {
    /// The text on one line (line breaks as spaces), with `…` where it was cut.
    pub text: String,
    /// The match within `text`, in characters (not bytes).
    pub highlight: Range<usize>,
}

impl PageText {
    /// A page text made elsewhere (OCR): `chars` with one box each (page
    /// space, points, y down: x0, y0, x1, y1), laid out as the extraction
    /// lays it out: lines in reading order separated by `'\n'`, words by
    /// `' '`, separators with `[0.0; 4]` boxes. Everything search and
    /// selection use is derived from these two lists, so such a page
    /// searches, highlights and selects words like an extracted one.
    ///
    /// Made consistent: when the lengths differ, the longer list is
    /// truncated to the shorter; other white space becomes `' '` (`'\r'`
    /// and `"\r\n"` a line break), control characters are dropped; a box
    /// with a coordinate that is not finite is empty, a box's corners are
    /// put in order, and separators get empty boxes. No flags (horizontal
    /// writing).
    pub fn from_parts(chars: Vec<char>, boxes: Vec<[f32; 4]>) -> Self {
        let n = chars.len().min(boxes.len());
        let mut out = PageText { chars: Vec::with_capacity(n), boxes: Vec::with_capacity(n), flags: Vec::with_capacity(n) };
        for (i, (&c, &b)) in chars.iter().zip(&boxes).take(n).enumerate() {
            let c = match c {
                '\r' if chars.get(i + 1) == Some(&'\n') => continue,
                '\n' | '\r' | '\u{2028}' | '\u{2029}' => '\n',
                c if c.is_whitespace() => ' ',
                c if c.is_control() => continue,
                c => c,
            };
            let b = if c == '\n' || c == ' ' || b.iter().any(|v| !v.is_finite()) {
                [0.0; 4]
            } else {
                [b[0].min(b[2]), b[1].min(b[3]), b[0].max(b[2]), b[1].max(b[3])]
            };
            out.chars.push(c);
            out.boxes.push(b);
            out.flags.push(0);
        }
        out
    }

    /// This (extracted) text with the words of `ocr` (an OCR result of the
    /// same page, [`PageText::from_parts`]) that it does not have: OCR
    /// words whose box lies mostly (more than half its area) over boxes of
    /// this text are left out, the others follow this text as lines of
    /// their own, in the OCR's reading order. A page without extracted
    /// text gives the OCR text as it is.
    pub fn merged_with_ocr(&self, ocr: &PageText) -> PageText {
        let has_text = self.boxes.iter().any(|b| b[0] < b[2] && b[1] < b[3]);
        if !has_text {
            return ocr.clone();
        }
        let mut out = self.clone();
        // Extracted boxes, for the coverage test.
        let mine: Vec<Rect> = (0..self.len()).map(|i| self.char_box(i)).filter(|b| b.width() > 0.0 && b.height() > 0.0).collect();
        let covered = |r: Rect| {
            let area = r.area();
            if area <= 0.0 {
                return true;
            }
            let over: f64 = mine.iter().map(|m| m.intersect(r)).filter(|x| x.width() > 0.0 && x.height() > 0.0).map(|x| x.area()).sum();
            over > 0.5 * area
        };
        let mut line_has_word = false;
        let mut new_line = true;
        let mut i = 0;
        while i < ocr.len() {
            let c = ocr.chars[i];
            if c == '\n' {
                new_line = true;
                i += 1;
                continue;
            }
            if c.is_whitespace() {
                i += 1;
                continue;
            }
            let start = i;
            while i < ocr.len() && !ocr.chars[i].is_whitespace() {
                i += 1;
            }
            let rect = (start..i).map(|k| ocr.char_box(k)).filter(|b| b.width() > 0.0 && b.height() > 0.0).reduce(|a, b| a.union(b));
            if rect.is_none_or(covered) {
                continue;
            }
            if new_line || !line_has_word {
                if !out.is_empty() {
                    out.push('\n', Rect::ZERO, 0);
                }
                new_line = false;
            } else {
                out.push(' ', Rect::ZERO, 0);
            }
            line_has_word = true;
            for k in start..i {
                out.chars.push(ocr.chars[k]);
                out.boxes.push(ocr.boxes[k]);
                out.flags.push(ocr.flags[k]);
            }
        }
        out
    }

    pub fn chars(&self) -> &[char] {
        &self.chars
    }

    pub fn len(&self) -> usize {
        self.chars.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    /// Box of character `i` in page space (empty for added separators).
    pub fn char_box(&self, i: usize) -> Rect {
        let b = self.boxes[i];
        Rect::new(b[0] as f64, b[1] as f64, b[2] as f64, b[3] as f64)
    }

    /// Whether character `i` was set in vertical writing mode.
    pub fn is_vertical(&self, i: usize) -> bool {
        self.flags.get(i).is_some_and(|f| f & FLAG_VERTICAL != 0)
    }

    /// The text as a string (line breaks as `\n`).
    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    /// The text as [`PageText::find`] compares it: enough to tell whether a
    /// page can contain a [`Needle`] without keeping the boxes.
    pub fn folded(&self) -> String {
        self.normalized(SearchOptions::default().normalization())
    }

    /// The text as searches with normalization `n` compare it (for
    /// [`Query::is_in`]).
    pub fn normalized(&self, n: Normalization) -> String {
        normalize(&self.chars, n).0.into_iter().collect()
    }

    /// All occurrences of `needle`, in text order, not overlapping.
    pub fn find(&self, needle: &Needle) -> Vec<TextMatch> {
        self.find_plain(&needle.0, SearchOptions::default().normalization(), false)
    }

    /// All matches of `query`, in text order, not overlapping. Each match's
    /// range is in [`PageText::chars`] (a match that begins or ends inside a
    /// ligature covers the whole ligature) and its rectangles cover the glyphs.
    pub fn search(&self, query: &Query) -> Vec<TextMatch> {
        match &query.kind {
            QueryKind::Plain(n) => self.find_plain(n, query.normalization(), query.options.whole_word),
            QueryKind::Regex(re) => {
                let (hay, src) = normalize(&self.chars, query.normalization());
                let s: String = hay.iter().collect();
                // Byte offset of every character of `s`, to turn the byte
                // ranges of the matches into character indices.
                let starts: Vec<usize> = s.char_indices().map(|(b, _)| b).collect();
                let char_at = |byte: usize| starts.binary_search(&byte).unwrap_or_else(|i| i);
                re.find_iter(&s)
                    .filter(|m| !m.is_empty())
                    .map(|m| self.match_of(&src, char_at(m.start()), char_at(m.end())))
                    .collect()
            }
        }
    }

    /// Convenience: prepare `text` with `options` and search for it.
    pub fn search_str(&self, text: &str, options: SearchOptions) -> Result<Vec<TextMatch>, QueryError> {
        Ok(self.search(&Query::new(text, options)?))
    }

    fn find_plain(&self, needle: &[char], n: Normalization, whole_word: bool) -> Vec<TextMatch> {
        let m = needle.len();
        let mut out = Vec::new();
        if m == 0 {
            return out;
        }
        let (hay, src) = normalize(&self.chars, n);
        let mut i = 0;
        while i + m <= hay.len() {
            if hay[i..i + m] == needle[..] && (!whole_word || word_bounded(&hay, i, i + m)) {
                out.push(self.match_of(&src, i, i + m));
                i += m;
            } else {
                i += 1;
            }
        }
        out
    }

    /// The match covering normalized characters `a..b`.
    fn match_of(&self, src: &[u32], a: usize, b: usize) -> TextMatch {
        let range = src[a] as usize..src[b - 1] as usize + 1;
        TextMatch { rects: self.rects_of(range.clone()), range }
    }

    /// The text around `range` (clamped) with about `context` characters on
    /// either side, cut at word boundaries where possible.
    pub fn snippet(&self, range: Range<usize>, context: usize) -> Snippet {
        let n = self.chars.len();
        let end = range.end.min(n);
        let start = range.start.min(end);
        let mut a = start.saturating_sub(context);
        let mut b = (end + context).min(n);
        // Not starting or ending in the middle of a word.
        if a > 0 && !self.chars[a - 1].is_whitespace() {
            if let Some(k) = (a..start).find(|&k| self.chars[k].is_whitespace()) {
                a = k + 1;
            }
        }
        if b < n && !self.chars[b].is_whitespace() {
            if let Some(k) = (end..b).rev().find(|&k| self.chars[k].is_whitespace()) {
                b = k;
            }
        }
        let mut text = String::new();
        let mut len = 0usize;
        let mut last_space = true;
        fn put(text: &mut String, len: &mut usize, last_space: &mut bool, c: char) {
            if c.is_whitespace() {
                if !*last_space {
                    text.push(' ');
                    *len += 1;
                    *last_space = true;
                }
            } else {
                text.push(c);
                *len += 1;
                *last_space = false;
            }
        }
        if a > 0 {
            put(&mut text, &mut len, &mut last_space, '…');
            last_space = false;
        }
        for &c in &self.chars[a..start] {
            put(&mut text, &mut len, &mut last_space, c);
        }
        let h0 = len;
        for &c in &self.chars[start..end] {
            // Inside the match a space is kept even after a space, so the
            // highlight never starts before its first character.
            if c.is_whitespace() && last_space && len > h0 {
                continue;
            }
            text.push(if c.is_whitespace() { ' ' } else { c });
            len += 1;
            last_space = c.is_whitespace();
        }
        let h1 = len;
        for &c in &self.chars[end..b] {
            put(&mut text, &mut len, &mut last_space, c);
        }
        if b < n {
            if last_space && text.ends_with(' ') && len > h1 {
                text.pop();
            }
            text.push('…');
        }
        Snippet { text, highlight: h0..h1 }
    }

    /// The characters in `range` as a string (the range is clamped).
    pub fn substring(&self, range: Range<usize>) -> String {
        let end = range.end.min(self.chars.len());
        self.chars[range.start.min(end)..end].iter().collect()
    }

    /// Index of the character whose box contains `p` (page space).
    pub fn index_at(&self, p: Point) -> Option<usize> {
        let (x, y) = (p.x as f32, p.y as f32);
        self.boxes.iter().position(|b| x >= b[0] && x < b[2] && y >= b[1] && y < b[3])
    }

    /// Index of the character nearest to `p`: the one under it, else the
    /// closest one, a distance across lines counting three times as much as
    /// one along a line (so a point past the end of a line picks that line's
    /// last character rather than something on the next line).
    pub fn nearest_index(&self, p: Point) -> Option<usize> {
        let (x, y) = (p.x as f32, p.y as f32);
        let mut best: Option<(f32, usize)> = None;
        for (i, b) in self.boxes.iter().enumerate() {
            if b[0] >= b[2] || b[1] >= b[3] {
                continue; // an added separator
            }
            let dx = (b[0] - x).max(x - b[2]).max(0.0);
            let dy = (b[1] - y).max(y - b[3]).max(0.0) * 3.0;
            let d = dx * dx + dy * dy;
            if d == 0.0 {
                return Some(i);
            }
            if best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, i));
            }
        }
        best.map(|(_, i)| i)
    }

    /// The word around character `i`: the run of letters and digits it is
    /// in, or the character alone if it is none (punctuation, a space). CJK
    /// text has no spaces: an ideograph is a word by itself and a run of
    /// hiragana or of katakana is one word.
    pub fn word_at(&self, i: usize) -> Range<usize> {
        let n = self.chars.len();
        if i >= n {
            return n..n;
        }
        let kind = word_kind(self.chars[i]);
        if matches!(kind, WordKind::None | WordKind::Han) {
            // A mark standing on the ideograph goes with it.
            let mut b = i + 1;
            while b < n && is_mark(self.chars[b]) {
                b += 1;
            }
            return i..if kind == WordKind::Han { b } else { i + 1 };
        }
        let same = |c: char| is_mark(c) || word_kind(c) == kind;
        let mut a = i;
        while a > 0 && same(self.chars[a - 1]) {
            a -= 1;
        }
        // Not starting with a mark of the previous word.
        while a < i && is_mark(self.chars[a]) {
            a += 1;
        }
        let mut b = i + 1;
        while b < n && same(self.chars[b]) {
            b += 1;
        }
        a..b
    }

    /// Rectangles covering the characters in `range` (clamped), one per line.
    pub fn range_rects(&self, range: Range<usize>) -> Vec<Rect> {
        let end = range.end.min(self.chars.len());
        self.rects_of(range.start.min(end)..end)
    }

    /// Rectangles covering the characters in `range`: boxes that continue on
    /// the same line (column, for vertical text) are joined; a line break, a
    /// box on another line or a gap wider than [`GUTTER_GAP`] (a column
    /// gutter) starts a new rectangle.
    fn rects_of(&self, range: Range<usize>) -> Vec<Rect> {
        let mut rects: Vec<Rect> = Vec::new();
        let mut fresh = true;
        let mut last_vertical = false;
        for i in range {
            if self.chars[i] == '\n' {
                fresh = true;
                continue;
            }
            let b = self.char_box(i);
            if b.width() <= 0.0 || b.height() <= 0.0 {
                continue;
            }
            let vertical = self.is_vertical(i);
            let joined = !fresh
                && rects.last_mut().is_some_and(|r| {
                    let ok = if vertical && last_vertical {
                        // Same column: overlapping horizontally by more than
                        // half, close vertically.
                        let w = b.width().min(r.width());
                        let gap = (b.y0 - r.y1).max(r.y0 - b.y1);
                        b.x0.max(r.x0) + 0.5 * w < b.x1.min(r.x1) && gap <= GUTTER_GAP * w
                    } else {
                        // Same line: overlapping vertically by more than half,
                        // close horizontally (the box is 1.02 em high).
                        let h = b.height().min(r.height());
                        let gap = (b.x0 - r.x1).max(r.x0 - b.x1);
                        b.y0.max(r.y0) + 0.5 * h < b.y1.min(r.y1) && gap <= GUTTER_GAP * h / 1.02
                    };
                    if ok {
                        *r = r.union(b);
                    }
                    ok
                });
            if !joined {
                rects.push(b);
            }
            fresh = false;
            last_vertical = vertical;
        }
        rects
    }

    fn push(&mut self, c: char, b: Rect, flags: u8) {
        self.chars.push(c);
        self.boxes.push([b.x0 as f32, b.y0 as f32, b.x1 as f32, b.y1 as f32]);
        self.flags.push(flags);
    }

    fn ends_with_space(&self) -> bool {
        self.chars.last().is_none_or(|c| c.is_whitespace())
    }
}

/// Whether `hay[a..b]` neither continues a word before `a` nor after `b`.
fn word_bounded(hay: &[char], a: usize, b: usize) -> bool {
    let is_word = |c: char| (c.is_alphanumeric() || c == '_' || is_mark(c)) && !is_cjk(c);
    let before = a == 0 || !is_word(hay[a - 1]) || !is_word(hay[a]);
    let after = b == hay.len() || !is_word(hay[b]) || !is_word(hay[b - 1]);
    before && after
}

// ---------------------------------------------------------------------------
// Normalization for searching

/// `chars` in the form searches compare, with the index in `chars` of every
/// output character (non-decreasing). White space runs become one space
/// (none at the start).
fn normalize(chars: &[char], n: Normalization) -> (Vec<char>, Vec<u32>) {
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut src: Vec<u32> = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            if out.last().is_some_and(|&l| l != ' ') {
                out.push(' ');
                src.push(i as u32);
            }
            i += 1;
            continue;
        }
        if n.hyphens && matches!(c, '-' | '\u{2010}' | '\u{AD}') {
            // A word hyphenated across a line break: drop the hyphen and the break.
            let mut j = i + 1;
            while j < chars.len() && chars[j] != '\n' && chars[j].is_whitespace() {
                j += 1;
            }
            if i > 0 && chars[i - 1].is_alphabetic() && j < chars.len() && chars[j] == '\n' {
                let mut k = j + 1;
                while k < chars.len() && chars[k].is_whitespace() {
                    k += 1;
                }
                if k < chars.len() && chars[k].is_alphabetic() && !chars[k].is_uppercase() {
                    i = k;
                    continue;
                }
            }
        }
        // Invisible: a soft hyphen elsewhere, zero-width spaces and joiners.
        if matches!(c, '\u{AD}' | '\u{200B}'..='\u{200D}' | '\u{2060}' | '\u{FEFF}') {
            i += 1;
            continue;
        }
        if n.strip_diacritics && (is_mark(c) || c == '\u{640}') {
            i += 1;
            continue;
        }
        let mut emit = |c: char| {
            if n.fold_case {
                fold_case(c, &mut |c| {
                    let c = if n.strip_diacritics { strip_diacritic(c) } else { c };
                    out.push(c);
                    src.push(i as u32);
                });
            } else {
                out.push(if n.strip_diacritics { strip_diacritic(c) } else { c });
                src.push(i as u32);
            }
        };
        match ligature(c).filter(|_| n.ligatures) {
            Some(s) => s.chars().for_each(&mut emit),
            None => emit(c),
        }
        i += 1;
    }
    if out.last() == Some(&' ') {
        out.pop();
        src.pop();
    }
    (out, src)
}

/// Full case folding of `c` (lower case, `ß` as `ss`, final sigma as sigma).
/// `İ` folds to a plain `i` (not `i` and a combining dot), so "istanbul"
/// finds "İstanbul".
fn fold_case(c: char, out: &mut impl FnMut(char)) {
    match c {
        'ß' | 'ẞ' => {
            out('s');
            out('s');
        }
        'ς' => out('σ'),
        'ſ' => out('s'),
        'İ' => out('i'),
        c if c.is_ascii() => out(c.to_ascii_lowercase()),
        c => c.to_lowercase().for_each(out),
    }
}

/// The letters a presentation-form ligature stands for.
fn ligature(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{FB00}' => "ff",
        '\u{FB01}' => "fi",
        '\u{FB02}' => "fl",
        '\u{FB03}' => "ffi",
        '\u{FB04}' => "ffl",
        '\u{FB05}' | '\u{FB06}' => "st",
        'Ĳ' => "IJ",
        'ĳ' => "ij",
        'Œ' => "OE",
        'œ' => "oe",
        'Æ' => "AE",
        'æ' => "ae",
        _ => return None,
    })
}

/// Letters with diacritics by their base letter (lower case).
const DIACRITICS: &[(char, &str)] = &[
    ('a', "àáâãäåāăąǎǟǡǻȁȃȧḁạảấầẩẫậắằẳẵặⱥ"),
    ('b', "ḃḅḇƀɓ"),
    ('c', "çćĉċčƈḉȼ"),
    ('d', "ďđḋḍḏḑḓɗɖ"),
    ('e', "èéêëēĕėęěȅȇȩḕḗḙḛḝẹẻẽếềểễệ"),
    ('f', "ḟƒ"),
    ('g', "ĝğġģǧǵḡǥ"),
    ('h', "ĥħȟḣḥḧḩḫẖ"),
    ('i', "ìíîïĩīĭįıǐȉȋḭḯỉị"),
    ('j', "ĵǰ"),
    ('k', "ķǩḱḳḵƙ"),
    ('l', "ĺļľŀłḷḹḻḽƚ"),
    ('m', "ḿṁṃ"),
    ('n', "ñńņňŉǹṅṇṉṋ"),
    ('o', "òóôõöøōŏőơǒǫǭǿȍȏȫȭȯȱṍṏṑṓọỏốồổỗộớờởỡợ"),
    ('p', "ṕṗ"),
    ('r', "ŕŗřȑȓṙṛṝṟ"),
    ('s', "śŝşšșṡṣṥṧṩ"),
    ('t', "ţťŧțṫṭṯṱẗ"),
    ('u', "ùúûüũūŭůűųưǔǖǘǚǜȕȗṳṵṷṹṻụủứừửữự"),
    ('v', "ṽṿ"),
    ('w', "ŵẁẃẅẇẉẘ"),
    ('x', "ẋẍ"),
    ('y', "ýÿŷȳẏẙỳỵỷỹƴ"),
    ('z', "źżžƶẑẓẕ"),
    ('α', "άἀἁἂἃἄἅἆἇὰᾰᾱᾶ"),
    ('ε', "έἐἑἒἓἔἕὲ"),
    ('η', "ήἠἡἢἣἤἥἦἧὴῆ"),
    ('ι', "ίϊΐἰἱἲἳἴἵἶἷὶῐῑῖ"),
    ('ο', "όὀὁὂὃὄὅὸ"),
    ('υ', "ύϋΰὐὑὒὓὔὕὖὗὺῠῡῦ"),
    ('ω', "ώὠὡὢὣὤὥὦὧὼῶ"),
    ('ρ', "ῤῥ"),
    ('е', "ёѐ"),
    ('и', "йѝ"),
    ('у', "ў"),
    ('і', "ї"),
];

/// `c` without its diacritics, keeping its case (`Č` -> `C`, `đ` -> `d`).
fn strip_diacritic(c: char) -> char {
    if c.is_ascii() {
        return c;
    }
    static MAP: OnceLock<FxHashMap<char, char>> = OnceLock::new();
    let map = MAP.get_or_init(|| {
        let mut m = FxHashMap::default();
        for &(base, accented) in DIACRITICS {
            for a in accented.chars() {
                m.insert(a, base);
            }
        }
        m
    });
    if c == 'İ' {
        return 'I';
    }
    let mut lower = c.to_lowercase();
    let (Some(l), None) = (lower.next(), lower.next()) else { return c };
    match map.get(&l) {
        Some(&base) if l != c => base.to_uppercase().next().unwrap_or(base),
        Some(&base) => base,
        None => c,
    }
}

/// A combining mark (it stands on the character before it): the general
/// combining blocks, Hebrew points, Arabic and Syriac vowel marks, Thai
/// vowels and tone marks.
fn is_mark(c: char) -> bool {
    matches!(c,
        '\u{300}'..='\u{36F}'
        | '\u{483}'..='\u{489}'
        | '\u{591}'..='\u{5BD}'
        | '\u{5BF}'
        | '\u{5C1}'..='\u{5C2}'
        | '\u{5C4}'..='\u{5C5}'
        | '\u{5C7}'
        | '\u{610}'..='\u{61A}'
        | '\u{64B}'..='\u{65F}'
        | '\u{670}'
        | '\u{6D6}'..='\u{6DC}'
        | '\u{6DF}'..='\u{6E4}'
        | '\u{6E7}'..='\u{6E8}'
        | '\u{6EA}'..='\u{6ED}'
        | '\u{711}'
        | '\u{730}'..='\u{74A}'
        | '\u{8D3}'..='\u{8E1}'
        | '\u{8E3}'..='\u{8FF}'
        | '\u{E31}'
        | '\u{E34}'..='\u{E3A}'
        | '\u{E47}'..='\u{E4E}'
        | '\u{1AB0}'..='\u{1AFF}'
        | '\u{1DC0}'..='\u{1DFF}'
        | '\u{20D0}'..='\u{20FF}'
        | '\u{3099}'..='\u{309A}'
        | '\u{FE20}'..='\u{FE2F}'
    )
}

/// CJK ideographs and kana (for word boundaries).
fn is_cjk(c: char) -> bool {
    !matches!(word_kind(c), WordKind::None | WordKind::Word)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordKind {
    None,
    Han,
    Hiragana,
    Katakana,
    Word,
}

fn word_kind(c: char) -> WordKind {
    match c {
        '\u{3005}'..='\u{3007}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{3FFFF}' => {
            WordKind::Han
        }
        '\u{3041}'..='\u{309F}' => WordKind::Hiragana,
        '\u{30A0}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' | '\u{FF66}'..='\u{FF9F}' => WordKind::Katakana,
        c if c.is_alphanumeric() || c == '_' || is_mark(c) => WordKind::Word,
        _ => WordKind::None,
    }
}

// ---------------------------------------------------------------------------
// Bidirectional text

/// Strong right-to-left letters (Hebrew, Arabic, Syriac, Thaana, NKo, ...).
fn is_rtl_char(c: char) -> bool {
    matches!(c,
        '\u{590}'..='\u{5FF}'
        | '\u{600}'..='\u{65F}'
        | '\u{66A}'..='\u{6EF}'
        | '\u{6FA}'..='\u{8FF}'
        | '\u{FB1D}'..='\u{FDFF}'
        | '\u{FE70}'..='\u{FEFF}'
        | '\u{10800}'..='\u{10FFF}'
        | '\u{1E800}'..='\u{1EFFF}'
    ) && !is_mark(c)
        && c != '\u{FEFF}'
}

/// The bidirectional classes the simplified algorithm tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bidi {
    /// Left to right letters.
    L,
    /// Right to left letters.
    R,
    /// Numbers (European and Arabic digits).
    Num,
    /// White space, punctuation, symbols.
    Neutral,
}

fn bidi_class(c: char) -> Bidi {
    if is_rtl_char(c) {
        Bidi::R
    } else if c.is_numeric() {
        Bidi::Num
    } else if c.is_alphabetic() {
        Bidi::L
    } else {
        Bidi::Neutral
    }
}

/// Embedding levels of a line given in visual order (UAX #9 rules W1-W7,
/// N1-N2 and I1-I2 simplified, no explicit embeddings): the paragraph is
/// right to left when it has at least as many right-to-left as
/// left-to-right letters.
fn bidi_levels(classes: &[Bidi]) -> Vec<u8> {
    let r = classes.iter().filter(|&&c| c == Bidi::R).count();
    let l = classes.iter().filter(|&&c| c == Bidi::L).count();
    let rtl = r >= l;
    let n = classes.len();
    // Whether a number is in a right-to-left context (W2/W7 by the nearest
    // letter before it, else after it).
    let number_rtl = |i: usize| {
        let strong = |j: &usize| matches!(classes[*j], Bidi::L | Bidi::R).then_some(classes[*j] == Bidi::R);
        (0..i).rev().find_map(|j| strong(&j)).or_else(|| (i + 1..n).find_map(|j| strong(&j))).unwrap_or(rtl)
    };
    // Direction a neutral sees on one side (N1: numbers count as right to left
    // when they are in a right-to-left context).
    let dir = |j: usize| match classes[j] {
        Bidi::L => Some(false),
        Bidi::R => Some(true),
        Bidi::Num => Some(rtl || number_rtl(j)),
        Bidi::Neutral => None,
    };
    (0..n)
        .map(|i| match classes[i] {
            Bidi::R => 1,
            Bidi::L => {
                if rtl {
                    2
                } else {
                    0
                }
            }
            Bidi::Num => {
                if rtl || number_rtl(i) {
                    2
                } else {
                    0
                }
            }
            Bidi::Neutral => {
                let before = (0..i).rev().find_map(dir);
                let after = (i + 1..n).find_map(dir);
                match (before, after) {
                    (Some(a), Some(b)) if a == b => {
                        if a {
                            1
                        } else if rtl {
                            2
                        } else {
                            0
                        }
                    }
                    _ => u8::from(rtl),
                }
            }
        })
        .collect()
}

/// Rule L2: from the highest level down to the lowest odd one, reverse every
/// run of items at that level or higher.
fn reorder<T>(items: &mut [T], levels: &mut [u8]) {
    let (Some(&max), Some(&min)) = (levels.iter().max(), levels.iter().min()) else { return };
    let lowest_odd = if min % 2 == 1 { min } else { min + 1 };
    let mut level = max;
    while level >= lowest_odd && level > 0 {
        let mut i = 0;
        while i < levels.len() {
            if levels[i] >= level {
                let mut j = i;
                while j < levels.len() && levels[j] >= level {
                    j += 1;
                }
                items[i..j].reverse();
                levels[i..j].reverse();
                i = j;
            } else {
                i += 1;
            }
        }
        level -= 1;
    }
}

// ---------------------------------------------------------------------------
// The extraction device

/// A glyph as drawn, with the combining marks standing on it.
#[derive(Debug, Clone)]
struct Cluster {
    /// Its characters (white space as `' '`); empty for a glyph without Unicode.
    chars: Vec<char>,
    bbox: Rect,
    /// Where the pen was before and after it.
    origin: Point,
    end: Point,
    /// Unit vector along its baseline (down the column for vertical text).
    dir: Vec2,
    /// Its font size in page units.
    em: f64,
    vertical: bool,
}

impl Cluster {
    fn is_space(&self) -> bool {
        !self.chars.is_empty() && self.chars.iter().all(|&c| c == ' ')
    }

    fn is_rtl(&self) -> bool {
        self.chars.iter().any(|&c| is_rtl_char(c))
    }

    fn bidi(&self) -> Bidi {
        self.chars.iter().find(|&&c| !is_mark(c)).map_or(Bidi::Neutral, |&c| bidi_class(c))
    }
}

/// Item of a line: a glyph cluster or a gap that becomes a space.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Tok {
    Glyph(usize),
    Gap,
}

enum Relation {
    Same,
    Space,
    Break,
}

/// What separates `cur` from `prev`, drawn just before it; `rtl_line`: the
/// line so far has right-to-left letters.
fn relation(prev: &Cluster, cur: &Cluster, rtl_line: bool) -> Relation {
    if prev.vertical != cur.vertical {
        return Relation::Break;
    }
    let d = cur.origin - prev.end;
    let size = prev.em.max(cur.em).max(1e-6);
    let forward = d.dot(prev.dir) / size;
    let sideways = d.cross(prev.dir).abs() / size;
    if sideways > LINE_GAP {
        Relation::Break
    } else if forward < -1.0 {
        // Glyphs placed right to left on the same baseline continue the
        // line (its spaces are found again from the positions).
        if !cur.vertical && (rtl_line || cur.is_rtl()) { Relation::Same } else { Relation::Break }
    } else if forward > SPACE_GAP {
        Relation::Space
    } else {
        Relation::Same
    }
}

/// The glyphs of a line with right-to-left letters, in logical order: sorted
/// by position along the baseline, gaps found again, then reordered.
fn logical_order(clusters: &[Cluster], line: &[Tok]) -> Vec<Tok> {
    let mut idx: Vec<usize> =
        line.iter().filter_map(|t| if let Tok::Glyph(i) = *t { Some(i) } else { None }).filter(|&i| !clusters[i].chars.is_empty()).collect();
    let Some(&first) = idx.first() else { return Vec::new() };
    let dir = clusters[first].dir;
    let along = |c: &Cluster| c.bbox.center().to_vec2().dot(dir);
    idx.sort_by(|&a, &b| along(&clusters[a]).total_cmp(&along(&clusters[b])));
    let mut visual: Vec<Tok> = Vec::with_capacity(idx.len() * 2);
    for (k, &i) in idx.iter().enumerate() {
        if k > 0 {
            let (a, b) = (&clusters[idx[k - 1]], &clusters[i]);
            let a_right = a.origin.to_vec2().dot(dir).max(a.end.to_vec2().dot(dir));
            let b_left = b.origin.to_vec2().dot(dir).min(b.end.to_vec2().dot(dir));
            if (b_left - a_right) / a.em.max(b.em).max(1e-6) > SPACE_GAP && !a.is_space() && !b.is_space() {
                visual.push(Tok::Gap);
            }
        }
        visual.push(Tok::Glyph(i));
    }
    let classes: Vec<Bidi> = visual
        .iter()
        .map(|t| match *t {
            Tok::Glyph(i) => clusters[i].bidi(),
            Tok::Gap => Bidi::Neutral,
        })
        .collect();
    let mut levels = bidi_levels(&classes);
    reorder(&mut visual, &mut levels);
    visual
}

/// A device that keeps the text and ignores everything else.
pub(crate) struct TextDevice {
    clusters: Vec<Cluster>,
    /// The page box (glyphs entirely outside it are dropped), if known.
    bounds: Option<Rect>,
    /// Bounding boxes of the active clips, each within the one before.
    clips: Vec<Rect>,
    /// The last glyph run drawn (fill-and-stroke text is drawn twice).
    last_run: Option<(usize, usize, [f64; 6], [f64; 6])>,
}

impl TextDevice {
    pub(crate) fn new() -> Self {
        Self { clusters: Vec::new(), bounds: None, clips: Vec::new(), last_run: None }
    }

    /// A device dropping text outside `page` (page space, as the device
    /// receives it: `Document::page_rect`).
    #[allow(dead_code)] // until `Document::page_text` passes the page box
    pub(crate) fn with_page_box(page: Rect) -> Self {
        Self { bounds: Some(page), ..Self::new() }
    }

    pub(crate) fn finish(self) -> PageText {
        let clusters = self.clusters;
        // Lines of tokens in drawing order.
        let mut lines: Vec<Vec<Tok>> = Vec::new();
        let mut line: Vec<Tok> = Vec::new();
        let mut rtl_line = false;
        let mut prev: Option<&Cluster> = None;
        for (i, c) in clusters.iter().enumerate() {
            if let Some(p) = prev {
                match relation(p, c, rtl_line) {
                    Relation::Break => {
                        lines.push(std::mem::take(&mut line));
                        rtl_line = false;
                    }
                    Relation::Space => line.push(Tok::Gap),
                    Relation::Same => {}
                }
            }
            line.push(Tok::Glyph(i));
            rtl_line |= c.is_rtl();
            prev = Some(c);
        }
        lines.push(line);

        let mut out = PageText::default();
        for line in lines {
            let rtl = line.iter().any(|t| matches!(*t, Tok::Glyph(i) if clusters[i].is_rtl() && !clusters[i].vertical));
            let toks = if rtl { logical_order(&clusters, &line) } else { line };
            let start = out.len();
            let mut broke = false;
            for tok in toks {
                match tok {
                    Tok::Gap => {
                        if out.len() > start && !out.ends_with_space() {
                            out.push(' ', Rect::ZERO, 0);
                        }
                    }
                    Tok::Glyph(i) => {
                        let c = &clusters[i];
                        let flags = if c.vertical { FLAG_VERTICAL } else { 0 };
                        for &ch in &c.chars {
                            if ch == ' ' && (out.len() == start || out.ends_with_space()) {
                                continue; // one space per gap, however the document spells it
                            }
                            if !broke && start > 0 {
                                // The line break before this line, now that it has text.
                                out.push('\n', Rect::ZERO, 0);
                                broke = true;
                            }
                            out.push(ch, c.bbox, flags);
                        }
                    }
                }
            }
            // No space at the end of a line.
            while out.len() > start && out.chars.last() == Some(&' ') {
                out.chars.pop();
                out.boxes.pop();
                out.flags.pop();
            }
        }
        out.chars.shrink_to_fit();
        out.boxes.shrink_to_fit();
        out.flags.shrink_to_fit();
        out
    }

    /// Whether a glyph with box `bbox` can be seen: its middle part (the
    /// nominal box is generous) is on the page and within the clip.
    fn visible(&self, bbox: Rect) -> bool {
        let (w, h) = (bbox.width() * 0.25, bbox.height() * 0.25);
        let inner = Rect::new(bbox.x0 + w, bbox.y0 + h, bbox.x1 - w, bbox.y1 - h);
        let meets = |r: &Rect| inner.x0 <= r.x1 && inner.x1 >= r.x0 && inner.y0 <= r.y1 && inner.y1 >= r.y0 && r.x0 < r.x1 && r.y0 < r.y1;
        self.bounds.as_ref().is_none_or(meets) && self.clips.last().is_none_or(meets)
    }

    #[cfg(test)]
    fn glyph(&mut self, unicode: Option<BfString>, advance: Option<f32>, t: Affine) {
        self.glyph_in(unicode, advance, t, false);
    }

    fn glyph_in(&mut self, unicode: Option<BfString>, advance: Option<f32>, t: Affine, vertical: bool) {
        let mut chars: Vec<char> = Vec::new();
        let mut add = |c: char| {
            if c.is_whitespace() {
                chars.push(' ');
            } else if !c.is_control() {
                chars.push(c);
            }
        };
        match unicode {
            Some(BfString::Char(c)) => add(c),
            // A ligature or another glyph standing for several characters:
            // they share its box.
            Some(BfString::String(s)) => s.chars().for_each(add),
            None => {}
        }
        let given = advance.map(|a| a as f64).filter(|a| a.is_finite());
        // In vertical mode the advance reported is the horizontal one of the
        // vertical metrics, 0: the em box is used.
        let zero = !vertical && given == Some(0.0);
        let adv = match given {
            Some(a) if a > 0.0 && !vertical => a,
            _ if vertical => VERTICAL_EM,
            _ => DEFAULT_ADVANCE,
        };
        let (o, e, b) = if vertical {
            (
                Point::new(adv / 2.0, VERTICAL_TOP),
                Point::new(adv / 2.0, VERTICAL_TOP - VERTICAL_EM),
                Rect::new(0.0, VERTICAL_TOP - VERTICAL_EM, adv, VERTICAL_TOP),
            )
        } else {
            (Point::ZERO, Point::new(adv, 0.0), Rect::new(0.0, DESCENT, adv, ASCENT))
        };
        let origin = t * o;
        let end = t * e;
        let em = ((t * Point::new(0.0, 1000.0)) - (t * Point::ZERO)).hypot();
        if !(origin.x.is_finite() && origin.y.is_finite() && end.x.is_finite() && end.y.is_finite() && em.is_finite()) {
            return;
        }
        let bbox = t.transform_rect_bbox(b);
        if !self.visible(bbox) {
            return;
        }

        // A combining mark, or a glyph without advance standing on the
        // previous one: part of that glyph, in its box.
        let marks = !chars.is_empty() && chars.iter().all(|&c| is_mark(c));
        if (marks || zero) && !chars.is_empty() {
            if let Some(prev) = self.clusters.last_mut() {
                let near = prev.bbox.inflate(0.3 * prev.em, 0.3 * prev.em).contains(origin);
                if near && !prev.chars.is_empty() && !prev.is_space() && prev.vertical == vertical {
                    prev.chars.extend(chars);
                    return;
                }
            }
        }

        let along = end - origin;
        let dir = if along.hypot() > 1e-9 { along / along.hypot() } else { Vec2::new(1.0, 0.0) };
        self.clusters.push(Cluster { chars, bbox, origin, end, dir, em, vertical });
    }
}

impl<'a> Device<'a> for TextDevice {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, clip: &ClipPath) {
        let b = clip.path.bounding_box();
        let b = if b.x0.is_finite() && b.y0.is_finite() && b.x1.is_finite() && b.y1.is_finite() { b } else { Rect::ZERO };
        let r = self.clips.last().map_or(b, |top| top.intersect(b));
        self.clips.push(r);
    }
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {
        self.clips.pop();
    }
    fn pop_transparency_group(&mut self) {}

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        let glyphs = run.glyphs();
        let (Some(first), Some(last)) = (glyphs.first(), glyphs.last()) else { return };
        // Text filled and stroked comes as the same run twice.
        let key = (
            glyphs.as_ptr() as usize,
            glyphs.len(),
            (props.transform * first.transform()).as_coeffs(),
            (props.transform * last.transform()).as_coeffs(),
        );
        if self.last_run == Some(key) {
            return;
        }
        self.last_run = Some(key);
        let vertical = run.writing_mode() == WritingMode::Vertical;
        for g in glyphs {
            let t = props.transform * g.transform();
            match &**g {
                Glyph::Outline(o) => self.glyph_in(o.as_unicode(), o.advance_width(), t, vertical),
                Glyph::Type3(t3) => self.glyph_in(t3.as_unicode(), t3.advance_width(), t, vertical),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text set at 10 pt on a page 800 pt high (y down), `x` from the left.
    fn glyph_at(dev: &mut TextDevice, c: char, x: f64, baseline: f64) {
        // Glyph space (1000 units per em, y up) -> page space.
        let t = Affine::new([0.01, 0.0, 0.0, -0.01, x, baseline]);
        dev.glyph(Some(BfString::Char(c)), Some(500.0), t);
    }

    fn line(dev: &mut TextDevice, text: &str, x: f64, baseline: f64) {
        let mut x = x;
        for c in text.chars() {
            if c == ' ' {
                // A gap, not a glyph (as most PDFs set word spaces).
                x += 5.0;
                continue;
            }
            if is_mark(c) {
                // A combining mark without advance, at the pen.
                let t = Affine::new([0.01, 0.0, 0.0, -0.01, x, baseline]);
                dev.glyph(Some(BfString::Char(c)), Some(0.0), t);
                continue;
            }
            glyph_at(dev, c, x, baseline);
            x += 5.0;
        }
    }

    /// `text` (logical order) drawn right to left from `right`: each glyph
    /// placed to the left of the previous one, as producers writing logical
    /// order do.
    fn rtl_line(dev: &mut TextDevice, text: &str, right: f64, baseline: f64) {
        let mut x = right;
        for c in text.chars() {
            x -= 5.0;
            if c == ' ' {
                continue;
            }
            glyph_at(dev, c, x, baseline);
        }
    }

    #[test]
    fn gaps_become_spaces_and_new_baselines_line_breaks() {
        let mut dev = TextDevice::new();
        line(&mut dev, "Hello big World", 100.0, 200.0);
        line(&mut dev, "next line", 100.0, 212.0);
        let text = dev.finish();
        assert_eq!(text.text(), "Hello big World\nnext line");
        // Character boxes: "H" starts at x = 100 and is 5 wide, around the baseline.
        let h = text.char_box(0);
        assert!((h.x0 - 100.0).abs() < 1e-3 && (h.x1 - 105.0).abs() < 1e-3, "{h:?}");
        assert!(h.y0 < 200.0 && h.y1 > 200.0 && (h.height() - 10.2).abs() < 1e-3, "{h:?}");
        // Added separators have empty boxes.
        assert_eq!(text.char_box(5), Rect::ZERO);
    }

    #[test]
    fn an_explicit_space_glyph_is_not_doubled() {
        let mut dev = TextDevice::new();
        glyph_at(&mut dev, 'a', 0.0, 50.0);
        glyph_at(&mut dev, ' ', 5.0, 50.0);
        glyph_at(&mut dev, ' ', 10.0, 50.0);
        glyph_at(&mut dev, 'b', 30.0, 50.0); // and a gap on top
        dev.glyph(Some(BfString::String("fi".into())), Some(600.0), Affine::new([0.01, 0.0, 0.0, -0.01, 35.0, 50.0]));
        dev.glyph(None, Some(500.0), Affine::new([0.01, 0.0, 0.0, -0.01, 41.0, 50.0]));
        assert_eq!(dev.finish().text(), "a bfi");
    }

    #[test]
    fn characters_are_found_by_position_for_selecting() {
        let mut dev = TextDevice::new();
        line(&mut dev, "Hello big World", 100.0, 200.0);
        line(&mut dev, "next line", 100.0, 212.0);
        let text = dev.finish();
        // "Hello big World\nnext line": 'b' is character 6, at x = 130..135.
        assert_eq!(text.index_at(Point::new(132.0, 198.0)), Some(6));
        assert_eq!(text.index_at(Point::new(127.0, 198.0)), None, "the gap between words");
        assert_eq!(text.index_at(Point::new(132.0, 150.0)), None, "above the text");
        // Nearest: in the gap, the neighbour; past the end of a line, its last
        // character (not one on the next line); below everything, the last line.
        assert_eq!(text.nearest_index(Point::new(127.0, 198.0)), Some(4));
        assert_eq!(text.nearest_index(Point::new(128.5, 198.0)), Some(6));
        assert_eq!(text.nearest_index(Point::new(400.0, 199.0)), Some(14), "end of the first line");
        assert_eq!(text.nearest_index(Point::new(400.0, 300.0)), Some(24), "end of the last line");
        assert_eq!(text.nearest_index(Point::new(0.0, 0.0)), Some(0));
        assert_eq!(PageText::default().nearest_index(Point::new(0.0, 0.0)), None);

        // Words, ranges and their text.
        assert_eq!(text.word_at(7), 6..9);
        assert_eq!(text.substring(text.word_at(7)), "big");
        assert_eq!(text.word_at(5), 5..6, "a space is its own unit");
        assert_eq!(text.word_at(99), 25..25);
        assert_eq!(text.substring(10..20), "World\nnext");
        assert_eq!(text.substring(20..999), " line");
        let rects = text.range_rects(10..20);
        assert_eq!(rects.len(), 2, "one rectangle per line");
        assert!((rects[0].x0 - 150.0).abs() < 1e-3 && (rects[0].x1 - 175.0).abs() < 1e-3, "{rects:?}");
        assert!((rects[1].x0 - 100.0).abs() < 1e-3 && (rects[1].x1 - 120.0).abs() < 1e-3, "{rects:?}");
        assert!(text.range_rects(30..40).is_empty());
    }

    #[test]
    fn find_ignores_case_and_white_space_kinds() {
        let mut dev = TextDevice::new();
        line(&mut dev, "The Quick brown", 100.0, 200.0);
        line(&mut dev, "fox. the END", 100.0, 212.0);
        let text = dev.finish();
        assert_eq!(text.text(), "The Quick brown\nfox. the END");

        let hits = text.find(&Needle::new("  tHe ").unwrap());
        assert_eq!(hits.iter().map(|h| h.range.clone()).collect::<Vec<_>>(), [0..3, 21..24]);
        assert_eq!(hits[0].rects.len(), 1);
        let r = hits[0].rects[0];
        assert!((r.x0 - 100.0).abs() < 1e-3 && (r.x1 - 115.0).abs() < 1e-3, "{r:?}");

        // Across the line break: one rectangle per line.
        let hits = text.find(&Needle::new("brown   fox").unwrap());
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rects.len(), 2);
        assert!(hits[0].rects[0].y1 < hits[0].rects[1].y1);
        assert!((hits[0].rects[1].x0 - 100.0).abs() < 1e-3);

        assert!(text.find(&Needle::new("cat").unwrap()).is_empty());
        assert!(Needle::new("   ").is_none());
        assert!(Needle::new("Fox.").unwrap().is_in(&text.folded()));
        assert!(!Needle::new("foxes").unwrap().is_in(&text.folded()));
        // Not overlapping.
        let mut dev = TextDevice::new();
        line(&mut dev, "aaaa", 0.0, 10.0);
        assert_eq!(dev.finish().find(&Needle::new("aa").unwrap()).len(), 2);
    }

    #[test]
    fn right_to_left_glyphs_stay_on_one_line_in_logical_order() {
        // Hebrew "שלום עולם" drawn glyph by glyph leftwards (logical order).
        let mut dev = TextDevice::new();
        rtl_line(&mut dev, "שלום עולם", 300.0, 100.0);
        let text = dev.finish();
        assert_eq!(text.text(), "שלום עולם");
        // The first letter (ש) is the rightmost glyph.
        let b = text.char_box(0);
        assert!((b.x0 - 295.0).abs() < 1e-3 && (b.x1 - 300.0).abs() < 1e-3, "{b:?}");
        let hits = text.search_str("עולם", SearchOptions::default()).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].range, 5..9);
        assert_eq!(hits[0].rects.len(), 1);
        assert!((hits[0].rects[0].x0 - 255.0).abs() < 1e-3 && (hits[0].rects[0].x1 - 275.0).abs() < 1e-3, "{:?}", hits[0].rects);

        // The same words drawn in visual order (left to right, as many
        // producers do) give the same logical text.
        let mut dev = TextDevice::new();
        let visual: String = "שלום עולם".chars().rev().collect();
        line(&mut dev, &visual, 255.0, 100.0);
        assert_eq!(dev.finish().text(), "שלום עולם");

        // Arabic with a number: the digits keep their left-to-right order.
        let mut dev = TextDevice::new();
        // Visual: "123 سلام" read right to left is "سلام 123".
        line(&mut dev, "123 مالس", 0.0, 50.0);
        assert_eq!(dev.finish().text(), "سلام 123");

        // A line of RTL followed by a new line.
        let mut dev = TextDevice::new();
        rtl_line(&mut dev, "אב", 100.0, 100.0);
        rtl_line(&mut dev, "גד", 100.0, 112.0);
        assert_eq!(dev.finish().text(), "אב\nגד");

        // Mixed: an English word inside a Hebrew sentence (logical "אבג abc דהו").
        let mut dev = TextDevice::new();
        rtl_line(&mut dev, "אבג", 300.0, 100.0); // 285..300
        line(&mut dev, "abc", 265.0, 100.0); // 265..280
        rtl_line(&mut dev, "דהו", 260.0, 100.0); // 245..260
        assert_eq!(dev.finish().text(), "אבג abc דהו");
    }

    #[test]
    fn combining_marks_share_the_box_of_their_base() {
        let mut dev = TextDevice::new();
        let t = |x: f64| Affine::new([0.01, 0.0, 0.0, -0.01, x, 50.0]);
        dev.glyph(Some(BfString::Char('c')), Some(500.0), t(0.0));
        // A zero-advance caron drawn at the pen after the base.
        dev.glyph(Some(BfString::Char('\u{30C}')), Some(0.0), t(5.0));
        dev.glyph(Some(BfString::Char('a')), Some(500.0), t(5.0));
        let text = dev.finish();
        assert_eq!(text.text(), "c\u{30C}a");
        assert_eq!(text.char_box(1), text.char_box(0));
        assert!((text.char_box(2).x0 - 5.0).abs() < 1e-3);

        // Hebrew with a point: bet + dagesh, then alef, drawn right to left.
        let mut dev = TextDevice::new();
        dev.glyph(Some(BfString::Char('ב')), Some(500.0), t(95.0));
        dev.glyph(Some(BfString::Char('\u{5BC}')), Some(0.0), t(95.0));
        dev.glyph(Some(BfString::Char('א')), Some(500.0), t(90.0));
        let text = dev.finish();
        assert_eq!(text.text(), "ב\u{5BC}א");
        assert_eq!(text.char_box(1), text.char_box(0));
        // Searching without diacritics finds the pointed word.
        let opts = SearchOptions { ignore_diacritics: true, ..SearchOptions::default() };
        assert_eq!(text.search_str("בא", opts).unwrap()[0].range, 0..3);
    }

    #[test]
    fn vertical_text_runs_down_columns() {
        // Vertical CJK, 10 pt: glyph origin displaced by (-500, -880) as hayro
        // does for the default DW2, columns from right to left.
        let mut dev = TextDevice::new();
        let glyph = |dev: &mut TextDevice, c: char, x: f64, top: f64| {
            let t = Affine::new([0.01, 0.0, 0.0, -0.01, x, top]) * Affine::translate((-500.0, -880.0));
            dev.glyph_in(Some(BfString::Char(c)), Some(0.0), t, true);
        };
        for (k, c) in "日本語".chars().enumerate() {
            glyph(&mut dev, c, 200.0, 100.0 + 10.0 * k as f64);
        }
        for (k, c) in "文字".chars().enumerate() {
            glyph(&mut dev, c, 185.0, 100.0 + 10.0 * k as f64);
        }
        let text = dev.finish();
        assert_eq!(text.text(), "日本語\n文字");
        assert!(text.is_vertical(0));
        let b = text.char_box(0);
        assert!((b.x0 - 195.0).abs() < 1e-3 && (b.x1 - 205.0).abs() < 1e-3, "{b:?}");
        assert!((b.y0 - 100.0).abs() < 1e-3 && (b.y1 - 110.0).abs() < 1e-3, "{b:?}");
        // One rectangle per column.
        let rects = text.range_rects(0..text.len());
        assert_eq!(rects.len(), 2, "{rects:?}");
        assert!((rects[0].y1 - 130.0).abs() < 1e-3 && (rects[0].width() - 10.0).abs() < 1e-3, "{rects:?}");
        // Double click: an ideograph alone.
        assert_eq!(text.word_at(1), 1..2);
    }

    #[test]
    fn clipped_and_off_page_text_is_left_out() {
        let mut dev = TextDevice::with_page_box(Rect::new(0.0, 0.0, 200.0, 200.0));
        line(&mut dev, "in", 10.0, 100.0);
        line(&mut dev, "out", 300.0, 100.0);
        line(&mut dev, "up", 10.0, -50.0);
        let mut clip = BezPath::new();
        clip.move_to((0.0, 150.0));
        clip.line_to((50.0, 150.0));
        clip.line_to((50.0, 170.0));
        clip.line_to((0.0, 170.0));
        clip.close_path();
        dev.push_clip_path(&ClipPath { path: clip, fill: hayro_interpret::FillRule::NonZero });
        line(&mut dev, "kept", 10.0, 160.0);
        line(&mut dev, "cut", 100.0, 160.0);
        dev.pop_clip();
        line(&mut dev, "end", 100.0, 180.0);
        assert_eq!(dev.finish().text(), "in\nkept\nend");
    }

    #[test]
    fn rectangles_split_at_column_gutters() {
        let mut dev = TextDevice::new();
        // Two columns on the same baselines, drawn line by line across both.
        line(&mut dev, "left", 0.0, 100.0);
        line(&mut dev, "right", 60.0, 100.0);
        let text = dev.finish();
        assert_eq!(text.text(), "left right");
        assert_eq!(text.range_rects(0..text.len()).len(), 2);
        // A word space is not a gutter.
        let mut dev = TextDevice::new();
        line(&mut dev, "a word", 0.0, 100.0);
        let text = dev.finish();
        assert_eq!(text.range_rects(0..text.len()).len(), 1);
    }

    #[test]
    fn case_folding_keeps_offsets() {
        let mut dev = TextDevice::new();
        line(&mut dev, "Die STRASSE und straße", 0.0, 100.0);
        line(&mut dev, "İstanbul", 0.0, 112.0);
        let text = dev.finish();
        let hits = text.find(&Needle::new("Straße").unwrap());
        let ranges: Vec<_> = hits.iter().map(|h| h.range.clone()).collect();
        assert_eq!(ranges, [4..11, 16..22]);
        assert_eq!(text.substring(16..22), "straße");
        // A match ending inside the "ss" of ß covers the whole ß.
        let hits = text.find(&Needle::new("stras").unwrap());
        assert_eq!(hits[1].range, 16..21);
        let hits = text.find(&Needle::new("istanbul").unwrap());
        assert_eq!(hits.len(), 1);
        assert_eq!(text.substring(hits[0].range.clone()), "İstanbul");
        // Case-sensitive search.
        let opts = SearchOptions { case_sensitive: true, ..SearchOptions::default() };
        assert_eq!(text.search_str("STRASSE", opts).unwrap().len(), 1);
        assert_eq!(text.search_str("strasse", opts).unwrap().len(), 0);
    }

    #[test]
    fn cjk_words_on_double_click() {
        let mut dev = TextDevice::new();
        line(&mut dev, "東京タワーへいくabc", 0.0, 100.0);
        let text = dev.finish();
        assert_eq!(text.word_at(0), 0..1, "an ideograph alone");
        assert_eq!(text.word_at(1), 1..2);
        assert_eq!(text.word_at(3), 2..5, "a katakana run");
        assert_eq!(text.word_at(6), 5..8, "a hiragana run");
        assert_eq!(text.word_at(9), 8..11, "latin after kana");
        // Accented word with a decomposed mark.
        let mut dev = TextDevice::new();
        line(&mut dev, "x", 0.0, 100.0);
        line(&mut dev, "ce\u{301}de y", 10.0, 100.0);
        let text = dev.finish();
        assert_eq!(text.substring(text.word_at(3)), "ce\u{301}de");
    }

    #[test]
    fn search_options() {
        let mut dev = TextDevice::new();
        line(&mut dev, "Čokolada i ćevapi, đak", 0.0, 100.0);
        line(&mut dev, "ﬁnal exam-", 0.0, 112.0);
        line(&mut dev, "ple cat category", 0.0, 124.0);
        let text = dev.finish();
        let plain = SearchOptions::default();
        let loose = SearchOptions { ignore_diacritics: true, ..plain };
        assert!(text.search_str("cokolada", plain).unwrap().is_empty());
        assert_eq!(text.search_str("cokolada", loose).unwrap()[0].range, 0..8);
        assert_eq!(text.search_str("cevapi", loose).unwrap().len(), 1);
        assert_eq!(text.search_str("dak", loose).unwrap().len(), 1);
        assert_eq!(text.search_str("ČOKO", loose).unwrap().len(), 1);
        // Ligature.
        let fin = text.search_str("final", plain).unwrap();
        assert_eq!(fin.len(), 1);
        assert_eq!(text.substring(fin[0].range.clone()), "ﬁnal");
        let off = SearchOptions { expand_ligatures: false, ..plain };
        assert!(text.search_str("final", off).unwrap().is_empty());
        // Hyphenated across the line break, highlighted on both lines.
        let ex = text.search_str("example", plain).unwrap();
        assert_eq!(ex.len(), 1);
        assert_eq!(ex[0].rects.len(), 2);
        assert_eq!(text.substring(ex[0].range.clone()), "exam-\nple");
        let no_join = SearchOptions { join_hyphenated: false, ..plain };
        assert!(text.search_str("example", no_join).unwrap().is_empty());
        assert_eq!(text.search_str("exam- ple", no_join).unwrap().len(), 1);
        // Whole word.
        let whole = SearchOptions { whole_word: true, ..plain };
        assert_eq!(text.search_str("cat", plain).unwrap().len(), 2);
        assert_eq!(text.search_str("cat", whole).unwrap().len(), 1);
        // Regex.
        let re = SearchOptions { regex: true, ..plain };
        let hits = text.search_str(r"cat\w*", re).unwrap();
        assert_eq!(hits.iter().map(|h| text.substring(h.range.clone())).collect::<Vec<_>>(), ["cat", "category"]);
        assert_eq!(text.search_str(r"CAT\b", re).unwrap().len(), 1);
        assert_eq!(text.search_str(r"cevapi", SearchOptions { ignore_diacritics: true, ..re }).unwrap().len(), 1);
        assert!(matches!(Query::new("(", re), Err(QueryError::Regex(_))));
        assert_eq!(Query::new("  ", plain).unwrap_err(), QueryError::Empty);
        // Prefilter.
        let q = Query::new("CEVAPI", loose).unwrap();
        assert!(q.is_in(&text.normalized(q.normalization())));
        assert!(!Query::new("burek", loose).unwrap().is_in(&text.normalized(loose.normalization())));
    }

    #[test]
    fn snippets_around_matches() {
        let mut dev = TextDevice::new();
        line(&mut dev, "one two three four", 0.0, 100.0);
        line(&mut dev, "five six seven", 0.0, 112.0);
        let text = dev.finish();
        let m = text.search_str("four five", SearchOptions::default()).unwrap();
        let s = text.snippet(m[0].range.clone(), 6);
        assert_eq!(s.text, "…three four five six…");
        let h: String = s.text.chars().skip(s.highlight.start).take(s.highlight.len()).collect();
        assert_eq!(h, "four five");
        let s = text.snippet(0..3, 100);
        assert_eq!(s.text, "one two three four five six seven");
        assert_eq!(s.highlight, 0..3);
    }

    #[test]
    fn bidi_reordering() {
        let mut items: Vec<char> = "abc".chars().collect();
        let mut levels = vec![1, 1, 1];
        reorder(&mut items, &mut levels);
        assert_eq!(items.iter().collect::<String>(), "cba");
        let mut items: Vec<char> = "ab12".chars().collect();
        let mut levels = vec![1, 1, 2, 2];
        reorder(&mut items, &mut levels);
        assert_eq!(items.iter().collect::<String>(), "12ba");
    }

    /// OCR-like parts: boxes on lines 20 apart, separators with empty boxes.
    fn ocr_parts(text: &str, y: f32) -> (Vec<char>, Vec<[f32; 4]>) {
        let mut chars = Vec::new();
        let mut boxes = Vec::new();
        let (mut x, mut line) = (10.0f32, 0.0f32);
        for c in text.chars() {
            chars.push(c);
            match c {
                '\n' => {
                    boxes.push([0.0; 4]);
                    line += 1.0;
                    x = 10.0;
                }
                ' ' => {
                    boxes.push([0.0; 4]);
                    x += 4.0;
                }
                _ => {
                    let y0 = y + line * 20.0;
                    boxes.push([x, y0, x + 6.0, y0 + 12.0]);
                    x += 6.0;
                }
            }
        }
        (chars, boxes)
    }

    #[test]
    fn page_text_from_parts_searches_and_selects() {
        let (chars, boxes) = ocr_parts("Čađa je crna\nŠuma zelena", 100.0);
        let t = PageText::from_parts(chars, boxes);
        assert_eq!(t.text(), "Čađa je crna\nŠuma zelena");
        // The default keeps diacritics: "čađa" finds it, "cada" only with
        // ignore_diacritics.
        assert!(t.search_str("cada", SearchOptions::default()).unwrap().is_empty());
        assert_eq!(t.search_str("ČAĐA", SearchOptions::default()).unwrap().len(), 1);
        let hits = t.search_str("cada", SearchOptions { ignore_diacritics: true, ..SearchOptions::default() }).unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].range, 0..4);
        assert_eq!(hits[0].rects.len(), 1);
        let r = hits[0].rects[0];
        assert!(r.width() > 0.0 && r.height() > 0.0);
        let word = (0..4).map(|i| t.char_box(i)).reduce(|a, b| a.union(b)).unwrap();
        assert!(r.x0 >= word.x0 && r.y0 >= word.y0 && r.x1 <= word.x1 && r.y1 <= word.y1, "{r:?} in {word:?}");
        // Across the line break: one rectangle per line.
        let hits = t.search_str("crna šuma", SearchOptions::default()).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rects.len(), 2);
        assert!(t.snippet(hits[0].range.clone(), 5).text.contains("crna Šuma"));
        // Words: a click in "zelena" selects it.
        let z = t.chars().iter().position(|&c| c == 'z').unwrap();
        assert_eq!(t.substring(t.word_at(z + 2)), "zelena");
        let p = t.char_box(z + 1).center();
        assert_eq!(t.index_at(p), Some(z + 1));
        assert_eq!(t.substring(t.word_at(t.nearest_index(p).unwrap())), "zelena");
        assert_eq!(t.substring(t.word_at(1)), "Čađa");
    }

    #[test]
    fn page_text_from_parts_is_made_consistent() {
        // Lengths differ: the longer list is cut.
        let t = PageText::from_parts(vec!['a', 'b', 'c'], vec![[0.0, 0.0, 1.0, 1.0], [3.0, 3.0, 2.0, 2.0]]);
        assert_eq!(t.text(), "ab");
        assert_eq!(t.char_box(1), Rect::new(2.0, 2.0, 3.0, 3.0), "corners in order");
        let t = PageText::from_parts(
            vec!['x', '\r', '\n', 'y', '\t', 'z', '\u{1}'],
            vec![[f32::NAN, 0.0, 1.0, 1.0], [1.0; 4], [1.0; 4], [0.0, 0.0, 1.0, 1.0], [5.0; 4], [2.0, 0.0, 3.0, 1.0], [0.0; 4]],
        );
        assert_eq!(t.text(), "x\ny z");
        assert_eq!(t.char_box(0), Rect::ZERO, "a box that is not finite is empty");
        assert_eq!(t.char_box(1), Rect::ZERO, "separators have empty boxes");
        assert_eq!(t.char_box(3), Rect::ZERO);
        assert!(PageText::from_parts(Vec::new(), Vec::new()).is_empty());
    }

    #[test]
    fn ocr_text_is_merged_with_extracted_text() {
        let (chars, boxes) = ocr_parts("Naslov stranice\nČađa je crna", 100.0);
        let ocr = PageText::from_parts(chars, boxes);
        // No extracted text: the OCR text.
        assert_eq!(PageText::default().merged_with_ocr(&ocr), ocr);
        // Extracted text covering the first OCR line: only the second is added.
        let (chars, boxes) = ocr_parts("Naslov stranice", 100.0);
        let m = PageText::from_parts(chars, boxes).merged_with_ocr(&ocr);
        assert_eq!(m.text(), "Naslov stranice\nČađa je crna");
        assert_eq!(m.search_str("čađa", SearchOptions::default()).unwrap().len(), 1);
        // Extracted text elsewhere on the page: everything is added.
        let (chars, boxes) = ocr_parts("Podnožje", 700.0);
        let m = PageText::from_parts(chars, boxes).merged_with_ocr(&ocr);
        assert_eq!(m.text(), "Podnožje\nNaslov stranice\nČađa je crna");
    }
}
