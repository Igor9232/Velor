//! What a tool adds to or changes in the pages as the writer copies them
//! (part of `writer.rs`): page dictionaries with other boxes, content
//! streams before and after a page's own (stamps), the page's content in a
//! transformation (resizing) with its annotations and the destinations into
//! it transformed the same way, another page's content in a page (replacing
//! pages), and pages made by the tool (n-up sheets, blank and image pages).
//!
//! New objects are described with [`Obj`] and [`Body`]: they may refer to
//! each other ([`Obj::Ref`]), to objects of the input documents (copied by
//! the writer like everything else), and to output pages. They are numbered
//! and written when something written refers to them.

use std::io::{self, Write};

use hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, ObjectIdentifier, Stream};
use hayro_syntax::page::Page;
use rustc_hash::{FxHashMap, FxHashSet};

use super::{attribute, name, string, Fate, OutPage, Patch, Writer, FIRST_PAGE};

pub(crate) use super::catalog::page_label_texts;

/// A PDF object a tool writes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Obj {
    Null,
    Int(i64),
    Real(f64),
    Name(Vec<u8>),
    /// A string (the bytes as they are written).
    Str(Vec<u8>),
    Array(Vec<Obj>),
    Dict(Vec<(Vec<u8>, Obj)>),
    /// New object `k` of the [`Extras`].
    Ref(usize),
    /// The (inherited) value of attribute `key` of page `page` of input
    /// document `doc`, copied (null if it has none).
    PageAttr { doc: usize, page: usize, key: Vec<u8> },
}

impl Obj {
    pub(crate) fn name(s: &str) -> Obj {
        Obj::Name(s.as_bytes().to_vec())
    }

    pub(crate) fn nums(v: &[f64]) -> Obj {
        Obj::Array(v.iter().map(|&x| Obj::Real(x)).collect())
    }
}

/// `s` as the bytes of a PDF text string.
pub(crate) fn text_bytes(s: &str) -> Vec<u8> {
    if s.bytes().all(|b| (0x20..0x7f).contains(&b) || b == b'\n' || b == b'\t') {
        return s.as_bytes().to_vec();
    }
    let mut b = vec![0xFE, 0xFF];
    for u in s.encode_utf16() {
        b.extend_from_slice(&u.to_be_bytes());
    }
    b
}

/// A PDF text string decoded (UTF-16BE or UTF-8 with a byte order mark,
/// else PDFDocEncoding, read as Latin-1 with its special characters).
pub(crate) fn decode_text(b: &[u8]) -> String {
    if b.starts_with(&[0xFE, 0xFF]) {
        let u: Vec<u16> = b[2..].chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect();
        return String::from_utf16_lossy(&u);
    }
    if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    const HIGH: [char; 32] = [
        '\u{2022}', '\u{2020}', '\u{2021}', '\u{2026}', '\u{2014}', '\u{2013}', '\u{0192}', '\u{2044}', '\u{2039}', '\u{203A}',
        '\u{2212}', '\u{2030}', '\u{201E}', '\u{201C}', '\u{201D}', '\u{2018}', '\u{2019}', '\u{201A}', '\u{2122}', '\u{FB01}',
        '\u{FB02}', '\u{0141}', '\u{0152}', '\u{0160}', '\u{0178}', '\u{017D}', '\u{0131}', '\u{0142}', '\u{0153}', '\u{0161}',
        '\u{017E}', '\u{FFFD}',
    ];
    b.iter().map(|&c| if (0x80..0xA0).contains(&c) { HIGH[(c - 0x80) as usize] } else { c as char }).collect()
}

/// A new object: a plain object or a stream (its data as it is written,
/// its dictionary without /Length).
#[derive(Debug, Clone)]
pub(crate) enum Body {
    Obj(Obj),
    Stream(Vec<(Vec<u8>, Obj)>, Vec<u8>),
    Written,
}

impl Body {
    /// A stream with `data` compressed (when that makes it smaller).
    pub(crate) fn flate(mut dict: Vec<(Vec<u8>, Obj)>, data: &[u8]) -> Body {
        match super::deflate(data).filter(|z| z.len() + 20 < data.len()) {
            Some(z) => {
                dict.push((b"Filter".to_vec(), Obj::name("FlateDecode")));
                Body::Stream(dict, z)
            }
            None => Body::Stream(dict, data.to_vec()),
        }
    }
}

/// Where the references of new objects lead.
pub(crate) trait Refs {
    /// Number of new object `k`.
    fn synth(&mut self, k: usize) -> u32;
    /// A page attribute of an input page, serialized; false if not possible.
    fn page_attr(&mut self, buf: &mut Vec<u8>, doc: usize, page: usize, key: &[u8]) -> bool;
}

/// `v` as PDF: integers as integers, other numbers with at most 5 decimals.
pub(crate) fn num(buf: &mut Vec<u8>, v: f64) {
    if !v.is_finite() {
        buf.push(b'0');
        return;
    }
    let r = (v * 100_000.0).round() / 100_000.0;
    if r.fract() == 0.0 && r.abs() < 1e15 {
        let _ = write!(buf, "{}", r as i64);
    } else {
        let s = format!("{r:.5}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        buf.extend_from_slice(if s == "-0" { b"0" } else { s.as_bytes() });
    }
}

pub(crate) fn serialize(buf: &mut Vec<u8>, o: &Obj, r: &mut dyn Refs) {
    match o {
        Obj::Null => buf.extend_from_slice(b"null"),
        Obj::Int(i) => {
            let _ = write!(buf, "{i}");
        }
        Obj::Real(v) => num(buf, *v),
        Obj::Name(n) => name(buf, n),
        Obj::Str(s) => string(buf, s),
        Obj::Array(a) => {
            buf.push(b'[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    buf.push(b' ');
                }
                serialize(buf, x, r);
            }
            buf.push(b']');
        }
        Obj::Dict(d) => {
            buf.extend_from_slice(b"<<");
            entries(buf, d, r);
            buf.extend_from_slice(b" >>");
        }
        Obj::Ref(k) => {
            let n = r.synth(*k);
            let _ = write!(buf, "{n} 0 R");
        }
        Obj::PageAttr { doc, page, key } => {
            if !r.page_attr(buf, *doc, *page, key) {
                buf.extend_from_slice(b"null");
            }
        }
    }
}

pub(crate) fn entries(buf: &mut Vec<u8>, d: &[(Vec<u8>, Obj)], r: &mut dyn Refs) {
    for (k, v) in d {
        buf.push(b' ');
        name(buf, k);
        buf.push(b' ');
        serialize(buf, v, r);
    }
}

/// What happens to the annotations of an edited page.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) enum Annots {
    #[default]
    Keep,
    Drop,
    /// Those whose rectangle meets this one (default user space).
    Within([f64; 4]),
}

/// A page the tool makes: its dictionary (without /Type and /Parent), and
/// the input pages that destinations into lead to it (n-up sheets).
#[derive(Debug, Clone, Default)]
pub(crate) struct Synthetic {
    pub dict: Vec<(Vec<u8>, Obj)>,
    pub stands_for: Vec<(usize, usize)>,
}

/// Changes to one output page.
#[derive(Debug, Clone, Default)]
pub(crate) struct PageEdit {
    /// Written instead of its plan page (which only gives it a document).
    pub synthetic: Option<Synthetic>,
    /// The content (contents, resources, boxes, group, user unit) of this
    /// input page instead of the page's own; annotations, structure and
    /// everything leading to the page stay the page's (replacing pages).
    pub content_from: Option<(usize, usize)>,
    /// Entries set, replacing the page's (own or inherited) ones.
    pub set: Vec<(Vec<u8>, Obj)>,
    /// Entries removed (boxes cleared).
    pub remove: Vec<Vec<u8>>,
    /// Content streams (new objects) drawn before and after the page's own;
    /// with `over` or `transform` the page's own content is put in `q`/`Q`.
    pub under: Vec<Obj>,
    pub over: Vec<Obj>,
    /// The page's content, annotations and the destinations into it in this
    /// transformation (scale and translation only: a, d, e, f matter).
    pub transform: Option<[f64; 6]>,
    /// Resources added: (category, name, value).
    pub resources: Vec<(Vec<u8>, Vec<u8>, Obj)>,
    /// Content streams of the page left out (objects of the content's
    /// document), and resources removed (category, name).
    pub drop_contents: Vec<ObjectIdentifier>,
    pub drop_resources: Vec<(Vec<u8>, Vec<u8>)>,
    pub annots: Annots,
}

impl PageEdit {
    fn changes_content(&self) -> bool {
        !self.under.is_empty() || !self.over.is_empty() || self.transform.is_some() || !self.drop_contents.is_empty()
    }
}

/// A new outline item.
#[derive(Debug, Clone, Default)]
pub(crate) struct Node {
    /// Its title (a PDF text string).
    pub title: Vec<u8>,
    pub target: Target,
    pub open: bool,
    pub color: Option<[f64; 3]>,
    /// /F: 1 italic, 2 bold.
    pub style: u8,
    pub kids: Vec<Node>,
}

/// Where an outline item leads.
#[derive(Debug, Clone, Default)]
pub(crate) enum Target {
    #[default]
    None,
    /// Output page `page`, then the rest of the destination ([/Fit],
    /// [/XYZ null 800 null], ...).
    Page { page: usize, fit: Vec<Obj> },
    /// The destination or action of this outline item of an input document.
    Item(usize, ObjectIdentifier),
}

/// Everything a tool adds; see the module documentation.
#[derive(Debug, Default)]
pub(crate) struct Extras {
    objects: Vec<Body>,
    numbers: Vec<Option<u32>>,
    pending: Vec<usize>,
    /// By output page index.
    pages: FxHashMap<usize, PageEdit>,
    transforms: FxHashMap<usize, [f64; 6]>,
    synthetic: FxHashSet<usize>,
    annots: FxHashMap<usize, Annots>,
    /// The outline of the new document, instead of the one made from the
    /// inputs' outlines.
    pub outline: Option<Vec<Node>>,
    /// Shared `q` and `Q` content streams.
    wrap: Option<(usize, usize)>,
    page_total: usize,
    /// New layers (optional content groups, new objects), on by default,
    /// added to the new catalog's `/OCProperties`.
    pub layers: Vec<usize>,
}

impl Extras {
    /// A new object; refer to it with `Obj::Ref`.
    pub(crate) fn add(&mut self, b: Body) -> usize {
        self.objects.push(b);
        self.numbers.push(None);
        self.objects.len() - 1
    }

    /// The changes to output page `i`.
    pub(crate) fn page(&mut self, i: usize) -> &mut PageEdit {
        self.pages.entry(i).or_default()
    }

    fn wrap_streams(&mut self) -> (usize, usize) {
        if let Some(w) = self.wrap {
            return w;
        }
        let q = self.add(Body::Stream(Vec::new(), WRAP_Q.to_vec()));
        let qq = self.add(Body::Stream(Vec::new(), WRAP_END.to_vec()));
        self.wrap = Some((q, qq));
        (q, qq)
    }

    /// The objects and pages are written by the writer; what is left of new
    /// objects (for writers of whole new files, `create.rs`).
    pub(crate) fn take_objects(&mut self) -> Vec<Body> {
        std::mem::take(&mut self.objects)
    }
}

/// The content streams that put a page's own content in `q` ... `Q` (a
/// comment marks them as PDFRUST's).
pub(crate) const WRAP_Q: &[u8] = b"q %PDFRUST\n";
pub(crate) const WRAP_END: &[u8] = b"\n%PDFRUST\nQ\n";

/// `p` transformed by `m`.
pub(crate) fn apply(m: &[f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

/// A rectangle transformed by `m` (its bounding box).
pub(crate) fn apply_rect(m: &[f64; 6], r: [f64; 4]) -> [f64; 4] {
    let pts = [apply(m, r[0], r[1]), apply(m, r[2], r[1]), apply(m, r[0], r[3]), apply(m, r[2], r[3])];
    let xs = pts.iter().map(|p| p.0);
    let ys = pts.iter().map(|p| p.1);
    [
        xs.clone().fold(f64::INFINITY, f64::min),
        ys.clone().fold(f64::INFINITY, f64::min),
        xs.fold(f64::NEG_INFINITY, f64::max),
        ys.fold(f64::NEG_INFINITY, f64::max),
    ]
}

/// The numbers of an array (`None` for a non-number item).
fn numbers(a: &Array<'_>) -> Vec<Option<f64>> {
    a.iter::<Object<'_>>().map(|o| o.into_number().map(|n| n.as_f64())).collect()
}

fn rect_of(d: &Dict<'_>) -> Option<[f64; 4]> {
    let v: Vec<f64> = numbers(&d.get::<Array<'_>>(b"Rect")?).into_iter().flatten().collect();
    (v.len() == 4).then(|| [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])])
}

fn meets(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// Coordinates of an annotation in `m`: the entries to set.
fn annot_geometry(d: &Dict<'_>, m: &[f64; 6]) -> Vec<(&'static [u8], Vec<u8>)> {
    let mut out = Vec::new();
    let pairs = |v: &[Option<f64>]| -> Vec<u8> {
        let mut b = b"[".to_vec();
        for (i, c) in v.chunks(2).enumerate() {
            if let [Some(x), Some(y)] = c {
                let (x, y) = apply(m, *x, *y);
                if i > 0 {
                    b.push(b' ');
                }
                num(&mut b, x);
                b.push(b' ');
                num(&mut b, y);
            }
        }
        b.push(b']');
        b
    };
    if let Some(r) = rect_of(d) {
        let r = apply_rect(m, r);
        let mut b = b"[".to_vec();
        for (i, v) in r.iter().enumerate() {
            if i > 0 {
                b.push(b' ');
            }
            num(&mut b, *v);
        }
        b.push(b']');
        out.push((&b"Rect"[..], b));
    }
    for key in [&b"QuadPoints"[..], b"Vertices", b"L", b"CL"] {
        if let Some(a) = d.get::<Array<'_>>(key) {
            let k: &'static [u8] = match key {
                b"QuadPoints" => b"QuadPoints",
                b"Vertices" => b"Vertices",
                b"L" => b"L",
                _ => b"CL",
            };
            out.push((k, pairs(&numbers(&a))));
        }
    }
    if let Some(ink) = d.get::<Array<'_>>(b"InkList") {
        let mut b = b"[".to_vec();
        for stroke in ink.iter::<Array<'_>>() {
            b.push(b' ');
            b.extend_from_slice(&pairs(&numbers(&stroke)));
        }
        b.extend_from_slice(b" ]");
        out.push((&b"InkList"[..], b));
    }
    if let Some(rd) = d.get::<Array<'_>>(b"RD") {
        let v: Vec<f64> = numbers(&rd).into_iter().flatten().collect();
        if v.len() == 4 {
            let mut b = b"[".to_vec();
            for (i, (x, s)) in v.iter().zip([m[0], m[3], m[0], m[3]]).enumerate() {
                if i > 0 {
                    b.push(b' ');
                }
                num(&mut b, x * s.abs());
            }
            b.push(b']');
            out.push((&b"RD"[..], b));
        }
    }
    out
}

/// The coordinates of an explicit destination after its page's fit
/// keyword, transformed by `m` (scale and translation).
pub(crate) fn transform_dest_args(fit: &[u8], args: &[Option<f64>], m: &[f64; 6]) -> Vec<Option<f64>> {
    let x = |v: Option<f64>| v.map(|v| m[0] * v + m[4]);
    let y = |v: Option<f64>| v.map(|v| m[3] * v + m[5]);
    let mut out: Vec<Option<f64>> = args.to_vec();
    match fit {
        b"XYZ" => {
            if let Some(v) = out.get_mut(0) {
                *v = x(*v);
            }
            if let Some(v) = out.get_mut(1) {
                *v = y(*v);
            }
        }
        b"FitH" | b"FitBH" => {
            if let Some(v) = out.get_mut(0) {
                *v = y(*v);
            }
        }
        b"FitV" | b"FitBV" => {
            if let Some(v) = out.get_mut(0) {
                *v = x(*v);
            }
        }
        b"FitR" if out.len() >= 4 => {
            out[0] = x(out[0]);
            out[1] = y(out[1]);
            out[2] = x(out[2]);
            out[3] = y(out[3]);
        }
        _ => {}
    }
    out
}

/// Writes the rest of an explicit destination array (after the page) with
/// its coordinates transformed.
pub(crate) fn dest_tail(buf: &mut Vec<u8>, items: &[Object<'_>], m: &[f64; 6]) {
    let fit: Vec<u8> = match items.first() {
        Some(Object::Name(n)) => n.to_vec(),
        _ => Vec::new(),
    };
    let args: Vec<Option<f64>> = items.iter().skip(1).map(|o| o.clone().into_number().map(|n| n.as_f64())).collect();
    let t = transform_dest_args(&fit, &args, m);
    buf.push(b' ');
    name(buf, &fit);
    for v in t {
        buf.push(b' ');
        match v {
            Some(v) => num(buf, v),
            None => buf.extend_from_slice(b"null"),
        }
    }
}

struct Ctx<'w, 'a, W: Write> {
    w: &'w mut Writer<'a, W>,
    x: &'w mut Extras,
}

impl<W: Write> Refs for Ctx<'_, '_, W> {
    fn synth(&mut self, k: usize) -> u32 {
        if let Some(n) = self.x.numbers[k] {
            return n;
        }
        let n = self.w.alloc();
        self.x.numbers[k] = Some(n);
        self.x.pending.push(k);
        n
    }

    fn page_attr(&mut self, buf: &mut Vec<u8>, doc: usize, page: usize, key: &[u8]) -> bool {
        let Some(d) = self.w.docs.get(doc).copied() else { return false };
        let Some(p) = d.pdf().pages().get(page) else { return false };
        match attribute(d, p.raw(), key) {
            Some(v) => {
                self.w.value(buf, doc as u32, 0, &v);
                true
            }
            None => false,
        }
    }
}

impl<'a, W: Write> Writer<'a, W> {
    /// Write the pages and objects of `extras` with the output.
    pub(crate) fn with_extras(mut self, extras: Extras) -> Self {
        self.extras = Some(extras);
        self
    }

    /// Whether output page `num` is changed (then [`Writer::extra_page`]
    /// writes it).
    pub(super) fn edited(&mut self, num: u32) -> Option<PageEdit> {
        let i = num.checked_sub(FIRST_PAGE)? as usize;
        self.extras.as_mut()?.pages.remove(&i)
    }

    /// The transformation of output page object `num`, if it has one.
    pub(super) fn page_transform(&self, num: u32) -> Option<[f64; 6]> {
        let i = num.checked_sub(FIRST_PAGE)? as usize;
        self.extras.as_ref()?.transforms.get(&i).copied()
    }

    /// Serialize `o` (numbering the new objects it refers to; they are
    /// written by [`Writer::flush_extras`]).
    pub(super) fn serialize_extra(&mut self, buf: &mut Vec<u8>, o: &Obj) {
        let Some(mut x) = self.extras.take() else {
            buf.extend_from_slice(b"null");
            return;
        };
        serialize(buf, o, &mut Ctx { w: self, x: &mut x });
        self.extras = Some(x);
    }

    /// Write the new objects that were referred to.
    pub(super) fn flush_extras(&mut self) -> io::Result<()> {
        let Some(mut x) = self.extras.take() else { return Ok(()) };
        let r = flush(&mut Ctx { w: self, x: &mut x });
        self.extras = Some(x);
        r
    }

    /// Before the pages are written (from `prepare_forms`): which pages are
    /// made by the tool and which are transformed; destinations into pages
    /// a sheet stands for lead to the sheet.
    pub(super) fn prepare_extras(&mut self, pages: &[OutPage]) {
        let Some(x) = self.extras.as_mut() else { return };
        x.page_total = pages.len();
        let mut stands: Vec<(usize, usize, usize)> = Vec::new();
        for (&i, e) in &x.pages {
            if let Some(t) = e.transform {
                x.transforms.insert(i, t);
            }
            if e.annots != Annots::Keep {
                x.annots.insert(i, e.annots);
            }
            if let Some(s) = &e.synthetic {
                x.synthetic.insert(i);
                stands.extend(s.stands_for.iter().map(|&(d, p)| (i, d, p)));
            }
        }
        let synthetic: Vec<usize> = x.synthetic.iter().copied().collect();
        for i in synthetic {
            let Some(p) = pages.get(i) else { continue };
            let num = FIRST_PAGE + i as u32;
            if let Some(id) = self.docs[p.doc].page_id(p.page) {
                if let Some(v) = self.kept[p.doc].get_mut(&id) {
                    v.retain(|n| *n != num);
                    if v.is_empty() {
                        self.kept[p.doc].remove(&id);
                    }
                }
            }
        }
        stands.sort_unstable();
        for (i, d, p) in stands {
            if let Some(id) = self.docs.get(d).and_then(|doc| doc.page_id(p)) {
                self.kept[d].entry(id).or_insert_with(|| vec![FIRST_PAGE + i as u32]);
            }
        }
    }

    /// Whether output page `i`'s annotation `a` is written (for the form
    /// fields, before the pages are written).
    pub(super) fn keeps_annot(&self, i: usize, a: &Dict<'a>) -> bool {
        let Some(x) = &self.extras else { return true };
        if x.synthetic.contains(&i) {
            return false;
        }
        match x.annots.get(&i) {
            None | Some(Annots::Keep) => true,
            Some(Annots::Drop) => false,
            Some(Annots::Within(r)) => rect_of(a).is_none_or(|a| meets(a, *r)),
        }
    }

    /// Write output page `num` with its changes.
    pub(super) fn extra_page(&mut self, num: u32, parent: u32, p: &OutPage, occ: u32, e: PageEdit) -> io::Result<()> {
        let mut x = self.extras.take().unwrap_or_default();
        let r = self.extra_page_in(&mut x, num, parent, p, occ, e);
        self.extras = Some(x);
        r?;
        self.flush_extras()
    }

    fn extra_page_in(&mut self, x: &mut Extras, num: u32, parent: u32, p: &OutPage, occ: u32, e: PageEdit) -> io::Result<()> {
        let doc = p.doc as u32;
        let d: &'a crate::source::Doc = self.docs[p.doc];
        let mut buf = Vec::new();
        write!(buf, "<< /Type /Page /Parent {parent} 0 R")?;
        if let Some(s) = &e.synthetic {
            entries(&mut buf, &s.dict, &mut Ctx { w: self, x });
            buf.extend_from_slice(b" >>");
            return self.put(num, &buf);
        }
        let pages = d.pdf().pages();
        let page: &'a Page<'a> = &pages[p.page];
        let raw = page.raw();
        let (cdoc, cpage) = e.content_from.unwrap_or((p.doc, p.page));
        let cd: &'a crate::source::Doc = self.docs[cdoc];
        let cpages = cd.pdf().pages();
        let content_page: &'a Page<'a> = &cpages[cpage];
        let craw = content_page.raw();
        let foreign = e.content_from.is_some();

        let mut annots = Vec::new();
        self.extra_annots(x, &mut annots, doc, page, occ, e.annots, e.transform)?;

        let set_keys: Vec<&[u8]> = e.set.iter().map(|(k, _)| k.as_slice()).collect();
        let removed = |k: &[u8]| set_keys.contains(&k) || e.remove.iter().any(|r| r.as_slice() == k);
        let mut skip: Vec<&[u8]> = vec![b"Type", b"Parent", b"Annots", b"Resources", b"MediaBox", b"CropBox", b"Rotate"];
        if !self.keep_beads {
            skip.push(b"B");
        }
        const CONTENT_KEYS: [&[u8]; 6] = [b"Contents", b"TrimBox", b"BleedBox", b"ArtBox", b"Group", b"UserUnit"];
        if foreign {
            skip.extend_from_slice(&CONTENT_KEYS);
        } else if e.changes_content() {
            skip.push(b"Contents");
        }
        skip.extend(set_keys.iter().copied());
        skip.extend(e.remove.iter().map(|k| k.as_slice()));
        self.entries(&mut buf, doc, occ, raw, &skip);
        if foreign {
            for k in CONTENT_KEYS {
                if removed(k) || (k == b"Contents" && e.changes_content()) {
                    continue;
                }
                if let Some(v) = craw.get_raw::<Object<'a>>(k) {
                    buf.push(b' ');
                    name(&mut buf, k);
                    buf.push(b' ');
                    self.value(&mut buf, cdoc as u32, occ, &v);
                }
            }
        }
        // Resources, merged with what the tool adds.
        if !removed(b"Resources") {
            let res = attribute(cd, craw, b"Resources");
            if e.resources.is_empty() && e.drop_resources.is_empty() {
                if let Some(res) = res {
                    buf.extend_from_slice(b" /Resources ");
                    self.value(&mut buf, cdoc as u32, occ, &res);
                }
            } else {
                let dict = res.and_then(|v| match v {
                    MaybeRef::NotRef(Object::Dict(d)) => Some(d),
                    MaybeRef::Ref(r) => cd.pdf().xref().get::<Dict<'a>>(r.into()),
                    _ => None,
                });
                buf.extend_from_slice(b" /Resources <<");
                let mut cats: Vec<&[u8]> = e.resources.iter().map(|r| r.0.as_slice()).collect();
                cats.extend(e.drop_resources.iter().map(|r| r.0.as_slice()));
                cats.sort_unstable();
                cats.dedup();
                if let Some(dict) = &dict {
                    self.entries(&mut buf, cdoc as u32, occ, dict, &cats);
                }
                for cat in cats {
                    let own = dict.as_ref().and_then(|d| d.get::<Dict<'a>>(cat));
                    let adds: Vec<&(Vec<u8>, Vec<u8>, Obj)> = e.resources.iter().filter(|r| r.0.as_slice() == cat).collect();
                    let mut skip: Vec<&[u8]> = e.drop_resources.iter().filter(|r| r.0.as_slice() == cat).map(|r| r.1.as_slice()).collect();
                    skip.extend(adds.iter().map(|a| a.1.as_slice()));
                    let mut inner = Vec::new();
                    if let Some(own) = &own {
                        self.entries(&mut inner, cdoc as u32, occ, own, &skip);
                    }
                    for (_, n, v) in adds {
                        inner.push(b' ');
                        name(&mut inner, n);
                        inner.push(b' ');
                        serialize(&mut inner, v, &mut Ctx { w: self, x });
                    }
                    if inner.is_empty() {
                        continue;
                    }
                    buf.push(b' ');
                    name(&mut buf, cat);
                    buf.extend_from_slice(b" <<");
                    buf.extend_from_slice(&inner);
                    buf.extend_from_slice(b" >>");
                }
                buf.extend_from_slice(b" >>");
            }
        }
        if !removed(b"MediaBox") {
            buf.extend_from_slice(b" /MediaBox ");
            match attribute(cd, craw, b"MediaBox") {
                Some(m) => self.value(&mut buf, cdoc as u32, occ, &m),
                None => super::rect(&mut buf, content_page.media_box()),
            }
        }
        if !removed(b"CropBox") {
            if let Some(c) = attribute(cd, craw, b"CropBox") {
                buf.extend_from_slice(b" /CropBox ");
                self.value(&mut buf, cdoc as u32, occ, &c);
            }
        }
        if !removed(b"Rotate") {
            match p.rotate {
                Some(r) => write!(buf, " /Rotate {}", r.rem_euclid(360))?,
                None => {
                    if let Some(r) = attribute(cd, craw, b"Rotate") {
                        buf.extend_from_slice(b" /Rotate ");
                        self.value(&mut buf, cdoc as u32, occ, &r);
                    }
                }
            }
        }
        if e.changes_content() {
            buf.extend_from_slice(b" /Contents [");
            for o in &e.under {
                buf.push(b' ');
                serialize(&mut buf, o, &mut Ctx { w: self, x });
            }
            let wrap = !e.over.is_empty() || e.transform.is_some();
            let (q, qq) = if wrap { x.wrap_streams() } else { (0, 0) };
            if wrap {
                buf.push(b' ');
                match e.transform {
                    Some(m) => {
                        let mut data = WRAP_Q.to_vec();
                        for v in m {
                            crate::writer::extras::num(&mut data, v);
                            data.push(b' ');
                        }
                        data.extend_from_slice(b"cm\n");
                        let k = x.add(Body::Stream(Vec::new(), data));
                        serialize(&mut buf, &Obj::Ref(k), &mut Ctx { w: self, x });
                    }
                    None => serialize(&mut buf, &Obj::Ref(q), &mut Ctx { w: self, x }),
                }
            }
            for item in content_items(cd, craw) {
                if let MaybeRef::Ref(r) = &item {
                    if e.drop_contents.contains(&ObjectIdentifier::from(*r)) {
                        continue;
                    }
                }
                buf.push(b' ');
                self.value(&mut buf, cdoc as u32, occ, &item);
            }
            if wrap {
                buf.push(b' ');
                serialize(&mut buf, &Obj::Ref(qq), &mut Ctx { w: self, x });
            }
            for o in &e.over {
                buf.push(b' ');
                serialize(&mut buf, o, &mut Ctx { w: self, x });
            }
            buf.extend_from_slice(b" ]");
        }
        entries(&mut buf, &e.set, &mut Ctx { w: self, x });
        if !annots.is_empty() {
            buf.extend_from_slice(b" /Annots [");
            buf.extend_from_slice(&annots);
            buf.extend_from_slice(b" ]");
        }
        buf.extend_from_slice(b" >>");
        self.put(num, &buf)
    }

    /// The annotations of an edited page that stay (see
    /// `Writer::annotations`), their coordinates in the page's
    /// transformation, links into transformed pages retargeted.
    #[allow(clippy::too_many_arguments)]
    fn extra_annots(
        &mut self,
        x: &mut Extras,
        out: &mut Vec<u8>,
        doc: u32,
        page: &'a Page<'a>,
        occ: u32,
        policy: Annots,
        transform: Option<[f64; 6]>,
    ) -> io::Result<()> {
        if policy == Annots::Drop {
            return Ok(());
        }
        let d: &'a crate::source::Doc = self.docs[doc as usize];
        let Some(list) = page.raw().get::<Array<'a>>(b"Annots") else { return Ok(()) };
        for item in list.raw_iter() {
            let (id, dict) = match item {
                MaybeRef::Ref(r) => {
                    let id: ObjectIdentifier = r.into();
                    match d.pdf().xref().get::<Dict<'a>>(id) {
                        Some(dict) => (Some(id), dict),
                        None => continue,
                    }
                }
                MaybeRef::NotRef(Object::Dict(dict)) => (None, dict),
                MaybeRef::NotRef(_) => continue,
            };
            if let Annots::Within(r) = policy {
                if rect_of(&dict).is_some_and(|a| !meets(a, r)) {
                    continue;
                }
            }
            let aocc = match id {
                Some(id) if occ > 0 && self.annots[doc as usize].contains(&id) => occ,
                _ => 0,
            };
            if let Some(id) = id {
                if let Some(&n) = self.map.get(&(doc, id, aocc)) {
                    write!(out, " {n} 0 R")?;
                    continue;
                }
            }
            let fate = self.fate(doc, aocc, &dict);
            if matches!(fate, Fate::Drop) {
                continue;
            }
            let mut set: Vec<(&'static [u8], Vec<u8>)> = transform.map(|m| annot_geometry(&dict, &m)).unwrap_or_default();
            let mut remove: Vec<&'static [u8]> = Vec::new();
            // A link into a transformed page: its destination transformed.
            let dest = match &fate {
                Fate::Retarget(dest) => Some(dest.clone()),
                _ => link_dest(&dict),
            };
            if let Some(Object::Array(arr)) = &dest {
                if let Some(b) = self.transformed_dest(x, doc, aocc, arr) {
                    set.push((b"Dest", b));
                    remove.push(b"A");
                }
            }
            let retarget = match fate {
                Fate::Retarget(dest) if !set.iter().any(|s| s.0 == b"Dest") => Some(dest),
                _ => None,
            };
            match id {
                Some(id) => {
                    let key = (doc, id, aocc);
                    let n = self.allocate(key);
                    if let Some(dest) = retarget {
                        let mut b = Vec::new();
                        self.retargeted(&mut b, doc, aocc, &dict, &dest);
                        // Retargeted links are written here; the geometry
                        // goes in by patching a copy.
                        if set.is_empty() {
                            self.put(n, &b)?;
                        } else {
                            let mut b = b"<<".to_vec();
                            let mut skip: Vec<&[u8]> = vec![b"Dest", b"A"];
                            skip.extend(set.iter().map(|s| s.0));
                            self.entries(&mut b, doc, aocc, &dict, &skip);
                            for (k, v) in &set {
                                b.push(b' ');
                                name(&mut b, k);
                                b.push(b' ');
                                b.extend_from_slice(v);
                            }
                            b.extend_from_slice(b" /Dest ");
                            self.object(&mut b, doc, aocc, &dest);
                            b.extend_from_slice(b" >>");
                            self.put(n, &b)?;
                        }
                    } else {
                        if !set.is_empty() || !remove.is_empty() {
                            let patch = self.patches.entry(key).or_insert_with(Patch::default);
                            patch.set.extend(set);
                            patch.remove.extend(remove);
                        }
                        self.queue.push((doc, id, n, aocc));
                    }
                    write!(out, " {n} 0 R")?;
                }
                None => {
                    let mut b = b"<<".to_vec();
                    let mut skip: Vec<&[u8]> = remove.clone();
                    skip.extend(set.iter().map(|s| s.0));
                    if retarget.is_some() {
                        skip.extend_from_slice(&[b"Dest", b"A"]);
                    }
                    self.entries(&mut b, doc, aocc, &dict, &skip);
                    for (k, v) in &set {
                        b.push(b' ');
                        name(&mut b, k);
                        b.push(b' ');
                        b.extend_from_slice(v);
                    }
                    if let Some(dest) = retarget {
                        b.extend_from_slice(b" /Dest ");
                        self.object(&mut b, doc, aocc, &dest);
                    }
                    b.extend_from_slice(b" >>");
                    out.push(b' ');
                    out.extend_from_slice(&b);
                }
            }
        }
        Ok(())
    }

    /// An explicit destination of `doc` whose page is transformed in the
    /// output, written with its coordinates transformed.
    fn transformed_dest(&mut self, x: &Extras, doc: u32, occ: u32, arr: &Array<'a>) -> Option<Vec<u8>> {
        let mut items = arr.raw_iter();
        let MaybeRef::Ref(r) = items.next()? else { return None };
        let n = self.map_ref(doc, r.into(), occ)?;
        let m = *x.transforms.get(&(n.checked_sub(FIRST_PAGE)? as usize))?;
        let rest: Vec<Object<'a>> = arr.iter::<Object<'a>>().skip(1).collect();
        let mut b = Vec::new();
        write!(b, "[{n} 0 R").ok()?;
        dest_tail(&mut b, &rest, &m);
        b.push(b']');
        Some(b)
    }
}

/// The explicit destination of a link annotation (/Dest or a GoTo action).
fn link_dest<'a>(d: &Dict<'a>) -> Option<Object<'a>> {
    if d.get::<Name<'_>>(b"Subtype").as_deref() != Some(b"Link".as_slice()) {
        return None;
    }
    if d.contains_key(b"Dest") {
        return d.get::<Object<'a>>(b"Dest");
    }
    let a = d.get::<Dict<'a>>(b"A")?;
    (a.get::<Name<'_>>(b"S").as_deref() == Some(b"GoTo".as_slice())).then(|| a.get::<Object<'a>>(b"D")).flatten()
}

/// The items of a page's /Contents: its stream, or the items of its array.
fn content_items<'a>(d: &'a crate::source::Doc, page: &Dict<'a>) -> Vec<MaybeRef<Object<'a>>> {
    match page.get_raw::<Object<'a>>(b"Contents") {
        Some(MaybeRef::Ref(r)) => match d.pdf().xref().get::<Object<'a>>(r.into()) {
            Some(Object::Array(a)) => a.raw_iter().collect(),
            Some(Object::Stream(_)) => vec![MaybeRef::Ref(r)],
            _ => Vec::new(),
        },
        Some(MaybeRef::NotRef(Object::Array(a))) => a.raw_iter().collect(),
        _ => Vec::new(),
    }
}

/// The content streams of a page: (object, decoded data).
pub(crate) fn page_contents(d: &crate::source::Doc, page: usize) -> Vec<(Option<ObjectIdentifier>, Vec<u8>)> {
    let pages = d.pdf().pages();
    let Some(p) = pages.get(page) else { return Vec::new() };
    content_items(d, p.raw())
        .into_iter()
        .filter_map(|item| {
            let (id, s) = match item {
                MaybeRef::Ref(r) => (Some(ObjectIdentifier::from(r)), d.pdf().xref().get::<Stream<'_>>(r.into())?),
                MaybeRef::NotRef(_) => return None,
            };
            Some((id, s.decoded().map(|c| c.into_owned()).unwrap_or_default()))
        })
        .collect()
}

fn flush<W: Write>(c: &mut Ctx<'_, '_, W>) -> io::Result<()> {
    while let Some(k) = c.x.pending.pop() {
        let n = c.x.numbers[k].expect("numbered");
        let body = std::mem::replace(&mut c.x.objects[k], Body::Written);
        let mut buf = Vec::new();
        match body {
            Body::Obj(o) => {
                serialize(&mut buf, &o, c);
                c.w.put(n, &buf)?;
            }
            Body::Stream(dict, data) => {
                buf.extend_from_slice(b"<<");
                entries(&mut buf, &dict, c);
                write!(buf, " /Length {} >>", data.len())?;
                c.w.put_stream(n, &buf, &data)?;
            }
            Body::Written => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_destinations() {
        let mut b = Vec::new();
        num(&mut b, 1.0 / 3.0);
        b.push(b' ');
        num(&mut b, -0.000001);
        b.push(b' ');
        num(&mut b, 12.5);
        assert_eq!(b, b"0.33333 0 12.5");
        let m = [0.5, 0.0, 0.0, 0.5, 10.0, 20.0];
        assert_eq!(transform_dest_args(b"XYZ", &[Some(100.0), Some(200.0), None], &m), [Some(60.0), Some(120.0), None]);
        assert_eq!(transform_dest_args(b"FitH", &[Some(100.0)], &m), [Some(70.0)]);
        assert_eq!(apply_rect(&m, [0.0, 0.0, 10.0, 10.0]), [10.0, 20.0, 15.0, 25.0]);
        assert_eq!(decode_text(&text_bytes("Čćđ")), "Čćđ");
        assert_eq!(decode_text(b"Plain"), "Plain");
    }
}
