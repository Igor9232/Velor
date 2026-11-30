//! Page-level document tools: extract pages to a new PDF, split a document
//! into several, merge documents, delete or insert pages, and turn pages
//! (their /Rotate) for good. Every tool writes a new file; the inputs are
//! only read.
//!
//! The inputs are memory-mapped and parsed by hayro-syntax ([`Doc`]); the
//! output is written object by object (`writer.rs`): page dictionaries with
//! their inherited attributes resolved, everything they reference copied
//! once and renumbered (objects that are the same in several merged files
//! once for all), stream data copied as it is (no recompression), a fresh
//! page tree, a catalog with what still holds for the new document
//! (`catalog.rs`), compressed object streams and a cross-reference stream
//! (or, [`Options::classic`], a classic cross-reference table), /Producer
//! "Velor".
//!
//! Encrypted inputs are decrypted on reading (with [`Options::password`]
//! when they need one) and written unencrypted ([`Outcome::decrypted`]); a
//! file whose permissions do not allow changing its pages is refused unless
//! its owner password is given. Signed files lose their signatures (a
//! rewrite breaks them; [`Outcome::signatures_removed`]). [`inspect`] tells
//! both before anything is written, so that the user can be asked first.
//!
//! Output goes to a uniquely named temporary file next to the target, which
//! is flushed to disk and then replaces the target. The target may be one
//! of the inputs (it is replaced once the inputs are closed; if another
//! program holds it open, [`EditError::InUse`]).

use std::fmt;
use std::io::BufWriter;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

mod encrypt;
mod linearize;
mod optimize;
mod standards;
mod range;
mod security;
mod source;
mod writer;

pub use range::{RangeError, describe_pages, parse_pages};
pub use source::Doc;
pub use writer::{CatalogFrom, OutPage};
pub use encrypt::{
    Algorithm, EncryptError, Encryption, LegacyPasswordEncoding, OutputSecurity, Permissions, SecurityInfo, SecurityOutcome,
    inspect_security, prepare_password, protect, security_info, unprotect,
};
pub use linearize::{Linearization, check as check_linearization, linearize};
pub use standards::{
    Claims, Conformance, Issue, PdfaOptions, PdfaReport, Standard, check as check_standard, convert_to_pdfa, detect as detect_standards,
};
pub use optimize::{
    Downsample, FontInfo, ImageOptions, OptimizeOptions, OptimizeReport, Resample, SpaceAudit, SpaceCategory, SpaceRow, audit, optimize,
};
pub use optimize::{FontSubset, ImageChange};

// True redaction and sanitizing (a complete rewrite of the object graph).
mod content;
// Editing page content (text, images, drawings) in place.
pub mod content_edit;
pub mod redact;
pub mod sanitize;
pub use redact::{Area, PendingRedaction, Rasterize, RedactOptions, RedactOutcome, RedactReport, pending as pending_redactions, redact, redact_doc, redact_doc_out};
pub use sanitize::{
    AnnotationFilter, Category, CoverWarning, FieldAction, Finding, SanitizeOptions, SanitizeOutcome, SanitizeReport, sanitize, sanitize_doc,
    sanitize_doc_out, scan, scan_doc,
};

// Organizing, page boxes, stamps, new documents, export, bookmarks.
mod boxes;
mod create;
mod export;
pub use export::{export_outline, export_text, extract_images, page_images, ImageFormat, OutlineFormat, PageImage};
// Export formats: encoders and container writers written here.
pub mod jpeg_enc;
pub use jpeg_enc::{encode_jpeg, jpeg_quality, JpegColor, JpegOptions, Subsampling};
pub mod ccitt_enc;
pub use ccitt_enc::{encode_g4, encode_g4_packed};
pub mod tiff;
pub use tiff::{write_tiff, TiffCompression, TiffPage, TiffPixels};
pub mod zip;
pub mod textexport;
pub mod docx;
pub use textexport::{text_document, to_csv, to_html, to_markdown, Block, Delimiter, TextDoc};
pub use docx::to_docx;
pub use export::{
    encode_page_image, export_csv, export_page_images, export_pages_tiff, export_svg, export_text_as, render_page, svg_image, PageExport, PageRaster,
    RasterColor, TableSource, TextFormat,
};
mod organize;
mod outline;
mod stamp;
// Print-production fixups (new page content, marks) written into a document.
pub mod fixups;
pub use create::{append_images, append_images_out, create_blank, create_from_images, create_from_text, ImageFit, ImageInfo, TextLayout};
pub use create::{create_from_image_data, dib_to_png};
pub use stamp::{
    add_background, add_background_ex, add_background_out, add_header_footer, add_header_footer_ex, add_header_footer_out, add_watermark,
    add_watermark_ex, add_watermark_out, bates_number,
    bates_number_out, find_stamps, remove_stamps, remove_stamps_out, Anchor, Bates, FontFamily, FoundStamp, HeaderFooter, PageSelect, Parity,
    StampDate, StampFont, StampKind, StampOptions, StampOutcome, StampSource, TextStyle, Watermark,
};
pub use boxes::{
    auto_crop, auto_crop_out, insert_blank_pages, insert_blank_pages_out, n_up, n_up_out, page_boxes, paper, resize_pages, resize_pages_out,
    resolve_box, set_boxes, set_boxes_out, split_spreads, split_spreads_out, BlankSize, BoxSpec, NUp, NUpOrder, PageBox, PageBoxes,
    PageGeometry, ResizeFit, SpreadCut,
};
pub use organize::{
    all_pages, interleave, interleaved, is_blank_page, move_items, odd_even_pages, organize, organize_files, organize_files_out, organize_out,
    part_targets, parts_by_bookmarks, parts_by_separators, parts_every, parts_ranges, parts_split, replace_pages, replace_pages_out,
    split_by_size, split_by_size_out, split_parts, split_parts_out, BoxOverrides, NewPage, PageRef, Part,
};
pub use outline::{
    bookmark_at, bookmark_at_mut, bookmarks_from_labels, bookmarks_from_list, indent_bookmark, insert_bookmark, move_bookmark,
    outdent_bookmark, outline_json, outline_text, read_outline, remove_bookmark, write_outline, write_outline_out, Bookmark, BookmarkTarget,
    Fit,
};

/// Why a tool failed.
#[derive(Debug)]
pub enum EditError {
    /// An input could not be opened.
    Open { path: PathBuf, reason: String },
    /// An input needs a password (none was given, or a wrong one).
    Password(PathBuf),
    /// No pages to write.
    NoPages,
    /// A page the document does not have (0-based).
    PageOutOfRange { page: usize, count: usize },
    /// Deleting every page.
    AllPagesDeleted,
    /// The output would replace an input that is still being read (only
    /// [`write`], which is given the opened documents).
    SameAsInput(PathBuf),
    /// Writing failed.
    Write { path: PathBuf, error: std::io::Error },
    /// An input could not be read while writing.
    Unreadable(PathBuf),
    Cancelled,
    /// The new file is complete but could not replace this file: another
    /// program (or the viewer showing it) has it open.
    InUse(PathBuf),
    /// [`split`]: these files exist already (see [`Options::replace`]).
    Exists(Vec<PathBuf>),
    /// The file's permissions do not allow changing its pages; its owner
    /// password lifts that.
    Restricted(PathBuf),
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EditError::Open { path, reason } => write!(f, "Could not open {}: {reason}.", file_name(path)),
            EditError::Password(path) => write!(f, "{} is protected by a password.", file_name(path)),
            EditError::NoPages => f.write_str("There are no pages to write."),
            EditError::PageOutOfRange { page, count } => {
                write!(f, "Page {} does not exist; the document has {count} pages.", page + 1)
            }
            EditError::AllPagesDeleted => f.write_str("A document cannot have all of its pages deleted."),
            EditError::SameAsInput(path) => write!(
                f,
                "{} is being read; choose another name for the new file.",
                file_name(path)
            ),
            EditError::Write { path, error } => write!(f, "Could not write {}: {error}.", file_name(path)),
            EditError::Unreadable(path) => write!(f, "{} could not be read completely.", file_name(path)),
            EditError::Cancelled => f.write_str("Cancelled."),
            EditError::InUse(path) => write!(
                f,
                "{} is open in another program (or shown in a viewer); close it, or save under another name.",
                file_name(path)
            ),
            EditError::Exists(paths) => {
                let names: Vec<String> = paths.iter().take(3).map(|p| file_name(p)).collect();
                let more = if paths.len() > 3 { format!(" and {} more", paths.len() - 3) } else { String::new() };
                write!(f, "{}{more} already exist.", names.join(", "))
            }
            EditError::Restricted(path) => write!(
                f,
                "The permissions of {} do not allow changing its pages; its owner password is needed.",
                file_name(path)
            ),
        }
    }
}

impl std::error::Error for EditError {}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// How a tool reads and writes.
#[derive(Clone, Default)]
pub struct Options {
    /// Password for encrypted inputs (the user or the owner password; tried
    /// on every input that does not open without one).
    pub password: Option<String>,
    /// Write a classic cross-reference table with every object on its own
    /// (no object streams, no compression of uncompressed streams), as PDF
    /// 1.4 readers expect.
    pub classic: bool,
    /// [`split`]: replace parts that exist already (otherwise
    /// [`EditError::Exists`]).
    pub replace: bool,
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Options")
            .field("password", &self.password.as_ref().map(|_| ".."))
            .field("classic", &self.classic)
            .field("replace", &self.replace)
            .finish()
    }
}

impl Options {
    fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }
}

/// What the user should know before a tool writes from some files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Notices {
    /// An input is encrypted: the new file is not.
    pub encrypted: bool,
    /// An input is signed: the new file has no valid signatures (they are
    /// removed).
    pub signed: bool,
    /// An input's permissions do not allow changing its pages: the tool
    /// refuses it ([`EditError::Restricted`]) unless the owner password is
    /// given.
    pub restricted: bool,
}

impl Notices {
    /// Whether to ask before writing.
    pub fn any(&self) -> bool {
        self.encrypted || self.signed || self.restricted
    }

    fn add(&mut self, o: Notices) {
        self.encrypted |= o.encrypted;
        self.signed |= o.signed;
        self.restricted |= o.restricted;
    }
}

/// Open `paths` (as the tools would) and tell what writing from them means.
pub fn inspect(paths: &[PathBuf], opts: &Options) -> Result<Notices, EditError> {
    let mut n = Notices::default();
    for p in paths {
        n.add(Doc::open_with(p, opts.password())?.notices());
    }
    Ok(n)
}

/// Progress of a running tool, shared with whoever shows it.
pub struct Progress {
    done: AtomicUsize,
    total: AtomicUsize,
    cancel: AtomicBool,
    /// Called (at most every 50 ms) when the progress moved.
    wake: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    last_wake: Mutex<Option<Instant>>,
}

impl Default for Progress {
    fn default() -> Self {
        Self::new()
    }
}

impl Progress {
    pub fn new() -> Self {
        Self {
            done: AtomicUsize::new(0),
            total: AtomicUsize::new(0),
            cancel: AtomicBool::new(false),
            wake: Mutex::new(None),
            last_wake: Mutex::new(None),
        }
    }

    /// `wake` is called from the working thread when there is progress.
    pub fn with_wake(wake: impl Fn() + Send + Sync + 'static) -> Self {
        let p = Self::new();
        *p.wake.lock().unwrap() = Some(Box::new(wake));
        p
    }

    /// Pages written so far and pages to write.
    pub fn pages(&self) -> (usize, usize) {
        (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed))
    }

    /// Ask the tool to stop (it does after the page it is writing).
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn set_total(&self, n: usize) {
        self.total.store(n, Ordering::Relaxed);
    }

    /// Set the progress of a job of the caller's own (steps `done` of
    /// `total`; `total` 0: not counted), waking whoever shows it.
    pub fn set(&self, done: usize, total: usize) {
        self.total.store(total, Ordering::Relaxed);
        self.done.store(done, Ordering::Relaxed);
        if let Some(w) = &*self.wake.lock().unwrap() {
            w();
        }
    }

    /// One more page written; whether to go on.
    fn step(&self) -> bool {
        self.done.fetch_add(1, Ordering::Relaxed);
        let now = Instant::now();
        let mut last = self.last_wake.lock().unwrap();
        if last.is_none_or(|t| now.duration_since(t).as_millis() >= 50) {
            *last = Some(now);
            if let Some(w) = &*self.wake.lock().unwrap() {
                w();
            }
        }
        !self.is_cancelled()
    }
}

/// What a tool wrote.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// The new files.
    pub files: Vec<PathBuf>,
    /// Pages written (in all files).
    pub pages: usize,
    /// Bytes written (in all files).
    pub bytes: u64,
    /// An input was encrypted; the new files are not.
    pub decrypted: bool,
    /// An input was signed; its signatures are not in the new files.
    pub signatures_removed: bool,
}

/// How to split a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Split {
    /// Parts of this many pages (the last one may be shorter).
    Every(usize),
    /// A new part starts at each of these pages (0-based).
    Before(Vec<usize>),
}

/// Pages `pages` (0-based, in this order) of `src` into a new file `out`.
pub fn extract(src: &Path, pages: &[usize], out: &Path, progress: &Progress) -> Result<Outcome, EditError> {
    extract_with(src, pages, out, &Options::default(), progress)
}

/// [`extract`] with options.
pub fn extract_with(src: &Path, pages: &[usize], out: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    extract_doc(Doc::open_with(src, opts.password())?, pages, out, opts, progress)
}

/// [`extract`] from a document opened already (it is closed before the
/// output replaces a file, so `out` may be the document itself).
pub fn extract_doc(doc: Doc, pages: &[usize], out: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    legacy(extract_doc_out(doc, pages, out, opts, &Output::default(), progress), out)
}

/// [`extract_doc`] writing a file as `output` says (encrypted, ...).
pub fn extract_doc_out(
    doc: Doc,
    pages: &[usize],
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<Outcome, ProcessError> {
    check_pages(&doc, pages)?;
    let plan: Vec<OutPage> = pages.iter().map(|&page| OutPage { doc: 0, page, rotate: None }).collect();
    run_out(vec![doc], plan, CatalogFrom::Minimal, Vec::new(), out, opts, output, progress)
}

/// `src` without pages `pages`.
pub fn delete(src: &Path, pages: &[usize], out: &Path, progress: &Progress) -> Result<Outcome, EditError> {
    delete_with(src, pages, out, &Options::default(), progress)
}

/// [`delete`] with options.
pub fn delete_with(src: &Path, pages: &[usize], out: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    delete_doc(Doc::open_with(src, opts.password())?, pages, out, opts, progress)
}

/// [`delete`] from a document opened already (see [`extract_doc`]).
pub fn delete_doc(doc: Doc, pages: &[usize], out: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    legacy(delete_doc_out(doc, pages, out, opts, &Output::default(), progress), out)
}

/// [`delete_doc`] writing a file as `output` says.
pub fn delete_doc_out(
    doc: Doc,
    pages: &[usize],
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<Outcome, ProcessError> {
    check_pages(&doc, pages)?;
    let gone: rustc_hash::FxHashSet<usize> = pages.iter().copied().collect();
    let plan: Vec<OutPage> =
        (0..doc.page_count()).filter(|p| !gone.contains(p)).map(|page| OutPage { doc: 0, page, rotate: None }).collect();
    if plan.is_empty() {
        return Err(EditError::AllPagesDeleted.into());
    }
    run_out(vec![doc], plan, CatalogFrom::Base(0), Vec::new(), out, opts, output, progress)
}

/// `src` with pages `pages` turned by `degrees` (a multiple of 90,
/// clockwise) on top of their own rotation.
pub fn rotate(src: &Path, pages: &[usize], degrees: i32, out: &Path, progress: &Progress) -> Result<Outcome, EditError> {
    rotate_with(src, pages, degrees, out, &Options::default(), progress)
}

/// [`rotate`] with options.
pub fn rotate_with(
    src: &Path,
    pages: &[usize],
    degrees: i32,
    out: &Path,
    opts: &Options,
    progress: &Progress,
) -> Result<Outcome, EditError> {
    rotate_doc(Doc::open_with(src, opts.password())?, pages, degrees, out, opts, progress)
}

/// [`rotate`] of a document opened already (see [`extract_doc`]).
pub fn rotate_doc(
    doc: Doc,
    pages: &[usize],
    degrees: i32,
    out: &Path,
    opts: &Options,
    progress: &Progress,
) -> Result<Outcome, EditError> {
    legacy(rotate_doc_out(doc, pages, degrees, out, opts, &Output::default(), progress), out)
}

/// [`rotate_doc`] writing a file as `output` says.
pub fn rotate_doc_out(
    doc: Doc,
    pages: &[usize],
    degrees: i32,
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<Outcome, ProcessError> {
    check_pages(&doc, pages)?;
    let turn: rustc_hash::FxHashSet<usize> = pages.iter().copied().collect();
    let plan: Vec<OutPage> = (0..doc.page_count())
        .map(|page| OutPage {
            doc: 0,
            page,
            rotate: turn.contains(&page).then(|| (doc.page_rotation(page).unwrap_or(0) + degrees).rem_euclid(360)),
        })
        .collect();
    run_out(vec![doc], plan, CatalogFrom::Full(0), Vec::new(), out, opts, output, progress)
}

/// `base` with pages `pages` of `from` inserted before page `at` of `base`
/// (0-based; `at` = page count of `base` appends them).
pub fn insert(base: &Path, at: usize, from: &Path, pages: &[usize], out: &Path, progress: &Progress) -> Result<Outcome, EditError> {
    insert_with(base, at, from, pages, out, &Options::default(), progress)
}

/// [`insert`] with options.
pub fn insert_with(
    base: &Path,
    at: usize,
    from: &Path,
    pages: &[usize],
    out: &Path,
    opts: &Options,
    progress: &Progress,
) -> Result<Outcome, EditError> {
    let a = Doc::open_with(base, opts.password())?;
    let b = if same_file(base, from) { None } else { Some(Doc::open_with(from, opts.password())?) };
    insert_docs(a, at, b, pages, out, opts, progress)
}

/// [`insert`] with the documents opened already; `from: None` takes the
/// pages from `base` itself (see [`extract_doc`]).
pub fn insert_docs(
    base: Doc,
    at: usize,
    from: Option<Doc>,
    pages: &[usize],
    out: &Path,
    opts: &Options,
    progress: &Progress,
) -> Result<Outcome, EditError> {
    legacy(insert_docs_out(base, at, from, pages, out, opts, &Output::default(), progress), out)
}

/// [`insert_docs`] writing a file as `output` says.
#[allow(clippy::too_many_arguments)]
pub fn insert_docs_out(
    base: Doc,
    at: usize,
    from: Option<Doc>,
    pages: &[usize],
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<Outcome, ProcessError> {
    let n = base.page_count();
    let mut docs = vec![base];
    let other = match from {
        Some(b) => {
            docs.push(b);
            1
        }
        None => 0,
    };
    check_pages(&docs[other], pages)?;
    if at > n {
        return Err(EditError::PageOutOfRange { page: at, count: n }.into());
    }
    let mut plan: Vec<OutPage> = (0..at).map(|page| OutPage { doc: 0, page, rotate: None }).collect();
    plan.extend(pages.iter().map(|&page| OutPage { doc: other, page, rotate: None }));
    plan.extend((at..n).map(|page| OutPage { doc: 0, page, rotate: None }));
    run_out(docs, plan, CatalogFrom::Base(0), Vec::new(), out, opts, output, progress)
}

/// All pages of `srcs`, one document after the other. A file given more
/// than once is read once (its objects are shared by all its copies).
pub fn merge(srcs: &[PathBuf], out: &Path, progress: &Progress) -> Result<Outcome, EditError> {
    merge_with(srcs, out, &Options::default(), progress)
}

/// [`merge`] with options. The new document has the first file's catalog
/// (viewer settings, output intents, metadata), an outline with one item
/// per file holding that file's own outline, every file's form fields
/// (renamed where names collide), named destinations, attached files and
/// layers.
pub fn merge_with(srcs: &[PathBuf], out: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    if srcs.is_empty() {
        return Err(EditError::NoPages);
    }
    let mut opened: Vec<Doc> = Vec::new();
    for s in srcs {
        if !opened.iter().any(|d| same_file(d.path(), s)) {
            opened.push(Doc::open_with(s, opts.password())?);
        }
    }
    merge_docs(opened, srcs, out, opts, progress)
}

/// [`merge_with`] with the files opened already: `docs` holds each of
/// `srcs` (a file given more than once once); a file of `srcs` that is not
/// among them is opened.
pub fn merge_docs(opened: Vec<Doc>, srcs: &[PathBuf], out: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    legacy(merge_docs_out(opened, srcs, out, opts, &Output::default(), progress), out)
}

/// [`merge_docs`] writing a file as `output` says ([`OutputSecurity::Keep`]
/// keeps the encryption of the first encrypted file).
pub fn merge_docs_out(
    mut opened: Vec<Doc>,
    srcs: &[PathBuf],
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<Outcome, ProcessError> {
    if srcs.is_empty() {
        return Err(EditError::NoPages.into());
    }
    let mut index = Vec::with_capacity(srcs.len());
    for s in srcs {
        match opened.iter().position(|d| same_file(d.path(), s)) {
            Some(i) => index.push(i),
            None => {
                opened.push(Doc::open_with(s, opts.password())?);
                index.push(opened.len() - 1);
            }
        }
    }
    let mut plan: Vec<OutPage> = Vec::new();
    let mut segments = Vec::new();
    for &d in &index {
        let n = opened[d].page_count();
        segments.push(writer::Segment { doc: d, start: plan.len(), len: n, title: doc_title(&opened[d]) });
        plan.extend((0..n).map(|page| OutPage { doc: d, page, rotate: None }));
    }
    run_out(opened, plan, CatalogFrom::Minimal, segments, out, opts, output, progress)
}

/// The title of a merged file's outline item: its /Title, else its name.
fn doc_title(d: &Doc) -> Vec<u8> {
    if let Some(t) = d.pdf().metadata().title.as_ref().filter(|t| !t.iter().all(|c| c.is_ascii_whitespace())) {
        return t.to_vec();
    }
    let stem = d.path().file_stem().map_or_else(|| "document".to_owned(), |s| s.to_string_lossy().into_owned());
    if stem.is_ascii() {
        return stem.into_bytes();
    }
    let mut b = vec![0xFE, 0xFF];
    for u in stem.encode_utf16() {
        b.extend_from_slice(&u.to_be_bytes());
    }
    b
}

/// Name of the part with pages `first..=last` (1-based) of a document named
/// `stem`.
pub fn part_name(stem: &str, first: usize, last: usize) -> String {
    if first == last {
        format!("{stem} (page {first}).pdf")
    } else {
        format!("{stem} (pages {first}-{last}).pdf")
    }
}

/// The parts of a document of `count` pages split `how`: their first pages
/// and ends (0-based, exclusive).
fn split_ranges(count: usize, how: &Split) -> Vec<(usize, usize)> {
    let mut starts: Vec<usize> = match how {
        Split::Every(k) => (0..count).step_by((*k).max(1)).collect(),
        Split::Before(at) => std::iter::once(0).chain(at.iter().copied().filter(|&p| p < count)).collect(),
    };
    starts.sort_unstable();
    starts.dedup();
    starts.iter().enumerate().map(|(i, &s)| (s, starts.get(i + 1).copied().unwrap_or(count))).collect()
}

/// The files [`split`] writes for `src` (of `count` pages) into `dir`, so
/// that the caller can ask before replacing any that exist.
pub fn split_targets(src: &Path, count: usize, how: &Split, dir: &Path) -> Vec<PathBuf> {
    let stem = src.file_stem().map_or_else(|| "document".to_owned(), |s| s.to_string_lossy().into_owned());
    split_ranges(count, how).into_iter().map(|(s, e)| dir.join(part_name(&stem, s + 1, e))).collect()
}

/// `src` split into parts, written into folder `dir` (named by
/// [`part_name`]). Parts that exist already are not replaced:
/// [`EditError::Exists`] (see [`split_with`]).
pub fn split(src: &Path, how: &Split, dir: &Path, progress: &Progress) -> Result<Outcome, EditError> {
    split_with(src, how, dir, &Options::default(), progress)
}

/// [`split`] with options ([`Options::replace`] replaces existing parts).
pub fn split_with(src: &Path, how: &Split, dir: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    split_doc(Doc::open_with(src, opts.password())?, how, dir, opts, progress)
}

/// [`split`] of a document opened already.
pub fn split_doc(doc: Doc, how: &Split, dir: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    legacy(split_doc_out(doc, how, dir, opts, &Output::default(), progress), dir)
}

/// [`split_doc`] writing files as `output` says (each part encrypted on
/// its own, with a file identifier of its own).
pub fn split_doc_out(doc: Doc, how: &Split, dir: &Path, opts: &Options, output: &Output, progress: &Progress) -> Result<Outcome, ProcessError> {
    let n = doc.page_count();
    if let Split::Before(at) = how {
        check_pages(&doc, at)?;
    }
    check_permissions(&[&doc])?;
    let targets = split_targets(doc.path(), n, how, dir);
    if let Some(t) = targets.iter().find(|t| same_file(doc.path(), t)) {
        return Err(EditError::SameAsInput(t.clone()).into());
    }
    if !opts.replace {
        let existing: Vec<PathBuf> = targets.iter().filter(|t| t.exists()).cloned().collect();
        if !existing.is_empty() {
            return Err(EditError::Exists(existing).into());
        }
    }
    progress.set_total(n);
    let layout = writer::Layout { classic: opts.classic, segments: Vec::new() };
    let mut all = Outcome { files: Vec::new(), pages: 0, bytes: 0, decrypted: doc.is_encrypted(), signatures_removed: false };
    for ((s, e), out) in split_ranges(n, how).into_iter().zip(targets) {
        let plan: Vec<OutPage> = (s..e).map(|page| OutPage { doc: 0, page, rotate: None }).collect();
        let enc = encrypt::encryptor(&output.security, &[&doc], opts).map_err(ProcessError::Encryption)?;
        all.decrypted &= enc.is_none();
        let post = Post { enc, output, classic: opts.classic, sink: None };
        let (tmp, w) = write_tmp_out(&[&doc], &plan, CatalogFrom::Minimal, layout.clone(), &out, progress, &post)?;
        commit(&tmp, &out, false)?;
        all.files.push(out);
        all.pages += plan.len();
        all.bytes += w.bytes;
        all.signatures_removed |= w.signatures_removed;
    }
    Ok(all)
}

fn check_pages(doc: &Doc, pages: &[usize]) -> Result<(), EditError> {
    if pages.is_empty() {
        return Err(EditError::NoPages);
    }
    let count = doc.page_count();
    match pages.iter().find(|&&p| p >= count) {
        Some(&page) => Err(EditError::PageOutOfRange { page, count }),
        None => Ok(()),
    }
}

/// Every document may have its pages changed.
fn check_permissions(docs: &[&Doc]) -> Result<(), EditError> {
    match docs.iter().find(|d| d.is_restricted()) {
        Some(d) => Err(EditError::Restricted(d.path().to_path_buf())),
        None => Ok(()),
    }
}

/// Whether two paths name the same file (both must exist to be equal by
/// identity; otherwise compared as written).
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

fn check_plan(docs: &[&Doc], pages: &[OutPage]) -> Result<(), EditError> {
    if pages.is_empty() {
        return Err(EditError::NoPages);
    }
    for p in pages {
        let count = docs.get(p.doc).map_or(0, |d| d.page_count());
        if p.page >= count {
            return Err(EditError::PageOutOfRange { page: p.page, count });
        }
    }
    let mut used: Vec<&Doc> = pages.iter().map(|p| docs[p.doc]).collect();
    used.dedup_by(|a, b| std::ptr::eq(*a, *b));
    check_permissions(&used)
}

/// Write `pages` of `docs` into `out` (through a temporary file next to it).
/// `out` must not be one of `docs` ([`EditError::SameAsInput`]: they are
/// still open); the tools themselves can replace an input.
pub fn write(docs: &[&Doc], pages: &[OutPage], catalog: CatalogFrom, out: &Path, progress: &Progress) -> Result<Outcome, EditError> {
    check_plan(docs, pages)?;
    if let Some(d) = docs.iter().find(|d| same_file(d.path(), out)) {
        return Err(EditError::SameAsInput(d.path().to_path_buf()));
    }
    let (tmp, w) = write_tmp(docs, pages, catalog, writer::Layout::default(), out, progress)?;
    commit(&tmp, out, false)?;
    Ok(outcome(docs, pages, out, &w))
}

/// Write the plan, close the documents, then replace `out`.
#[allow(dead_code)]
fn run(
    docs: Vec<Doc>,
    plan: Vec<OutPage>,
    catalog: CatalogFrom,
    segments: Vec<writer::Segment>,
    out: &Path,
    opts: &Options,
    progress: &Progress,
) -> Result<Outcome, EditError> {
    legacy(run_out(docs, plan, catalog, segments, out, opts, &Output::default(), progress), out)
}

/// [`run`] writing the file as `output` says.
#[allow(clippy::too_many_arguments)]
fn run_out(
    docs: Vec<Doc>,
    plan: Vec<OutPage>,
    catalog: CatalogFrom,
    segments: Vec<writer::Segment>,
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<Outcome, ProcessError> {
    run_out_with(docs, plan, catalog, segments, out, opts, output, progress, None)
}

/// [`run_out`], the optimization report (if `output` optimizes) into `sink`.
#[allow(clippy::too_many_arguments)]
fn run_out_with(
    docs: Vec<Doc>,
    plan: Vec<OutPage>,
    catalog: CatalogFrom,
    segments: Vec<writer::Segment>,
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
    sink: Option<&Mutex<Option<OptimizeReport>>>,
) -> Result<Outcome, ProcessError> {
    let refs: Vec<&Doc> = docs.iter().collect();
    check_plan(&refs, &plan)?;
    progress.set_total(plan.len());
    let in_place = refs.iter().any(|d| same_file(d.path(), out));
    let layout = writer::Layout { classic: opts.classic, segments };
    // The documents with pages in the new file, in the order of their
    // first page (whose encryption `Keep` keeps).
    let mut base: Vec<&Doc> = Vec::new();
    for p in &plan {
        if !base.iter().any(|d| std::ptr::eq(*d, refs[p.doc])) {
            base.push(refs[p.doc]);
        }
    }
    let enc = encrypt::encryptor(&output.security, &base, opts).map_err(ProcessError::Encryption)?;
    let encrypted = enc.is_some();
    let (tmp, w) = write_tmp_out(&refs, &plan, catalog, layout, out, progress, &Post { enc, output, classic: opts.classic, sink })?;
    let mut o = outcome(&refs, &plan, out, &w);
    o.decrypted &= !encrypted;
    // The inputs are memory-mapped: closed before one of them is replaced.
    drop(refs);
    drop(docs);
    commit(&tmp, out, in_place)?;
    Ok(o)
}

fn outcome(docs: &[&Doc], pages: &[OutPage], out: &Path, w: &Written) -> Outcome {
    let mut used: Vec<usize> = pages.iter().map(|p| p.doc).collect();
    used.sort_unstable();
    used.dedup();
    Outcome {
        files: vec![out.to_path_buf()],
        pages: pages.len(),
        bytes: w.bytes,
        decrypted: used.iter().any(|&d| docs[d].is_encrypted()),
        signatures_removed: w.signatures_removed,
    }
}

struct Written {
    bytes: u64,
    signatures_removed: bool,
}

/// A temporary file next to `out` that no other run uses.
fn temp_file(out: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = out.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    for _ in 0..100 {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = out.with_file_name(format!(".{name}.{}-{n}-{nanos:08x}.pdfrust-part", std::process::id()));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no free temporary file name"))
}

/// Write into a new temporary file next to `out`, flushed to disk.
fn write_tmp(
    docs: &[&Doc],
    pages: &[OutPage],
    catalog: CatalogFrom,
    layout: writer::Layout,
    out: &Path,
    progress: &Progress,
) -> Result<(PathBuf, Written), EditError> {
    write_tmp_out(docs, pages, catalog, layout, out, progress, &Post { enc: None, output: &Output::default(), classic: false, sink: None })
}

/// What is done to the new file as it is written.
struct Post<'o> {
    enc: Option<std::sync::Arc<encrypt::Encryptor>>,
    output: &'o Output,
    /// [`Options::classic`].
    classic: bool,
    sink: Option<&'o Mutex<Option<OptimizeReport>>>,
}

/// [`write_tmp`], encrypted (and processed) as `post` says.
fn write_tmp_out(
    docs: &[&Doc],
    pages: &[OutPage],
    catalog: CatalogFrom,
    layout: writer::Layout,
    out: &Path,
    progress: &Progress,
    post: &Post<'_>,
) -> Result<(PathBuf, Written), EditError> {
    let werr = |error: std::io::Error| EditError::Write { path: out.to_path_buf(), error };
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(werr)?;
    }
    let (tmp, file) = temp_file(out).map_err(werr)?;
    let result = catch_unwind(AssertUnwindSafe(|| {
        if post.output.optimize.is_some() || post.output.linearize {
            // Written into memory, then processed as a whole (optimize.rs,
            // linearize.rs), encrypted at the end.
            let w = writer::Writer::new(Vec::with_capacity(1 << 20), docs, layout).write(pages, catalog, |_| progress.step())?;
            let (data, report) =
                optimize::finish(w.out, post.output, post.enc.clone(), post.classic).map_err(std::io::Error::other)?;
            if let (Some(sink), Some(r)) = (post.sink, report) {
                if let Ok(mut s) = sink.lock() {
                    *s = Some(r);
                }
            }
            let mut file = file;
            std::io::Write::write_all(&mut file, &data)?;
            file.sync_all()?;
            return Ok::<_, std::io::Error>(Written { bytes: data.len() as u64, signatures_removed: w.signatures_removed });
        }
        let w = writer::Writer::new(BufWriter::with_capacity(1 << 20, file), docs, layout)
            .encrypt_with(post.enc.clone())
            .write(pages, catalog, |_| progress.step())?;
        let file = w.out.into_inner().map_err(|e| e.into_error())?;
        // On disk before it replaces anything.
        file.sync_all()?;
        Ok::<_, std::io::Error>(Written { bytes: w.bytes, signatures_removed: w.signatures_removed })
    }));
    match result {
        Ok(Ok(w)) => Ok((tmp, w)),
        Ok(Err(e)) => {
            let _ = std::fs::remove_file(&tmp);
            Err(if e.kind() == std::io::ErrorKind::Interrupted { EditError::Cancelled } else { werr(e) })
        }
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            Err(EditError::Unreadable(docs[pages[0].doc].path().to_path_buf()))
        }
    }
}

/// Replace `out` with the finished temporary file `tmp`.
fn commit(tmp: &Path, out: &Path, in_place: bool) -> Result<(), EditError> {
    match std::fs::rename(tmp, out) {
        Ok(()) => {
            #[cfg(unix)]
            if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
                let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
            }
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(tmp);
            // Windows: ERROR_ACCESS_DENIED (5), ERROR_SHARING_VIOLATION (32),
            // ERROR_LOCK_VIOLATION (33), ERROR_USER_MAPPED_FILE (1224).
            let busy = matches!(e.raw_os_error(), Some(5 | 32 | 33 | 1224)) || e.kind() == std::io::ErrorKind::PermissionDenied;
            if busy && (in_place || out.exists()) {
                Err(EditError::InUse(out.to_path_buf()))
            } else {
                Err(EditError::Write { path: out.to_path_buf(), error: e })
            }
        }
    }
}

// ---------------------------------------------------------------- output

/// What the new file of a tool is like, beyond [`Options`]: its
/// encryption. The default is what the tools without `_out` write.
#[derive(Debug, Clone, Default)]
pub struct Output {
    pub security: OutputSecurity,
    /// Make the file smaller ([`optimize`]).
    pub optimize: Option<OptimizeOptions>,
    /// Write it linearized for Fast Web View ([`linearize`]; classic
    /// cross-reference tables, no object streams).
    pub linearize: bool,
}

/// Why a tool that writes as [`Output`] says failed.
#[derive(Debug)]
pub enum ProcessError {
    Edit(EditError),
    Encryption(EncryptError),
}

impl fmt::Display for ProcessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProcessError::Edit(e) => e.fmt(f),
            ProcessError::Encryption(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for ProcessError {}

impl From<EditError> for ProcessError {
    fn from(e: EditError) -> Self {
        ProcessError::Edit(e)
    }
}

/// The result of a tool run with the default [`Output`] (which fails only
/// with an [`EditError`]).
fn legacy<T>(r: Result<T, ProcessError>, out: &Path) -> Result<T, EditError> {
    r.map_err(|e| match e {
        ProcessError::Edit(e) => e,
        other => EditError::Write { path: out.to_path_buf(), error: std::io::Error::other(other.to_string()) },
    })
}

/// Every page of `doc`, its whole catalog, written as `output` says (what
/// [`protect`], [`unprotect`] and the whole-document tools write).
pub(crate) fn rewrite_doc(doc: Doc, out: &Path, opts: &Options, output: &Output, progress: &Progress) -> Result<Outcome, ProcessError> {
    rewrite_doc_with(doc, out, opts, output, progress, None)
}

/// [`rewrite_doc`], the optimization report into `sink`.
pub(crate) fn rewrite_doc_with(
    doc: Doc,
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
    sink: Option<&Mutex<Option<OptimizeReport>>>,
) -> Result<Outcome, ProcessError> {
    let plan: Vec<OutPage> = (0..doc.page_count()).map(|page| OutPage { doc: 0, page, rotate: None }).collect();
    run_out_with(vec![doc], plan, CatalogFrom::Full(0), Vec::new(), out, opts, output, progress, sink)
}

#[cfg(test)]
fn pdf_date(d: &hayro_syntax::object::DateTime) -> String {
    let zone = if d.utc_offset_hour == 0 && d.utc_offset_minute == 0 {
        "Z".to_owned()
    } else {
        let sign = if d.utc_offset_hour < 0 { '-' } else { '+' };
        format!("{sign}{:02}'{:02}'", d.utc_offset_hour.unsigned_abs(), d.utc_offset_minute)
    };
    format!("D:{:04}{:02}{:02}{:02}{:02}{:02}{zone}", d.year, d.month, d.day, d.hour, d.minute, d.second)
}

/// The current time (UTC): year, month, day, hour, minute, second.
fn now_parts() -> (i64, i64, i64, i64, i64, i64) {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day, rem / 3600, rem % 3600 / 60, rem % 60)
}

/// The current time (UTC) as a PDF date.
pub(crate) fn now_date() -> String {
    let (y, mo, d, h, mi, s) = now_parts();
    format!("D:{y:04}{mo:02}{d:02}{h:02}{mi:02}{s:02}Z")
}

/// The current time (UTC) as an XMP (ISO 8601) date: the same instant as
/// [`now_date`].
pub(crate) fn now_iso() -> String {
    let (y, mo, d, h, mi, s) = now_parts();
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_pdf_dates() {
        let d = now_date();
        assert_eq!(d.len(), 17, "{d}");
        assert!(d.starts_with("D:20") && d.ends_with('Z'));
        assert_eq!(now_iso().len(), 20);
        let dt = hayro_syntax::object::DateTime {
            year: 2024,
            month: 2,
            day: 29,
            hour: 13,
            minute: 5,
            second: 9,
            utc_offset_hour: -5,
            utc_offset_minute: 30,
        };
        assert_eq!(pdf_date(&dt), "D:20240229130509-05'30'");
    }

    #[test]
    fn parts_are_named_by_their_pages() {
        assert_eq!(part_name("Report", 1, 5), "Report (pages 1-5).pdf");
        assert_eq!(part_name("Report", 6, 6), "Report (page 6).pdf");
        let t = split_targets(Path::new("C:/x/Report.pdf"), 7, &Split::Every(3), Path::new("D:/out"));
        assert_eq!(t.len(), 3);
        assert_eq!(t[2].file_name().unwrap(), "Report (page 7).pdf");
        assert_eq!(split_ranges(7, &Split::Before(vec![4, 2, 4])), vec![(0, 2), (2, 4), (4, 7)]);
    }
}
