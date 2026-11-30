//! Organizing pages: one operation, [`organize`], builds a document from an
//! ordered list of pages of one or several open documents ([`PageRef`]: a
//! page, a turn on top of its own rotation, boxes to set). Reordering
//! (drag and drop), duplicating, reversing, deleting, rotating, inserting
//! from other documents and moving pages are all that call with another
//! list; everything at the catalog level is carried over as for the other
//! tools (outlines pruned, inserted documents' outlines each under an item
//! of their own, form fields, with the copies of a duplicated page's field
//! widgets as widgets of one field, page labels, named destinations; the
//! structure tree when the pages are the document's own, in order).
//!
//! Also here: replacing pages (the content of other pages in pages that
//! keep their bookmarks, links into them and form fields), interleaving two
//! documents (scanned fronts and backs), and splitting a document by its
//! top-level bookmarks, by size, every N pages, by page ranges, at blank
//! separator pages, and into odd and even pages.

use std::io::BufWriter;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use hayro_syntax::content::UntypedIter;
use hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, ObjectIdentifier};
use rustc_hash::FxHashSet;

use crate::writer::extras::{Extras, Obj};
use crate::writer::{CatalogFrom, Layout, OutPage, Writer};
use crate::{
    check_pages, check_plan, commit, outcome, part_name, same_file, temp_file, Doc, EditError, Options, Outcome, Output, ProcessError,
    Progress, Split, Written,
};

/// One page of an organized document.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PageRef {
    /// Index into the documents given to [`organize`].
    pub doc: usize,
    /// 0-based page of that document.
    pub page: usize,
    /// Turned by this many degrees clockwise on top of the page's own
    /// rotation (a multiple of 90; 0 keeps it).
    pub rotate: i32,
    /// Page boxes set on this page.
    pub boxes: BoxOverrides,
    /// The page keeps its identity (bookmarks, links and destinations into
    /// it, annotations, form fields, label, structure) but shows the
    /// contents, resources and boxes of this page (document index, 0-based
    /// page) instead, as [`replace_pages`] does; `rotate` then turns on top
    /// of that page's own rotation.
    pub content_from: Option<(usize, usize)>,
    /// A page made here instead of a document's page: blank, or showing an
    /// image (no temporary one-page document needed). `doc` must still name
    /// one of the documents (its catalog and encryption are what the new
    /// page is written with); `page`, `content_from` and `boxes` are
    /// ignored, `rotate` turns it.
    pub new_page: Option<NewPage>,
}

/// A page [`organize`] makes (see [`PageRef::new_page`]).
#[derive(Debug, Clone, PartialEq)]
pub enum NewPage {
    /// A blank page of this size (points, width and height).
    Blank { size: (f64, f64) },
    /// A page showing the image file `path` (JPEG, PNG), as
    /// [`crate::create_from_images`] makes it.
    Image { path: PathBuf, fit: crate::ImageFit },
}

impl PageRef {
    pub fn new(doc: usize, page: usize) -> Self {
        Self { doc, page, ..Self::default() }
    }

    /// A blank page of `size` (points), written with document `doc`.
    pub fn blank(doc: usize, size: (f64, f64)) -> Self {
        Self { doc, new_page: Some(NewPage::Blank { size }), ..Self::default() }
    }

    /// A page showing the image `path`, written with document `doc`.
    pub fn image(doc: usize, path: impl Into<PathBuf>, fit: crate::ImageFit) -> Self {
        Self { doc, new_page: Some(NewPage::Image { path: path.into(), fit }), ..Self::default() }
    }

    /// Page `page` of document `doc` turned by `degrees`.
    pub fn turned(doc: usize, page: usize, degrees: i32) -> Self {
        Self { doc, page, rotate: degrees, ..Self::default() }
    }
}

/// Boxes of a page set to these rectangles (default user space of the page,
/// x0 y0 x1 y1), each `None` to keep the page's own.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BoxOverrides {
    pub media: Option<[f64; 4]>,
    pub crop: Option<[f64; 4]>,
    pub trim: Option<[f64; 4]>,
    pub bleed: Option<[f64; 4]>,
    pub art: Option<[f64; 4]>,
}

impl BoxOverrides {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn entries(&self) -> Vec<(Vec<u8>, Obj)> {
        let mut out = Vec::new();
        for (k, v) in [("MediaBox", self.media), ("CropBox", self.crop), ("TrimBox", self.trim), ("BleedBox", self.bleed), ("ArtBox", self.art)] {
            if let Some(r) = v {
                out.push((k.as_bytes().to_vec(), Obj::nums(&normalized(r))));
            }
        }
        out
    }
}

pub(crate) fn normalized(r: [f64; 4]) -> [f64; 4] {
    [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])]
}

/// Every page of a document of `count` pages, in order, as [`PageRef`]s of
/// document `doc`.
pub fn all_pages(doc: usize, count: usize) -> Vec<PageRef> {
    (0..count).map(|p| PageRef::new(doc, p)).collect()
}

/// Move the items at `selected` (indexes into `list`, any order) so that
/// they stand, in their order in `list`, before the item that was at index
/// `to` (`list.len()`: at the end): what dropping dragged thumbnails does.
/// Returns the new index of the first moved item.
pub fn move_items<T>(list: &mut Vec<T>, selected: &[usize], to: usize) -> usize {
    let mut sel: Vec<usize> = selected.iter().copied().filter(|&i| i < list.len()).collect();
    sel.sort_unstable();
    sel.dedup();
    let to = to.min(list.len());
    let before = sel.iter().filter(|&&i| i < to).count();
    let mut moved = Vec::with_capacity(sel.len());
    for &i in sel.iter().rev() {
        moved.push(list.remove(i));
    }
    moved.reverse();
    let at = to - before;
    for (k, item) in moved.into_iter().enumerate() {
        list.insert(at + k, item);
    }
    at
}

/// Write the pages `pages` (of the documents `docs`, opened already) into a
/// new document `out`. The catalog is the first document's (with what no
/// longer holds pruned); the outlines of the other documents whose pages
/// are used each go under an item of their own. `out` may be one of the
/// documents (it is replaced once they are closed).
pub fn organize(docs: Vec<Doc>, pages: &[PageRef], out: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    crate::legacy(organize_out(docs, pages, out, opts, &Output::default(), progress), out)
}

/// [`organize`] writing the file as `output` says ([`crate::OutputSecurity::Keep`]
/// keeps the encryption of the first encrypted document with pages in it).
pub fn organize_out(
    docs: Vec<Doc>,
    pages: &[PageRef],
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<Outcome, ProcessError> {
    let mut extras = Extras::default();
    let mut plan = Vec::with_capacity(pages.len());
    for (i, p) in pages.iter().enumerate() {
        let Some(d) = docs.get(p.doc) else {
            return Err(EditError::PageOutOfRange { page: p.page, count: 0 }.into());
        };
        if let Some(np) = &p.new_page {
            let dict = match np {
                NewPage::Blank { size } => {
                    if !(size.0 > 0.0 && size.1 > 0.0 && size.0.is_finite() && size.1.is_finite()) {
                        return Err(EditError::NoPages.into());
                    }
                    vec![(b"MediaBox".to_vec(), Obj::nums(&[0.0, 0.0, size.0, size.1])), (b"Resources".to_vec(), Obj::Dict(Vec::new()))]
                }
                NewPage::Image { path, fit } => {
                    let data = crate::create::read_image(path)?;
                    crate::create::image_page(&mut extras, &data, *fit).map_err(|reason| EditError::Open { path: path.clone(), reason })?
                }
            };
            let mut dict = dict;
            if p.rotate.rem_euclid(360) != 0 {
                dict.push((b"Rotate".to_vec(), Obj::Int(i64::from(p.rotate.rem_euclid(360)))));
            }
            extras.page(i).synthetic = Some(crate::writer::extras::Synthetic { dict, stands_for: Vec::new() });
            // The page the writer resolves the new one with (any page of
            // the document; nothing of it is written for this one).
            plan.push(OutPage { doc: p.doc, page: 0, rotate: None });
            continue;
        }
        if p.page >= d.page_count() {
            return Err(EditError::PageOutOfRange { page: p.page, count: d.page_count() }.into());
        }
        let own = d.page_rotation(p.page).unwrap_or(0);
        let mut rotate = (p.rotate.rem_euclid(360) != 0).then(|| (own + p.rotate).rem_euclid(360));
        if let Some((cd, cp)) = p.content_from {
            let Some(c) = docs.get(cd) else {
                return Err(EditError::PageOutOfRange { page: cp, count: 0 }.into());
            };
            if cp >= c.page_count() {
                return Err(EditError::PageOutOfRange { page: cp, count: c.page_count() }.into());
            }
            crate::check_permissions(&[c])?;
            // (Without a turn the writer takes that page's own /Rotate.)
            rotate = (p.rotate.rem_euclid(360) != 0).then(|| (c.page_rotation(cp).unwrap_or(0) + p.rotate).rem_euclid(360));
            extras.page(i).content_from = Some((cd, cp));
        }
        plan.push(OutPage { doc: p.doc, page: p.page, rotate });
        if !p.boxes.is_empty() {
            extras.page(i).set = p.boxes.entries();
        }
    }
    let catalog = if plan.iter().any(|p| p.doc == 0) { CatalogFrom::Base(0) } else { CatalogFrom::Minimal };
    run_x_out(docs, plan, catalog, extras, out, opts, output, progress)
}

/// [`organize`] of files: each of `paths` is opened (with
/// [`Options::password`]).
pub fn organize_files(paths: &[PathBuf], pages: &[PageRef], out: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    let docs = paths.iter().map(|p| Doc::open_with(p, opts.password())).collect::<Result<Vec<_>, _>>()?;
    organize(docs, pages, out, opts, progress)
}

/// [`organize_files`] writing the file as `output` says.
pub fn organize_files_out(
    paths: &[PathBuf],
    pages: &[PageRef],
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<Outcome, ProcessError> {
    let docs = paths.iter().map(|p| Doc::open_with(p, opts.password())).collect::<Result<Vec<_>, _>>()?;
    organize_out(docs, pages, out, opts, output, progress)
}

/// `base` with the content of other pages in some of its pages: for each
/// (page of `base`, page of `from`), the page keeps its bookmarks, the links
/// and destinations into it, its annotations and form fields, its page
/// label and structure, and gets the other page's contents, resources and
/// boxes. `from: None` takes the pages from `base` itself.
pub fn replace_pages(
    base: Doc,
    from: Option<Doc>,
    pairs: &[(usize, usize)],
    out: &Path,
    opts: &Options,
    progress: &Progress,
) -> Result<Outcome, EditError> {
    crate::legacy(replace_pages_out(base, from, pairs, out, opts, &Output::default(), progress), out)
}

/// [`replace_pages`] writing the file as `output` says.
pub fn replace_pages_out(
    base: Doc,
    from: Option<Doc>,
    pairs: &[(usize, usize)],
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<Outcome, ProcessError> {
    if pairs.is_empty() {
        return Err(EditError::NoPages.into());
    }
    let src = usize::from(from.is_some());
    let mut docs = vec![base];
    docs.extend(from);
    check_pages(&docs[0], &pairs.iter().map(|p| p.0).collect::<Vec<_>>())?;
    check_pages(&docs[src], &pairs.iter().map(|p| p.1).collect::<Vec<_>>())?;
    check_plan(&[&docs[src]], &[OutPage { doc: 0, page: pairs[0].1, rotate: None }])?;
    let mut extras = Extras::default();
    for &(at, with) in pairs {
        extras.page(at).content_from = Some((src, with));
    }
    let plan: Vec<OutPage> = (0..docs[0].page_count()).map(|page| OutPage { doc: 0, page, rotate: None }).collect();
    run_x_out(docs, plan, CatalogFrom::Base(0), extras, out, opts, output, progress)
}

/// The pages of `a` and `b` alternately (a1, b1, a2, b2, ...; the rest of
/// the longer one at the end). `reverse_second`: `b`'s pages from its last
/// one (the backs of a stack scanned on one side, turned over). `b: None`
/// interleaves `a` with itself.
pub fn interleave(a: Doc, b: Option<Doc>, reverse_second: bool, out: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    let second = usize::from(b.is_some());
    let mut docs = vec![a];
    docs.extend(b);
    let pages = interleaved(docs[0].page_count(), docs[second].page_count(), second, reverse_second);
    organize(docs, &pages, out, opts, progress)
}

/// The page list of [`interleave`] for documents of `na` and `nb` pages.
pub fn interleaved(na: usize, nb: usize, second: usize, reverse_second: bool) -> Vec<PageRef> {
    let b: Vec<usize> = if reverse_second { (0..nb).rev().collect() } else { (0..nb).collect() };
    let mut out = Vec::with_capacity(na + nb);
    for i in 0..na.max(nb) {
        if i < na {
            out.push(PageRef::new(0, i));
        }
        if let Some(&p) = b.get(i) {
            out.push(PageRef::new(second, p));
        }
    }
    out
}

/// The odd (1, 3, 5, ...: `odd`) or even pages of a document of `count`
/// pages (0-based indexes).
pub fn odd_even_pages(count: usize, odd: bool) -> Vec<usize> {
    (0..count).filter(|p| (p % 2 == 0) == odd).collect()
}

// ------------------------------------------------------------------ split

/// One file a document is split into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// Its pages (0-based, in this order).
    pub pages: Vec<usize>,
    /// Its file name (in the folder the parts are written to).
    pub name: String,
}

fn stem(d: &Doc) -> String {
    d.path().file_stem().map_or_else(|| "document".to_owned(), |s| s.to_string_lossy().into_owned())
}

/// Parts named as [`crate::split`] names them: by their first and last page.
fn ranged(stem: &str, ranges: impl IntoIterator<Item = Vec<usize>>) -> Vec<Part> {
    ranges
        .into_iter()
        .filter(|r| !r.is_empty())
        .map(|pages| {
            let name = if pages.windows(2).all(|w| w[1] == w[0] + 1) {
                part_name(stem, pages[0] + 1, pages[pages.len() - 1] + 1)
            } else {
                format!("{stem} (pages {}).pdf", crate::describe_pages(&pages).replace(", ", ","))
            };
            Part { pages, name }
        })
        .collect()
}

/// Parts of `every` pages.
pub fn parts_every(doc: &Doc, every: usize) -> Vec<Part> {
    let n = doc.page_count();
    let every = every.max(1);
    ranged(&stem(doc), (0..n).step_by(every).map(|s| (s..(s + every).min(n)).collect()))
}

/// One part per page list (as [`crate::parse_pages`] reads them).
pub fn parts_ranges(doc: &Doc, ranges: &[Vec<usize>]) -> Vec<Part> {
    ranged(&stem(doc), ranges.iter().cloned())
}

/// One part per top-level bookmark: from its page to the page before the
/// next one's; pages before the first bookmark are a part of their own.
/// Named after the bookmarks. Empty if the document has no bookmark that
/// leads to one of its pages.
pub fn parts_by_bookmarks(doc: &Doc) -> Vec<Part> {
    let n = doc.page_count();
    let mut starts: Vec<(usize, String)> = Vec::new();
    for b in crate::outline::read_outline(doc) {
        if let Some(p) = b.page() {
            if !starts.iter().any(|s| s.0 == p) {
                starts.push((p, b.title.clone()));
            }
        }
    }
    starts.sort_by_key(|s| s.0);
    if starts.is_empty() {
        return Vec::new();
    }
    let stem = stem(doc);
    let mut parts = Vec::new();
    if starts[0].0 > 0 {
        parts.extend(ranged(&stem, [(0..starts[0].0).collect()]));
    }
    let mut used: FxHashSet<String> = FxHashSet::default();
    for (i, (s, title)) in starts.iter().enumerate() {
        let e = starts.get(i + 1).map_or(n, |x| x.0);
        let base = format!("{stem} - {}", file_safe(title));
        let mut name = format!("{base}.pdf");
        let mut k = 2;
        while !used.insert(name.to_lowercase()) {
            name = format!("{base} ({k}).pdf");
            k += 1;
        }
        parts.push(Part { pages: (*s..e).collect(), name });
    }
    parts
}

/// `s` usable in a file name.
fn file_safe(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let t = t.trim().trim_end_matches('.').trim();
    let t: String = t.chars().take(80).collect();
    if t.is_empty() { "part".to_owned() } else { t }
}

/// Parts separated by the pages `separator` says are separators (blank
/// sheets put into a scanned stack, see [`is_blank_page`]); `keep` keeps
/// each separator as the last page of the part before it.
pub fn parts_by_separators(doc: &Doc, separator: impl Fn(usize) -> bool, keep: bool) -> Vec<Part> {
    let mut ranges: Vec<Vec<usize>> = vec![Vec::new()];
    for p in 0..doc.page_count() {
        if separator(p) {
            if keep {
                ranges.last_mut().unwrap().push(p);
            }
            ranges.push(Vec::new());
        } else {
            ranges.last_mut().unwrap().push(p);
        }
    }
    let stem = stem(doc);
    let mut parts: Vec<Part> = Vec::new();
    for (k, pages) in ranges.into_iter().filter(|r| !r.is_empty()).enumerate() {
        parts.push(Part { name: format!("{stem} (part {}).pdf", k + 1), pages });
    }
    parts
}

/// Whether a page draws nothing: its content has no operator that paints
/// (paths, text, images, shadings, forms) and it has no annotation that is
/// shown (links and pop-ups do not count).
pub fn is_blank_page(doc: &Doc, page: usize) -> bool {
    catch_unwind(AssertUnwindSafe(|| blank(doc, page))).unwrap_or(false)
}

fn blank(doc: &Doc, page: usize) -> bool {
    let Some(p) = doc.pdf().pages().get(page) else { return false };
    if let Some(annots) = p.raw().get::<Array<'_>>(b"Annots") {
        for a in annots.iter::<Dict<'_>>() {
            let sub = a.get::<Name<'_>>(b"Subtype");
            if !matches!(sub.as_deref(), Some(b"Link" | b"Popup")) {
                return false;
            }
        }
    }
    let data = p.page_stream().unwrap_or(&[]);
    !paints(data)
}

/// Whether content `data` has an operator that paints.
pub(crate) fn paints(data: &[u8]) -> bool {
    const PAINT: &[&[u8]] = &[b"S", b"s", b"f", b"F", b"f*", b"B", b"B*", b"b", b"b*", b"sh", b"Do", b"BI", b"EI", b"Tj", b"TJ", b"'", b"\"", b"d0", b"d1"];
    let mut it = UntypedIter::new(data);
    while let Some(i) = it.next() {
        let op: &[u8] = &i.operator;
        if PAINT.contains(&op) {
            return true;
        }
    }
    false
}

/// The files [`split_parts`] writes for `parts` into `dir`.
pub fn part_targets(parts: &[Part], dir: &Path) -> Vec<PathBuf> {
    parts.iter().map(|p| dir.join(&p.name)).collect()
}

/// Write `parts` of `doc` into folder `dir`. Parts that exist already are
/// not replaced unless [`Options::replace`] ([`EditError::Exists`]).
pub fn split_parts(doc: Doc, parts: &[Part], dir: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    crate::legacy(split_parts_out(doc, parts, dir, opts, &Output::default(), progress), dir)
}

/// [`split_parts`] writing each part as `output` says (`Keep`: each part
/// encrypted as `doc` is).
pub fn split_parts_out(doc: Doc, parts: &[Part], dir: &Path, opts: &Options, output: &Output, progress: &Progress) -> Result<Outcome, ProcessError> {
    if parts.is_empty() || parts.iter().all(|p| p.pages.is_empty()) {
        return Err(EditError::NoPages.into());
    }
    for p in parts {
        check_pages(&doc, &p.pages)?;
    }
    crate::check_permissions(&[&doc])?;
    let targets = part_targets(parts, dir);
    if let Some(t) = targets.iter().find(|t| same_file(doc.path(), t)) {
        return Err(EditError::SameAsInput(t.clone()).into());
    }
    if !opts.replace {
        let existing: Vec<PathBuf> = targets.iter().filter(|t| t.exists()).cloned().collect();
        if !existing.is_empty() {
            return Err(EditError::Exists(existing).into());
        }
    }
    progress.set_total(parts.iter().map(|p| p.pages.len()).sum());
    let mut all = Outcome { files: Vec::new(), pages: 0, bytes: 0, decrypted: doc.is_encrypted(), signatures_removed: false };
    for (part, out) in parts.iter().zip(targets) {
        let plan: Vec<OutPage> = part.pages.iter().map(|&page| OutPage { doc: 0, page, rotate: None }).collect();
        let enc = crate::encrypt::encryptor(&output.security, &[&doc], opts).map_err(ProcessError::Encryption)?;
        all.decrypted &= enc.is_none();
        let (tmp, w) = write_tmp_x_out(&[&doc], &plan, CatalogFrom::Minimal, opts, Extras::default(), &out, progress, enc, output)?;
        commit(&tmp, &out, false)?;
        all.files.push(out);
        all.pages += plan.len();
        all.bytes += w.bytes;
        all.signatures_removed |= w.signatures_removed;
    }
    Ok(all)
}

/// `doc` split into parts of at most `max_bytes` each (a single page larger
/// than that is a part of its own), written into `dir` and named by their
/// pages. The parts are cut where an estimate of the pages' sizes says, and
/// cut again where a written part turns out larger.
pub fn split_by_size(doc: Doc, max_bytes: u64, dir: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    crate::legacy(split_by_size_out(doc, max_bytes, dir, opts, &Output::default(), progress), dir)
}

/// [`split_by_size`] writing each part as `output` says (`Keep`: each part
/// encrypted as `doc` is, with a file identifier of its own; optimized,
/// linearized). The size limit applies to the parts as written.
pub fn split_by_size_out(doc: Doc, max_bytes: u64, dir: &Path, opts: &Options, output: &Output, progress: &Progress) -> Result<Outcome, ProcessError> {
    crate::check_permissions(&[&doc])?;
    let n = doc.page_count();
    let stem = stem(&doc);
    // Estimated sizes: what a part needs, counting shared objects once.
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut seen: FxHashSet<ObjectIdentifier> = FxHashSet::default();
    let mut size = 0u64;
    let mut start = 0;
    for p in 0..n {
        let mut part_seen = seen.clone();
        let add = page_cost(&doc, p, &mut part_seen) + 300;
        if p > start && size + add > max_bytes {
            ranges.push((start, p));
            start = p;
            seen.clear();
            size = page_cost(&doc, p, &mut seen) + 300;
        } else {
            seen = part_seen;
            size += add;
        }
    }
    ranges.push((start, n));
    progress.set_total(n);
    let mut all = Outcome { files: Vec::new(), pages: 0, bytes: 0, decrypted: doc.is_encrypted(), signatures_removed: false };
    let mut todo: Vec<(usize, usize)> = ranges.into_iter().rev().collect();
    let mut written: Vec<(usize, PathBuf, PathBuf, Written)> = Vec::new();
    let quiet = Progress::new();
    while let Some((s, e)) = todo.pop() {
        let out = dir.join(part_name(&stem, s + 1, e));
        let plan: Vec<OutPage> = (s..e).map(|page| OutPage { doc: 0, page, rotate: None }).collect();
        let enc = match crate::encrypt::encryptor(&output.security, &[&doc], opts) {
            Ok(e) => e,
            Err(e) => {
                for (_, t, _, _) in written {
                    let _ = std::fs::remove_file(t);
                }
                return Err(ProcessError::Encryption(e));
            }
        };
        all.decrypted &= enc.is_none();
        let (tmp, w) = match write_tmp_x_out(&[&doc], &plan, CatalogFrom::Minimal, opts, Extras::default(), &out, &quiet, enc, output) {
            Ok(x) => x,
            Err(e) => {
                for (_, t, _, _) in written {
                    let _ = std::fs::remove_file(t);
                }
                return Err(e.into());
            }
        };
        if progress.is_cancelled() {
            let _ = std::fs::remove_file(&tmp);
            for (_, t, _, _) in written {
                let _ = std::fs::remove_file(t);
            }
            return Err(EditError::Cancelled.into());
        }
        if w.bytes > max_bytes && e - s > 1 {
            let _ = std::fs::remove_file(&tmp);
            let mid = s + (e - s) / 2;
            todo.push((mid, e));
            todo.push((s, mid));
            continue;
        }
        for _ in s..e {
            progress.step();
        }
        written.push((s, tmp, out, w));
    }
    written.sort_by_key(|w| w.0);
    let targets: Vec<&PathBuf> = written.iter().map(|w| &w.2).collect();
    if !opts.replace {
        let existing: Vec<PathBuf> = targets.iter().filter(|t| t.exists()).map(|t| (*t).clone()).collect();
        if !existing.is_empty() {
            for (_, t, _, _) in &written {
                let _ = std::fs::remove_file(t);
            }
            return Err(EditError::Exists(existing).into());
        }
    }
    for (s, tmp, out, w) in written {
        commit(&tmp, &out, false)?;
        let _ = s;
        all.files.push(out);
        all.bytes += w.bytes;
        all.signatures_removed |= w.signatures_removed;
    }
    all.pages = n;
    Ok(all)
}

fn visit<'a>(d: &Dict<'a>, refs: &mut Vec<ObjectIdentifier>, stack: &mut Vec<Object<'a>>) {
    for (k, v) in d.entries() {
        if matches!(&*k, b"Parent" | b"P" | b"Pg" | b"StructParent") {
            continue;
        }
        match v {
            MaybeRef::Ref(r) => refs.push(r.into()),
            MaybeRef::NotRef(o @ (Object::Dict(_) | Object::Array(_))) => stack.push(o),
            _ => {}
        }
    }
}

/// Estimated bytes page `p` adds to a file that has the objects of `seen`
/// already (which it adds to).
fn page_cost(doc: &Doc, p: usize, seen: &mut FxHashSet<ObjectIdentifier>) -> u64 {
    let pages = doc.pdf().pages();
    let Some(page) = pages.get(p) else { return 0 };
    let xref = doc.pdf().xref();
    let mut cost = 200u64;
    let mut stack: Vec<Object<'_>> = vec![Object::Dict(page.raw().clone())];
    if let Some(r) = page.raw().get_raw::<Object<'_>>(b"Resources") {
        if let MaybeRef::NotRef(o) = r {
            stack.push(o);
        }
    }
    let mut budget = 200_000;
    while let Some(o) = stack.pop() {
        budget -= 1;
        if budget == 0 {
            break;
        }
        let mut refs: Vec<ObjectIdentifier> = Vec::new();
        match &o {
            Object::Dict(d) => visit(d, &mut refs, &mut stack),
            Object::Stream(s) => {
                cost += s.raw_data().len() as u64;
                visit(s.dict(), &mut refs, &mut stack);
            }
            Object::Array(a) => {
                for item in a.raw_iter() {
                    match item {
                        MaybeRef::Ref(r) => refs.push(r.into()),
                        MaybeRef::NotRef(o @ (Object::Dict(_) | Object::Array(_))) => stack.push(o),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        for id in refs {
            if doc.is_page(&id) || doc.is_tree_node(&id) || id == xref.root_id() || !seen.insert(id) {
                continue;
            }
            cost += 40;
            if let Some(obj) = xref.get::<Object<'_>>(id) {
                stack.push(obj);
            }
        }
    }
    cost
}

/// Split by the given method, as [`crate::split_doc`] would (re-exported
/// for one place to call): `Split::Every` and `Split::Before` parts.
pub fn parts_split(doc: &Doc, how: &Split) -> Vec<Part> {
    let n = doc.page_count();
    let starts: Vec<usize> = match how {
        Split::Every(k) => return parts_every(doc, *k),
        Split::Before(at) => {
            let mut s: Vec<usize> = std::iter::once(0).chain(at.iter().copied().filter(|&p| p < n)).collect();
            s.sort_unstable();
            s.dedup();
            s
        }
    };
    ranged(&stem(doc), starts.iter().enumerate().map(|(i, &s)| (s..starts.get(i + 1).copied().unwrap_or(n)).collect()))
}

// ----------------------------------------------------------------- running

/// Write the plan with `extras`, close the documents, then replace `out`
/// (as `crate::run`).
#[allow(dead_code)]
pub(crate) fn run_x(
    docs: Vec<Doc>,
    plan: Vec<OutPage>,
    catalog: CatalogFrom,
    extras: Extras,
    out: &Path,
    opts: &Options,
    progress: &Progress,
) -> Result<Outcome, EditError> {
    crate::legacy(run_x_out(docs, plan, catalog, extras, out, opts, &Output::default(), progress), out)
}

/// [`run_x`] writing the file as `output` says (encrypted as the input,
/// optimized, linearized): the documents whose pages are in the new file,
/// in the order of their first page, give the encryption `Keep` keeps.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_x_out(
    docs: Vec<Doc>,
    plan: Vec<OutPage>,
    catalog: CatalogFrom,
    extras: Extras,
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<Outcome, ProcessError> {
    let refs: Vec<&Doc> = docs.iter().collect();
    check_plan(&refs, &plan)?;
    progress.set_total(plan.len());
    let in_place = refs.iter().any(|d| same_file(d.path(), out));
    let mut base: Vec<&Doc> = Vec::new();
    for p in &plan {
        if !base.iter().any(|d| std::ptr::eq(*d, refs[p.doc])) {
            base.push(refs[p.doc]);
        }
    }
    let enc = crate::encrypt::encryptor(&output.security, &base, opts).map_err(ProcessError::Encryption)?;
    let encrypted = enc.is_some();
    let (tmp, w) = write_tmp_x_out(&refs, &plan, catalog, opts, extras, out, progress, enc, output)?;
    let mut o = outcome(&refs, &plan, out, &w);
    o.decrypted &= !encrypted;
    drop(refs);
    drop(docs);
    commit(&tmp, out, in_place)?;
    Ok(o)
}

/// Write into a new temporary file next to `out`, flushed to disk (as
/// `crate::write_tmp`, with the tool's extras).
#[allow(dead_code)]
pub(crate) fn write_tmp_x(
    docs: &[&Doc],
    pages: &[OutPage],
    catalog: CatalogFrom,
    opts: &Options,
    extras: Extras,
    out: &Path,
    progress: &Progress,
) -> Result<(PathBuf, Written), EditError> {
    write_tmp_x_out(docs, pages, catalog, opts, extras, out, progress, None, &Output::default())
}

/// [`write_tmp_x`], encrypted with `enc` and processed as `output` says.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_tmp_x_out(
    docs: &[&Doc],
    pages: &[OutPage],
    catalog: CatalogFrom,
    opts: &Options,
    extras: Extras,
    out: &Path,
    progress: &Progress,
    enc: Option<std::sync::Arc<crate::encrypt::Encryptor>>,
    output: &Output,
) -> Result<(PathBuf, Written), EditError> {
    let werr = |error: std::io::Error| EditError::Write { path: out.to_path_buf(), error };
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(werr)?;
    }
    let (tmp, file) = temp_file(out).map_err(werr)?;
    let layout = Layout { classic: opts.classic, segments: Vec::new() };
    let result = catch_unwind(AssertUnwindSafe(|| {
        if output.optimize.is_some() || output.linearize {
            // Written into memory, then processed as a whole, encrypted at
            // the end (as `crate::write_tmp_out`).
            let w = Writer::new(Vec::with_capacity(1 << 20), docs, layout)
                .with_extras(extras)
                .write(pages, catalog, |_| progress.step())?;
            let (data, _) = crate::optimize::finish(w.out, output, enc, opts.classic).map_err(std::io::Error::other)?;
            let mut file = file;
            std::io::Write::write_all(&mut file, &data)?;
            file.sync_all()?;
            return Ok::<_, std::io::Error>(Written { bytes: data.len() as u64, signatures_removed: w.signatures_removed });
        }
        let w = Writer::new(BufWriter::with_capacity(1 << 20, file), docs, layout)
            .with_extras(extras)
            .encrypt_with(enc)
            .write(pages, catalog, |_| progress.step())?;
        let file = w.out.into_inner().map_err(|e| e.into_error())?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_items_works_like_dropping_thumbnails() {
        let mut v: Vec<u32> = (0..6).collect();
        assert_eq!(move_items(&mut v, &[4, 1], 0), 0);
        assert_eq!(v, [1, 4, 0, 2, 3, 5]);
        let mut v: Vec<u32> = (0..6).collect();
        assert_eq!(move_items(&mut v, &[0, 1], 6), 4);
        assert_eq!(v, [2, 3, 4, 5, 0, 1]);
        let mut v: Vec<u32> = (0..6).collect();
        move_items(&mut v, &[2], 5);
        assert_eq!(v, [0, 1, 3, 4, 2, 5]);
    }

    #[test]
    fn interleaving_and_parity() {
        let p = interleaved(3, 2, 1, true);
        let pairs: Vec<(usize, usize)> = p.iter().map(|r| (r.doc, r.page)).collect();
        assert_eq!(pairs, [(0, 0), (1, 1), (0, 1), (1, 0), (0, 2)]);
        assert_eq!(odd_even_pages(5, true), [0, 2, 4]);
        assert_eq!(odd_even_pages(5, false), [1, 3]);
        assert_eq!(file_safe(" a/b: c. "), "a_b_ c");
    }

    #[test]
    fn painting_operators_are_found() {
        assert!(!paints(b"q 1 0 0 1 0 0 cm 0 g Q"));
        assert!(!paints(b"BT /F1 12 Tf ET % (x) Tj"));
        assert!(paints(b"0 0 10 10 re f"));
        assert!(paints(b"BT (x) Tj ET"));
        assert!(paints(b"/Im0 Do"));
    }
}
