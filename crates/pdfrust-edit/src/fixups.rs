//! Print-production fixups written into a document: new page content (RGB
//! to CMYK, spot to process, black text overprint, white overprint
//! removed) and overlays (printer's marks) made by a [`Fixer`], applied to
//! every page and to the streams the pages draw with their own resources:
//! form XObjects, tiling pattern cells and annotation appearances (with the
//! forms they draw, at any depth).
//!
//! The document is first rewritten as a whole by the page writer (into
//! memory, decrypted), loaded as owned objects (`optimize/model.rs`),
//! changed, and written again (object streams; encrypted as the input was
//! with [`crate::OutputSecurity::Keep`]) through a temporary file next to
//! the target, like `convert_to_pdfa`.
//!
//! A page's content (all its content streams, concatenated) is replaced by
//! one new stream; content streams shared with other pages are never
//! changed in place. Forms, patterns and appearances are changed in place,
//! once (a form reached from several pages is fixed with its own
//! resources, so the result is the same for all). Resources the new content
//! needs are added to the stream's resource dictionary (or the dictionary
//! it refers to; a form without resources gets its own).
//!
//! Not handled: Type 3 glyph procedures, images and shadings (their colours
//! are data, not operators), and inline images' colour spaces.

use std::path::Path;

use hayro_syntax::object::{Dict as HDict, Stream as HStream};
use hayro_syntax::Pdf;
use rustc_hash::FxHashSet;

use crate::optimize::model::{self, Dict, Item, Model, Obj, Stream};
use crate::source::Doc;
use crate::{EditError, Options, Outcome, Output, ProcessError, Progress};

pub use hayro_syntax::object::Dict as ResourceDict;

/// What kind of stream a fix is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    Page,
    Form,
    Pattern,
    Appearance,
}

/// The colour-space and ExtGState sub-dictionaries of the stream's
/// resources (empty dicts when missing).
pub struct StreamResources<'a> {
    pub color_spaces: ResourceDict<'a>,
    pub ext_g_states: ResourceDict<'a>,
}

/// A resource the new content uses: `category` (`ExtGState`, `ColorSpace`)
/// / `name` = `object` (PDF object syntax).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewResource {
    pub category: String,
    pub name: String,
    pub object: String,
}

/// New content of one stream.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StreamFix {
    /// Decoded, uncompressed.
    pub content: Vec<u8>,
    pub resources: Vec<NewResource>,
    pub changes: usize,
}

/// Content drawn over a page (marks).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageOverlay {
    /// In default user space, drawn over the page.
    pub content: Vec<u8>,
    pub resources: Vec<NewResource>,
    pub changes: usize,
    /// The MediaBox (and the CropBox, if the page has one) becomes this.
    pub media_box: Option<[f64; 4]>,
    /// Written when the page has none (so the final size does not move when
    /// the media box is enlarged).
    pub trim_box: Option<[f64; 4]>,
    pub bleed_box: Option<[f64; 4]>,
}

/// Makes the fixes (`pdfrust-scene`'s `fix_content` and `marks_overlay` in
/// the application).
pub trait Fixer: Send + Sync {
    /// `content` decoded. `page`: 0-based page the stream was reached from.
    /// `None`: unchanged.
    fn fix(&self, kind: StreamKind, page: usize, content: &[u8], resources: &StreamResources<'_>) -> Option<StreamFix>;
    fn overlay(&self, _page: usize) -> Option<PageOverlay> {
        None
    }
}

/// What [`apply_fixups`] wrote and changed.
#[derive(Debug, Clone)]
pub struct FixupReport {
    pub outcome: Outcome,
    /// Operators changed or inserted (and marks drawn), in all.
    pub changes: usize,
    /// Pages whose content or overlay changed.
    pub pages_changed: usize,
    /// Form XObjects, tiling patterns and appearance streams changed.
    pub forms: usize,
    pub patterns: usize,
    pub appearances: usize,
}

/// Apply `fixer` to every page of `doc` and write the result to `out`.
pub fn apply_fixups(doc: Doc, out: &Path, opts: &Options, output: &Output, fixer: &dyn Fixer, progress: &Progress) -> Result<FixupReport, ProcessError> {
    if doc.is_encrypted() {
        let a = crate::encrypt::authority(&doc, opts)?;
        if !a.owner && !a.permissions.modify {
            return Err(ProcessError::Encryption(crate::EncryptError::NotOwner));
        }
    }
    let enc = crate::encrypt::encryptor(&output.security, &[&doc], opts).map_err(ProcessError::Encryption)?;
    let encrypted = enc.is_some();
    let plan: Vec<crate::OutPage> = (0..doc.page_count()).map(|page| crate::OutPage { doc: 0, page, rotate: None }).collect();
    let total = plan.len();
    progress.set_total(total * 2);
    let docs = [&doc];
    let w = crate::writer::Writer::new(Vec::new(), &docs, crate::writer::Layout::default())
        .write(&plan, crate::CatalogFrom::Full(0), |_| progress.step())
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::Interrupted {
                ProcessError::Edit(EditError::Cancelled)
            } else {
                ProcessError::Edit(EditError::Write { path: out.to_path_buf(), error })
            }
        })?;
    let signatures_removed = w.signatures_removed;
    let pdf = Pdf::new(w.out).map_err(|_| ProcessError::Edit(EditError::Unreadable(doc.path().to_path_buf())))?;
    let mut m = model::load(&pdf);
    let mut st = Run { pdf: &pdf, fixer, visited: FxHashSet::default(), changes: 0, forms: 0, patterns: 0, appearances: 0 };
    let pages = m.pages();
    let mut pages_changed = 0;
    for (i, &pn) in pages.iter().enumerate() {
        if progress.is_cancelled() {
            return Err(ProcessError::Edit(EditError::Cancelled));
        }
        if st.page(&mut m, i, pn) {
            pages_changed += 1;
        }
        progress.set(total + i + 1, total * 2);
    }
    let report_counts = (st.changes, st.forms, st.patterns, st.appearances);
    m.collect_garbage();
    let data = model::write(&m, &model::WriteOptions { object_streams: true, enc, order: crate::optimize::page_order(&m), level: 6 });
    let werr = |error: std::io::Error| ProcessError::Edit(EditError::Write { path: out.to_path_buf(), error });
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(werr)?;
    }
    let in_place = crate::same_file(doc.path(), out);
    let decrypted = doc.is_encrypted() && !encrypted;
    drop(m);
    drop(pdf);
    drop(doc);
    let (tmp, mut file) = crate::temp_file(out).map_err(werr)?;
    if let Err(e) = std::io::Write::write_all(&mut file, &data).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(werr(e));
    }
    drop(file);
    crate::commit(&tmp, out, in_place)?;
    let outcome = Outcome { files: vec![out.to_path_buf()], pages: total, bytes: data.len() as u64, decrypted, signatures_removed };
    let (changes, forms, patterns, appearances) = report_counts;
    Ok(FixupReport { outcome, changes, pages_changed, forms, patterns, appearances })
}

/// Where a stream's resource dictionary is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holder {
    /// Object `n` is the resource dictionary.
    Obj(u32),
    /// Object `n`'s dictionary has it directly under /Resources.
    Key(u32),
}

fn holder(m: &Model, n: u32) -> Option<Holder> {
    match m.dict(n)?.get(b"Resources")? {
        Obj::Ref(r) if m.dict(*r).is_some() => Some(Holder::Obj(*r)),
        Obj::Dict(_) => Some(Holder::Key(n)),
        _ => None,
    }
}

fn res_dict(m: &Model, h: Holder) -> Option<&Dict> {
    match h {
        Holder::Obj(r) => m.dict(r),
        Holder::Key(n) => match m.dict(n)?.get(b"Resources")? {
            Obj::Dict(d) => Some(d),
            _ => None,
        },
    }
}

fn res_dict_mut(m: &mut Model, h: Holder) -> Option<&mut Dict> {
    match h {
        Holder::Obj(r) => m.dict_mut(r),
        Holder::Key(n) => match m.dict_mut(n)?.get_mut(b"Resources")? {
            Obj::Dict(d) => Some(d),
            _ => None,
        },
    }
}

/// Object `n` (a stream) gets a /Resources dictionary of its own (a copy of
/// the parent's, or a reference to the parent's when that is an object).
fn own_holder(m: &mut Model, n: u32, parent: Option<Holder>) -> Option<Holder> {
    if let Some(h) = holder(m, n) {
        return Some(h);
    }
    let value = match parent {
        Some(Holder::Obj(r)) => Obj::Ref(r),
        Some(p) => Obj::Dict(res_dict(m, p).cloned().unwrap_or_default()),
        None => Obj::Dict(Dict::default()),
    };
    m.dict_mut(n)?.set(b"Resources", value);
    holder(m, n)
}

fn add_resources(m: &mut Model, h: Holder, adds: &[NewResource]) {
    for a in adds {
        // (The fixers' objects are generated; one that does not parse is
        // left out rather than written damaged.)
        let Some(obj) = parse_object(&a.object) else { continue };
        let (cat, name) = (a.category.as_bytes(), a.name.as_bytes());
        let current = res_dict(m, h).and_then(|d| d.get(cat)).cloned();
        match current {
            Some(Obj::Ref(c)) if m.dict(c).is_some() => {
                if let Some(d) = m.dict_mut(c) {
                    d.set(name, obj);
                }
            }
            Some(Obj::Dict(_)) => {
                if let Some(Obj::Dict(d)) = res_dict_mut(m, h).and_then(|r| r.get_mut(cat)) {
                    d.set(name, obj);
                }
            }
            _ => {
                if let Some(r) = res_dict_mut(m, h) {
                    r.set(cat, Obj::Dict(Dict(vec![(name.to_vec(), obj)])));
                }
            }
        }
    }
}

fn flate_stream(content: &[u8]) -> Stream {
    Stream { dict: Dict(vec![(b"Filter".to_vec(), Obj::name("FlateDecode"))]), data: model::deflate_level(content, 6) }
}

fn rect_obj(r: [f64; 4]) -> Obj {
    Obj::Array(r.iter().map(|v| Obj::Real(*v)).collect())
}

struct Run<'p> {
    pdf: &'p Pdf,
    fixer: &'p dyn Fixer,
    visited: FxHashSet<u32>,
    changes: usize,
    forms: usize,
    patterns: usize,
    appearances: usize,
}

impl<'p> Run<'p> {
    /// The hayro dictionary of model object `n` (a stream's dictionary too).
    fn hdict(&self, m: &Model, n: u32) -> Option<HDict<'p>> {
        let id = (*m.origin.get(n as usize)?)?;
        let xref = self.pdf.xref();
        if let Some(s) = xref.get::<HStream<'p>>(id) {
            return Some(s.dict().clone());
        }
        xref.get::<HDict<'p>>(id)
    }

    fn resources_of(&self, m: &Model, n: u32) -> Option<HDict<'p>> {
        self.hdict(m, n)?.get::<HDict<'p>>(b"Resources")
    }

    fn view(res: &Option<HDict<'p>>) -> StreamResources<'p> {
        let get = |k: &[u8]| res.as_ref().and_then(|r| r.get::<HDict<'p>>(k)).unwrap_or_default();
        StreamResources { color_spaces: get(b"ColorSpace"), ext_g_states: get(b"ExtGState") }
    }

    /// Fix page `i` (object `pn`); whether it changed.
    fn page(&mut self, m: &mut Model, i: usize, pn: u32) -> bool {
        let hres = self.resources_of(m, pn);
        // The page's content streams.
        let items: Vec<u32> = match m.dict(pn).and_then(|d| d.get(b"Contents")).cloned() {
            Some(Obj::Ref(r)) => match m.get(r) {
                Some(Item::Stream(_)) => vec![r],
                Some(Item::Obj(Obj::Array(a))) => a.iter().filter_map(Obj::as_ref).collect(),
                _ => Vec::new(),
            },
            Some(Obj::Array(a)) => a.iter().filter_map(Obj::as_ref).collect(),
            _ => Vec::new(),
        };
        let mut content = Vec::new();
        for (k, s) in items.iter().enumerate() {
            if k > 0 {
                content.push(b'\n');
            }
            content.extend_from_slice(&m.decoded(self.pdf, *s).unwrap_or_default());
        }
        let mut changed = false;
        let fix = self.fixer.fix(StreamKind::Page, i, &content, &Self::view(&hres)).filter(|f| f.changes > 0);
        if let Some(f) = fix {
            self.changes += f.changes;
            content = f.content;
            if !f.resources.is_empty() {
                if let Some(h) = own_holder(m, pn, None) {
                    add_resources(m, h, &f.resources);
                }
            }
            changed = true;
        }
        if let Some(o) = self.fixer.overlay(i).filter(|o| o.changes > 0 || o.media_box.is_some()) {
            self.changes += o.changes;
            let mut c = b"q\n".to_vec();
            c.extend_from_slice(&content);
            c.extend_from_slice(b"\nQ\n");
            c.extend_from_slice(&o.content);
            content = c;
            if !o.resources.is_empty() {
                if let Some(h) = own_holder(m, pn, None) {
                    add_resources(m, h, &o.resources);
                }
            }
            if let Some(d) = m.dict_mut(pn) {
                if let Some(mb) = o.media_box {
                    d.set(b"MediaBox", rect_obj(mb));
                    if d.contains(b"CropBox") {
                        d.set(b"CropBox", rect_obj(mb));
                    }
                }
                if let Some(t) = o.trim_box.filter(|_| !d.contains(b"TrimBox")) {
                    d.set(b"TrimBox", rect_obj(t));
                }
                if let Some(b) = o.bleed_box.filter(|_| !d.contains(b"BleedBox")) {
                    d.set(b"BleedBox", rect_obj(b));
                }
            }
            changed = true;
        }
        if changed {
            let s = m.add(Item::Stream(flate_stream(&content)));
            if let Some(d) = m.dict_mut(pn) {
                d.set(b"Contents", Obj::Ref(s));
            }
        }
        // What the page draws with its resources.
        if let Some(h) = holder(m, pn) {
            self.walk(m, i, h, &hres);
        }
        // Annotation appearances.
        let annots: Vec<u32> = match m.dict(pn).and_then(|d| d.get(b"Annots")).and_then(|o| m.resolve(o)) {
            Some(Obj::Array(a)) => a.iter().filter_map(Obj::as_ref).collect(),
            _ => Vec::new(),
        };
        for a in annots {
            let Some(ap) = m.dict(a).and_then(|d| d.get(b"AP")).and_then(|o| m.resolve_dict(o)).cloned() else { continue };
            for key in [&b"N"[..], b"R", b"D"] {
                let streams: Vec<u32> = match ap.get(key) {
                    Some(Obj::Ref(r)) if m.stream(*r).is_some() => vec![*r],
                    Some(o) => match m.resolve_dict(o) {
                        Some(states) => states.0.iter().filter_map(|(_, v)| v.as_ref()).filter(|r| m.stream(*r).is_some()).collect(),
                        None => Vec::new(),
                    },
                    None => Vec::new(),
                };
                for s in streams {
                    self.stream(m, StreamKind::Appearance, i, s, None, &None);
                }
            }
        }
        changed
    }

    /// The forms and tiling patterns of resources `h`.
    fn walk(&mut self, m: &mut Model, page: usize, h: Holder, hres: &Option<HDict<'p>>) {
        let Some(res) = res_dict(m, h) else { return };
        let list = |cat: &[u8]| -> Vec<u32> {
            res.get(cat).and_then(|o| m.resolve_dict(o)).map(|d| d.0.iter().filter_map(|(_, v)| v.as_ref()).collect()).unwrap_or_default()
        };
        let xobjects = list(b"XObject");
        let patterns = list(b"Pattern");
        for x in xobjects {
            if m.stream(x).is_some_and(|s| s.dict.name(b"Subtype") == Some(b"Form")) {
                self.stream(m, StreamKind::Form, page, x, Some(h), hres);
            }
        }
        for p in patterns {
            if m.stream(p).is_some_and(|s| s.dict.get(b"PatternType").and_then(Obj::as_i64) == Some(1)) {
                self.stream(m, StreamKind::Pattern, page, p, Some(h), hres);
            }
        }
    }

    /// Fix stream `n` in place (once), then what it draws.
    fn stream(&mut self, m: &mut Model, kind: StreamKind, page: usize, n: u32, parent: Option<Holder>, parent_res: &Option<HDict<'p>>) {
        if !self.visited.insert(n) {
            return;
        }
        let own = self.resources_of(m, n);
        let has_own = holder(m, n).is_some();
        let hres = if has_own { own } else { parent_res.clone() };
        let Some(content) = m.decoded(self.pdf, n) else { return };
        if let Some(f) = self.fixer.fix(kind, page, &content, &Self::view(&hres)).filter(|f| f.changes > 0) {
            self.changes += f.changes;
            match kind {
                StreamKind::Form => self.forms += 1,
                StreamKind::Pattern => self.patterns += 1,
                StreamKind::Appearance => self.appearances += 1,
                StreamKind::Page => {}
            }
            if let Some(Item::Stream(s)) = m.get_mut(n) {
                s.data = model::deflate_level(&f.content, 6);
                s.dict.set(b"Filter", Obj::name("FlateDecode"));
                s.dict.remove(b"DecodeParms");
            }
            if !f.resources.is_empty() {
                if let Some(h) = own_holder(m, n, parent) {
                    add_resources(m, h, &f.resources);
                }
            }
        }
        if let Some(h) = holder(m, n).filter(|_| has_own) {
            self.walk(m, page, h, &hres);
        }
    }
}

// ---------------------------------------------------------------- parsing

/// A PDF object from its text (dictionaries, arrays, names, numbers,
/// booleans, null, literal and hex strings; no references).
pub(crate) fn parse_object(s: &str) -> Option<Obj> {
    let b = s.as_bytes();
    let mut i = 0;
    let o = parse_at(b, &mut i, 0)?;
    skip_ws(b, &mut i);
    (i == b.len()).then_some(o)
}

fn skip_ws(b: &[u8], i: &mut usize) {
    while *i < b.len() {
        match b[*i] {
            b' ' | b'\t' | b'\r' | b'\n' | 0x0c | 0 => *i += 1,
            b'%' => {
                while *i < b.len() && b[*i] != b'\n' && b[*i] != b'\r' {
                    *i += 1;
                }
            }
            _ => break,
        }
    }
}

fn regular(c: u8) -> bool {
    !matches!(c, b' ' | b'\t' | b'\r' | b'\n' | 0x0c | 0 | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

fn parse_at(b: &[u8], i: &mut usize, depth: u32) -> Option<Obj> {
    if depth > 32 {
        return None;
    }
    skip_ws(b, i);
    let c = *b.get(*i)?;
    match c {
        b'/' => {
            *i += 1;
            let start = *i;
            while *i < b.len() && regular(b[*i]) {
                *i += 1;
            }
            let raw = &b[start..*i];
            // #xx escapes.
            let mut name = Vec::new();
            let mut k = 0;
            while k < raw.len() {
                if raw[k] == b'#' && k + 2 < raw.len() {
                    if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&raw[k + 1..k + 3]).ok()?, 16) {
                        name.push(v);
                        k += 3;
                        continue;
                    }
                }
                name.push(raw[k]);
                k += 1;
            }
            Some(Obj::Name(name))
        }
        b'[' => {
            *i += 1;
            let mut items = Vec::new();
            loop {
                skip_ws(b, i);
                if *b.get(*i)? == b']' {
                    *i += 1;
                    return Some(Obj::Array(items));
                }
                items.push(parse_at(b, i, depth + 1)?);
            }
        }
        b'<' if b.get(*i + 1) == Some(&b'<') => {
            *i += 2;
            let mut d = Dict::default();
            loop {
                skip_ws(b, i);
                if b.get(*i) == Some(&b'>') && b.get(*i + 1) == Some(&b'>') {
                    *i += 2;
                    return Some(Obj::Dict(d));
                }
                let Obj::Name(k) = parse_at(b, i, depth + 1)? else { return None };
                let v = parse_at(b, i, depth + 1)?;
                d.0.push((k, v));
            }
        }
        b'<' => {
            *i += 1;
            let mut hex = Vec::new();
            while *b.get(*i)? != b'>' {
                let c = b[*i];
                if c.is_ascii_hexdigit() {
                    hex.push(c);
                }
                *i += 1;
            }
            *i += 1;
            if hex.len() % 2 == 1 {
                hex.push(b'0');
            }
            let bytes = hex.chunks(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap_or("00"), 16).unwrap_or(0)).collect();
            Some(Obj::Str(bytes))
        }
        b'(' => {
            *i += 1;
            let mut out = Vec::new();
            let mut depth_p = 0;
            loop {
                let c = *b.get(*i)?;
                *i += 1;
                match c {
                    b'\\' => {
                        let e = *b.get(*i)?;
                        *i += 1;
                        match e {
                            b'n' => out.push(b'\n'),
                            b'r' => out.push(b'\r'),
                            b't' => out.push(b'\t'),
                            b'b' => out.push(8),
                            b'f' => out.push(12),
                            b'0'..=b'7' => {
                                let mut v = (e - b'0') as u32;
                                for _ in 0..2 {
                                    match b.get(*i) {
                                        Some(d @ b'0'..=b'7') => {
                                            v = v * 8 + (d - b'0') as u32;
                                            *i += 1;
                                        }
                                        _ => break,
                                    }
                                }
                                out.push(v as u8);
                            }
                            b'\n' => {}
                            b'\r' => {
                                if b.get(*i) == Some(&b'\n') {
                                    *i += 1;
                                }
                            }
                            other => out.push(other),
                        }
                    }
                    b'(' => {
                        depth_p += 1;
                        out.push(c);
                    }
                    b')' if depth_p == 0 => return Some(Obj::Str(out)),
                    b')' => {
                        depth_p -= 1;
                        out.push(c);
                    }
                    _ => out.push(c),
                }
            }
        }
        _ => {
            let start = *i;
            while *i < b.len() && regular(b[*i]) {
                *i += 1;
            }
            let t = std::str::from_utf8(&b[start..*i]).ok()?;
            match t {
                "true" => Some(Obj::Bool(true)),
                "false" => Some(Obj::Bool(false)),
                "null" => Some(Obj::Null),
                "" => None,
                _ if t.contains('.') => t.parse::<f64>().ok().map(Obj::Real),
                _ => t.parse::<i64>().ok().map(Obj::Int).or_else(|| t.parse::<f64>().ok().map(Obj::Real)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    use pdfrust_core::kurbo::{Point, Rect};
    use pdfrust_scene::prepress::{fix_content, marks_overlay, ColorConverter, FixupContext, Fixups, MarkOptions, SepCache, SepRequest, Separations};

    /// A test fixer: `fix_content` of pdfrust-scene, marks from the source
    /// document's boxes.
    struct SceneFixer {
        fixes: Fixups,
        conv: ColorConverter,
        marks: Option<(Arc<pdfrust_scene::Document>, MarkOptions)>,
    }

    fn adds(r: &[pdfrust_scene::prepress::ResourceAdd]) -> Vec<NewResource> {
        r.iter().map(|a| NewResource { category: a.category.to_owned(), name: a.name.clone(), object: a.object.clone() }).collect()
    }

    impl Fixer for SceneFixer {
        fn fix(&self, _kind: StreamKind, _page: usize, content: &[u8], res: &StreamResources<'_>) -> Option<StreamFix> {
            if self.fixes == Fixups::default() {
                return None;
            }
            let ctx = FixupContext::from_resources(&res.color_spaces, &res.ext_g_states);
            let r = fix_content(content, &ctx, self.fixes, &self.conv);
            (r.changes > 0).then(|| StreamFix { content: r.content, resources: adds(&r.resources), changes: r.changes })
        }

        fn overlay(&self, page: usize) -> Option<PageOverlay> {
            let (doc, o) = self.marks.as_ref()?;
            let b = doc.page_boxes(page)?;
            let r = marks_overlay(&b, o);
            let k = |r: Rect| [r.x0, r.y0, r.x1, r.y1];
            use pdfrust_scene::prepress::BoxKind;
            Some(PageOverlay {
                content: r.content,
                resources: adds(&r.resources),
                changes: r.changes,
                media_box: r.media_box.map(k),
                trim_box: Some(k(b.get(BoxKind::Trim).pdf)),
                bleed_box: Some(k(b.get(BoxKind::Bleed).pdf)),
            })
        }
    }

    /// A one-page PDF (100 x 100) with `content`, page `resources` and more
    /// objects numbered from 5 (`extra_page`: more page entries).
    fn pdf(content: &str, resources: &str, extra_page: &str, extra: &[String]) -> Vec<u8> {
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << {resources} >> /Contents 4 0 R {extra_page} >>"),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        ];
        objs.extend(extra.iter().cloned());
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    fn stream_obj(dict: &str, data: &str) -> String {
        format!("<< {dict} /Length {} >>\nstream\n{data}\nendstream", data.len())
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pdfrust-fixups-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Apply `fixes` (and marks) to `bytes`; the result's bytes and report.
    fn run(name: &str, bytes: &[u8], fixes: Fixups, marks: Option<MarkOptions>) -> (Vec<u8>, FixupReport) {
        let d = dir(name);
        let src = d.join("in.pdf");
        std::fs::write(&src, bytes).unwrap();
        let scene = pdfrust_scene::Document::from_bytes(Arc::new(bytes.to_vec())).unwrap();
        let fixer = SceneFixer { fixes, conv: ColorConverter::generic(), marks: marks.map(|o| (scene, o)) };
        let out = d.join("in-fixed.pdf");
        let doc = Doc::open(&src).unwrap();
        let r = apply_fixups(doc, &out, &Options::default(), &Output::default(), &fixer, &Progress::new()).unwrap();
        let data = std::fs::read(&out).unwrap();
        let _ = std::fs::remove_dir_all(&d);
        (data, r)
    }

    fn seps(bytes: &[u8]) -> Separations {
        let d = pdfrust_scene::Document::from_bytes(Arc::new(bytes.to_vec())).unwrap();
        let size = { use pdfrust_core::PageSource as _; d.page_size(0) };
        let req = SepRequest { page: 0, region: Rect::new(0.0, 0.0, size.width, size.height), scale: 1.0, max_pixels: 1 << 20 };
        d.separations(&req, &mut SepCache::new(), &|| false).unwrap()
    }

    /// Plate values by name at a page point (PDF user space, y up, on a
    /// 100 pt page).
    fn at(s: &Separations, x: f64, y: f64) -> Vec<(String, f32)> {
        let v = s.values_at(Point::new(x, 100.0 - y)).unwrap();
        s.plates.iter().zip(v).map(|(p, v)| (p.name.clone(), v)).filter(|(_, v)| *v > 0.0).collect()
    }

    fn plate(s: &Separations, name: &str, x: f64, y: f64) -> f32 {
        at(s, x, y).into_iter().find(|(n, _)| n == name).map_or(0.0, |(_, v)| v)
    }

    #[test]
    fn fixups_parse_resource_objects() {
        let o = parse_object("<< /Type /ExtGState /OP true /op false /OPM 1 /X 0.5 /S (a\\)b) /N null /A [1 /B#20C <0aFF>] >>").unwrap();
        let Obj::Dict(d) = o else { panic!() };
        assert_eq!(d.get(b"OP"), Some(&Obj::Bool(true)));
        assert_eq!(d.get(b"OPM"), Some(&Obj::Int(1)));
        assert_eq!(d.get(b"X"), Some(&Obj::Real(0.5)));
        assert_eq!(d.get(b"S"), Some(&Obj::Str(b"a)b".to_vec())));
        assert_eq!(d.get(b"A"), Some(&Obj::Array(vec![Obj::Int(1), Obj::Name(b"B C".to_vec()), Obj::Str(vec![10, 255])])));
        assert!(parse_object("<< /A").is_none());
    }

    /// RGB becomes CMYK; a CMYK object elsewhere keeps its values.
    #[test]
    fn fixups_rgb_to_cmyk_on_the_page() {
        let src = pdf("1 0 0 rg 0 0 40 40 re f 0.2 0.3 0 0.1 k 60 60 30 30 re f", "", "", &[]);
        let before = seps(&src);
        assert!(before.notes.rgb_converted);
        let (out, r) = run("rgb", &src, Fixups { rgb_to_cmyk: true, ..Default::default() }, None);
        assert_eq!((r.pages_changed, r.changes), (1, 1));
        let after = seps(&out);
        assert!(!after.notes.rgb_converted, "{:?}", after.notes);
        assert!(plate(&after, "Magenta", 20.0, 20.0) > 0.99 && plate(&after, "Yellow", 20.0, 20.0) > 0.99);
        assert_eq!(at(&before, 75.0, 75.0), at(&after, 75.0, 75.0));
    }

    /// A spot colour becomes its CMYK alternate; the spot plate is gone.
    #[test]
    fn fixups_spot_to_process() {
        let cs = "/ColorSpace << /Sp [/Separation /Gold /DeviceCMYK << /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [0 0.4 1 0] /N 1 >>] >>";
        let src = pdf("/Sp cs 1 scn 0 0 40 40 re f 0 0 0 1 k 60 60 30 30 re f", cs, "", &[]);
        let before = seps(&src);
        assert!(plate(&before, "Gold", 20.0, 20.0) > 0.99);
        let (out, _) = run("spot", &src, Fixups { spot_to_process: true, ..Default::default() }, None);
        let after = seps(&out);
        assert_eq!(plate(&after, "Gold", 20.0, 20.0), 0.0);
        assert!((plate(&after, "Magenta", 20.0, 20.0) - 0.4).abs() < 0.01 && plate(&after, "Yellow", 20.0, 20.0) > 0.99);
        assert_eq!(at(&before, 75.0, 75.0), at(&after, 75.0, 75.0));
    }

    /// Black text overprints the cyan under it after the fix.
    #[test]
    fn fixups_black_text_overprint() {
        let res = "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >>";
        let src = pdf("1 0 0 0 k 0 0 100 60 re f 0 0 0 1 k BT /F1 60 Tf 5 10 Td (HH) Tj ET 0 0 1 0 k 80 80 15 15 re f", res, "", &[]);
        let count = |s: &Separations, overprinted: bool| {
            let mut n = 0;
            for y in 0..60 {
                for x in 0..100 {
                    let (k, c) = (plate(s, "Black", x as f64 + 0.5, y as f64 + 0.5), plate(s, "Cyan", x as f64 + 0.5, y as f64 + 0.5));
                    if k > 0.9 && (c > 0.9) == overprinted {
                        n += 1;
                    }
                }
            }
            n
        };
        let before = seps(&src);
        assert!(count(&before, false) > 50, "text knocks out before");
        let (out, r) = run("text", &src, Fixups { black_text_overprint: true, ..Default::default() }, None);
        assert_eq!(r.changes, 2);
        let after = seps(&out);
        assert!(count(&after, true) > 50 && count(&after, false) == 0, "text overprints after");
        assert_eq!(at(&before, 87.0, 87.0), at(&after, 87.0, 87.0));
    }

    /// White that overprinted (and so vanished) knocks out after the fix.
    #[test]
    fn fixups_remove_white_overprint() {
        let res = "/ExtGState << /GOp << /Type /ExtGState /op true /OP true /OPM 1 >> >>";
        let src = pdf("1 0 0 0 k 0 0 100 100 re f q /GOp gs 0 0 0 0 k 20 20 30 30 re f Q", res, "", &[]);
        let before = seps(&src);
        assert!(plate(&before, "Cyan", 35.0, 35.0) > 0.99, "white overprints: invisible");
        let (out, _) = run("white", &src, Fixups { remove_white_overprint: true, ..Default::default() }, None);
        let after = seps(&out);
        assert_eq!(plate(&after, "Cyan", 35.0, 35.0), 0.0, "white knocks out");
        assert_eq!(at(&before, 80.0, 80.0), at(&after, 80.0, 80.0));
    }

    /// RGB inside a form XObject is converted (the form changed in place).
    #[test]
    fn fixups_reach_form_xobjects() {
        let form = stream_obj("/Type /XObject /Subtype /Form /BBox [0 0 100 100]", "0 0 1 rg 0 0 40 40 re f");
        let src = pdf("/Fm0 Do 0 1 0 0 k 60 60 30 30 re f", "/XObject << /Fm0 5 0 R >>", "", &[form]);
        let before = seps(&src);
        assert!(before.notes.rgb_converted);
        let (out, r) = run("form", &src, Fixups { rgb_to_cmyk: true, ..Default::default() }, None);
        assert_eq!((r.forms, r.pages_changed), (1, 0));
        let after = seps(&out);
        assert!(!after.notes.rgb_converted);
        assert!(plate(&after, "Cyan", 20.0, 20.0) > 0.99 && plate(&after, "Magenta", 20.0, 20.0) > 0.99);
        assert_eq!(at(&before, 75.0, 75.0), at(&after, 75.0, 75.0));
    }

    /// RGB in an annotation's appearance stream is converted.
    #[test]
    fn fixups_reach_annotation_appearances() {
        let ap = stream_obj("/Type /XObject /Subtype /Form /BBox [0 0 20 20]", "1 0 0 rg 0 0 20 20 re f");
        let annot = "<< /Type /Annot /Subtype /Square /Rect [10 10 30 30] /F 4 /AP << /N 5 0 R >> >>".to_string();
        let src = pdf("0 0 0 1 k 60 60 30 30 re f", "", "/Annots [6 0 R]", &[ap, annot]);
        let (out, r) = run("annot", &src, Fixups { rgb_to_cmyk: true, ..Default::default() }, None);
        assert_eq!(r.appearances, 1);
        // The appearance now paints CMYK.
        let p = Pdf::new(out.clone()).unwrap();
        let page = &p.pages()[0];
        let annots = page.raw().get::<hayro_syntax::object::Array<'_>>(b"Annots").unwrap();
        let a = annots.iter::<HDict<'_>>().next().unwrap();
        let n = a.get::<HDict<'_>>(b"AP").unwrap().get::<HStream<'_>>(b"N").unwrap();
        let data = String::from_utf8_lossy(&n.decoded().unwrap()).into_owned();
        assert!(data.contains(" k") && !data.contains("rg"), "{data}");
        // The page itself is as it was.
        assert_eq!(at(&seps(&src), 75.0, 75.0), at(&seps(&out), 75.0, 75.0));
    }

    /// Crop marks: the media box grows round them, the trim box stays, the
    /// marks print on every plate (registration), the page content stays.
    #[test]
    fn fixups_marks_enlarge_the_media_box_and_keep_the_trim() {
        let src = pdf("0 1 0 0 k 10 10 80 80 re f", "", "/TrimBox [0 0 100 100]", &[]);
        let o = MarkOptions { crop: true, bleed: false, line_width: 2.0, ..Default::default() };
        let (out, r) = run("marks", &src, Fixups::default(), Some(o));
        assert_eq!(r.pages_changed, 1);
        let d = pdfrust_scene::Document::from_bytes(Arc::new(out.clone())).unwrap();
        let b = d.page_boxes(0).unwrap();
        use pdfrust_scene::prepress::BoxKind;
        let (media, trim) = (b.get(BoxKind::Media).pdf, b.get(BoxKind::Trim).pdf);
        assert_eq!(trim, Rect::new(0.0, 0.0, 100.0, 100.0));
        assert!(media.x0 < -20.0 && media.y0 < -20.0 && media.x1 > 120.0 && media.y1 > 120.0, "{media:?}");
        // The content still sits on the trim: magenta in the middle.
        let s = {
            use pdfrust_core::PageSource as _;
            let size = d.page_size(0);
            let req = SepRequest { page: 0, region: Rect::new(0.0, 0.0, size.width, size.height), scale: 1.0, max_pixels: 1 << 20 };
            d.separations(&req, &mut SepCache::new(), &|| false).unwrap()
        };
        // Page space: user x - media.x0, media.y1 - user y.
        let v = |x: f64, y: f64| {
            let vals = s.values_at(Point::new(x - media.x0, media.y1 - y)).unwrap();
            s.plates.iter().zip(vals).map(|(p, v)| (p.name.clone(), v)).collect::<Vec<_>>()
        };
        assert!(v(50.0, 50.0).iter().any(|(n, x)| n == "Magenta" && *x > 0.99));
        // A crop mark below the lower left corner, on all four plates.
        let off = MarkOptions::default().offset;
        let mark = v(0.0, -(off + 5.0));
        let inked = mark.iter().filter(|(_, x)| *x > 0.3).count();
        assert!(inked >= 4, "{mark:?}");
    }
}
