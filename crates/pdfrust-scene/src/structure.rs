//! Tagged PDF: the logical structure tree (`/StructTreeRoot`) with its
//! standard types (through `/RoleMap`), alternate descriptions and
//! content references, the marked-content ids of each page mapped to their
//! structure elements, and the text of a page in logical (reading) order.
//!
//! The tree is read from objects only and bounded ([`MAX_ELEMENTS`]
//! elements, [`MAX_KIDS`] references, [`MAX_DEPTH`] levels, every element
//! once). Reading-order text interprets the page once, splitting its text
//! by marked-content id (`/MCID` of `BDC`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use hayro_interpret::font::GlyphRun;
use hayro_interpret::hayro_syntax::object::String as PdfString;
use hayro_interpret::hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, ObjectIdentifier};
use hayro_interpret::{BlendMode, ClipPath, Device, DrawMode, DrawProps, Image, ImageDrawProps, SoftMask, interpret_page};
use pdfrust_core::SourceError;
use pdfrust_core::kurbo::{BezPath, Rect};

use crate::nav::{Nav, text_string};
use crate::text::{PageText, TextDevice};

/// Structure elements read at most.
pub const MAX_ELEMENTS: usize = 200_000;
/// Kids (elements and content references) read at most in all.
pub const MAX_KIDS: usize = 1_000_000;
/// Nesting followed at most.
pub const MAX_DEPTH: usize = 128;
/// Role map steps followed at most (a role mapped to itself, or in a ring).
const MAX_ROLE_STEPS: usize = 16;
/// Characters kept of an alternate description, actual text, title.
const MAX_TEXT_CHARS: usize = 16 * 1024;

/// The standard structure types of PDF 1.7 and PDF 2.0.
const STANDARD: &[&str] = &[
    "Document", "DocumentFragment", "Part", "Art", "Sect", "Div", "Aside", "BlockQuote", "Caption", "TOC", "TOCI", "Index",
    "NonStruct", "Private", "Title", "FENote", "P", "H", "H1", "H2", "H3", "H4", "H5", "H6", "L", "LI", "Lbl", "LBody",
    "Table", "TR", "TH", "TD", "THead", "TBody", "TFoot", "Span", "Quote", "Note", "Reference", "BibEntry", "Code", "Link",
    "Annot", "Ruby", "RB", "RT", "RP", "Warichu", "WT", "WP", "Figure", "Formula", "Form", "Sub", "Em", "Strong", "Artifact",
];

/// Types that do not start a block of their own in reading order.
const INLINE: &[&str] = &[
    "Span", "Quote", "Note", "Reference", "BibEntry", "Code", "Link", "Annot", "Ruby", "RB", "RT", "RP", "Warichu", "WT", "WP",
    "Lbl", "LBody", "Em", "Strong", "Sub", "Form", "NonStruct", "Private",
];

fn is_standard(t: &str) -> bool {
    STANDARD.contains(&t) || (t.len() > 1 && t.starts_with('H') && t[1..].bytes().all(|b| b.is_ascii_digit()) && !t[1..].starts_with('0'))
}

/// A kid of a structure element.
#[derive(Debug, Clone, PartialEq)]
pub enum StructKid {
    /// Another element (index into [`StructTree::elements`]).
    Element(usize),
    /// Marked content `mcid` of a page's content stream, or of a form
    /// XObject's (`in_xobject`: `/Stm`; such ids are not mapped to the
    /// page).
    Content { page: Option<usize>, mcid: i64, in_xobject: bool },
    /// A whole object: an annotation (`subtype` its `/Subtype`, `Link`,
    /// `Widget`, ...) or an XObject.
    Object { page: Option<usize>, subtype: Option<String> },
}

/// Attributes (`/A`) of the standard owners that matter for reading:
/// tables, lists, layout.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StructAttributes {
    /// `/Table /RowSpan`, `/ColSpan`.
    pub row_span: Option<u32>,
    pub col_span: Option<u32>,
    /// `/Table /Scope`: Row, Column, Both.
    pub scope: Option<String>,
    /// `/Table /Headers`: ids of the header cells.
    pub headers: Vec<String>,
    /// `/Table /Summary`.
    pub summary: Option<String>,
    /// `/List /ListNumbering`: None, Disc, Circle, Square, Decimal,
    /// UpperRoman, LowerRoman, UpperAlpha, LowerAlpha, ...
    pub list_numbering: Option<String>,
    /// `/Layout /Placement`: Block, Inline, Before, Start, End.
    pub placement: Option<String>,
    /// `/Layout /BBox` (user space of its page).
    pub bbox: Option<[f64; 4]>,
}

/// One structure element.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StructElement {
    /// `/S` as written.
    pub raw_type: String,
    /// The standard type it maps to through the role map (`None`: none).
    pub standard_type: Option<String>,
    pub parent: Option<usize>,
    /// `/ID`.
    pub id: Option<String>,
    /// `/T`.
    pub title: Option<String>,
    pub lang: Option<String>,
    /// `/Alt`: the alternate description (figures, formulas).
    pub alt: Option<String>,
    /// `/ActualText`: the text the content stands for.
    pub actual_text: Option<String>,
    /// `/E`: the expansion of an abbreviation.
    pub expansion: Option<String>,
    /// `/Pg`: the page of its content (inherited by its kids).
    pub page: Option<usize>,
    pub kids: Vec<StructKid>,
    pub attributes: StructAttributes,
}

impl StructElement {
    /// The standard type, else the type as written.
    pub fn kind(&self) -> &str {
        self.standard_type.as_deref().unwrap_or(&self.raw_type)
    }

    /// 1 to 6 (or more, PDF 2.0) for `H1`..`Hn`; `Some(0)` for `H`
    /// (a heading whose level follows from nesting).
    pub fn heading_level(&self) -> Option<u32> {
        let k = self.kind();
        if k == "H" {
            return Some(0);
        }
        k.strip_prefix('H').filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).and_then(|n| n.parse().ok())
    }

    pub fn is_figure(&self) -> bool {
        matches!(self.kind(), "Figure" | "Formula")
    }

    pub fn is_table(&self) -> bool {
        self.kind() == "Table"
    }

    /// `TH` or `TD`.
    pub fn is_table_cell(&self) -> bool {
        matches!(self.kind(), "TH" | "TD")
    }

    pub fn is_list(&self) -> bool {
        self.kind() == "L"
    }

    pub fn is_list_item(&self) -> bool {
        self.kind() == "LI"
    }

    pub fn is_link(&self) -> bool {
        self.kind() == "Link"
    }

    /// Does not start a block of its own in reading order.
    pub fn is_inline(&self) -> bool {
        INLINE.contains(&self.kind()) || self.attributes.placement.as_deref() == Some("Inline")
    }
}

/// The structure tree of a tagged document.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StructTree {
    pub elements: Vec<StructElement>,
    /// The top-level elements (`/K` of the root), in order.
    pub roots: Vec<usize>,
    /// `/RoleMap` as written.
    pub role_map: Vec<(String, String)>,
    /// A limit was reached; the tree is incomplete.
    pub truncated: bool,
    /// Page → (mcid, element) in logical order.
    page_mcids: HashMap<usize, Vec<(i64, usize)>>,
    mcid_owner: HashMap<(usize, i64), usize>,
}

/// The text of a page split by marked-content id.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MarkedText {
    /// Text of each marked-content id, in the order the ids first appear
    /// in the content stream.
    pub by_mcid: Vec<(i64, PageText)>,
    /// Text outside any marked content with an id (artifacts: running
    /// headers, page numbers, ... in a well-tagged document), and the text
    /// of annotation appearances.
    pub unmarked: PageText,
}

impl MarkedText {
    pub fn get(&self, mcid: i64) -> Option<&PageText> {
        self.by_mcid.iter().find(|(m, _)| *m == mcid).map(|(_, t)| t)
    }
}

impl StructTree {
    /// The element owning marked content `mcid` of page `page`.
    pub fn element_for_mcid(&self, page: usize, mcid: i64) -> Option<usize> {
        self.mcid_owner.get(&(page, mcid)).copied()
    }

    /// The marked-content ids of page `page` with their elements, in
    /// logical order.
    pub fn page_mcids(&self, page: usize) -> &[(i64, usize)] {
        self.page_mcids.get(&page).map_or(&[], |v| v.as_slice())
    }

    /// The chain of elements from a root down to `element`.
    pub fn path_to(&self, element: usize) -> Vec<usize> {
        let mut out = vec![element];
        let mut e = element;
        while let Some(p) = self.elements.get(e).and_then(|el| el.parent) {
            if out.len() > MAX_DEPTH {
                break;
            }
            out.push(p);
            e = p;
        }
        out.reverse();
        out
    }

    /// Whether `e` or an element below it has content on `page`.
    fn has_content_on(&self, e: usize, page: usize, depth: usize) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        let el = &self.elements[e];
        el.kids.iter().any(|k| match k {
            StructKid::Element(c) => self.has_content_on(*c, page, depth + 1),
            StructKid::Content { page: p, in_xobject: false, .. } => *p == Some(page),
            _ => false,
        })
    }

    /// The text of page `page` in logical order, from its text split by
    /// marked content: elements in tree order, one line per block element
    /// (table cells of a row separated by tabs), `/ActualText` instead of
    /// the content it stands for, a figure's `/Alt` instead of its
    /// content. Marked content no element refers to follows at the end;
    /// unmarked content (artifacts) is left out.
    pub fn reading_order_text(&self, page: usize, marked: &MarkedText) -> String {
        let mut w = Writer { out: String::new(), block: None, last_box: None, tree: self };
        let mut used = HashSet::new();
        for &r in &self.roots {
            self.read_element(r, page, marked, &mut w, &mut used, 0);
        }
        for (mcid, text) in &marked.by_mcid {
            if !used.contains(mcid) {
                w.segment(&text_of(text), None, None, None);
            }
        }
        w.out.trim_end().to_owned()
    }

    fn block_of(&self, e: usize) -> Option<usize> {
        let mut cur = Some(e);
        let mut steps = 0;
        while let Some(i) = cur {
            let el = &self.elements[i];
            if !el.is_inline() {
                return Some(i);
            }
            steps += 1;
            if steps > MAX_DEPTH {
                break;
            }
            cur = el.parent;
        }
        None
    }

    fn read_element(&self, e: usize, page: usize, marked: &MarkedText, w: &mut Writer<'_>, used: &mut HashSet<i64>, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let el = &self.elements[e];
        if el.kind() == "Artifact" {
            return;
        }
        let replacement = el.actual_text.clone().or_else(|| if el.is_figure() { el.alt.clone() } else { None });
        if let Some(text) = replacement {
            if self.has_content_on(e, page, 0) {
                w.segment(&text, self.block_of(e), None, None);
                self.mark_used(e, page, used, 0);
            }
            return;
        }
        for kid in &el.kids {
            match kid {
                StructKid::Element(c) => self.read_element(*c, page, marked, w, used, depth + 1),
                StructKid::Content { page: Some(p), mcid, in_xobject: false } if *p == page => {
                    if !used.insert(*mcid) {
                        continue;
                    }
                    if let Some(t) = marked.get(*mcid) {
                        let first = (!t.is_empty()).then(|| t.char_box(first_boxed(t)));
                        let last = (!t.is_empty()).then(|| t.char_box(last_boxed(t)));
                        w.segment(&text_of(t), self.block_of(e), first, last);
                    }
                }
                _ => {}
            }
        }
    }

    fn mark_used(&self, e: usize, page: usize, used: &mut HashSet<i64>, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        for k in &self.elements[e].kids {
            match k {
                StructKid::Element(c) => self.mark_used(*c, page, used, depth + 1),
                StructKid::Content { page: Some(p), mcid, in_xobject: false } if *p == page => {
                    used.insert(*mcid);
                }
                _ => {}
            }
        }
    }
}

/// Index of the first character with a box (not an added space).
fn first_boxed(t: &PageText) -> usize {
    (0..t.len()).find(|&i| t.char_box(i).area() > 0.0).unwrap_or(0)
}

fn last_boxed(t: &PageText) -> usize {
    (0..t.len()).rev().find(|&i| t.char_box(i).area() > 0.0).unwrap_or(0)
}

/// A page text as one run (its line breaks as spaces).
fn text_of(t: &PageText) -> String {
    t.text().split('\n').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

struct Writer<'t> {
    out: String,
    /// The block element of the last segment (`None` with nothing written
    /// or after an unowned segment).
    block: Option<Option<usize>>,
    last_box: Option<Rect>,
    tree: &'t StructTree,
}

impl Writer<'_> {
    fn segment(&mut self, text: &str, block: Option<usize>, first: Option<Rect>, last: Option<Rect>) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        match self.block {
            None => {}
            Some(prev) if prev == block && block.is_some() => {
                // The same block: a space unless the two runs touch.
                let touch = match (self.last_box, first) {
                    (Some(a), Some(b)) => {
                        let h = a.height().max(b.height()).max(1e-6);
                        let same_line = a.y0.max(b.y0) < a.y1.min(b.y1);
                        same_line && (b.x0 - a.x1).abs() < 0.15 * h
                    }
                    _ => false,
                };
                if !touch && !self.out.ends_with(char::is_whitespace) {
                    self.out.push(' ');
                }
            }
            Some(prev) => {
                let cell_row = |b: Option<usize>| {
                    let el = &self.tree.elements[b?];
                    el.is_table_cell().then_some(el.parent).flatten()
                };
                let sep = if cell_row(prev).is_some() && cell_row(prev) == cell_row(block) { '\t' } else { '\n' };
                while self.out.ends_with(' ') {
                    self.out.pop();
                }
                self.out.push(sep);
            }
        }
        self.out.push_str(text);
        self.block = Some(block);
        self.last_box = last;
    }
}

// --------------------------------------------------------------- reading

struct Reader<'n, 'a> {
    nav: &'n Nav<'a>,
    role_map: HashMap<Vec<u8>, Vec<u8>>,
    tree: StructTree,
    seen: HashSet<ObjectIdentifier>,
    kids_left: usize,
}

fn cut(s: String) -> String {
    if s.chars().count() > MAX_TEXT_CHARS { s.chars().take(MAX_TEXT_CHARS).collect() } else { s }
}

impl<'a> Reader<'_, 'a> {
    fn standard(&self, raw: &[u8]) -> Option<String> {
        let mut t = raw.to_vec();
        for _ in 0..=MAX_ROLE_STEPS {
            let s = String::from_utf8_lossy(&t).into_owned();
            if is_standard(&s) {
                return Some(s);
            }
            t = self.role_map.get(&t)?.clone();
        }
        None
    }

    fn page_of(&self, d: &Dict<'a>) -> Option<usize> {
        d.get_ref(b"Pg").and_then(|r| self.nav.page_index(r.into()))
    }

    fn text(d: &Dict<'a>, k: &[u8]) -> Option<String> {
        d.get::<PdfString<'a>>(k).map(|s| cut(text_string(&s))).filter(|s| !s.trim().is_empty())
    }

    /// Element `d` (already known not to be a reference dictionary).
    /// `id`: the reference `d` was reached through (direct dictionaries
    /// report the id of the object holding them, so only references are
    /// remembered).
    fn element(
        &mut self,
        d: &Dict<'a>,
        id: Option<ObjectIdentifier>,
        parent: Option<usize>,
        inherited_page: Option<usize>,
        depth: usize,
    ) -> Option<usize> {
        if depth > MAX_DEPTH || self.tree.elements.len() >= MAX_ELEMENTS {
            self.tree.truncated = true;
            return None;
        }
        if let Some(id) = id {
            if !self.seen.insert(id) {
                return None;
            }
        }
        let raw = d.get::<Name<'a>>(b"S").map(|n| n.as_ref().to_vec()).unwrap_or_default();
        let page = self.page_of(d).or(inherited_page);
        let index = self.tree.elements.len();
        self.tree.elements.push(StructElement {
            raw_type: String::from_utf8_lossy(&raw).into_owned(),
            standard_type: self.standard(&raw),
            parent,
            id: d.get::<PdfString<'a>>(b"ID").map(|s| text_string(&s)),
            title: Self::text(d, b"T"),
            lang: Self::text(d, b"Lang"),
            alt: Self::text(d, b"Alt"),
            actual_text: Self::text(d, b"ActualText"),
            expansion: Self::text(d, b"E"),
            page,
            kids: Vec::new(),
            attributes: attributes(d),
        });
        let mut kids = Vec::new();
        match d.get_raw::<Object<'a>>(b"K") {
            Some(k) => self.kids(k, index, page, depth, &mut kids),
            None => {}
        }
        self.tree.elements[index].kids = kids;
        Some(index)
    }

    fn resolve(&self, o: MaybeRef<Object<'a>>) -> Option<Object<'a>> {
        match o {
            MaybeRef::Ref(r) => self.nav_xref().get::<Object<'a>>(r.into()),
            MaybeRef::NotRef(o) => Some(o),
        }
    }

    fn nav_xref(&self) -> &'a hayro_interpret::hayro_syntax::xref::XRef {
        self.nav.xref()
    }

    /// `/K`: one kid or an array of them.
    fn kids(&mut self, k: MaybeRef<Object<'a>>, parent: usize, page: Option<usize>, depth: usize, out: &mut Vec<StructKid>) {
        if let Some(r) = k.as_obj_ref() {
            // `/K` refers to an array of kids, or to one kid (whose id then
            // counts).
            match self.resolve(MaybeRef::Ref(r)) {
                Some(Object::Array(a)) => self.kids(MaybeRef::NotRef(Object::Array(a)), parent, page, depth, out),
                Some(_) => self.kid(MaybeRef::Ref(r), parent, page, depth, out),
                None => {}
            }
            return;
        }
        match self.resolve(k) {
            Some(Object::Array(a)) => {
                for item in a.raw_iter() {
                    if self.kids_left == 0 {
                        self.tree.truncated = true;
                        return;
                    }
                    match item {
                        MaybeRef::NotRef(Object::Array(_)) => continue,
                        item => self.kid(item, parent, page, depth, out),
                    }
                }
            }
            Some(o) => self.kid(MaybeRef::NotRef(o), parent, page, depth, out),
            None => {}
        }
    }

    fn kid(&mut self, item: MaybeRef<Object<'a>>, parent: usize, page: Option<usize>, depth: usize, out: &mut Vec<StructKid>) {
        if self.kids_left == 0 {
            self.tree.truncated = true;
            return;
        }
        self.kids_left -= 1;
        let id: Option<ObjectIdentifier> = item.as_obj_ref().map(Into::into);
        match self.resolve(item) {
            Some(Object::Number(n)) => out.push(StructKid::Content { page, mcid: n.as_i64(), in_xobject: false }),
            Some(Object::Dict(d)) => match d.get::<Name<'a>>(b"Type").as_deref() {
                Some(b"MCR") => {
                    let Some(mcid) = d.get::<i64>(b"MCID") else { return };
                    out.push(StructKid::Content { page: self.page_of(&d).or(page), mcid, in_xobject: d.contains_key(b"Stm") })
                }
                Some(b"OBJR") => {
                    let subtype = d.get::<Dict<'a>>(b"Obj").and_then(|o| o.get::<Name<'a>>(b"Subtype")).or_else(|| {
                        d.get::<hayro_interpret::hayro_syntax::object::Stream<'a>>(b"Obj").and_then(|s| s.dict().get::<Name<'a>>(b"Subtype"))
                    });
                    out.push(StructKid::Object { page: self.page_of(&d).or(page), subtype: subtype.map(|s| s.as_str().to_owned()) })
                }
                _ => {
                    if let Some(i) = self.element(&d, id, Some(parent), page, depth + 1) {
                        out.push(StructKid::Element(i));
                    }
                }
            },
            _ => {}
        }
    }
}

fn attributes(d: &Dict<'_>) -> StructAttributes {
    let mut a = StructAttributes::default();
    let mut apply = |o: &Dict<'_>| {
        let owner = o.get::<Name<'_>>(b"O").map(|n| n.as_ref().to_vec()).unwrap_or_default();
        let name = |k: &[u8]| o.get::<Name<'_>>(k).map(|n| String::from_utf8_lossy(n.as_ref()).into_owned());
        match owner.as_slice() {
            b"Table" => {
                a.row_span = a.row_span.or(o.get::<i64>(b"RowSpan").filter(|n| (1..=100_000).contains(n)).map(|n| n as u32));
                a.col_span = a.col_span.or(o.get::<i64>(b"ColSpan").filter(|n| (1..=100_000).contains(n)).map(|n| n as u32));
                a.scope = a.scope.take().or_else(|| name(b"Scope"));
                if a.headers.is_empty() {
                    if let Some(h) = o.get::<Array<'_>>(b"Headers") {
                        a.headers = h.iter::<PdfString<'_>>().take(256).map(|s| text_string(&s)).collect();
                    }
                }
                a.summary = a.summary.take().or_else(|| o.get::<PdfString<'_>>(b"Summary").map(|s| cut(text_string(&s))));
            }
            b"List" => a.list_numbering = a.list_numbering.take().or_else(|| name(b"ListNumbering")),
            b"Layout" => {
                a.placement = a.placement.take().or_else(|| name(b"Placement"));
                if a.bbox.is_none() {
                    a.bbox = o.get::<[f64; 4]>(b"BBox").filter(|b| b.iter().all(|v| v.is_finite()));
                }
            }
            _ => {}
        }
    };
    match d.get::<Object<'_>>(b"A") {
        Some(Object::Dict(o)) => apply(&o),
        Some(Object::Array(arr)) => {
            for o in arr.iter::<Dict<'_>>().take(64) {
                apply(&o);
            }
        }
        _ => {}
    }
    a
}

pub(crate) fn read(nav: &Nav<'_>) -> Option<StructTree> {
    let root = nav.catalog()?.get::<Dict<'_>>(b"StructTreeRoot")?;
    let mut role_map = HashMap::new();
    let mut listed = Vec::new();
    if let Some(rm) = root.get::<Dict<'_>>(b"RoleMap") {
        for k in rm.keys().take(10_000) {
            if let Some(v) = rm.get::<Name<'_>>(k.as_ref()) {
                listed.push((String::from_utf8_lossy(k.as_ref()).into_owned(), String::from_utf8_lossy(v.as_ref()).into_owned()));
                role_map.insert(k.as_ref().to_vec(), v.as_ref().to_vec());
            }
        }
    }
    let mut r = Reader { nav, role_map, tree: StructTree { role_map: listed, ..Default::default() }, seen: HashSet::new(), kids_left: MAX_KIDS };
    if let Some(id) = root.obj_id() {
        r.seen.insert(id);
    }
    let mut top = Vec::new();
    if let Some(k) = root.get_raw::<Object<'_>>(b"K") {
        // The root is no element: its kids are read with a placeholder
        // parent, then made roots.
        r.tree.elements.push(StructElement::default());
        r.kids(k, 0, None, 0, &mut top);
    }
    let mut tree = r.tree;
    if tree.elements.is_empty() {
        return Some(tree);
    }
    // Drop the placeholder (index 0) and shift every index down by one.
    tree.elements.remove(0);
    for el in &mut tree.elements {
        el.parent = el.parent.and_then(|p| p.checked_sub(1));
        for k in &mut el.kids {
            if let StructKid::Element(i) = k {
                *i -= 1;
            }
        }
    }
    tree.roots = top.iter().filter_map(|k| if let StructKid::Element(i) = k { Some(i - 1) } else { None }).collect();
    // Marked content references in logical order (depth first).
    let mut stack: Vec<usize> = tree.roots.iter().rev().copied().collect();
    let mut visited = HashSet::new();
    while let Some(e) = stack.pop() {
        if !visited.insert(e) {
            continue;
        }
        for k in &tree.elements[e].kids {
            if let StructKid::Content { page: Some(p), mcid, in_xobject: false } = *k {
                if let std::collections::hash_map::Entry::Vacant(v) = tree.mcid_owner.entry((p, mcid)) {
                    v.insert(e);
                    tree.page_mcids.entry(p).or_default().push((mcid, e));
                }
            }
        }
        for k in tree.elements[e].kids.iter().rev() {
            if let StructKid::Element(c) = k {
                stack.push(*c);
            }
        }
    }
    Some(tree)
}

// ------------------------------------------------- text by marked content

/// A device keeping the text of each marked-content id apart.
struct MarkedDevice {
    page_box: Rect,
    /// One entry per open `BMC` / `BDC`: its `/MCID`, if any.
    stack: Vec<Option<i64>>,
    clips: Vec<ClipPath>,
    devices: Vec<(i64, TextDevice)>,
    index: HashMap<i64, usize>,
    unmarked: TextDevice,
    annotations: usize,
}

impl MarkedDevice {
    fn new(page_box: Rect) -> Self {
        Self {
            page_box,
            stack: Vec::new(),
            clips: Vec::new(),
            devices: Vec::new(),
            index: HashMap::new(),
            unmarked: TextDevice::with_page_box(page_box),
            annotations: 0,
        }
    }

    fn current(&mut self) -> &mut TextDevice {
        let mcid = if self.annotations > 0 { None } else { self.stack.iter().rev().find_map(|m| *m) };
        let Some(mcid) = mcid else { return &mut self.unmarked };
        let i = match self.index.get(&mcid) {
            Some(&i) => i,
            None => {
                let mut d = TextDevice::with_page_box(self.page_box);
                // The clips already in effect.
                for c in &self.clips {
                    Device::push_clip_path(&mut d, c);
                }
                self.devices.push((mcid, d));
                self.index.insert(mcid, self.devices.len() - 1);
                self.devices.len() - 1
            }
        };
        &mut self.devices[i].1
    }

    fn finish(self) -> MarkedText {
        MarkedText {
            by_mcid: self.devices.into_iter().map(|(m, d)| (m, d.finish())).collect(),
            unmarked: self.unmarked.finish(),
        }
    }
}

impl<'a> Device<'a> for MarkedDevice {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, clip: &ClipPath) {
        Device::push_clip_path(&mut self.unmarked, clip);
        for (_, d) in &mut self.devices {
            Device::push_clip_path(d, clip);
        }
        self.clips.push(clip.clone());
    }
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        Device::draw_glyph_run(self.current(), run, props, mode);
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {
        Device::<'a>::pop_clip(&mut self.unmarked);
        for (_, d) in &mut self.devices {
            Device::<'a>::pop_clip(d);
        }
        self.clips.pop();
    }
    fn pop_transparency_group(&mut self) {}
    fn begin_marked_content(&mut self, _tag: &[u8], properties: Option<&Dict<'_>>) {
        if self.stack.len() < 4096 {
            self.stack.push(properties.and_then(|p| p.get::<i64>(b"MCID")));
        }
    }
    fn end_marked_content(&mut self) {
        self.stack.pop();
    }
    fn begin_annotation(&mut self, _info: &hayro_interpret::AnnotationInfo) {
        self.annotations += 1;
    }
    fn end_annotation(&mut self) {
        self.annotations = self.annotations.saturating_sub(1);
    }
}

impl crate::Document {
    /// The structure tree of a tagged document (`None` without
    /// `/StructTreeRoot`). Read once, then kept.
    pub fn structure_tree(&self) -> Option<Arc<StructTree>> {
        self.nav
            .structure
            .get_or_init(|| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(&Nav::new(&self.pdf, &self.nav)).map(Arc::new)))
                    .ok()
                    .flatten()
            })
            .clone()
    }

    /// The text of page `index` split by marked-content id. Interprets the
    /// page (no image is decoded): for a background thread.
    pub fn marked_text(&self, index: usize) -> Result<MarkedText, SourceError> {
        self.with_page(index, |page, ctx| {
            let mut device = MarkedDevice::new(self.page_rect(index));
            interpret_page(page, ctx, &mut device);
            device.finish()
        })
    }

    /// The text of page `index` in logical order (see
    /// [`StructTree::reading_order_text`]); `Ok(None)` if the document has
    /// no structure tree (use [`crate::Document::page_text`] then).
    pub fn reading_order_text(&self, index: usize) -> Result<Option<String>, SourceError> {
        let Some(tree) = self.structure_tree() else { return Ok(None) };
        let marked = self.marked_text(index)?;
        Ok(Some(tree.reading_order_text(index, &marked)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Document;
    use crate::testpdf::{Builder, V};

    /// A tagged page: the content draws, in this order, a footer artifact,
    /// the second paragraph (MCID 2), the heading (MCID 0), the first
    /// paragraph in two runs (MCID 1 and 3, a span), a table row (MCID 4,
    /// 5), a figure (MCID 6) and an abbreviation with actual text (MCID 7).
    fn tagged_doc() -> Vec<u8> {
        let mut b = Builder::new();
        b.add(
            1,
            V::dict(&[
                ("Type", V::name("Catalog")),
                ("Pages", V::Ref(2)),
                ("MarkInfo", V::dict(&[("Marked", V::Bool(true))])),
                ("StructTreeRoot", V::Ref(100)),
            ]),
        );
        b.add(2, V::dict(&[("Type", V::name("Pages")), ("Kids", V::Arr(vec![V::Ref(10)])), ("Count", V::Int(1))]));
        b.add(5, V::dict(&[("Type", V::name("Font")), ("Subtype", V::name("Type1")), ("BaseFont", V::name("Helvetica"))]));
        b.add(
            10,
            V::dict(&[
                ("Type", V::name("Page")),
                ("Parent", V::Ref(2)),
                ("MediaBox", V::rect([0.0, 0.0, 400.0, 600.0])),
                ("Contents", V::Ref(11)),
                ("StructParents", V::Int(0)),
                ("Resources", V::dict(&[("Font", V::dict(&[("F1", V::Ref(5))])), ("Properties", V::dict(&[("P7", V::dict(&[("MCID", V::Int(7))]))]))])),
            ]),
        );
        let content = "BT /F1 10 Tf \
            /Artifact BMC 1 0 0 1 40 20 Tm (Page 1) Tj EMC \
            /P <</MCID 2>> BDC 1 0 0 1 40 400 Tm (Second paragraph.) Tj EMC \
            /H1 <</MCID 0>> BDC 1 0 0 1 40 550 Tm (Title) Tj EMC \
            /P <</MCID 1>> BDC 1 0 0 1 40 500 Tm (First ) Tj EMC \
            /Span <</MCID 3>> BDC 1 0 0 1 70 500 Tm (part.) Tj EMC \
            /TD <</MCID 4>> BDC 1 0 0 1 40 300 Tm (A1) Tj EMC \
            /TD <</MCID 5>> BDC 1 0 0 1 200 300 Tm (B1) Tj EMC \
            /Figure <</MCID 6>> BDC 1 0 0 1 40 200 Tm (fig text) Tj EMC \
            /Span /P7 BDC 1 0 0 1 40 100 Tm (Dr.) Tj EMC \
            ET";
        b.stream(11, &[], content.as_bytes());
        b.add(
            100,
            V::dict(&[
                ("Type", V::name("StructTreeRoot")),
                ("RoleMap", V::dict(&[("Heading", V::name("H1")), ("Para", V::name("P")), ("Loop", V::name("Loop"))])),
                ("K", V::Ref(101)),
            ]),
        );
        let pg = ("Pg", V::Ref(10));
        let elem = |s: &str, parent: u32, k: V| V::dict(&[("Type", V::name("StructElem")), ("S", V::name(s)), ("P", V::Ref(parent)), ("K", k)]);
        b.add(101, V::dict(&[("Type", V::name("StructElem")), ("S", V::name("Document")), pg.clone(), ("Lang", V::str("en")), ("K", V::Arr(vec![V::Ref(102), V::Ref(103), V::Ref(104), V::Ref(105), V::Ref(110), V::Ref(111), V::Ref(112), V::Ref(101)]))]));
        b.add(102, elem("Heading", 101, V::Int(0)));
        // The first paragraph: MCID 1 and a span with MCID 3 (a reference dictionary).
        b.add(103, elem("Para", 101, V::Arr(vec![V::Int(1), V::Ref(106)])));
        b.add(106, elem("Span", 103, V::dict(&[("Type", V::name("MCR")), ("MCID", V::Int(3)), pg.clone()])));
        b.add(104, elem("P", 101, V::Int(2)));
        // A table with one row of two cells.
        b.add(105, V::dict(&[("Type", V::name("StructElem")), ("S", V::name("Table")), ("P", V::Ref(101)), ("A", V::dict(&[("O", V::name("Table")), ("Summary", V::str("Grid"))])), ("K", V::Ref(107))]));
        b.add(107, elem("TR", 105, V::Arr(vec![V::Ref(108), V::Ref(109)])));
        b.add(108, V::dict(&[("Type", V::name("StructElem")), ("S", V::name("TD")), ("P", V::Ref(107)), ("K", V::Int(4)), ("A", V::dict(&[("O", V::name("Table")), ("ColSpan", V::Int(2)), ("Scope", V::name("Row"))]))]));
        b.add(109, elem("TD", 107, V::Int(5)));
        b.add(110, V::dict(&[("Type", V::name("StructElem")), ("S", V::name("Figure")), ("P", V::Ref(101)), ("Alt", V::str("A red circle")), ("K", V::Int(6))]));
        b.add(111, V::dict(&[("Type", V::name("StructElem")), ("S", V::name("Span")), ("P", V::Ref(101)), ("E", V::str("Doctor")), ("ActualText", V::str("Doctor")), ("K", V::Int(7))]));
        // A link with an object reference, and a role mapped to itself.
        b.add(112, elem("Loop", 101, V::dict(&[("Type", V::name("OBJR")), ("Obj", V::Ref(113))])));
        b.add(113, V::dict(&[("Type", V::name("Annot")), ("Subtype", V::name("Link")), ("Rect", V::rect([0.0, 0.0, 1.0, 1.0]))]));
        b.finish(1)
    }

    #[test]
    fn reads_the_structure_tree() {
        let doc = Document::from_bytes(Arc::new(tagged_doc())).unwrap();
        let t = doc.structure_tree().expect("tagged");
        assert!(!t.truncated);
        assert_eq!(t.roots.len(), 1);
        let root = &t.elements[t.roots[0]];
        assert_eq!((root.kind(), root.lang.as_deref(), root.page), ("Document", Some("en"), Some(0)));
        assert_eq!(root.kids.len(), 7, "the kid back to itself is not followed");
        let kinds: Vec<&str> = t.elements.iter().map(|e| e.kind()).collect();
        assert_eq!(kinds, ["Document", "H1", "P", "Span", "P", "Table", "TR", "TD", "TD", "Figure", "Span", "Loop"]);
        assert_eq!(t.elements[1].raw_type, "Heading");
        assert_eq!(t.elements[1].heading_level(), Some(1));
        assert_eq!(t.elements[11].standard_type, None, "a role mapped to itself is no standard type");
        assert!(t.elements[5].is_table() && t.elements[7].is_table_cell() && t.elements[9].is_figure());
        assert_eq!(t.elements[5].attributes.summary.as_deref(), Some("Grid"));
        assert_eq!((t.elements[7].attributes.col_span, t.elements[7].attributes.scope.as_deref()), (Some(2), Some("Row")));
        assert_eq!(t.elements[10].expansion.as_deref(), Some("Doctor"));
        assert_eq!(t.elements[11].kids, [StructKid::Object { page: Some(0), subtype: Some("Link".into()) }]);
        assert_eq!(t.elements[3].parent, Some(2));
        assert_eq!(t.path_to(3), [0, 2, 3]);
        let order: Vec<i64> = t.page_mcids(0).iter().map(|(m, _)| *m).collect();
        assert_eq!(order, [0, 1, 3, 2, 4, 5, 6, 7]);
        assert_eq!(t.element_for_mcid(0, 3), Some(3));
        assert_eq!(t.element_for_mcid(0, 99), None);
        assert!(t.page_mcids(1).is_empty());
    }

    #[test]
    fn gives_text_in_reading_order() {
        let doc = Document::from_bytes(Arc::new(tagged_doc())).unwrap();
        let marked = doc.marked_text(0).unwrap();
        assert_eq!(marked.get(2).unwrap().text(), "Second paragraph.");
        assert_eq!(marked.get(7).unwrap().text(), "Dr.", "through a named property list");
        assert_eq!(marked.unmarked.text(), "Page 1");
        let ids: Vec<i64> = marked.by_mcid.iter().map(|(m, _)| *m).collect();
        assert_eq!(ids, [2, 0, 1, 3, 4, 5, 6, 7], "drawing order");
        let text = doc.reading_order_text(0).unwrap().unwrap();
        assert_eq!(text, "Title\nFirst part.\nSecond paragraph.\nA1\tB1\nA red circle\nDoctor");
        // Untagged: no reading order.
        let plain = Document::from_bytes(Arc::new(crate::testpdf::simple(1, &[], |_| Vec::new()).finish(1))).unwrap();
        assert!(plain.structure_tree().is_none());
        assert_eq!(plain.reading_order_text(0).unwrap(), None);
    }

    #[test]
    fn bounds_hostile_trees() {
        // 2^40 paths through a DAG of 40 levels, each element listing the
        // next twice, and a deep chain past MAX_DEPTH.
        let mut b = crate::testpdf::simple(1, &[("StructTreeRoot", V::dict(&[("K", V::Arr(vec![V::Ref(500), V::Ref(1000)]))]))], |_| Vec::new());
        for i in 0..40u32 {
            b.add(500 + i, V::dict(&[("S", V::name("Div")), ("K", V::Arr(vec![V::Ref(501 + i), V::Ref(501 + i), V::Int(i as i64)]))]));
        }
        b.add(540, V::dict(&[("S", V::name("P")), ("K", V::Int(99))]));
        for i in 0..(MAX_DEPTH as u32 + 50) {
            b.add(1000 + i, V::dict(&[("S", V::name("Sect")), ("K", V::Ref(1001 + i))]));
        }
        let doc = Document::from_bytes(Arc::new(b.finish(1))).unwrap();
        let t0 = std::time::Instant::now();
        let t = doc.structure_tree().unwrap();
        assert!(t0.elapsed().as_secs() < 5);
        assert!(t.truncated, "the deep chain is cut");
        assert!(t.elements.len() < 41 + MAX_DEPTH + 5, "{}", t.elements.len());
        assert_eq!(t.elements.iter().filter(|e| e.kind() == "Div").count(), 40);
    }
}
