//! The background side of File → Compare documents… (`compare_ui.rs` is
//! the interface): opening the two documents (a file, an open tab, the
//! saved version of a tab with unsaved changes, an earlier revision of a
//! file saved incrementally), feeding them to `pdfrust_scene::compare`,
//! rendering the pages the compare view shows, and writing an annotated
//! copy of the new document.
//!
//! The compare view shows the pages as CPU renderings (hayro, as the
//! thumbnails): the GPU engine shows one document per window.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use pdfrust_core::kurbo::{Point, Rect};
use pdfrust_core::PageSource;
use pdfrust_scene::compare::{
    AttachmentInput, ChangeKind, CommentInput, CompareOptions, CompareResult, CompareSource, DocMeta, PageInput, Raster,
};
use pdfrust_scene::Document;

/// A file is read whole to list its revisions only up to this size.
pub const MAX_REVISION_SCAN: u64 = 512 << 20;
/// Revisions listed at most.
const MAX_REVISIONS: usize = 64;
/// Longer side of a page image the view asks for, pixels at most.
pub const MAX_IMAGE_SIDE: u32 = 2400;

/// Where one side of the comparison comes from.
#[derive(Clone)]
pub enum Side {
    /// A document already open (the shown tab, its edited state).
    Open { name: String, doc: Arc<Document>, path: Option<PathBuf> },
    /// A file, opened for the comparison.
    File(PathBuf),
    /// The first `len` bytes of `path`: the file as an earlier save left it.
    Revision { path: PathBuf, len: usize, number: usize },
}

/// A file's incremental saves: the lengths of the file after each earlier
/// save (each ends with `%%EOF` and its line end), oldest first. The last
/// `%%EOF`, the whole file, is not listed.
pub fn revisions(bytes: &[u8]) -> Vec<usize> {
    const EOF: &[u8] = b"%%EOF";
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(k) = bytes[i..].windows(EOF.len()).position(|w| w == EOF) {
        let mut end = i + k + EOF.len();
        // Its line end.
        if bytes.get(end) == Some(&b'\r') {
            end += 1;
        }
        if bytes.get(end) == Some(&b'\n') {
            end += 1;
        }
        out.push(end);
        i = i + k + EOF.len();
        if out.len() > MAX_REVISIONS + 1 {
            out.remove(0);
        }
    }
    // The last one is the file itself (white space after it does not count).
    if let Some(&last) = out.last() {
        if bytes[last..].iter().all(|b| b.is_ascii_whitespace() || *b == 0) {
            out.pop();
        }
    }
    out.retain(|&e| e > 64);
    out
}

/// The revisions of `path` (see [`revisions`]); empty for a file too large
/// to scan or that cannot be read.
pub fn file_revisions(path: &Path) -> Vec<usize> {
    match std::fs::metadata(path) {
        Ok(m) if m.len() <= MAX_REVISION_SCAN => std::fs::read(path).map(|b| revisions(&b)).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// A document's pages for the comparison.
pub struct DocSource(pub Arc<Document>);

fn rotation_of(doc: &Document, index: usize) -> u16 {
    use hayro::hayro_syntax::page::Rotation;
    doc.raw_pdf().pages().get(index).map_or(0, |p| match p.rotation() {
        Rotation::None => 0,
        Rotation::Horizontal => 90,
        Rotation::Flipped => 180,
        Rotation::FlippedHorizontal => 270,
    })
}

/// Page `index` of `doc` rendered on the CPU at `scale` pixels per point:
/// (width, height, premultiplied RGBA on white).
pub fn render_rgba(doc: &Document, index: usize, scale: f32) -> Option<(usize, usize, Vec<u8>)> {
    let pdf = doc.raw_pdf();
    let pages = pdf.pages();
    let p = pages.get(index)?;
    if !(scale.is_finite() && scale > 0.0) {
        return None;
    }
    let cache = hayro::RenderCache::new();
    // A malformed page must not take the thread down.
    let pix = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        hayro::render(
            p,
            &cache,
            &hayro::hayro_interpret::InterpreterSettings::default(),
            &hayro::RenderSettings::default(),
            &hayro::PixmapSettings { x_scale: scale, y_scale: scale, bg_color: hayro::vello_cpu::color::palette::css::WHITE },
        )
    }))
    .ok()?;
    let (w, h) = (pix.width() as usize, pix.height() as usize);
    (w > 0 && h > 0).then(|| (w, h, pix.data_as_u8_slice().to_vec()))
}

/// RGBA to grey (one byte per pixel).
pub fn to_gray(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4).map(|px| ((px[0] as u32 * 299 + px[1] as u32 * 587 + px[2] as u32 * 114) / 1000) as u8).collect()
}

impl CompareSource for DocSource {
    fn page_count(&self) -> usize {
        self.0.page_count()
    }

    fn page(&self, index: usize) -> PageInput {
        let s = self.0.page_size(index);
        PageInput {
            text: self.0.page_text(index).unwrap_or_default(),
            size: (s.width, s.height),
            rotation: rotation_of(&self.0, index),
            label: self.0.page_label(index),
        }
    }

    fn render(&self, index: usize, scale: f32) -> Option<Raster> {
        let (w, h, rgba) = render_rgba(&self.0, index, scale)?;
        Some(Raster { width: w, height: h, gray: to_gray(&rgba) })
    }
}

/// The document-level lists of `doc`: information entries, outline,
/// attachments, and (through an editing session) comments and form values.
pub fn doc_meta(doc: &Arc<Document>, password: Option<&str>) -> DocMeta {
    fn walk(nodes: &[pdfrust_scene::OutlineNode], depth: usize, out: &mut Vec<String>) {
        for n in nodes {
            if out.len() >= 100_000 {
                return;
            }
            out.push(format!("{}{}", "  ".repeat(depth.min(32)), n.title));
            walk(&n.children, depth + 1, out);
        }
    }
    let info = doc.document_info();
    let mut outline = Vec::new();
    walk(&doc.outline_nodes(), 0, &mut outline);
    let mut meta = DocMeta {
        info: info.info.iter().map(|e| (e.key.clone(), e.value.to_string())).collect(),
        outline,
        attachments: doc.attachments().into_iter().map(|a| AttachmentInput { name: a.name, size: a.size, checksum: a.checksum }).collect(),
        ..Default::default()
    };
    let session = match password {
        Some(pw) => pdfrust_annot::EditSession::new_with_password(doc.clone(), pw.as_bytes()),
        None => pdfrust_annot::EditSession::new(doc.clone()),
    };
    if let Ok(mut s) = session {
        let add = |c: &pdfrust_annot::Comment, meta: &mut DocMeta| {
            meta.comments.push(CommentInput { page: c.page, kind: c.subtype_name.clone(), author: c.author.clone(), text: c.contents.clone() });
        };
        fn replies(c: &pdfrust_annot::Comment, f: &mut dyn FnMut(&pdfrust_annot::Comment), depth: usize) {
            if depth > 32 {
                return;
            }
            for r in &c.replies {
                f(r);
                replies(r, f, depth + 1);
            }
        }
        for c in s.all_comments().iter().take(50_000) {
            add(c, &mut meta);
            let mut list = Vec::new();
            replies(c, &mut |r| list.push(r.clone()), 0);
            for r in &list {
                add(r, &mut meta);
            }
        }
        meta.fields = s.forms().fields.iter().take(50_000).map(|f| (f.name.clone(), f.value.clone())).collect();
    }
    meta
}

/// A side opened: the document, its name, its page labels.
pub struct Opened {
    pub doc: Arc<Document>,
    pub name: String,
    pub labels: Vec<String>,
    /// The file to write an annotated copy from (`None`: the side is not a
    /// saved file as it is, e.g. unsaved changes or an earlier revision).
    pub path: Option<PathBuf>,
}

/// Why a side could not be opened.
#[derive(Debug, Clone, PartialEq)]
pub enum OpenError {
    /// It needs a password (open it in a tab first).
    Password(String),
    Failed(String, String),
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

pub fn open_side(side: &Side) -> Result<Opened, OpenError> {
    let labels = |d: &Document| (0..d.page_count()).map(|i| d.page_label(i)).collect::<Vec<_>>();
    let fail = |name: String, e: pdfrust_core::SourceError| match e {
        pdfrust_core::SourceError::PasswordRequired => OpenError::Password(name),
        e => OpenError::Failed(name, e.to_string()),
    };
    match side {
        Side::Open { name, doc, path } => Ok(Opened { labels: labels(doc), doc: doc.clone(), name: name.clone(), path: path.clone() }),
        Side::File(p) => {
            let doc = Document::open(p).map_err(|e| fail(file_name(p), e))?;
            Ok(Opened { labels: labels(&doc), doc, name: file_name(p), path: Some(p.clone()) })
        }
        Side::Revision { path, len, number } => {
            let name = format!("{} #{number}", file_name(path));
            let mut bytes = std::fs::read(path).map_err(|e| OpenError::Failed(name.clone(), e.to_string()))?;
            if *len > bytes.len() {
                return Err(OpenError::Failed(name, "the file is shorter than the revision".into()));
            }
            bytes.truncate(*len);
            let doc = Document::from_bytes(Arc::new(bytes)).map_err(|e| fail(name.clone(), e))?;
            Ok(Opened { labels: labels(&doc), doc, name, path: None })
        }
    }
}

/// A finished comparison.
pub struct Outcome {
    pub result: CompareResult,
    pub old: Opened,
    pub new: Opened,
}

/// Open both sides and compare them. `progress` gets 0..1; `cancel` stops.
pub fn run_compare(old: &Side, new: &Side, opts: &CompareOptions, cancel: &AtomicBool, progress: &mut dyn FnMut(f32)) -> Result<Outcome, OpenError> {
    let a = open_side(old)?;
    let b = open_side(new)?;
    let (ma, mb) = (doc_meta(&a.doc, None), doc_meta(&b.doc, None));
    let (sa, sb) = (DocSource(a.doc.clone()), DocSource(b.doc.clone()));
    let result = pdfrust_scene::compare::compare(&sa, &sb, &ma, &mb, opts, cancel, progress);
    Ok(Outcome { result, old: a, new: b })
}

// ------------------------------------------------------ page images

/// One page image the view asks for: side (0 old, 1 new), page, width in
/// pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageKey {
    pub side: u8,
    pub page: usize,
    pub width: u32,
}

/// A page image made: its key, size, premultiplied RGBA.
pub type Image = (ImageKey, usize, usize, Vec<u8>);

/// Renders the page images of the compare view on a thread of its own,
/// newest request first (pages scrolled away before their turn are
/// dropped from its list). Ends when dropped.
pub struct Images {
    tx: Sender<Vec<ImageKey>>,
    pub rx: Receiver<Image>,
}

impl Images {
    pub fn spawn(docs: [Arc<Document>; 2], wake: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let (tx, jobs) = mpsc::channel::<Vec<ImageKey>>();
        let (out, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("pdfrust-compare-pages".into())
            .spawn(move || {
                let mut list: VecDeque<ImageKey> = VecDeque::new();
                loop {
                    let next = if list.is_empty() { jobs.recv().map_err(|_| true) } else { jobs.try_recv().map_err(|e| e == mpsc::TryRecvError::Disconnected) };
                    match next {
                        Ok(l) => {
                            list = l.into();
                            while let Ok(l) = jobs.try_recv() {
                                list = l.into();
                            }
                        }
                        Err(true) => return,
                        Err(false) => {}
                    }
                    let Some(k) = list.pop_front() else { continue };
                    let doc = &docs[(k.side as usize).min(1)];
                    if k.page >= doc.page_count() {
                        continue;
                    }
                    let size = doc.page_size(k.page);
                    let scale = (k.width.clamp(16, MAX_IMAGE_SIDE) as f64 / size.width.max(1.0)) as f32;
                    // Long pages are capped on their longer side.
                    let scale = scale.min(MAX_IMAGE_SIDE as f32 / size.height.max(1.0) as f32);
                    if let Some((w, h, rgba)) = render_rgba(doc, k.page, scale) {
                        if out.send((k, w, h, rgba)).is_err() {
                            return;
                        }
                        wake();
                    }
                }
            })
            .ok()?;
        Some(Self { tx, rx })
    }

    /// The images wanted now, most important first (replaces the last list).
    pub fn want(&self, keys: Vec<ImageKey>) {
        let _ = self.tx.send(keys);
    }
}

// ------------------------------------------------- annotated copy

/// The highlight colour of a kind of change (RGB 0..1).
pub fn kind_color(kind: ChangeKind) -> [f32; 3] {
    match kind {
        ChangeKind::Inserted | ChangeKind::PageInserted => [0.20, 0.70, 0.30],
        ChangeKind::Deleted | ChangeKind::PageDeleted => [0.90, 0.25, 0.25],
        ChangeKind::Replaced => [0.95, 0.65, 0.10],
        ChangeKind::Moved | ChangeKind::PageMoved => [0.25, 0.50, 0.95],
        ChangeKind::PageSize | ChangeKind::PageRotation | ChangeKind::Visual => [0.70, 0.35, 0.85],
    }
}

/// Write a copy of the file at `source` with every change of `result` as a
/// highlight (or, where the new page has no text for it, a note) carrying
/// `describe(change)` as its comment, to `target`. Returns how many
/// annotations were made.
pub fn export_annotated(
    source: &Path,
    password: Option<&str>,
    result: &CompareResult,
    describe: &dyn Fn(&pdfrust_scene::compare::Change) -> String,
    target: &Path,
) -> Result<usize, String> {
    let doc = match password {
        Some(pw) => Document::open_with_password(source, pw),
        None => Document::open(source),
    }
    .map_err(|e| e.to_string())?;
    let mut s = match password {
        Some(pw) => pdfrust_annot::EditSession::new_with_password(doc.clone(), pw.as_bytes()),
        None => pdfrust_annot::EditSession::new(doc.clone()),
    }?;
    let mut made = 0usize;
    for c in &result.changes {
        let Some(page) = c.new_page else { continue };
        if page >= s.page_count() {
            continue;
        }
        let text = describe(c);
        let color = kind_color(c.kind);
        let rects: Vec<Rect> = if !c.new_detail.is_empty() { c.new_detail.clone() } else { c.new_rects.clone() };
        let full_page = matches!(c.kind, ChangeKind::PageInserted);
        let id = if !rects.is_empty() && !full_page && c.kind != ChangeKind::Visual {
            s.add_markup_with_opacity(page, pdfrust_annot::Markup::Highlight, &rects, color, 0.45)?
        } else {
            // A note at the top left of the place (or of the page).
            let at = rects.first().map_or(Point::new(24.0, 24.0), |r| Point::new(r.x0, r.y0));
            s.add_note(page, at, &text, color)?
        };
        if !text.is_empty() {
            // (A note has its text already; a highlight gets it as comment.)
            let _ = s.set_comment(page, id, &text);
        }
        made += 1;
    }
    let mut bytes = doc.pdf().data().as_ref().to_vec();
    bytes.extend_from_slice(&s.update_bytes());
    let tmp = target.with_extension("pdfrust-tmp");
    std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })?;
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revisions_of_an_incrementally_saved_file() {
        let mut f = b"%PDF-1.7\n".to_vec();
        f.extend(std::iter::repeat_n(b'x', 100));
        f.extend_from_slice(b"\n%%EOF\n");
        let first = f.len();
        f.extend(std::iter::repeat_n(b'y', 50));
        f.extend_from_slice(b"\n%%EOF\r\n");
        let second = f.len();
        f.extend(std::iter::repeat_n(b'z', 50));
        f.extend_from_slice(b"\n%%EOF\n\n");
        assert_eq!(revisions(&f), vec![first, second]);
        // A file saved once has no earlier revision.
        let mut g = b"%PDF-1.7\n".to_vec();
        g.extend(std::iter::repeat_n(b'x', 100));
        g.extend_from_slice(b"%%EOF");
        assert!(revisions(&g).is_empty());
        assert!(revisions(b"").is_empty());
    }

    /// A one-page document with `text` in Helvetica.
    pub(crate) fn doc_with(text: &str) -> Arc<Document> {
        use pdfrust_scene::testpdf::{Builder, V};
        let mut b = Builder::new();
        b.add(1, V::dict(&[("Type", V::name("Catalog")), ("Pages", V::Ref(2))]));
        b.add(2, V::dict(&[("Type", V::name("Pages")), ("Kids", V::Arr(vec![V::Ref(3)])), ("Count", V::Int(1))]));
        b.add(5, V::dict(&[("Type", V::name("Font")), ("Subtype", V::name("Type1")), ("BaseFont", V::name("Helvetica"))]));
        b.add(
            3,
            V::dict(&[
                ("Type", V::name("Page")),
                ("Parent", V::Ref(2)),
                ("MediaBox", V::rect([0.0, 0.0, 400.0, 600.0])),
                ("Contents", V::Ref(4)),
                ("Resources", V::dict(&[("Font", V::dict(&[("F1", V::Ref(5))]))])),
            ]),
        );
        let content = format!("BT /F1 14 Tf 40 530 Td ({text}) Tj ET");
        b.stream(4, &[], content.as_bytes());
        Document::from_bytes(Arc::new(b.finish(1))).unwrap()
    }

    #[test]
    fn comparing_two_generated_documents() {
        let a = doc_with("Hello world from Zagreb");
        let b = doc_with("Hello world from Split");
        let cancel = AtomicBool::new(false);
        let opts = CompareOptions { visual: true, ..Default::default() };
        let out = run_compare(
            &Side::Open { name: "a".into(), doc: a, path: None },
            &Side::Open { name: "b".into(), doc: b, path: None },
            &opts,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        let r = &out.result;
        assert!(r.changes.iter().any(|c| c.kind == ChangeKind::Replaced && c.old_text == "Zagreb" && c.new_text == "Split"), "{:?}", r.changes);
        // The changed word's pixels are text: no separate graphics change.
        assert!(!r.changes.iter().any(|c| c.kind == ChangeKind::Visual), "{:?}", r.changes);
    }
}
