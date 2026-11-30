//! Comparing two documents: which pages correspond, what text changed on
//! them (word by word, with the changed characters inside a replaced word),
//! what else changed on the pages (size, rotation, pixels) and in the
//! document (metadata, outline, attachments, comments, form values).
//!
//! Pure: the pages come from a [`CompareSource`] the caller implements (text
//! with character boxes from [`PageText`], the page size, and optionally a
//! small grey rendering for the visual comparison), the document-level lists
//! as a [`DocMeta`]. Nothing here renders or reads files.
//!
//! * Pages are matched by text similarity (MinHash estimates of the Jaccard
//!   similarity of word 3-grams, then an alignment that keeps page order), so
//!   an inserted, deleted or moved page shows as that and not as every
//!   following page changed; or simply page by page ([`PageAlignment`]).
//! * The text of a matched pair is split into words and punctuation (line
//!   breaks and runs of spaces never count, a word hyphenated across a line
//!   break is one word), so a reflowed paragraph is no difference. The words
//!   are compared with a patience diff (unique words as anchors) and Myers'
//!   algorithm between them; a replaced word gets its changed characters.
//!   A deleted run whose words reappear inserted elsewhere is reported once,
//!   as moved.
//! * Repeated running headers and footers and page numbers can be left out.
//!
//! Bounded: at most [`CompareOptions::max_tokens`] words per document,
//! [`CompareOptions::max_time`], [`CompareOptions::max_changes`]; Myers'
//! algorithm gives up beyond [`MAX_EDIT_DISTANCE`] edits in one stretch (the
//! stretch is then one replacement). Whatever was cut short is said in
//! [`CompareResult::notes`] and [`CompareResult::truncated`]. Deterministic:
//! the same inputs give the same result.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use pdfrust_core::kurbo::Rect;

use crate::text::PageText;

/// Edits Myers' algorithm looks for in one stretch between anchors at most
/// (its trace holds about the square of this many numbers).
pub const MAX_EDIT_DISTANCE: usize = 1500;
/// Old × new pages aligned by similarity at most; larger documents are
/// aligned page by page (and a note says so).
pub const MAX_ALIGN_CELLS: usize = 4_000_000;
/// MinHash functions per page.
const SIGNATURE: usize = 32;
/// Estimated similarity below which two pages are never matched directly.
const MATCH_MIN: f32 = 0.2;
/// Estimated similarity from which a page found elsewhere counts as moved.
const MOVED_MIN: f32 = 0.5;
/// Text kept of a change (characters, each side).
const SNIPPET_CHARS: usize = 240;
/// Regions of one page the visual comparison reports at most.
const MAX_REGIONS: usize = 200;
/// The top and bottom part of a page (fraction of its height) where running
/// headers, footers and page numbers are looked for.
const ZONE: f64 = 0.12;

// --------------------------------------------------------------- options

/// How pages of the two documents are paired.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PageAlignment {
    /// By the similarity of their text: inserted, deleted and moved pages
    /// are found.
    #[default]
    Similarity,
    /// Page 1 with page 1, page 2 with page 2, ...
    SameNumbers,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompareOptions {
    pub alignment: PageAlignment,
    pub ignore_case: bool,
    /// Words split or joined by a space ("data base" / "database") are no
    /// difference. (Line breaks and runs of spaces never are.)
    pub ignore_whitespace: bool,
    /// `č` = `c`, `é` = `e` ...
    pub ignore_diacritics: bool,
    /// Lines repeated at the top or bottom of the pages of a document.
    pub ignore_headers_footers: bool,
    /// A line at the top or bottom of a page that is only a page number
    /// ("12", "- 12 -", "Page 3 of 9", "xiv").
    pub ignore_page_numbers: bool,
    /// Compare the rendered pages too ([`CompareSource::render`]).
    pub visual: bool,
    /// Pixels per point of the visual comparison's renderings.
    pub visual_scale: f32,
    /// Grey levels (0-255) two pixels may differ by and count as equal.
    pub visual_tolerance: u8,
    /// Words read per document at most.
    pub max_tokens: usize,
    pub max_time: Duration,
    pub max_changes: usize,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            alignment: PageAlignment::Similarity,
            ignore_case: false,
            ignore_whitespace: false,
            ignore_diacritics: false,
            ignore_headers_footers: false,
            ignore_page_numbers: false,
            visual: true,
            visual_scale: 0.75,
            visual_tolerance: 48,
            max_tokens: 3_000_000,
            max_time: Duration::from_secs(180),
            max_changes: 50_000,
        }
    }
}

// ---------------------------------------------------------------- inputs

/// One page as the comparison needs it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageInput {
    /// The text with its character boxes (page space as shown, y down).
    pub text: PageText,
    /// Width and height as shown (after `/Rotate`), points.
    pub size: (f64, f64),
    /// `/Rotate`, degrees clockwise.
    pub rotation: u16,
    /// The page label ("iv", "A-3"), or empty.
    pub label: String,
}

/// A page rendered in grey (one byte per pixel, 0 black, 255 white), row by
/// row, for the visual comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Raster {
    pub width: usize,
    pub height: usize,
    pub gray: Vec<u8>,
}

impl Raster {
    fn at(&self, x: usize, y: usize) -> u8 {
        self.gray[y * self.width + x]
    }
}

/// The pages of one document.
pub trait CompareSource {
    fn page_count(&self) -> usize;
    /// Page `index` (an empty text for a page that cannot be read).
    fn page(&self, index: usize) -> PageInput;
    /// Page `index` rendered at `scale` pixels per point, in grey; `None`
    /// when it cannot be (no visual comparison of it then).
    fn render(&self, _index: usize, _scale: f32) -> Option<Raster> {
        None
    }
}

impl CompareSource for Vec<PageInput> {
    fn page_count(&self) -> usize {
        self.len()
    }
    fn page(&self, index: usize) -> PageInput {
        self.get(index).cloned().unwrap_or_default()
    }
}

/// An attachment of a document, for the comparison.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AttachmentInput {
    pub name: String,
    pub size: Option<u64>,
    /// MD5 in hexadecimal, when the document has it.
    pub checksum: Option<String>,
}

/// A comment (annotation) of a document, for the comparison.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CommentInput {
    /// 0-based.
    pub page: usize,
    /// `Text`, `Highlight`, ...
    pub kind: String,
    pub author: String,
    pub text: String,
}

/// The document-level lists of a document (all optional: empty lists
/// compare as equal).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DocMeta {
    /// Information dictionary entries (key, value as shown).
    pub info: Vec<(String, String)>,
    /// Outline titles in order, each indented by two spaces per level.
    pub outline: Vec<String>,
    pub attachments: Vec<AttachmentInput>,
    pub comments: Vec<CommentInput>,
    /// Form fields: (fully qualified name, value).
    pub fields: Vec<(String, String)>,
}

// --------------------------------------------------------------- results

/// What kind of difference a [`Change`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ChangeKind {
    /// Text only in the new document.
    Inserted,
    /// Text only in the old document.
    Deleted,
    /// Text replaced by other text.
    Replaced,
    /// Text that is in both, at another place.
    Moved,
    /// A page only in the new document.
    PageInserted,
    /// A page only in the old document.
    PageDeleted,
    /// A page that is in both, at another position.
    PageMoved,
    PageSize,
    PageRotation,
    /// Pixels differ (images, drawings) where the text does not.
    Visual,
}

impl ChangeKind {
    pub const ALL: [ChangeKind; 10] = [
        ChangeKind::Inserted,
        ChangeKind::Deleted,
        ChangeKind::Replaced,
        ChangeKind::Moved,
        ChangeKind::PageInserted,
        ChangeKind::PageDeleted,
        ChangeKind::PageMoved,
        ChangeKind::PageSize,
        ChangeKind::PageRotation,
        ChangeKind::Visual,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&k| k == self).unwrap_or(0)
    }

    /// A change of the text (not of a page as a whole).
    pub fn is_text(self) -> bool {
        matches!(self, ChangeKind::Inserted | ChangeKind::Deleted | ChangeKind::Replaced | ChangeKind::Moved)
    }

    /// A stable name (command line, tests).
    pub fn code(self) -> &'static str {
        match self {
            ChangeKind::Inserted => "inserted",
            ChangeKind::Deleted => "deleted",
            ChangeKind::Replaced => "replaced",
            ChangeKind::Moved => "moved",
            ChangeKind::PageInserted => "page-inserted",
            ChangeKind::PageDeleted => "page-deleted",
            ChangeKind::PageMoved => "page-moved",
            ChangeKind::PageSize => "page-size",
            ChangeKind::PageRotation => "page-rotation",
            ChangeKind::Visual => "visual",
        }
    }
}

/// Two pages that correspond (or a page of one document only).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PagePair {
    /// 0-based page of the old document.
    pub old: Option<usize>,
    pub new: Option<usize>,
    /// Estimated text similarity (0..1; 0 for a page of one document).
    pub similarity: f32,
    /// The pages are at different positions (the page was moved).
    pub moved: bool,
}

/// One difference. Rectangles are in page space (points, y down) of the old
/// and of the new page.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub kind: ChangeKind,
    /// Index in [`CompareResult::pairs`] (for a moved text: the pair of its
    /// new place).
    pub pair: usize,
    pub old_page: Option<usize>,
    pub new_page: Option<usize>,
    /// The text's lines (one rectangle per line part).
    pub old_rects: Vec<Rect>,
    pub new_rects: Vec<Rect>,
    /// Inside a replaced word: just the changed characters (empty when the
    /// replacement was not refined).
    pub old_detail: Vec<Rect>,
    pub new_detail: Vec<Rect>,
    /// The text (cut to [`SNIPPET_CHARS`] characters), or a description for
    /// page-level changes ("595 × 842").
    pub old_text: String,
    pub new_text: String,
}

/// What a [`DocChange`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DocChangeKind {
    Metadata,
    Outline,
    Attachment,
    Comment,
    FormField,
}

impl DocChangeKind {
    pub const ALL: [DocChangeKind; 5] =
        [DocChangeKind::Metadata, DocChangeKind::Outline, DocChangeKind::Attachment, DocChangeKind::Comment, DocChangeKind::FormField];

    pub fn code(self) -> &'static str {
        match self {
            DocChangeKind::Metadata => "metadata",
            DocChangeKind::Outline => "outline",
            DocChangeKind::Attachment => "attachment",
            DocChangeKind::Comment => "comment",
            DocChangeKind::FormField => "form-field",
        }
    }
}

/// A difference of the document as a whole. `old` / `new` is `None` for
/// something only in the other document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocChange {
    pub kind: DocChangeKind,
    /// The key, field, attachment name, or outline position.
    pub name: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

/// Why a comparison is incomplete or simplified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Note {
    /// More words than [`CompareOptions::max_tokens`]: later pages were not
    /// compared.
    TokenLimit,
    /// [`CompareOptions::max_time`] passed.
    TimeLimit,
    /// More differences than [`CompareOptions::max_changes`].
    ChangeLimit,
    /// Too many pages for alignment by similarity: compared page by page.
    AlignmentSimplified,
    /// A stretch with very many edits was taken as one replacement.
    DiffSimplified,
    /// A page had more differing regions than are listed.
    RegionLimit,
    /// The comparison was cancelled.
    Cancelled,
}

/// Counts of a result.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    /// Changes of each kind, indexed by [`ChangeKind::index`].
    pub counts: [usize; 10],
    /// Pages of the old and of the new document with a change, sorted.
    pub old_pages: Vec<usize>,
    pub new_pages: Vec<usize>,
    pub doc_changes: usize,
    pub old_page_count: usize,
    pub new_page_count: usize,
}

impl Summary {
    pub fn count(&self, kind: ChangeKind) -> usize {
        self.counts[kind.index()]
    }

    pub fn total(&self) -> usize {
        self.counts.iter().sum::<usize>() + self.doc_changes
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompareResult {
    pub pairs: Vec<PagePair>,
    /// In the order of the pairs, and on a page in reading order.
    pub changes: Vec<Change>,
    pub doc_changes: Vec<DocChange>,
    pub summary: Summary,
    /// Something was not compared (see `notes`).
    pub truncated: bool,
    pub notes: Vec<Note>,
}

impl CompareResult {
    pub fn has_differences(&self) -> bool {
        !self.changes.is_empty() || !self.doc_changes.is_empty()
    }

    /// Comparing stops: cancelled, out of time, too many changes.
    fn halted(&self) -> bool {
        self.notes.iter().any(|n| matches!(n, Note::Cancelled | Note::TimeLimit | Note::ChangeLimit))
    }

    fn note(&mut self, n: Note) {
        if !self.notes.contains(&n) {
            self.notes.push(n);
        }
        if !matches!(n, Note::AlignmentSimplified | Note::DiffSimplified) {
            self.truncated = true;
        }
    }
}

// ------------------------------------------------------------ comparing

/// Compare `old` with `new`. `cancel` stops it (the result so far comes
/// back with [`Note::Cancelled`]); `progress` gets 0..1 as it goes.
pub fn compare(
    old: &dyn CompareSource,
    new: &dyn CompareSource,
    old_meta: &DocMeta,
    new_meta: &DocMeta,
    opts: &CompareOptions,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> CompareResult {
    let start = Instant::now();
    let deadline = start + opts.max_time;
    let mut result = CompareResult::default();
    let stop = |r: &mut CompareResult| -> bool {
        if cancel.load(Ordering::Relaxed) {
            r.note(Note::Cancelled);
            return true;
        }
        if Instant::now() > deadline {
            r.note(Note::TimeLimit);
            return true;
        }
        false
    };

    // 1. Words of every page.
    let mut interner = Interner::default();
    let (n_old, n_new) = (old.page_count(), new.page_count());
    let total = (n_old + n_new).max(1) as f32;
    let mut done = 0usize;
    let mut docs: Vec<Vec<PageData>> = Vec::with_capacity(2);
    for src in [old, new] {
        let mut pages = Vec::with_capacity(src.page_count());
        let mut lines = Vec::with_capacity(src.page_count());
        let mut tokens = 0usize;
        let mut halted = false;
        for i in 0..src.page_count() {
            if !halted && (tokens >= opts.max_tokens || stop(&mut result)) {
                if tokens >= opts.max_tokens {
                    result.note(Note::TokenLimit);
                }
                halted = true;
            }
            let input = src.page(i);
            let (page, page_lines) = if halted {
                (PageData::without_text(&input), Vec::new())
            } else {
                extract(&input, opts, &mut interner)
            };
            tokens += page.tokens.len();
            pages.push(page);
            lines.push(page_lines);
            done += 1;
            progress(0.4 * done as f32 / total);
        }
        if opts.ignore_headers_footers || opts.ignore_page_numbers {
            drop_running_lines(&mut pages, &lines, opts);
        }
        docs.push(pages);
    }
    let new_pages = docs.pop().unwrap_or_default();
    let old_pages = docs.pop().unwrap_or_default();
    result.summary.old_page_count = n_old;
    result.summary.new_page_count = n_new;

    // 2. Which pages correspond.
    let sig_old: Vec<Signature> = old_pages.iter().map(|p| Signature::of(&p.keys())).collect();
    let sig_new: Vec<Signature> = new_pages.iter().map(|p| Signature::of(&p.keys())).collect();
    result.pairs = match opts.alignment {
        PageAlignment::SameNumbers => same_numbers(&sig_old, &sig_new),
        PageAlignment::Similarity if n_old.saturating_mul(n_new) > MAX_ALIGN_CELLS => {
            result.note(Note::AlignmentSimplified);
            same_numbers(&sig_old, &sig_new)
        }
        PageAlignment::Similarity => align_pages(&sig_old, &sig_new),
    };
    progress(0.45);

    // 3. The text of each pair, page-level differences.
    let mut changes: Vec<(usize, Change)> = Vec::new();
    let pair_count = result.pairs.len().max(1) as f32;
    let mut simplified = false;
    for (pi, pair) in result.pairs.clone().iter().enumerate() {
        if result.halted() {
            break;
        }
        match (pair.old, pair.new) {
            (Some(o), Some(n)) => {
                let (a, b) = (&old_pages[o], &new_pages[n]);
                if pair.moved {
                    changes.push((pi, page_change(ChangeKind::PageMoved, pi, Some(o), Some(n), a, b)));
                }
                if (a.size.0 - b.size.0).abs() > 0.5 || (a.size.1 - b.size.1).abs() > 0.5 {
                    let mut c = page_change(ChangeKind::PageSize, pi, Some(o), Some(n), a, b);
                    c.old_text = size_text(a.size);
                    c.new_text = size_text(b.size);
                    changes.push((pi, c));
                }
                if a.rotation % 360 != b.rotation % 360 {
                    let mut c = page_change(ChangeKind::PageRotation, pi, Some(o), Some(n), a, b);
                    c.old_text = format!("{}°", a.rotation % 360);
                    c.new_text = format!("{}°", b.rotation % 360);
                    changes.push((pi, c));
                }
                for c in diff_pages(a, b, pi, o, n, opts, &mut simplified) {
                    changes.push((pi, c));
                }
            }
            (Some(o), None) => {
                let mut c = page_change(ChangeKind::PageDeleted, pi, Some(o), None, &old_pages[o], &PageData::default());
                c.old_text = snippet(&old_pages[o].plain_text());
                changes.push((pi, c));
            }
            (None, Some(n)) => {
                let mut c = page_change(ChangeKind::PageInserted, pi, None, Some(n), &PageData::default(), &new_pages[n]);
                c.new_text = snippet(&new_pages[n].plain_text());
                changes.push((pi, c));
            }
            (None, None) => {}
        }
        if changes.len() > opts.max_changes {
            result.note(Note::ChangeLimit);
        }
        if pi % 8 == 0 && stop(&mut result) {
            break;
        }
        progress(0.45 + 0.3 * (pi + 1) as f32 / pair_count);
    }
    if simplified {
        result.note(Note::DiffSimplified);
    }

    // 4. Deleted text found inserted elsewhere: moved.
    find_moves(&mut changes);

    // 5. Pixels.
    if opts.visual && !result.halted() {
        let matched: Vec<(usize, usize, usize)> =
            result.pairs.iter().enumerate().filter_map(|(i, p)| Some((i, p.old?, p.new?))).collect();
        let count = matched.len().max(1) as f32;
        for (k, &(pi, o, n)) in matched.iter().enumerate() {
            if stop(&mut result) {
                break;
            }
            let (Some(ra), Some(rb)) = (old.render(o, opts.visual_scale), new.render(n, opts.visual_scale)) else { continue };
            let (regions, capped) = visual_regions(&ra, &rb, opts.visual_tolerance);
            if capped {
                result.note(Note::RegionLimit);
            }
            let scale = opts.visual_scale.max(1e-3) as f64;
            let text: Vec<Rect> = changes
                .iter()
                .filter(|(p, c)| *p == pi || c.new_page == Some(n) || c.old_page == Some(o))
                .flat_map(|(_, c)| c.old_rects.iter().chain(&c.new_rects).copied())
                .map(|r| r.inflate(2.0, 2.0))
                .collect();
            for (old_r, new_r) in regions {
                let to_page = |r: Rect| Rect::new(r.x0 / scale, r.y0 / scale, r.x1 / scale, r.y1 / scale);
                let (ro, rn) = (to_page(old_r), to_page(new_r));
                if covered(rn, &text) >= 0.5 || covered(ro, &text) >= 0.5 {
                    continue;
                }
                changes.push((
                    pi,
                    Change {
                        kind: ChangeKind::Visual,
                        pair: pi,
                        old_page: Some(o),
                        new_page: Some(n),
                        old_rects: vec![ro],
                        new_rects: vec![rn],
                        old_detail: Vec::new(),
                        new_detail: Vec::new(),
                        old_text: String::new(),
                        new_text: String::new(),
                    },
                ));
            }
            progress(0.75 + 0.2 * (k + 1) as f32 / count);
        }
    }

    // In pair order (stable: a page's changes keep reading order).
    changes.sort_by_key(|(p, _)| *p);
    let mut changes: Vec<Change> = changes.into_iter().map(|(_, c)| c).collect();
    if changes.len() > opts.max_changes {
        changes.truncate(opts.max_changes);
        result.note(Note::ChangeLimit);
    }
    result.changes = changes;

    // 6. The document as a whole.
    result.doc_changes = compare_meta(old_meta, new_meta);
    result.summary = summarize(&result, n_old, n_new);
    progress(1.0);
    result
}

fn page_change(kind: ChangeKind, pair: usize, o: Option<usize>, n: Option<usize>, a: &PageData, b: &PageData) -> Change {
    let full = |p: &PageData, has: bool| if has { vec![Rect::new(0.0, 0.0, p.size.0, p.size.1)] } else { Vec::new() };
    Change {
        kind,
        pair,
        old_page: o,
        new_page: n,
        old_rects: if matches!(kind, ChangeKind::PageDeleted) { full(a, true) } else { Vec::new() },
        new_rects: if matches!(kind, ChangeKind::PageInserted) { full(b, true) } else { Vec::new() },
        old_detail: Vec::new(),
        new_detail: Vec::new(),
        old_text: String::new(),
        new_text: String::new(),
    }
}

fn size_text(s: (f64, f64)) -> String {
    format!("{:.0} × {:.0} pt", s.0, s.1)
}

fn snippet(s: &str) -> String {
    let s = s.trim();
    if s.chars().count() <= SNIPPET_CHARS {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(SNIPPET_CHARS).collect();
    out.push('…');
    out
}

/// The fraction of `r`'s area under `rects` (overlaps counted once each,
/// so at most an estimate; clamped to 1).
fn covered(r: Rect, rects: &[Rect]) -> f64 {
    let area = r.area();
    if area <= 0.0 {
        return 1.0;
    }
    let over: f64 = rects.iter().map(|t| t.intersect(r)).filter(|x| x.width() > 0.0 && x.height() > 0.0).map(|x| x.area()).sum();
    (over / area).min(1.0)
}

fn summarize(r: &CompareResult, n_old: usize, n_new: usize) -> Summary {
    let mut s = Summary { old_page_count: n_old, new_page_count: n_new, doc_changes: r.doc_changes.len(), ..Default::default() };
    for c in &r.changes {
        s.counts[c.kind.index()] += 1;
        if let Some(p) = c.old_page {
            s.old_pages.push(p);
        }
        if let Some(p) = c.new_page {
            s.new_pages.push(p);
        }
    }
    s.old_pages.sort_unstable();
    s.old_pages.dedup();
    s.new_pages.sort_unstable();
    s.new_pages.dedup();
    s
}

// ------------------------------------------------------------ extraction

#[derive(Default)]
struct Interner {
    ids: HashMap<String, u32>,
}

impl Interner {
    fn id(&mut self, key: String) -> u32 {
        let next = self.ids.len() as u32;
        *self.ids.entry(key).or_insert(next)
    }
}

/// A word or a punctuation character of a page.
#[derive(Debug, Clone, Copy, Default)]
struct Token {
    /// The normalized text, interned.
    key: u32,
    /// Its text as written (byte range of [`PageData::text`]).
    text: (u32, u32),
    /// Its rectangles (range of [`PageData::rects`]), one per line part.
    rects: (u32, u32),
    /// Left edge of each character and the right edge of the last (range of
    /// [`PageData::xs`]); empty unless the word is on one line, horizontal.
    xs: (u32, u32),
    /// White space before it in the page.
    space_before: bool,
}

#[derive(Debug, Default)]
struct PageData {
    size: (f64, f64),
    rotation: u16,
    tokens: Vec<Token>,
    text: String,
    rects: Vec<Rect>,
    xs: Vec<f32>,
}

/// A line of a page, for running headers and footers.
struct LineInfo {
    /// Lower case, digit runs as `#`, single spaces.
    shape: String,
    /// The line as written, trimmed.
    raw: String,
    /// In the top (`Some(true)`) or bottom (`Some(false)`) zone.
    zone: Option<bool>,
    /// Its tokens (range of [`PageData::tokens`]).
    tokens: (usize, usize),
}

impl PageData {
    fn without_text(p: &PageInput) -> Self {
        Self { size: p.size, rotation: p.rotation, ..Default::default() }
    }

    fn keys(&self) -> Vec<u32> {
        self.tokens.iter().map(|t| t.key).collect()
    }

    fn token_text(&self, t: &Token) -> &str {
        &self.text[t.text.0 as usize..t.text.1 as usize]
    }

    fn token_rects(&self, t: &Token) -> &[Rect] {
        &self.rects[t.rects.0 as usize..t.rects.1 as usize]
    }

    /// The text of tokens `a..b` with the spaces between them.
    fn joined(&self, a: usize, b: usize) -> String {
        let mut s = String::new();
        for (k, t) in self.tokens[a..b].iter().enumerate() {
            if k > 0 && t.space_before {
                s.push(' ');
            }
            s.push_str(self.token_text(t));
        }
        s
    }

    fn plain_text(&self) -> String {
        self.joined(0, self.tokens.len())
    }

    /// Rectangles of tokens `a..b`, joined along a line.
    fn rects_of(&self, a: usize, b: usize) -> Vec<Rect> {
        let mut out: Vec<Rect> = Vec::new();
        for t in &self.tokens[a..b] {
            for &r in self.token_rects(t) {
                match out.last_mut() {
                    Some(last) if same_line(*last, r) => *last = last.union(r),
                    _ => out.push(r),
                }
            }
        }
        out
    }
}

/// Two rectangles on the same line, near each other.
fn same_line(a: Rect, b: Rect) -> bool {
    let h = a.height().min(b.height()).max(1e-6);
    let overlap = a.y1.min(b.y1) - a.y0.max(b.y0);
    let gap = (b.x0 - a.x1).max(a.x0 - b.x1);
    overlap > 0.5 * h && gap < 3.0 * h
}

fn is_mark(c: char) -> bool {
    matches!(c,
        '\u{300}'..='\u{36F}' | '\u{483}'..='\u{489}' | '\u{591}'..='\u{5C7}' | '\u{610}'..='\u{61A}' | '\u{64B}'..='\u{65F}'
        | '\u{670}' | '\u{E31}' | '\u{E34}'..='\u{E3A}' | '\u{E47}'..='\u{E4E}' | '\u{1AB0}'..='\u{1AFF}'
        | '\u{1DC0}'..='\u{1DFF}' | '\u{20D0}'..='\u{20FF}' | '\u{FE20}'..='\u{FE2F}')
}

/// Characters that are a word by themselves (no spaces between them).
fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{AC00}'..='\u{D7AF}')
}

fn is_word_char(c: char) -> bool {
    (c.is_alphanumeric() || is_mark(c)) && !is_cjk(c)
}

fn is_hyphen(c: char) -> bool {
    matches!(c, '-' | '\u{2010}' | '\u{AD}')
}

fn ligature(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{FB00}' => "ff",
        '\u{FB01}' => "fi",
        '\u{FB02}' => "fl",
        '\u{FB03}' => "ffi",
        '\u{FB04}' => "ffl",
        '\u{FB05}' | '\u{FB06}' => "st",
        _ => return None,
    })
}

/// Letters with diacritics and their base letter (lower case; upper case is
/// looked up through its lower case).
const DIACRITICS: &[(char, &str)] = &[
    ('a', "àáâãäåāăąǎǟǡǻȁȃȧạảấầẩẫậắằẳẵặ"),
    ('c', "çćĉċčƈ"),
    ('d', "ďđɗ"),
    ('e', "èéêëēĕėęěȅȇȩẹẻẽếềểễệ"),
    ('g', "ĝğġģǧǵ"),
    ('h', "ĥħȟ"),
    ('i', "ìíîïĩīĭįıǐȉȋịỉ"),
    ('j', "ĵǰ"),
    ('k', "ķǩ"),
    ('l', "ĺļľŀł"),
    ('n', "ñńņňǹ"),
    ('o', "òóôõöøōŏőơǒǫǭȍȏȫȭȯȱọỏốồổỗộớờởỡợ"),
    ('r', "ŕŗřȑȓ"),
    ('s', "śŝşšșſ"),
    ('t', "ţťŧț"),
    ('u', "ùúûüũūŭůűųưǔǖǘǚǜȕȗụủứừửữự"),
    ('w', "ŵẁẃẅ"),
    ('y', "ýÿŷȳỳỵỷỹ"),
    ('z', "źżžƶ"),
];

fn fold_diacritic(c: char) -> char {
    if c.is_ascii() {
        return c;
    }
    static MAP: OnceLock<HashMap<char, char>> = OnceLock::new();
    let map = MAP.get_or_init(|| {
        let mut m = HashMap::new();
        for &(base, accented) in DIACRITICS {
            for a in accented.chars() {
                m.insert(a, base);
            }
        }
        m
    });
    let mut lower = c.to_lowercase();
    let (Some(l), None) = (lower.next(), lower.next()) else { return c };
    match map.get(&l) {
        Some(&base) if l != c => base.to_ascii_uppercase(),
        Some(&base) => base,
        None => c,
    }
}

/// The form a character is compared in (one character; case folding that
/// expands, `ß` to `ss`, happens in [`key_of`] only).
fn fold_char(c: char, opts: &CompareOptions) -> char {
    let c = if opts.ignore_diacritics { fold_diacritic(c) } else { c };
    if opts.ignore_case {
        c.to_lowercase().next().unwrap_or(c)
    } else {
        c
    }
}

/// The text a token is compared by.
fn key_of(text: &str, opts: &CompareOptions) -> String {
    let mut s = String::with_capacity(text.len());
    let push = |c: char, s: &mut String| {
        if opts.ignore_diacritics && is_mark(c) {
            return;
        }
        let c = if opts.ignore_diacritics { fold_diacritic(c) } else { c };
        if opts.ignore_case {
            s.extend(c.to_lowercase());
        } else {
            s.push(c);
        }
    };
    for c in text.chars() {
        match ligature(c) {
            Some(l) => l.chars().for_each(|x| push(x, &mut s)),
            None => push(c, &mut s),
        }
    }
    s
}

/// The tokens and lines of a page.
fn extract(input: &PageInput, opts: &CompareOptions, interner: &mut Interner) -> (PageData, Vec<LineInfo>) {
    let t = &input.text;
    let chars = t.chars();
    let n = chars.len();
    let mut page = PageData::without_text(input);
    let mut lines: Vec<LineInfo> = Vec::new();
    // The line being read: its first token, raw text, box.
    let mut line_start = 0usize;
    let mut line_raw = String::new();
    let mut line_box: Option<Rect> = None;
    let height = input.size.1.max(1.0);
    let finish_line = |page: &PageData, lines: &mut Vec<LineInfo>, start: &mut usize, raw: &mut String, bx: &mut Option<Rect>| {
        let end = page.tokens.len();
        if end > *start {
            let zone = bx.map(|b| {
                if b.y1 <= height * ZONE {
                    Some(true)
                } else if b.y0 >= height * (1.0 - ZONE) {
                    Some(false)
                } else {
                    None
                }
            });
            lines.push(LineInfo { shape: shape_of(raw), raw: raw.trim().to_owned(), zone: zone.flatten(), tokens: (*start, end) });
        }
        *start = end;
        raw.clear();
        *bx = None;
    };
    let mut space_before = false;
    let mut i = 0usize;
    while i < n {
        let c = chars[i];
        if c == '\n' {
            finish_line(&page, &mut lines, &mut line_start, &mut line_raw, &mut line_box);
            space_before = true;
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            space_before = true;
            line_raw.push(' ');
            i += 1;
            continue;
        }
        let start = i;
        let mut display = String::new();
        let mut multiline = false;
        let mut end;
        if is_word_char(c) {
            let mut j = i;
            loop {
                while j < n && is_word_char(chars[j]) {
                    display.push(chars[j]);
                    j += 1;
                }
                // "exam-" at the end of a line and "ple" on the next: one word.
                if j < n && is_hyphen(chars[j]) {
                    let mut k = j + 1;
                    while k < n && chars[k] != '\n' && chars[k].is_whitespace() {
                        k += 1;
                    }
                    if k < n && chars[k] == '\n' {
                        let mut q = k + 1;
                        while q < n && chars[q].is_whitespace() {
                            q += 1;
                        }
                        if q < n && is_word_char(chars[q]) && !chars[q].is_uppercase() {
                            multiline = true;
                            j = q;
                            continue;
                        }
                    }
                }
                break;
            }
            end = j;
        } else {
            display.push(c);
            end = i + 1;
            // A mark standing on it goes with it.
            while end < n && is_mark(chars[end]) {
                display.push(chars[end]);
                end += 1;
            }
        }
        let rects = t.range_rects(start..end);
        let r0 = page.rects.len() as u32;
        page.rects.extend(rects.iter().copied());
        let r1 = page.rects.len() as u32;
        // Left edges of the characters (for the refinement of replaced words).
        let x0 = page.xs.len() as u32;
        if !multiline && rects.len() == 1 && !t.is_vertical(start) {
            let mut ok = true;
            let mut xs = Vec::with_capacity(end - start + 1);
            for k in start..end {
                let b = t.char_box(k);
                if b.width() <= 0.0 && !is_mark(chars[k]) {
                    ok = false;
                    break;
                }
                xs.push(b.x0 as f32);
            }
            if ok {
                xs.push(rects[0].x1 as f32);
                page.xs.extend(xs);
            }
        }
        let x1 = page.xs.len() as u32;
        let tx0 = page.text.len() as u32;
        page.text.push_str(&display);
        let tx1 = page.text.len() as u32;
        let key = interner.id(key_of(&display, opts));
        page.tokens.push(Token { key, text: (tx0, tx1), rects: (r0, r1), xs: (x0, x1), space_before });
        for &r in &rects {
            line_box = Some(line_box.map_or(r, |b| b.union(r)));
        }
        line_raw.push_str(&display);
        if multiline {
            // The word ends on the next line: the line it started on ends.
            let tok = page.tokens.pop();
            finish_line(&page, &mut lines, &mut line_start, &mut line_raw, &mut line_box);
            if let Some(tok) = tok {
                page.tokens.push(tok);
            }
            line_start = page.tokens.len() - 1;
            line_raw.push_str(&display);
        }
        space_before = false;
        i = end;
    }
    finish_line(&page, &mut lines, &mut line_start, &mut line_raw, &mut line_box);
    (page, lines)
}

/// A line's text as running headers are matched: lower case, every run of
/// digits as `#`, single spaces.
fn shape_of(raw: &str) -> String {
    let mut s = String::with_capacity(raw.len());
    let mut digit = false;
    for c in raw.trim().chars() {
        if c.is_ascii_digit() {
            if !digit {
                s.push('#');
            }
            digit = true;
            continue;
        }
        digit = false;
        if c.is_whitespace() {
            if !s.ends_with(' ') {
                s.push(' ');
            }
        } else {
            s.extend(c.to_lowercase());
        }
    }
    s
}

/// Whether a line is only a page number: "12", "- 12 -", "[12]", "Page 3",
/// "Page 3 of 9", "3/9", "Stranica 3 od 9", "xiv".
pub fn is_page_number(line: &str) -> bool {
    let s: String = line.trim().to_lowercase();
    let s = s.trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '–' | '—' | '|' | '(' | ')' | '[' | ']' | '.' | '·' | '•'));
    let mut words: Vec<&str> = s.split_whitespace().collect();
    const PREFIX: &[&str] = &["page", "p.", "pg.", "str.", "stranica", "strana", "seite", "pagina", "página", "s."];
    if words.first().is_some_and(|w| PREFIX.contains(w)) {
        words.remove(0);
    }
    let number = |w: &str| {
        (!w.is_empty() && w.len() <= 6 && w.bytes().all(|b| b.is_ascii_digit()))
            || (!w.is_empty() && w.len() <= 8 && w.chars().all(|c| matches!(c, 'i' | 'v' | 'x' | 'l' | 'c' | 'd' | 'm')))
    };
    match words.as_slice() {
        [w] => number(w) || w.split_once('/').is_some_and(|(a, b)| number(a) && number(b)),
        [a, sep, b] => number(a) && matches!(*sep, "of" | "od" | "/" | "von" | "de" | "di" | "sur") && number(b),
        _ => false,
    }
}

/// Leave out the running headers and footers and the page numbers (as the
/// options say) of the pages of one document.
fn drop_running_lines(pages: &mut [PageData], lines: &[Vec<LineInfo>], opts: &CompareOptions) {
    // How many pages have each top / bottom line shape.
    let mut seen: HashMap<(bool, &str), usize> = HashMap::new();
    if opts.ignore_headers_footers {
        for page_lines in lines {
            let mut once: Vec<(bool, &str)> = page_lines.iter().filter_map(|l| Some((l.zone?, l.shape.as_str()))).collect();
            once.sort_unstable();
            once.dedup();
            for k in once {
                *seen.entry(k).or_default() += 1;
            }
        }
    }
    let with_text = pages.iter().filter(|p| !p.tokens.is_empty()).count();
    let needed = if with_text < 6 { 2 } else { 3 };
    for (page, page_lines) in pages.iter_mut().zip(lines) {
        let mut drop = vec![false; page.tokens.len()];
        for l in page_lines {
            let Some(zone) = l.zone else { continue };
            let running = opts.ignore_headers_footers && seen.get(&(zone, l.shape.as_str())).is_some_and(|&c| c >= needed && with_text >= 2);
            let number = opts.ignore_page_numbers && is_page_number(&l.raw);
            if running || number {
                for d in &mut drop[l.tokens.0..l.tokens.1.min(page.tokens.len())] {
                    *d = true;
                }
            }
        }
        if drop.iter().any(|&d| d) {
            let mut k = 0;
            page.tokens.retain(|_| {
                let keep = !drop[k];
                k += 1;
                keep
            });
        }
    }
}

// ------------------------------------------------------------- alignment

/// MinHash signature of a page's word 3-grams (single words for a page of
/// fewer than three).
#[derive(Debug, Clone)]
struct Signature {
    mins: [u64; SIGNATURE],
    empty: bool,
}

fn mix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

impl Signature {
    fn of(keys: &[u32]) -> Self {
        let mut mins = [u64::MAX; SIGNATURE];
        let mut add = |h: u64| {
            for (k, m) in mins.iter_mut().enumerate() {
                let v = mix64(h ^ (k as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
                if v < *m {
                    *m = v;
                }
            }
        };
        if keys.len() < 3 {
            for &k in keys {
                add(mix64(k as u64 + 7));
            }
        } else {
            for w in keys.windows(3) {
                add(mix64((w[0] as u64) | (w[1] as u64) << 21 | (w[2] as u64) << 42));
            }
        }
        Self { mins, empty: keys.is_empty() }
    }

    fn similarity(&self, other: &Self) -> f32 {
        match (self.empty, other.empty) {
            (true, true) => 0.5,
            (true, false) | (false, true) => 0.0,
            _ => self.mins.iter().zip(&other.mins).filter(|(a, b)| a == b).count() as f32 / SIGNATURE as f32,
        }
    }
}

fn same_numbers(a: &[Signature], b: &[Signature]) -> Vec<PagePair> {
    let n = a.len().max(b.len());
    (0..n)
        .map(|i| {
            let (o, nw) = ((i < a.len()).then_some(i), (i < b.len()).then_some(i));
            let similarity = match (o, nw) {
                (Some(o), Some(nw)) => a[o].similarity(&b[nw]),
                _ => 0.0,
            };
            PagePair { old: o, new: nw, similarity, moved: false }
        })
        .collect()
}

/// Pages paired keeping their order, maximizing the summed similarity; then
/// pages left over found elsewhere (moved), and pages left over between the
/// same matched pages paired in order (rewritten pages).
fn align_pages(a: &[Signature], b: &[Signature]) -> Vec<PagePair> {
    let (n, m) = (a.len(), b.len());
    let w = m + 1;
    let mut sim = vec![0f32; n * m];
    for i in 0..n {
        for j in 0..m {
            sim[i * m + j] = a[i].similarity(&b[j]);
        }
    }
    // score[i][j]: the best of pages a[..i] and b[..j]; dir: 0 match, 1 skip a, 2 skip b.
    let mut score = vec![0f32; (n + 1) * w];
    let mut dir = vec![0u8; (n + 1) * w];
    for i in 0..=n {
        for j in 0..=m {
            if i == 0 && j == 0 {
                continue;
            }
            let mut best = f32::NEG_INFINITY;
            let mut d = 0u8;
            if i > 0 && j > 0 {
                let s = sim[(i - 1) * m + j - 1];
                if s >= MATCH_MIN {
                    best = score[(i - 1) * w + j - 1] + s;
                    d = 0;
                }
            }
            if i > 0 && score[(i - 1) * w + j] > best {
                best = score[(i - 1) * w + j];
                d = 1;
            }
            if j > 0 && score[i * w + j - 1] > best {
                best = score[i * w + j - 1];
                d = 2;
            }
            score[i * w + j] = best;
            dir[i * w + j] = d;
        }
    }
    let mut new_to_old: Vec<Option<usize>> = vec![None; m];
    let mut old_used = vec![false; n];
    let (mut i, mut j) = (n, m);
    while i > 0 || j > 0 {
        match dir[i * w + j] {
            0 if i > 0 && j > 0 => {
                new_to_old[j - 1] = Some(i - 1);
                old_used[i - 1] = true;
                i -= 1;
                j -= 1;
            }
            1 if i > 0 => i -= 1,
            _ if j > 0 => j -= 1,
            _ => i -= 1,
        }
    }
    let mut moved = vec![false; m];
    // Gaps: the number of pages matched in order before a page.
    let mut gap_old = vec![0usize; n];
    let mut c = 0;
    for o in 0..n {
        gap_old[o] = c;
        c += old_used[o] as usize;
    }
    let mut gap_new = vec![0usize; m];
    let mut c = 0;
    for j in 0..m {
        gap_new[j] = c;
        c += new_to_old[j].is_some() as usize;
    }
    // Moved pages: a left-over new page much like a left-over old page of
    // another gap.
    for j in 0..m {
        if new_to_old[j].is_some() {
            continue;
        }
        let gj = gap_new[j];
        let mut best: Option<(f32, usize)> = None;
        for o in 0..n {
            if old_used[o] || gap_old[o] == gj {
                continue;
            }
            let s = sim[o * m + j];
            if s >= MOVED_MIN && best.is_none_or(|(bs, _)| s > bs) {
                best = Some((s, o));
            }
        }
        if let Some((_, o)) = best {
            new_to_old[j] = Some(o);
            old_used[o] = true;
            moved[j] = true;
        }
    }
    // Left-over pages between the same matched pages: paired in order.
    let mut by_gap_old: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for o in 0..n {
        if !old_used[o] {
            by_gap_old.entry(gap_old[o]).or_default().push(o);
        }
    }
    for j in 0..m {
        if new_to_old[j].is_some() {
            continue;
        }
        if let Some(list) = by_gap_old.get_mut(&gap_new[j]) {
            if !list.is_empty() {
                let o = list.remove(0);
                new_to_old[j] = Some(o);
                old_used[o] = true;
            }
        }
    }
    // In the order of the new document; a deleted page after the pair of
    // the old page before it.
    let mut out = Vec::with_capacity(n.max(m));
    let mut emitted = vec![false; n];
    let emit_deleted_before = |limit: usize, out: &mut Vec<PagePair>, emitted: &mut Vec<bool>| {
        for o in 0..limit {
            if !old_used[o] && !emitted[o] {
                emitted[o] = true;
                out.push(PagePair { old: Some(o), new: None, similarity: 0.0, moved: false });
            }
        }
    };
    for j in 0..m {
        if let (Some(o), false) = (new_to_old[j], moved[j]) {
            emit_deleted_before(o, &mut out, &mut emitted);
        }
        let similarity = new_to_old[j].map_or(0.0, |o| sim[o * m + j]);
        out.push(PagePair { old: new_to_old[j], new: Some(j), similarity, moved: moved[j] });
    }
    emit_deleted_before(n, &mut out, &mut emitted);
    out
}

// ------------------------------------------------------------------ diff

/// A step of a diff: so many equal, deleted (only in the old sequence) or
/// inserted (only in the new) items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Equal(usize),
    Delete(usize),
    Insert(usize),
}

fn push_op(ops: &mut Vec<Op>, op: Op) {
    let len = match op {
        Op::Equal(l) | Op::Delete(l) | Op::Insert(l) => l,
    };
    if len == 0 {
        return;
    }
    match (ops.last_mut(), op) {
        (Some(Op::Equal(a)), Op::Equal(b)) | (Some(Op::Delete(a)), Op::Delete(b)) | (Some(Op::Insert(a)), Op::Insert(b)) => *a += b,
        _ => ops.push(op),
    }
}

/// The steps that turn `a` into `b`: common ends stripped, words unique to
/// both as anchors (patience), Myers' algorithm between them. A stretch with
/// more than [`MAX_EDIT_DISTANCE`] edits becomes one deletion and insertion
/// (`simplified` is set then).
pub fn diff<T: Eq + std::hash::Hash>(a: &[T], b: &[T], simplified: &mut bool) -> Vec<Op> {
    let mut ops = Vec::new();
    diff_into(a, b, &mut ops, 0, simplified);
    ops
}

fn diff_into<T: Eq + std::hash::Hash>(a: &[T], b: &[T], ops: &mut Vec<Op>, depth: usize, simplified: &mut bool) {
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (a1, b1) = (&a[prefix..], &b[prefix..]);
    let suffix = a1.iter().rev().zip(b1.iter().rev()).take_while(|(x, y)| x == y).count();
    let (a2, b2) = (&a1[..a1.len() - suffix], &b1[..b1.len() - suffix]);
    push_op(ops, Op::Equal(prefix));
    if a2.is_empty() {
        push_op(ops, Op::Insert(b2.len()));
    } else if b2.is_empty() {
        push_op(ops, Op::Delete(a2.len()));
    } else {
        let anchors = if depth < 16 { patience_anchors(a2, b2) } else { Vec::new() };
        if anchors.is_empty() {
            match myers(a2, b2, MAX_EDIT_DISTANCE) {
                Some(m) => m.into_iter().for_each(|op| push_op(ops, op)),
                None => {
                    *simplified = true;
                    push_op(ops, Op::Delete(a2.len()));
                    push_op(ops, Op::Insert(b2.len()));
                }
            }
        } else {
            let (mut pa, mut pb) = (0, 0);
            for (i, j) in anchors {
                diff_into(&a2[pa..i], &b2[pb..j], ops, depth + 1, simplified);
                push_op(ops, Op::Equal(1));
                pa = i + 1;
                pb = j + 1;
            }
            diff_into(&a2[pa..], &b2[pb..], ops, depth + 1, simplified);
        }
    }
    push_op(ops, Op::Equal(suffix));
}

/// Positions (in `a`, in `b`) of items that occur once in each, the longest
/// run of them in the same order in both.
fn patience_anchors<T: Eq + std::hash::Hash>(a: &[T], b: &[T]) -> Vec<(usize, usize)> {
    // item -> (count in a, position in a, count in b, position in b)
    let mut seen: HashMap<&T, (u32, usize, u32, usize)> = HashMap::with_capacity(a.len() + b.len());
    for (i, x) in a.iter().enumerate() {
        let e = seen.entry(x).or_insert((0, i, 0, 0));
        e.0 += 1;
    }
    for (j, x) in b.iter().enumerate() {
        if let Some(e) = seen.get_mut(x) {
            e.2 += 1;
            e.3 = j;
        }
    }
    let mut pairs: Vec<(usize, usize)> = seen.values().filter(|e| e.0 == 1 && e.2 == 1).map(|e| (e.1, e.3)).collect();
    if pairs.is_empty() {
        return pairs;
    }
    pairs.sort_unstable();
    // Longest increasing run of the positions in b.
    let mut tails: Vec<usize> = Vec::new(); // indices into pairs
    let mut prev: Vec<Option<usize>> = vec![None; pairs.len()];
    for (k, &(_, j)) in pairs.iter().enumerate() {
        let pos = tails.partition_point(|&t| pairs[t].1 < j);
        if pos > 0 {
            prev[k] = Some(tails[pos - 1]);
        }
        if pos == tails.len() {
            tails.push(k);
        } else {
            tails[pos] = k;
        }
    }
    let mut out = Vec::with_capacity(tails.len());
    let mut cur = tails.last().copied();
    while let Some(k) = cur {
        out.push(pairs[k]);
        cur = prev[k];
    }
    out.reverse();
    out
}

/// Myers' O((N+M)D) diff; `None` when more than `max_d` edits are needed.
fn myers<T: PartialEq>(a: &[T], b: &[T], max_d: usize) -> Option<Vec<Op>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let limit = max_d.min(a.len() + b.len()) as isize;
    let off = limit + 1;
    let mut v = vec![0isize; (2 * limit + 3) as usize];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    for d in 0..=limit {
        let mut found = false;
        let mut k = -d;
        while k <= d {
            let idx = (k + off) as usize;
            let mut x = if k == -d || (k != d && v[idx - 1] < v[idx + 1]) { v[idx + 1] } else { v[idx - 1] + 1 };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if x >= n && y >= m {
                found = true;
                break;
            }
            k += 2;
        }
        trace.push(v[(off - d) as usize..=(off + d) as usize].to_vec());
        if found {
            return Some(backtrack(&trace, n, m));
        }
    }
    None
}

fn backtrack(trace: &[Vec<isize>], n: isize, m: isize) -> Vec<Op> {
    let mut rev: Vec<Op> = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (0..trace.len() as isize).rev() {
        let k = x - y;
        if d == 0 {
            rev.push(Op::Equal(x as usize));
            break;
        }
        let prev = &trace[(d - 1) as usize];
        let get = |k: isize| prev[(k + d - 1) as usize];
        let down = k == -d || (k != d && get(k - 1) < get(k + 1));
        let pk = if down { k + 1 } else { k - 1 };
        let px = get(pk);
        let py = px - pk;
        let (mx, _my) = if down { (px, py + 1) } else { (px + 1, py) };
        rev.push(Op::Equal((x - mx) as usize));
        rev.push(if down { Op::Insert(1) } else { Op::Delete(1) });
        x = px;
        y = py;
    }
    let mut ops = Vec::with_capacity(rev.len());
    for op in rev.into_iter().rev() {
        push_op(&mut ops, op);
    }
    ops
}

// ---------------------------------------------------- the text of a pair

fn cut_chars(s: &str) -> String {
    snippet(s)
}

/// Slide every insertion or deletion that has equal steps on both sides
/// along them, to where it starts with a word and ends with punctuation
/// when it can ("Third ... buses." rather than ". Third ... buses"): the
/// diff is the same, the run reads as a whole sentence.
fn slide(ops: &mut [Op], a: &[u32], b: &[u32], word_a: &dyn Fn(usize) -> bool, word_b: &dyn Fn(usize) -> bool) {
    let (mut i, mut j) = (0usize, 0usize);
    for k in 0..ops.len() {
        let (del, l) = match ops[k] {
            Op::Equal(l) => {
                i += l;
                j += l;
                continue;
            }
            Op::Delete(l) => (true, l),
            Op::Insert(l) => (false, l),
        };
        let neighbours = (k > 0 && k + 1 < ops.len()).then(|| (ops[k - 1], ops[k + 1]));
        if let Some((Op::Equal(e1), Op::Equal(e2))) = neighbours {
            let (seq, start, word) = if del { (a, i, word_a) } else { (b, j, word_b) };
            let mut lo = start;
            while lo > start - e1.min(start) && seq[lo - 1] == seq[lo + l - 1] {
                lo -= 1;
            }
            let mut hi = start;
            while hi < start + e2 && hi + l < seq.len() && seq[hi] == seq[hi + l] {
                hi += 1;
            }
            if lo < hi {
                let score = |p: usize| word(p) as u8 + !word(p + l - 1) as u8;
                let best = (lo..=hi).rev().max_by_key(|&p| (score(p), p)).unwrap_or(start);
                let shift = best as isize - start as isize;
                ops[k - 1] = Op::Equal((e1 as isize + shift) as usize);
                ops[k + 1] = Op::Equal((e2 as isize - shift) as usize);
                i = (i as isize + shift) as usize;
                j = (j as isize + shift) as usize;
            }
        }
        if del {
            i += l;
        } else {
            j += l;
        }
    }
}

/// The text differences of two matched pages.
fn diff_pages(a: &PageData, b: &PageData, pair: usize, o: usize, n: usize, opts: &CompareOptions, simplified: &mut bool) -> Vec<Change> {
    let (ka, kb) = (a.keys(), b.keys());
    let mut ops = diff(&ka, &kb, simplified);
    let is_word = |p: &PageData, k: usize| p.tokens.get(k).is_some_and(|t| p.token_text(t).chars().next().is_some_and(char::is_alphanumeric));
    slide(&mut ops, &ka, &kb, &|k| is_word(a, k), &|k| is_word(b, k));
    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    let (mut di, mut dj) = (0usize, 0usize); // start of the pending deletions / insertions
    let mut pending = false;
    let flush = |i: usize, j: usize, di: usize, dj: usize, out: &mut Vec<Change>| {
        let (del, ins) = (i - di, j - dj);
        if del == 0 && ins == 0 {
            return;
        }
        if opts.ignore_whitespace && del > 0 && ins > 0 {
            // Only spaces differ: the same characters in the same order.
            let glue = |p: &PageData, s: usize, e: usize| -> String { p.tokens[s..e].iter().map(|t| key_of(p.token_text(t), opts)).collect() };
            if glue(a, di, i) == glue(b, dj, j) {
                return;
            }
        }
        let kind = match (del > 0, ins > 0) {
            (true, true) => ChangeKind::Replaced,
            (true, false) => ChangeKind::Deleted,
            _ => ChangeKind::Inserted,
        };
        let mut c = Change {
            kind,
            pair,
            old_page: Some(o),
            new_page: Some(n),
            old_rects: a.rects_of(di, i),
            new_rects: b.rects_of(dj, j),
            old_detail: Vec::new(),
            new_detail: Vec::new(),
            old_text: cut_chars(&a.joined(di, i)),
            new_text: cut_chars(&b.joined(dj, j)),
        };
        if kind == ChangeKind::Replaced && del <= 2 && ins <= 2 {
            refine(a, di, i, b, dj, j, opts, &mut c);
        }
        out.push(c);
    };
    for op in ops {
        match op {
            Op::Equal(l) => {
                if pending {
                    flush(i, j, di, dj, &mut out);
                    pending = false;
                }
                i += l;
                j += l;
                di = i;
                dj = j;
            }
            Op::Delete(l) => {
                pending = true;
                i += l;
            }
            Op::Insert(l) => {
                pending = true;
                j += l;
            }
        }
    }
    if pending {
        flush(i, j, di, dj, &mut out);
    }
    out
}

/// The characters of tokens `s..e` of `p` with, for each, the token and
/// its index in the token's text (a space between tokens: `None`).
fn chars_of(p: &PageData, s: usize, e: usize) -> Vec<(char, Option<(usize, usize)>)> {
    let mut out = Vec::new();
    for (k, t) in p.tokens[s..e].iter().enumerate() {
        if k > 0 {
            out.push((' ', None));
        }
        for (ci, c) in p.token_text(t).chars().enumerate() {
            out.push((c, Some((s + k, ci))));
        }
    }
    out
}

/// Rectangles of characters `from..to` of token `ti` of `p` (from the
/// characters' left edges), `None` if the token has none.
fn char_span(p: &PageData, ti: usize, from: usize, to: usize) -> Option<Rect> {
    let t = &p.tokens[ti];
    let xs = &p.xs[t.xs.0 as usize..t.xs.1 as usize];
    let r = *p.token_rects(t).first()?;
    if xs.len() < 2 || to >= xs.len() || from >= to {
        return None;
    }
    Some(Rect::new(xs[from] as f64, r.y0, xs[to] as f64, r.y1))
}

/// For a replacement of a word or two: the changed characters.
#[allow(clippy::too_many_arguments)]
fn refine(a: &PageData, a0: usize, a1: usize, b: &PageData, b0: usize, b1: usize, opts: &CompareOptions, c: &mut Change) {
    let (ca, cb) = (chars_of(a, a0, a1), chars_of(b, b0, b1));
    if ca.len() + cb.len() > 160 {
        return;
    }
    let fa: Vec<char> = ca.iter().map(|x| fold_char(x.0, opts)).collect();
    let fb: Vec<char> = cb.iter().map(|x| fold_char(x.0, opts)).collect();
    let Some(ops) = myers(&fa, &fb, 200) else { return };
    let edits: usize = ops.iter().map(|op| if let Op::Delete(l) | Op::Insert(l) = op { *l } else { 0 }).sum();
    // Mostly different: the whole words say it better.
    if edits * 10 > (fa.len() + fb.len()) * 7 {
        return;
    }
    let (mut i, mut j) = (0usize, 0usize);
    let mut spans_a: Vec<(usize, usize)> = Vec::new();
    let mut spans_b: Vec<(usize, usize)> = Vec::new();
    for op in &ops {
        match *op {
            Op::Equal(l) => {
                i += l;
                j += l;
            }
            Op::Delete(l) => {
                spans_a.push((i, i + l));
                i += l;
            }
            Op::Insert(l) => {
                spans_b.push((j, j + l));
                j += l;
            }
        }
    }
    // A pure insertion on one side marks the place on the other side by
    // the character it follows... nothing to mark there: keep the word.
    let to_rects = |p: &PageData, chars: &[(char, Option<(usize, usize)>)], spans: &[(usize, usize)]| -> Option<Vec<Rect>> {
        let mut out: Vec<Rect> = Vec::new();
        for &(s, e) in spans {
            // Per token inside the span.
            let mut k = s;
            while k < e {
                let Some((ti, ci)) = chars[k].1 else {
                    k += 1;
                    continue;
                };
                let mut end = k + 1;
                while end < e && chars[end].1.is_some_and(|(t, _)| t == ti) {
                    end += 1;
                }
                let last = chars[end - 1].1.map_or(ci, |(_, c)| c);
                out.push(char_span(p, ti, ci, last + 1)?);
                k = end;
            }
        }
        Some(out)
    };
    if let (Some(ra), Some(rb)) = (to_rects(a, &ca, &spans_a), to_rects(b, &cb, &spans_b)) {
        c.old_detail = ra;
        c.new_detail = rb;
    }
}

/// A deleted run of words that is inserted elsewhere (the same words) is
/// one moved change: its old place and its new place.
fn find_moves(changes: &mut Vec<(usize, Change)>) {
    let norm = |s: &str| -> String { s.split_whitespace().collect::<Vec<_>>().join(" ") };
    let mut inserted: HashMap<String, Vec<usize>> = HashMap::new();
    for (k, (_, c)) in changes.iter().enumerate() {
        if c.kind == ChangeKind::Inserted && c.new_text.split_whitespace().count() >= 3 && !c.new_text.ends_with('…') {
            inserted.entry(norm(&c.new_text)).or_default().push(k);
        }
    }
    if inserted.is_empty() {
        return;
    }
    let mut remove = vec![false; changes.len()];
    for k in 0..changes.len() {
        let c = &changes[k].1;
        if c.kind != ChangeKind::Deleted || c.old_text.split_whitespace().count() < 3 || c.old_text.ends_with('…') {
            continue;
        }
        let Some(list) = inserted.get_mut(&norm(&c.old_text)) else { continue };
        let Some(pos) = list.iter().position(|&x| !remove[x]) else { continue };
        let target = list.remove(pos);
        let (old_rects, old_page, old_text) = (c.old_rects.clone(), c.old_page, c.old_text.clone());
        let t = &mut changes[target].1;
        t.kind = ChangeKind::Moved;
        t.old_rects = old_rects;
        t.old_page = old_page;
        t.old_text = old_text;
        remove[k] = true;
    }
    let mut k = 0;
    changes.retain(|_| {
        let keep = !remove[k];
        k += 1;
        keep
    });
}

// ---------------------------------------------------------------- pixels

/// Regions where two renderings of a page differ by more than `tolerance`
/// grey levels, as (rectangle on the old rendering, on the new), pixels.
/// The renderings are aligned first (a shift of up to 3 pixels). The flag:
/// more than [`MAX_REGIONS`] regions (the rest are left out).
pub fn visual_regions(a: &Raster, b: &Raster, tolerance: u8) -> (Vec<(Rect, Rect)>, bool) {
    if a.width == 0 || a.height == 0 || b.width == 0 || b.height == 0 || a.gray.len() < a.width * a.height || b.gray.len() < b.width * b.height {
        return (Vec::new(), false);
    }
    // The shift of b against a that matches best (sampled).
    let (mut best, mut shift) = (u64::MAX, (0isize, 0isize));
    let sample = |dx: isize, dy: isize| -> u64 {
        let mut sum = 0u64;
        let mut y = 4;
        while y + 4 < a.height {
            let mut x = 4;
            while x + 4 < a.width {
                let (bx, by) = (x as isize + dx, y as isize + dy);
                if bx >= 0 && by >= 0 && (bx as usize) < b.width && (by as usize) < b.height {
                    sum += a.at(x, y).abs_diff(b.at(bx as usize, by as usize)) as u64;
                } else {
                    sum += 64;
                }
                x += 1;
            }
            y += 1;
        }
        sum
    };
    let zero = sample(0, 0);
    if zero > 0 {
        for dy in -3isize..=3 {
            for dx in -3isize..=3 {
                let s = if (dx, dy) == (0, 0) { zero } else { sample(dx, dy) };
                if s < best {
                    best = s;
                    shift = (dx, dy);
                }
            }
        }
        // A shift only when it is clearly better.
        if best as f64 > zero as f64 * 0.5 {
            shift = (0, 0);
        }
    }
    const CELL: usize = 4;
    let (w, h) = (a.width.max(b.width), a.height.max(b.height));
    let (cw, ch) = (w.div_ceil(CELL), h.div_ceil(CELL));
    let mut cells = vec![0u16; cw * ch];
    let tol = tolerance as u32;
    for y in 0..h {
        for x in 0..w {
            let va = (x < a.width && y < a.height).then(|| a.at(x, y));
            let (bx, by) = (x as isize + shift.0, y as isize + shift.1);
            let vb = (bx >= 0 && by >= 0 && (bx as usize) < b.width && (by as usize) < b.height).then(|| b.at(bx as usize, by as usize));
            let d = match (va, vb) {
                (Some(p), Some(q)) => p.abs_diff(q) as u32,
                (Some(p), None) | (None, Some(p)) => 255 - p as u32,
                (None, None) => 0,
            };
            if d > tol {
                // A strong difference counts double (one stray anti-aliased
                // pixel does not mark a cell).
                cells[(y / CELL) * cw + x / CELL] += if d > tol * 2 { 2 } else { 1 };
            }
        }
    }
    let marked: Vec<bool> = cells.iter().map(|&c| c >= 2).collect();
    // Connected regions of marked cells (8 neighbours, with a gap of one
    // cell bridged).
    let mut seen = vec![false; cw * ch];
    let mut out: Vec<(Rect, Rect)> = Vec::new();
    let mut capped = false;
    let mut stack = Vec::new();
    for start in 0..cw * ch {
        if !marked[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
        let mut count = 0usize;
        while let Some(c) = stack.pop() {
            let (cx, cy) = (c % cw, c / cw);
            count += 1;
            x0 = x0.min(cx);
            y0 = y0.min(cy);
            x1 = x1.max(cx);
            y1 = y1.max(cy);
            for ny in cy.saturating_sub(2)..=(cy + 2).min(ch - 1) {
                for nx in cx.saturating_sub(2)..=(cx + 2).min(cw - 1) {
                    let k = ny * cw + nx;
                    if marked[k] && !seen[k] {
                        seen[k] = true;
                        stack.push(k);
                    }
                }
            }
        }
        if count < 2 {
            continue;
        }
        if out.len() >= MAX_REGIONS {
            capped = true;
            break;
        }
        let r = Rect::new((x0 * CELL) as f64, (y0 * CELL) as f64, ((x1 + 1) * CELL).min(w) as f64, ((y1 + 1) * CELL).min(h) as f64);
        let rb = r + pdfrust_core::kurbo::Vec2::new(shift.0 as f64, shift.1 as f64);
        out.push((r, rb));
    }
    (out, capped)
}

// -------------------------------------------------------------- document

fn compare_meta(a: &DocMeta, b: &DocMeta) -> Vec<DocChange> {
    let mut out = Vec::new();
    // Information entries by key.
    let ia: BTreeMap<&str, &str> = a.info.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let ib: BTreeMap<&str, &str> = b.info.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    keyed(&ia, &ib, DocChangeKind::Metadata, &mut out);
    // Outline: the titles as a sequence.
    let mut simplified = false;
    let ops = diff(&a.outline, &b.outline, &mut simplified);
    let (mut i, mut j) = (0usize, 0usize);
    for op in ops {
        match op {
            Op::Equal(l) => {
                i += l;
                j += l;
            }
            Op::Delete(l) => {
                for k in i..i + l {
                    out.push(DocChange { kind: DocChangeKind::Outline, name: format!("{}", k + 1), old: Some(a.outline[k].clone()), new: None });
                }
                i += l;
            }
            Op::Insert(l) => {
                for k in j..j + l {
                    out.push(DocChange { kind: DocChangeKind::Outline, name: format!("{}", k + 1), old: None, new: Some(b.outline[k].clone()) });
                }
                j += l;
            }
        }
    }
    // Attachments by name.
    let desc = |x: &AttachmentInput| {
        let mut s = match x.size {
            Some(n) => format!("{n} B"),
            None => String::from("?"),
        };
        if let Some(c) = &x.checksum {
            let _ = write!(s, ", MD5 {c}");
        }
        s
    };
    let aa: BTreeMap<&str, String> = a.attachments.iter().map(|x| (x.name.as_str(), desc(x))).collect();
    let ab: BTreeMap<&str, String> = b.attachments.iter().map(|x| (x.name.as_str(), desc(x))).collect();
    let aa2: BTreeMap<&str, &str> = aa.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let ab2: BTreeMap<&str, &str> = ab.iter().map(|(k, v)| (*k, v.as_str())).collect();
    keyed(&aa2, &ab2, DocChangeKind::Attachment, &mut out);
    // Comments as a multiset.
    let mut ca = a.comments.clone();
    let mut cb = b.comments.clone();
    ca.sort();
    cb.sort();
    let (mut x, mut y) = (0usize, 0usize);
    let show = |c: &CommentInput| format!("{} ({}): {}", c.kind, c.author, c.text);
    while x < ca.len() || y < cb.len() {
        match (ca.get(x), cb.get(y)) {
            (Some(p), Some(q)) if p == q => {
                x += 1;
                y += 1;
            }
            (Some(p), Some(q)) if p < q => {
                out.push(DocChange { kind: DocChangeKind::Comment, name: format!("{}", p.page + 1), old: Some(show(p)), new: None });
                x += 1;
            }
            (Some(_), Some(q)) => {
                out.push(DocChange { kind: DocChangeKind::Comment, name: format!("{}", q.page + 1), old: None, new: Some(show(q)) });
                y += 1;
            }
            (Some(p), None) => {
                out.push(DocChange { kind: DocChangeKind::Comment, name: format!("{}", p.page + 1), old: Some(show(p)), new: None });
                x += 1;
            }
            (None, Some(q)) => {
                out.push(DocChange { kind: DocChangeKind::Comment, name: format!("{}", q.page + 1), old: None, new: Some(show(q)) });
                y += 1;
            }
            (None, None) => break,
        }
    }
    // Form fields by name.
    let fa: BTreeMap<&str, &str> = a.fields.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let fb: BTreeMap<&str, &str> = b.fields.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    keyed(&fa, &fb, DocChangeKind::FormField, &mut out);
    out
}

fn keyed(a: &BTreeMap<&str, &str>, b: &BTreeMap<&str, &str>, kind: DocChangeKind, out: &mut Vec<DocChange>) {
    let mut keys: Vec<&str> = a.keys().chain(b.keys()).copied().collect();
    keys.sort_unstable();
    keys.dedup();
    for k in keys {
        let (x, y) = (a.get(k), b.get(k));
        if x != y {
            out.push(DocChange { kind, name: k.to_owned(), old: x.map(|s| s.to_string()), new: y.map(|s| s.to_string()) });
        }
    }
}

// ---------------------------------------------------------------- report

/// The words of a report (English by default; an application passes its
/// own language's).
#[derive(Debug, Clone, PartialEq)]
pub struct ReportLabels {
    pub title: String,
    pub old: String,
    pub new: String,
    pub summary: String,
    pub pages: String,
    pub page: String,
    pub no_differences: String,
    pub document: String,
    pub truncated: String,
    /// One per [`ChangeKind::ALL`].
    pub kinds: [String; 10],
    /// One per [`DocChangeKind::ALL`].
    pub doc_kinds: [String; 5],
    /// One per [`Note`] variant, in declaration order.
    pub notes: [String; 7],
    pub changed_pages: String,
    pub none: String,
}

impl Default for ReportLabels {
    fn default() -> Self {
        let s = |v: &str| v.to_owned();
        Self {
            title: s("Document comparison"),
            old: s("Old"),
            new: s("New"),
            summary: s("Summary"),
            pages: s("pages"),
            page: s("Page"),
            no_differences: s("No differences found."),
            document: s("Document"),
            truncated: s("The comparison is incomplete:"),
            kinds: [
                s("Inserted"),
                s("Deleted"),
                s("Replaced"),
                s("Moved"),
                s("Page inserted"),
                s("Page deleted"),
                s("Page moved"),
                s("Page size"),
                s("Page rotation"),
                s("Graphics"),
            ],
            doc_kinds: [s("Metadata"), s("Bookmarks"), s("Attachments"), s("Comments"), s("Form fields")],
            notes: [
                s("too much text; later pages were not compared"),
                s("the time limit was reached"),
                s("too many differences; the rest are not listed"),
                s("too many pages to match by content; compared page by page"),
                s("heavily changed passages are shown as one replacement"),
                s("some pages have more changed regions than listed"),
                s("cancelled"),
            ],
            changed_pages: s("Changed pages"),
            none: s("none"),
        }
    }
}

fn note_index(n: Note) -> usize {
    match n {
        Note::TokenLimit => 0,
        Note::TimeLimit => 1,
        Note::ChangeLimit => 2,
        Note::AlignmentSimplified => 3,
        Note::DiffSimplified => 4,
        Note::RegionLimit => 5,
        Note::Cancelled => 6,
    }
}

/// Plain text or Markdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportFormat {
    Text,
    Markdown,
}

/// "3" or "3 (iv)" for page `p` (0-based) with its label.
fn page_name(p: usize, labels: &[String]) -> String {
    match labels.get(p).filter(|l| !l.is_empty() && **l != (p + 1).to_string()) {
        Some(l) => format!("{} ({l})", p + 1),
        None => format!("{}", p + 1),
    }
}

fn page_list(pages: &[usize]) -> String {
    // Runs as ranges: 1-3, 7.
    let mut out = String::new();
    let mut k = 0;
    while k < pages.len() {
        let mut e = k;
        while e + 1 < pages.len() && pages[e + 1] == pages[e] + 1 {
            e += 1;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        if e > k {
            let _ = write!(out, "{}-{}", pages[k] + 1, pages[e] + 1);
        } else {
            let _ = write!(out, "{}", pages[k] + 1);
        }
        k = e + 1;
    }
    out
}

/// A report of `r`. `old_name` / `new_name`: the files; `old_labels` /
/// `new_labels`: page labels (may be empty).
pub fn write_report(
    r: &CompareResult,
    old_name: &str,
    new_name: &str,
    old_labels: &[String],
    new_labels: &[String],
    format: ReportFormat,
    l: &ReportLabels,
) -> String {
    let md = format == ReportFormat::Markdown;
    let mut s = String::new();
    let quote = |t: &str| -> String {
        let t = t.replace('\n', " ");
        if md { format!("`{}`", t.replace('`', "'")) } else { format!("\u{201c}{t}\u{201d}") }
    };
    if md {
        let _ = writeln!(s, "# {}\n", l.title);
        let _ = writeln!(s, "- **{}:** {} ({} {})", l.old, old_name, r.summary.old_page_count, l.pages);
        let _ = writeln!(s, "- **{}:** {} ({} {})\n", l.new, new_name, r.summary.new_page_count, l.pages);
        let _ = writeln!(s, "## {}\n", l.summary);
    } else {
        let _ = writeln!(s, "{}\n", l.title);
        let _ = writeln!(s, "{}: {} ({} {})", l.old, old_name, r.summary.old_page_count, l.pages);
        let _ = writeln!(s, "{}: {} ({} {})\n", l.new, new_name, r.summary.new_page_count, l.pages);
        let _ = writeln!(s, "{}", l.summary);
    }
    if !r.has_differences() {
        let _ = writeln!(s, "{}", l.no_differences);
    }
    for k in ChangeKind::ALL {
        let c = r.summary.count(k);
        if c > 0 {
            let _ = writeln!(s, "{}{}: {c}", if md { "- " } else { "  " }, l.kinds[k.index()]);
        }
    }
    for (i, k) in DocChangeKind::ALL.iter().enumerate() {
        let c = r.doc_changes.iter().filter(|d| d.kind == *k).count();
        if c > 0 {
            let _ = writeln!(s, "{}{}: {c}", if md { "- " } else { "  " }, l.doc_kinds[i]);
        }
    }
    if r.has_differences() {
        let pages = if r.summary.new_pages.is_empty() { l.none.clone() } else { page_list(&r.summary.new_pages) };
        let _ = writeln!(s, "{}{} ({}): {pages}", if md { "- " } else { "  " }, l.changed_pages, l.new);
    }
    if !r.notes.is_empty() {
        let notes: Vec<&str> = r.notes.iter().map(|n| l.notes[note_index(*n)].as_str()).collect();
        let _ = writeln!(s, "\n{} {}", if r.truncated { l.truncated.as_str() } else { "" }, notes.join("; "));
    }
    // By page pair.
    let mut current: Option<usize> = None;
    for c in &r.changes {
        if current != Some(c.pair) {
            current = Some(c.pair);
            let p = r.pairs.get(c.pair).copied().unwrap_or(PagePair { old: c.old_page, new: c.new_page, similarity: 0.0, moved: false });
            let side = |pg: Option<usize>, labels: &[String]| pg.map_or_else(|| "—".to_owned(), |x| page_name(x, labels));
            let head = format!("{} {} → {}", l.page, side(p.old, old_labels), side(p.new, new_labels));
            if md {
                let _ = writeln!(s, "\n## {head}\n");
            } else {
                let _ = writeln!(s, "\n{head}");
            }
        }
        let kind = &l.kinds[c.kind.index()];
        let bullet = if md { "- " } else { "  " };
        let line = match c.kind {
            ChangeKind::Inserted => format!("{kind}: {}", quote(&c.new_text)),
            ChangeKind::Deleted => format!("{kind}: {}", quote(&c.old_text)),
            ChangeKind::Replaced => format!("{kind}: {} → {}", quote(&c.old_text), quote(&c.new_text)),
            ChangeKind::Moved => {
                let from = c.old_page.map_or_else(String::new, |p| format!(" ({} {})", l.page.to_lowercase(), page_name(p, old_labels)));
                format!("{kind}{from}: {}", quote(&c.new_text))
            }
            ChangeKind::PageSize | ChangeKind::PageRotation => format!("{kind}: {} → {}", c.old_text, c.new_text),
            ChangeKind::Visual => {
                let r = c.new_rects.first().copied().unwrap_or_default();
                format!("{kind}: {:.0}, {:.0} – {:.0}, {:.0} pt", r.x0, r.y0, r.x1, r.y1)
            }
            ChangeKind::PageInserted => format!("{kind}: {}", quote(&c.new_text)),
            ChangeKind::PageDeleted => format!("{kind}: {}", quote(&c.old_text)),
            ChangeKind::PageMoved => kind.clone(),
        };
        let _ = writeln!(s, "{bullet}{line}");
    }
    if !r.doc_changes.is_empty() {
        if md {
            let _ = writeln!(s, "\n## {}\n", l.document);
        } else {
            let _ = writeln!(s, "\n{}", l.document);
        }
        for d in &r.doc_changes {
            let k = &l.doc_kinds[DocChangeKind::ALL.iter().position(|x| *x == d.kind).unwrap_or(0)];
            let old = d.old.as_deref().map_or_else(|| "—".to_owned(), |t| quote(t));
            let new = d.new.as_deref().map_or_else(|| "—".to_owned(), |t| quote(t));
            let _ = writeln!(s, "{}{k}: {}: {old} → {new}", if md { "- " } else { "  " }, d.name);
        }
    }
    s
}

// ----------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    const W: (f64, f64) = (595.0, 842.0);

    /// A page of `lines` at `top` (points), 6 points per character, 14
    /// per line.
    fn page_at(lines: &[&str], top: f64) -> PageText {
        let mut chars = Vec::new();
        let mut boxes = Vec::new();
        for (li, line) in lines.iter().enumerate() {
            if li > 0 {
                chars.push('\n');
                boxes.push([0.0; 4]);
            }
            let y = (top + li as f64 * 14.0) as f32;
            for (ci, c) in line.chars().enumerate() {
                let x = 50.0 + ci as f32 * 6.0;
                chars.push(c);
                boxes.push([x, y, x + 6.0, y + 12.0]);
            }
        }
        PageText::from_parts(chars, boxes)
    }

    /// Body lines with an optional header at the top and footer at the
    /// bottom.
    fn page(header: Option<&str>, body: &[&str], footer: Option<&str>) -> PageInput {
        let mut text_lines: Vec<(f64, String)> = Vec::new();
        if let Some(h) = header {
            text_lines.push((20.0, h.to_owned()));
        }
        for (k, b) in body.iter().enumerate() {
            text_lines.push((150.0 + k as f64 * 14.0, (*b).to_owned()));
        }
        if let Some(f) = footer {
            text_lines.push((810.0, f.to_owned()));
        }
        // One PageText with the lines at their heights.
        let mut chars = Vec::new();
        let mut boxes = Vec::new();
        for (k, (y, line)) in text_lines.iter().enumerate() {
            if k > 0 {
                chars.push('\n');
                boxes.push([0.0; 4]);
            }
            for (ci, c) in line.chars().enumerate() {
                let x = 50.0 + ci as f32 * 6.0;
                chars.push(c);
                boxes.push([x, *y as f32, x + 6.0, *y as f32 + 12.0]);
            }
        }
        PageInput { text: PageText::from_parts(chars, boxes), size: W, rotation: 0, label: String::new() }
    }

    fn simple(lines: &[&str]) -> PageInput {
        PageInput { text: page_at(lines, 100.0), size: W, rotation: 0, label: String::new() }
    }

    fn run(a: Vec<PageInput>, b: Vec<PageInput>, opts: &CompareOptions) -> CompareResult {
        let cancel = AtomicBool::new(false);
        compare(&a, &b, &DocMeta::default(), &DocMeta::default(), opts, &cancel, &mut |_| {})
    }

    fn text_only() -> CompareOptions {
        CompareOptions { visual: false, ..Default::default() }
    }

    fn kinds(r: &CompareResult) -> Vec<ChangeKind> {
        r.changes.iter().map(|c| c.kind).collect()
    }

    #[test]
    fn identical_documents_have_no_differences() {
        let a = vec![simple(&["The quick brown fox", "jumps over the lazy dog."])];
        let r = run(a.clone(), a, &text_only());
        assert!(!r.has_differences(), "{:?}", r.changes);
        assert_eq!(r.pairs.len(), 1);
        assert!(r.pairs[0].similarity > 0.9);
    }

    #[test]
    fn a_replaced_word_is_found_with_its_place() {
        let a = vec![simple(&["The quick brown fox jumps"])];
        let b = vec![simple(&["The quick red fox jumps"])];
        let r = run(a, b, &text_only());
        assert_eq!(kinds(&r), vec![ChangeKind::Replaced]);
        let c = &r.changes[0];
        assert_eq!((c.old_text.as_str(), c.new_text.as_str()), ("brown", "red"));
        // "brown" starts at character 10: x = 50 + 60.
        assert_eq!(c.old_rects.len(), 1);
        assert!((c.old_rects[0].x0 - 110.0).abs() < 0.01 && (c.old_rects[0].x1 - 140.0).abs() < 0.01);
        assert!((c.new_rects[0].x1 - 128.0).abs() < 0.01);
        assert_eq!(r.summary.count(ChangeKind::Replaced), 1);
        assert_eq!(r.summary.new_pages, vec![0]);
    }

    #[test]
    fn inserted_and_deleted_words() {
        let a = vec![simple(&["one two three four"])];
        let b = vec![simple(&["one two and a half three four five"])];
        let r = run(a.clone(), b.clone(), &text_only());
        assert_eq!(kinds(&r), vec![ChangeKind::Inserted, ChangeKind::Inserted]);
        assert_eq!(r.changes[0].new_text, "and a half");
        assert!(r.changes[0].old_rects.is_empty());
        let back = run(b, a, &text_only());
        assert_eq!(kinds(&back), vec![ChangeKind::Deleted, ChangeKind::Deleted]);
        assert_eq!(back.changes[1].old_text, "five");
    }

    #[test]
    fn a_reflowed_paragraph_is_no_difference() {
        let a = vec![simple(&["Lorem ipsum dolor sit amet,", "consectetur adipiscing elit, sed", "do eiusmod tempor."])];
        let b = vec![simple(&["Lorem ipsum dolor", "sit amet, consectetur", "adipiscing elit, sed do", "eiusmod tempor."])];
        assert!(!run(a, b, &text_only()).has_differences());
        // A word hyphenated across the break is the same word.
        let a = vec![simple(&["a careful exam-", "ple of hyphenation"])];
        let b = vec![simple(&["a careful example of", "hyphenation"])];
        let r = run(a, b, &text_only());
        assert!(!r.has_differences(), "{:?}", r.changes);
    }

    #[test]
    fn croatian_text_and_ignoring_diacritics() {
        let a = vec![simple(&["Ovo je čaša vode iz Đakova."])];
        let b = vec![simple(&["Ovo je casa vode iz Dakova."])];
        let r = run(a.clone(), b.clone(), &text_only());
        assert_eq!(kinds(&r), vec![ChangeKind::Replaced, ChangeKind::Replaced]);
        let c = &r.changes[0];
        assert_eq!((c.old_text.as_str(), c.new_text.as_str()), ("čaša", "casa"));
        // Just "č" and "š" (characters 7 and 9: x 92 and 104).
        assert_eq!(c.old_detail.len(), 2, "{:?}", c.old_detail);
        assert!((c.old_detail[0].x0 - 92.0).abs() < 0.01 && (c.old_detail[0].x1 - 98.0).abs() < 0.01);
        assert!((c.new_detail[1].x0 - 104.0).abs() < 0.01);
        let opts = CompareOptions { ignore_diacritics: true, ..text_only() };
        assert!(!run(a, b, &opts).has_differences());
        // Case.
        let a = vec![simple(&["ŠKOLA i Žuta Kuća"])];
        let b = vec![simple(&["škola i žuta kuća"])];
        // ("i" is equal: "ŠKOLA", then "Žuta Kuća" as one replacement.)
        assert_eq!(run(a.clone(), b.clone(), &text_only()).changes.len(), 2);
        assert!(!run(a, b, &CompareOptions { ignore_case: true, ..text_only() }).has_differences());
    }

    #[test]
    fn a_moved_paragraph_is_reported_once_as_moved() {
        let a = vec![simple(&[
            "First paragraph talks about apples and pears.",
            "Second paragraph is about the weather today.",
            "Third paragraph concerns trains and buses.",
        ])];
        let b = vec![simple(&[
            "First paragraph talks about apples and pears.",
            "Third paragraph concerns trains and buses.",
            "Second paragraph is about the weather today.",
        ])];
        let r = run(a, b, &text_only());
        assert_eq!(kinds(&r), vec![ChangeKind::Moved], "{:?}", r.changes);
        let c = &r.changes[0];
        assert!(!c.old_rects.is_empty() && !c.new_rects.is_empty());
        assert_eq!(c.old_text, c.new_text);
        // Old line 2 (y 114), new line 3 (y 128), or the other paragraph.
        assert!(c.old_rects[0].y0 != c.new_rects[0].y0);
    }

    #[test]
    fn an_inserted_page_does_not_change_the_pages_after_it() {
        let p1 = simple(&["Chapter one begins with a long introduction about nothing."]);
        let p2 = simple(&["Chapter two continues the story with many more words here."]);
        let p3 = simple(&["Chapter three ends the story and the book is closed now."]);
        let extra = simple(&["An inserted page about something completely different entirely."]);
        let a = vec![p1.clone(), p2.clone(), p3.clone()];
        let b = vec![p1, extra, p2, p3];
        let r = run(a.clone(), b.clone(), &text_only());
        assert_eq!(kinds(&r), vec![ChangeKind::PageInserted], "{:?}", r.pairs);
        assert_eq!(r.changes[0].new_page, Some(1));
        let pairs: Vec<(Option<usize>, Option<usize>)> = r.pairs.iter().map(|p| (p.old, p.new)).collect();
        assert_eq!(pairs, vec![(Some(0), Some(0)), (None, Some(1)), (Some(1), Some(2)), (Some(2), Some(3))]);
        // The other way: a deleted page, after the page before it.
        let r = run(b, a, &text_only());
        assert_eq!(kinds(&r), vec![ChangeKind::PageDeleted]);
        let pairs: Vec<(Option<usize>, Option<usize>)> = r.pairs.iter().map(|p| (p.old, p.new)).collect();
        assert_eq!(pairs, vec![(Some(0), Some(0)), (Some(1), None), (Some(2), Some(1)), (Some(3), Some(2))]);
        // Page by page, everything after the insertion differs.
        let p = |s: &str| simple(&[s]);
        let a = vec![p("alpha beta gamma delta"), p("one two three four")];
        let b = vec![p("new page here now"), p("alpha beta gamma delta"), p("one two three four")];
        let same = run(a.clone(), b.clone(), &CompareOptions { alignment: PageAlignment::SameNumbers, ..text_only() });
        assert!(same.changes.len() >= 3, "{:?}", same.changes);
        assert!(same.changes.iter().any(|c| c.kind == ChangeKind::PageInserted));
        let smart = run(a, b, &text_only());
        assert_eq!(kinds(&smart), vec![ChangeKind::PageInserted]);
    }

    #[test]
    fn a_moved_page_is_found() {
        let p = |s: &str| simple(&[s]);
        let a = vec![
            p("alpha beta gamma delta epsilon zeta eta theta"),
            p("one two three four five six seven eight nine"),
            p("red orange yellow green blue indigo violet black"),
            p("north south east west up down left right"),
        ];
        let b = vec![a[1].clone(), a[2].clone(), a[3].clone(), a[0].clone()];
        let r = run(a, b, &text_only());
        assert_eq!(kinds(&r), vec![ChangeKind::PageMoved]);
        assert_eq!((r.changes[0].old_page, r.changes[0].new_page), (Some(0), Some(3)));
    }

    #[test]
    fn rewritten_pages_between_matches_are_paired() {
        let p = |s: &str| simple(&[s]);
        let a = vec![p("alpha beta gamma delta epsilon"), p("completely old text here"), p("one two three four five")];
        let b = vec![p("alpha beta gamma delta epsilon"), p("something new instead now"), p("one two three four five")];
        let r = run(a, b, &text_only());
        assert_eq!(r.pairs.len(), 3);
        assert_eq!((r.pairs[1].old, r.pairs[1].new), (Some(1), Some(1)));
        assert_eq!(kinds(&r), vec![ChangeKind::Replaced]);
    }

    #[test]
    fn running_headers_footers_and_page_numbers_can_be_left_out() {
        let body = ["Body text of the page number", "with some more words to compare"];
        let mk = |year: &str, total: usize| -> Vec<PageInput> {
            (0..3)
                .map(|i| {
                    let header = format!("ACME Corporation annual report {year}");
                    let footer = format!("Page {} of {total}", i + 1);
                    let line = format!("{} {}", body[0], i + 1);
                    page(Some(&header), &[&line, body[1]], Some(&footer))
                })
                .collect()
        };
        let (a, b) = (mk("2024", 3), mk("2025", 4));
        let all = run(a.clone(), b.clone(), &text_only());
        // Header year on 3 pages, the "of N" footer on 3 pages.
        assert_eq!(all.changes.len(), 6, "{:?}", all.changes);
        let opts = CompareOptions { ignore_headers_footers: true, ..text_only() };
        let r = run(a.clone(), b.clone(), &opts);
        assert!(!r.has_differences(), "{:?}", r.changes);
        let opts = CompareOptions { ignore_page_numbers: true, ..text_only() };
        let r = run(a, b, &opts);
        assert_eq!(r.changes.len(), 3, "only the headers: {:?}", r.changes);
        assert!(r.changes.iter().all(|c| c.old_text == "2024"));
    }

    #[test]
    fn page_numbers_are_recognized() {
        for s in ["12", "- 12 -", "[3]", "Page 3", "page 3 of 9", "3/9", "Stranica 4 od 10", "xiv", "– 7 –"] {
            assert!(is_page_number(s), "{s}");
        }
        for s in ["Chapter 3", "12 apples", "2024 report", "", "page"] {
            assert!(!is_page_number(s), "{s}");
        }
    }

    #[test]
    fn ignoring_white_space() {
        let a = vec![simple(&["the data base is ready"])];
        let b = vec![simple(&["the database is ready"])];
        assert_eq!(run(a.clone(), b.clone(), &text_only()).changes.len(), 1);
        assert!(!run(a, b, &CompareOptions { ignore_whitespace: true, ..text_only() }).has_differences());
        // Runs of spaces never count.
        let a = vec![simple(&["two  spaces   here"])];
        let b = vec![simple(&["two spaces here"])];
        assert!(!run(a, b, &text_only()).has_differences());
    }

    #[test]
    fn page_size_and_rotation_changes() {
        let a = vec![simple(&["same text"])];
        let mut b = a.clone();
        b[0].size = (842.0, 595.0);
        b[0].rotation = 90;
        let r = run(a, b, &text_only());
        assert_eq!(kinds(&r), vec![ChangeKind::PageSize, ChangeKind::PageRotation]);
        assert_eq!(r.changes[1].new_text, "90°");
    }

    struct Rendered {
        pages: Vec<PageInput>,
        rasters: Vec<Raster>,
    }

    impl CompareSource for Rendered {
        fn page_count(&self) -> usize {
            self.pages.len()
        }
        fn page(&self, i: usize) -> PageInput {
            self.pages[i].clone()
        }
        fn render(&self, i: usize, _scale: f32) -> Option<Raster> {
            self.rasters.get(i).cloned()
        }
    }

    fn blank(w: usize, h: usize) -> Raster {
        Raster { width: w, height: h, gray: vec![255; w * h] }
    }

    fn fill(r: &mut Raster, x0: usize, y0: usize, x1: usize, y1: usize, v: u8) {
        for y in y0..y1 {
            for x in x0..x1 {
                r.gray[y * r.width + x] = v;
            }
        }
    }

    #[test]
    fn the_visual_comparison_finds_a_changed_picture() {
        let (w, h) = (100, 140);
        let mut a = blank(w, h);
        fill(&mut a, 10, 10, 30, 30, 0);
        let mut b = a.clone();
        fill(&mut b, 60, 80, 80, 100, 40);
        let (regions, capped) = visual_regions(&a, &b, 48);
        assert!(!capped);
        assert_eq!(regions.len(), 1, "{regions:?}");
        let r = regions[0].1;
        assert!(r.x0 <= 60.0 && r.y0 <= 80.0 && r.x1 >= 80.0 && r.y1 >= 100.0 && r.x1 <= 84.0, "{r:?}");
        // Equal pictures, and a shift of a pixel or two, give nothing.
        assert!(visual_regions(&a, &a, 48).0.is_empty());
        let mut shifted = blank(w, h);
        fill(&mut shifted, 12, 11, 32, 31, 0);
        assert!(visual_regions(&a, &shifted, 48).0.is_empty());
        // Through compare: the region in points (scale 0.5: pixels / 0.5).
        let pages = vec![simple(&["words"])];
        let old = Rendered { pages: pages.clone(), rasters: vec![a] };
        let new = Rendered { pages, rasters: vec![b] };
        let opts = CompareOptions { visual_scale: 0.5, ..Default::default() };
        let cancel = AtomicBool::new(false);
        let r = compare(&old, &new, &DocMeta::default(), &DocMeta::default(), &opts, &cancel, &mut |_| {});
        assert_eq!(kinds(&r), vec![ChangeKind::Visual]);
        assert!(r.changes[0].new_rects[0].x0 <= 120.0 && r.changes[0].new_rects[0].x1 >= 160.0);
    }

    #[test]
    fn document_level_differences() {
        let a = DocMeta {
            info: vec![("Title".into(), "Report".into()), ("Author".into(), "Ana".into())],
            outline: vec!["Intro".into(), "  Details".into(), "End".into()],
            attachments: vec![AttachmentInput { name: "data.csv".into(), size: Some(10), checksum: None }],
            comments: vec![CommentInput { page: 0, kind: "Text".into(), author: "Ana".into(), text: "Check this".into() }],
            fields: vec![("name".into(), "Ivo".into()), ("city".into(), "Zagreb".into())],
        };
        let b = DocMeta {
            info: vec![("Title".into(), "Report v2".into()), ("Author".into(), "Ana".into())],
            outline: vec!["Intro".into(), "End".into(), "Appendix".into()],
            attachments: vec![
                AttachmentInput { name: "data.csv".into(), size: Some(12), checksum: None },
                AttachmentInput { name: "more.txt".into(), size: None, checksum: None },
            ],
            comments: vec![],
            fields: vec![("name".into(), "Ivo".into()), ("city".into(), "Split".into())],
        };
        let d = compare_meta(&a, &b);
        let by = |k: DocChangeKind| d.iter().filter(|c| c.kind == k).count();
        assert_eq!(by(DocChangeKind::Metadata), 1);
        assert_eq!(by(DocChangeKind::Outline), 2);
        assert_eq!(by(DocChangeKind::Attachment), 2);
        assert_eq!(by(DocChangeKind::Comment), 1);
        assert_eq!(by(DocChangeKind::FormField), 1);
        let f = d.iter().find(|c| c.kind == DocChangeKind::FormField).unwrap();
        assert_eq!((f.name.as_str(), f.old.as_deref(), f.new.as_deref()), ("city", Some("Zagreb"), Some("Split")));
        assert!(compare_meta(&a, &a).is_empty());
    }

    #[test]
    fn the_report_lists_the_changes() {
        let a = vec![simple(&["The quick brown fox jumps"])];
        let b = vec![simple(&["The quick red fox jumps high"])];
        let cancel = AtomicBool::new(false);
        let meta_b = DocMeta { info: vec![("Title".into(), "New".into())], ..Default::default() };
        let r = compare(&a, &b, &DocMeta::default(), &meta_b, &text_only(), &cancel, &mut |_| {});
        let md = write_report(&r, "a.pdf", "b.pdf", &[], &[], ReportFormat::Markdown, &ReportLabels::default());
        assert!(md.starts_with("# Document comparison"), "{md}");
        assert!(md.contains("- Replaced: `brown` → `red`"), "{md}");
        assert!(md.contains("- Inserted: `high`"), "{md}");
        assert!(md.contains("## Page 1 → 1"), "{md}");
        assert!(md.contains("Metadata: Title: — → `New`"), "{md}");
        let txt = write_report(&r, "a.pdf", "b.pdf", &[], &[], ReportFormat::Text, &ReportLabels::default());
        assert!(txt.contains("Replaced: \u{201c}brown\u{201d} → \u{201c}red\u{201d}"), "{txt}");
        let none = run(a.clone(), a, &text_only());
        let t = write_report(&none, "a.pdf", "a.pdf", &[], &[], ReportFormat::Text, &ReportLabels::default());
        assert!(t.contains("No differences found."));
        assert_eq!(page_list(&[0, 1, 2, 6, 8, 9]), "1-3, 7, 9-10");
    }

    #[test]
    fn limits_and_cancelling_are_reported() {
        let p = |s: &str| simple(&[s]);
        let a = vec![p("one two three"), p("four five six"), p("seven eight nine")];
        let opts = CompareOptions { max_tokens: 4, ..text_only() };
        let r = run(a.clone(), a.clone(), &opts);
        assert!(r.truncated && r.notes.contains(&Note::TokenLimit));
        let cancel = AtomicBool::new(true);
        let r = compare(&a, &a, &DocMeta::default(), &DocMeta::default(), &text_only(), &cancel, &mut |_| {});
        assert!(r.truncated && r.notes.contains(&Note::Cancelled));
        let opts = CompareOptions { max_changes: 1, ..text_only() };
        let b = vec![p("one 2 three"), p("four 5 six"), p("seven 8 nine")];
        let r = run(a, b, &opts);
        assert!(r.notes.contains(&Note::ChangeLimit));
        assert!(r.changes.len() <= 1);
    }

    /// A small deterministic generator for the property test.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self, n: u64) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) % n
        }
    }

    fn apply(a: &[u32], b: &[u32], ops: &[Op]) -> Vec<u32> {
        let (mut i, mut j) = (0, 0);
        let mut out = Vec::new();
        for op in ops {
            match *op {
                Op::Equal(l) => {
                    assert_eq!(&a[i..i + l], &b[j..j + l]);
                    out.extend_from_slice(&a[i..i + l]);
                    i += l;
                    j += l;
                }
                Op::Delete(l) => i += l,
                Op::Insert(l) => {
                    out.extend_from_slice(&b[j..j + l]);
                    j += l;
                }
            }
        }
        assert_eq!((i, j), (a.len(), b.len()));
        out
    }

    #[test]
    fn the_diff_turns_one_sequence_into_the_other() {
        let mut g = Lcg(42);
        for round in 0..300 {
            let n = g.next(40) as usize;
            let alphabet = 2 + g.next(12);
            let a: Vec<u32> = (0..n).map(|_| g.next(alphabet) as u32).collect();
            let mut b = a.clone();
            for _ in 0..g.next(10) {
                match g.next(3) {
                    0 if !b.is_empty() => {
                        let k = g.next(b.len() as u64) as usize;
                        b.remove(k);
                    }
                    1 => {
                        let k = g.next(b.len() as u64 + 1) as usize;
                        b.insert(k, g.next(alphabet) as u32);
                    }
                    _ if !b.is_empty() => {
                        let k = g.next(b.len() as u64) as usize;
                        b[k] = g.next(alphabet) as u32;
                    }
                    _ => {}
                }
            }
            let mut simplified = false;
            let ops = diff(&a, &b, &mut simplified);
            assert_eq!(apply(&a, &b, &ops), b, "round {round}");
            assert!(!simplified);
            // Myers alone is minimal: never more edits than the patience path.
            let m = myers(&a, &b, 10_000).unwrap();
            assert_eq!(apply(&a, &b, &m), b);
            let edits = |ops: &[Op]| ops.iter().map(|o| if let Op::Delete(l) | Op::Insert(l) = o { *l } else { 0 }).sum::<usize>();
            assert!(edits(&m) <= edits(&ops));
        }
        // Too many edits: one replacement, said so.
        let a: Vec<u32> = (0..5000).collect();
        let b: Vec<u32> = (5000..10000).collect();
        let mut simplified = false;
        assert_eq!(diff(&a, &b, &mut simplified), vec![Op::Delete(5000), Op::Insert(5000)]);
        assert!(simplified);
    }

    #[test]
    fn diacritics_fold_keeps_case() {
        assert_eq!(fold_diacritic('Č'), 'C');
        assert_eq!(fold_diacritic('đ'), 'd');
        assert_eq!(fold_diacritic('Ž'), 'Z');
        assert_eq!(fold_diacritic('ß'), 'ß');
        let o = CompareOptions { ignore_case: true, ignore_diacritics: true, ..Default::default() };
        assert_eq!(key_of("ŠĆ\u{FB01}", &o), "scfi");
        assert_eq!(key_of("Straße", &o), "straße");
    }

    #[test]
    fn deterministic() {
        let a = vec![simple(&["alpha beta gamma"]), simple(&["delta epsilon"])];
        let b = vec![simple(&["alpha beta gamma delta"]), simple(&["epsilon zeta"])];
        let r1 = run(a.clone(), b.clone(), &text_only());
        let r2 = run(a, b, &text_only());
        assert_eq!(r1, r2);
    }
}
