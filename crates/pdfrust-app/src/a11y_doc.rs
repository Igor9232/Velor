//! The pages in view for screen readers: an accessibility subtree under a
//! "document" node, made of what the page says.
//!
//! - Tagged documents: the structure tree (`pdfrust_scene::StructTree`):
//!   headings with their level, paragraphs, lists and items, tables with
//!   rows and cells, figures with their alternate description, links,
//!   block quotes, notes, code, captions; the language of an element
//!   (`/Lang`) where it has one.
//! - Other documents: paragraphs made of the extracted lines, in the order
//!   the text extraction puts them.
//! - Both: the links of the page (focusable, clickable), named by the text
//!   under them (else their address).
//!
//! Every node carries its bounds in the page's own space (points, y down);
//! the page node's transform maps that space to window points, so scrolling
//! and zooming only change the page nodes, never the text below them.
//!
//! The models are made on a thread of their own ([`DocA11y`]), only while an
//! assistive technology is attached, for the pages in view, a bounded
//! amount per page ([`MAX_NODES`], [`MAX_LABEL_CHARS`]), and kept for a
//! handful of pages.

// Without the `a11y` feature only the keyboard and High Contrast parts are used.
#![cfg_attr(not(feature = "a11y"), allow(dead_code, unused_imports))]

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use egui::accesskit::{self as ak, Action, Node, NodeId, Role};
use pdfrust_scene::{Document, Link, MarkedText, PageText, StructTree, Target};

/// Nodes made at most for one page (the rest of the page is left out and
/// the page says so).
pub const MAX_NODES: usize = 1500;
/// Characters of text kept in one node.
pub const MAX_LABEL_CHARS: usize = 4000;
/// Pages whose models are kept.
const MAX_PAGES: usize = 12;
/// Pages asked for at once.
const MAX_PENDING: usize = 4;
/// Structure levels followed at most.
const MAX_DEPTH: usize = 64;

/// What a node of a page is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A grouping element (`Sect`, `Div`, `Part`, `Art`, ...).
    Section,
    Article,
    /// Level 1..; `H` without a number gets its level from nesting.
    Heading(u32),
    Paragraph,
    BlockQuote,
    Caption,
    Note,
    Code,
    List,
    ListItem,
    Table,
    RowGroup,
    Row,
    ColumnHeader,
    RowHeader,
    Cell,
    /// A figure or formula: its alternate description is its name.
    Figure,
    Formula,
    /// A link; the index of the page's link annotation it stands for.
    Link(Option<u32>),
}

impl Kind {
    pub fn role(self) -> Role {
        match self {
            Kind::Section => Role::Section,
            Kind::Article => Role::Article,
            Kind::Heading(_) => Role::Heading,
            Kind::Paragraph => Role::Paragraph,
            Kind::BlockQuote => Role::Blockquote,
            Kind::Caption => Role::Caption,
            Kind::Note => Role::Note,
            Kind::Code => Role::Code,
            Kind::List => Role::List,
            Kind::ListItem => Role::ListItem,
            Kind::Table => Role::Table,
            Kind::RowGroup => Role::RowGroup,
            Kind::Row => Role::Row,
            Kind::ColumnHeader => Role::ColumnHeader,
            Kind::RowHeader => Role::RowHeader,
            Kind::Cell => Role::Cell,
            Kind::Figure => Role::Image,
            Kind::Formula => Role::Math,
            Kind::Link(_) => Role::Link,
        }
    }
}

/// The node kind of a structure type (its standard type, through the
/// role map), `None` for inline types whose text belongs to the block
/// around them. `Link` is inline too but gets a node of its own.
pub fn kind_of(standard: &str, scope: Option<&str>) -> Option<Kind> {
    Some(match standard {
        "Document" | "DocumentFragment" | "Part" | "Sect" | "Div" | "Aside" | "Index" | "NonStruct" | "Private" | "Annot" | "Form" => Kind::Section,
        "Art" => Kind::Article,
        "Title" => Kind::Heading(1),
        "H" => Kind::Heading(0),
        "P" => Kind::Paragraph,
        "BlockQuote" => Kind::BlockQuote,
        "Caption" => Kind::Caption,
        "Note" | "FENote" => Kind::Note,
        "Code" => Kind::Code,
        "L" | "TOC" => Kind::List,
        "LI" | "TOCI" => Kind::ListItem,
        "Table" => Kind::Table,
        "THead" | "TBody" | "TFoot" => Kind::RowGroup,
        "TR" => Kind::Row,
        "TH" => {
            if scope == Some("Row") {
                Kind::RowHeader
            } else {
                Kind::ColumnHeader
            }
        }
        "TD" => Kind::Cell,
        "Figure" => Kind::Figure,
        "Formula" => Kind::Formula,
        "Link" => Kind::Link(None),
        h if h.len() > 1 && h.starts_with('H') && h[1..].bytes().all(|b| b.is_ascii_digit()) => Kind::Heading(h[1..].parse().unwrap_or(1).clamp(1, 9)),
        _ => return None,
    })
}

/// One node of a page.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub kind: Kind,
    /// What it says (headings, paragraphs, cells: their text; figures:
    /// the alternate description; links: the text under them).
    pub text: String,
    /// Page space (points, y down): x0, y0, x1, y1.
    pub bounds: Option<[f32; 4]>,
    pub children: Vec<u32>,
    /// `/Lang` of its element.
    pub lang: Option<String>,
    /// Links: the address (`/URI`).
    pub url: Option<String>,
}

impl Item {
    fn new(kind: Kind) -> Self {
        Item { kind, text: String::new(), bounds: None, children: Vec::new(), lang: None, url: None }
    }
}

/// What a page says, as nodes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageModel {
    pub items: Vec<Item>,
    /// The top-level nodes, in reading order.
    pub roots: Vec<u32>,
    /// [`MAX_NODES`] was reached.
    pub truncated: bool,
    /// Made from the structure tree (else from the extracted text).
    pub tagged: bool,
    /// The page's links (index = `Kind::Link`'s).
    pub links: Vec<Link>,
}

impl PageModel {
    fn push(&mut self, item: Item, parent: Option<u32>) -> Option<u32> {
        if self.items.len() >= MAX_NODES {
            self.truncated = true;
            return None;
        }
        let i = self.items.len() as u32;
        self.items.push(item);
        match parent {
            Some(p) => self.items[p as usize].children.push(i),
            None => self.roots.push(i),
        }
        Some(i)
    }
}

fn union(a: Option<[f32; 4]>, b: [f32; 4]) -> Option<[f32; 4]> {
    if !(b[2] > b[0] && b[3] > b[1]) || !b.iter().all(|v| v.is_finite()) {
        return a;
    }
    Some(match a {
        None => b,
        Some(a) => [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])],
    })
}

fn rect_of(r: pdfrust_core::kurbo::Rect) -> [f32; 4] {
    [r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32]
}

/// `t`'s characters `range` as one run of text (line breaks as spaces) and
/// the union of their boxes.
fn text_and_box(t: &PageText, range: std::ops::Range<usize>) -> (String, Option<[f32; 4]>) {
    let mut s = String::with_capacity(range.len());
    let mut b = None;
    for i in range {
        let c = t.chars()[i];
        s.push(if c == '\n' || c == '\r' { ' ' } else { c });
        b = union(b, rect_of(t.char_box(i)));
    }
    (s, b)
}

/// Adds `more` to `text` with a space between words, up to [`MAX_LABEL_CHARS`].
fn append(text: &mut String, more: &str) {
    let more = more.trim();
    if more.is_empty() {
        return;
    }
    let have = text.chars().count();
    if have >= MAX_LABEL_CHARS {
        return;
    }
    if !text.is_empty() && !text.ends_with(char::is_whitespace) {
        text.push(' ');
    }
    text.extend(more.chars().take(MAX_LABEL_CHARS - have));
}

// ---------------------------------------------------------------- tagged

/// The model of `page` of a tagged document from its structure and its
/// text split by marked content. Content no element of the tree refers to
/// is left out (artifacts); `links` get nodes where a `Link` element lies
/// over them, the others at the end. `mcids`: the page's marked-content
/// ids with their elements (`StructTree::page_mcids`).
pub fn from_structure(tree: &StructTree, page: usize, mcids: &[(i64, usize)], marked: &MarkedText, links: Vec<Link>) -> PageModel {
    let mut m = PageModel { tagged: true, links, ..Default::default() };
    // The elements with content on this page: owners of its marked content
    // and their ancestors.
    let mut on_page = vec![false; tree.elements.len()];
    for &(_, e) in mcids {
        let mut cur = Some(e);
        let mut steps = 0;
        while let Some(i) = cur {
            if i >= on_page.len() || on_page[i] || steps > MAX_DEPTH {
                break;
            }
            on_page[i] = true;
            cur = tree.elements[i].parent;
            steps += 1;
        }
    }
    let mut b = Builder { tree, page, marked, on_page: &on_page, used_links: HashSet::new() };
    for &r in &tree.roots {
        b.visit(&mut m, r, None, 0, 0);
    }
    let used = std::mem::take(&mut b.used_links);
    add_links(&mut m, &used, |r| text_under(marked.by_mcid.iter().map(|(_, t)| t).chain([&marked.unmarked]), r));
    m
}

struct Builder<'a> {
    tree: &'a StructTree,
    page: usize,
    marked: &'a MarkedText,
    on_page: &'a [bool],
    used_links: HashSet<u32>,
}

impl Builder<'_> {
    /// Element `e`: a node under `parent`, or its text into `parent`'s.
    /// `sections`: grouping elements above (the level of `H`).
    fn visit(&mut self, m: &mut PageModel, e: usize, parent: Option<u32>, depth: usize, sections: u32) {
        if depth > MAX_DEPTH || !self.on_page.get(e).copied().unwrap_or(false) {
            return;
        }
        let el = &self.tree.elements[e];
        if el.kind() == "Artifact" {
            return;
        }
        let kind = kind_of(el.kind(), el.attributes.scope.as_deref());
        let Some(mut kind) = kind else {
            // Inline: its text and kids belong to the block around it.
            self.contents(m, e, parent, depth, sections);
            return;
        };
        if let Kind::Heading(0) = kind {
            kind = Kind::Heading((sections + 1).min(6));
        }
        let mut item = Item::new(kind);
        item.lang = el.lang.clone();
        let replacement = el.actual_text.clone().or_else(|| if el.is_figure() { el.alt.clone() } else { None });
        if let Some(t) = &replacement {
            append(&mut item.text, t);
        }
        let Some(n) = m.push(item, parent) else { return };
        if replacement.is_some() {
            // The bounds of what it stands for; its own text is not read.
            let b = self.bounds_of(e, 0);
            m.items[n as usize].bounds = b;
        } else {
            let inner = if kind == Kind::Section { sections + 1 } else { sections };
            self.contents(m, e, Some(n), depth, inner);
        }
        if let Kind::Link(_) = kind {
            // The link annotation under it, by overlap.
            let b = m.items[n as usize].bounds;
            if let Some(li) = b.and_then(|b| best_link(&m.links, b)) {
                m.items[n as usize].kind = Kind::Link(Some(li));
                m.items[n as usize].url = link_url(&m.links[li as usize]);
                self.used_links.insert(li);
            }
            // The text of a link also reads as part of its block.
            if let Some(p) = parent {
                let t = m.items[n as usize].text.clone();
                append(&mut m.items[p as usize].text, &t);
            }
        }
        // Bounds go up to the block around.
        if let (Some(p), Some(b)) = (parent, m.items[n as usize].bounds) {
            let pb = m.items[p as usize].bounds;
            m.items[p as usize].bounds = union(pb, b);
        }
    }

    /// The kids of `e`: text of its marked content into `into`, elements
    /// visited.
    fn contents(&mut self, m: &mut PageModel, e: usize, into: Option<u32>, depth: usize, sections: u32) {
        let el = &self.tree.elements[e];
        for kid in &el.kids {
            match kid {
                pdfrust_scene::StructKid::Element(c) => self.visit(m, *c, into, depth + 1, sections),
                pdfrust_scene::StructKid::Content { page: Some(p), mcid, in_xobject: false } if *p == self.page => {
                    let Some(t) = self.marked.get(*mcid) else { continue };
                    let (s, b) = text_and_box(t, 0..t.len());
                    match into {
                        Some(i) => {
                            append(&mut m.items[i as usize].text, &s);
                            if let Some(b) = b {
                                let ib = m.items[i as usize].bounds;
                                m.items[i as usize].bounds = union(ib, b);
                            }
                        }
                        // Text directly under the root: a paragraph of its own.
                        None if !s.trim().is_empty() => {
                            let mut p = Item::new(Kind::Paragraph);
                            append(&mut p.text, &s);
                            p.bounds = b;
                            m.push(p, None);
                        }
                        None => {}
                    }
                }
                _ => {}
            }
        }
    }

    /// The union of the boxes of `e`'s content on the page.
    fn bounds_of(&self, e: usize, depth: usize) -> Option<[f32; 4]> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut out = None;
        for kid in &self.tree.elements[e].kids {
            match kid {
                pdfrust_scene::StructKid::Element(c) if self.on_page.get(*c).copied().unwrap_or(false) => {
                    if let Some(b) = self.bounds_of(*c, depth + 1) {
                        out = union(out, b);
                    }
                }
                pdfrust_scene::StructKid::Content { page: Some(p), mcid, in_xobject: false } if *p == self.page => {
                    if let Some(t) = self.marked.get(*mcid) {
                        if let (_, Some(b)) = text_and_box(t, 0..t.len()) {
                            out = union(out, b);
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }
}

// --------------------------------------------------------------- untagged

/// The model of a page without structure: its extracted lines grouped into
/// paragraphs (a new one where the gap to the line above is larger than
/// about half a line, or the line starts far to the left or right of the
/// one above), the links inside the paragraph they lie in.
pub fn from_text(t: &PageText, links: Vec<Link>) -> PageModel {
    let mut m = PageModel { links, ..Default::default() };
    let mut lines: Vec<(String, Option<[f32; 4]>)> = Vec::new();
    let mut start = 0;
    let n = t.len();
    for i in 0..=n {
        if i == n || t.chars()[i] == '\n' {
            if i > start {
                let (s, b) = text_and_box(t, start..i);
                if !s.trim().is_empty() {
                    lines.push((s, b));
                }
            }
            start = i + 1;
        }
    }
    let mut para: Option<u32> = None;
    let mut last: Option<[f32; 4]> = None;
    for (s, b) in lines {
        let new_para = match (last, b, para) {
            (_, _, None) => true,
            (Some(l), Some(b), _) => {
                let h = (l[3] - l[1]).max(1.0);
                let gap = b[1] - l[3];
                gap > 0.6 * h || gap < -2.0 * h || (b[0] - l[0]).abs() > 6.0 * h
            }
            _ => false,
        };
        if new_para {
            let Some(p) = m.push(Item::new(Kind::Paragraph), None) else { break };
            para = Some(p);
        }
        let p = para.unwrap() as usize;
        let item = &mut m.items[p];
        // A word broken at the end of a line is joined again.
        if item.text.ends_with('-') && s.trim_start().starts_with(|c: char| c.is_lowercase()) {
            item.text.pop();
            let have = item.text.chars().count();
            item.text.extend(s.trim().chars().take(MAX_LABEL_CHARS.saturating_sub(have)));
        } else {
            append(&mut item.text, &s);
        }
        if let Some(b) = b {
            item.bounds = union(item.bounds, b);
        }
        last = b.or(last);
    }
    add_links(&mut m, &HashSet::new(), |r| text_under([t], r));
    m
}

// ------------------------------------------------------------------ links

/// The index of the link annotation overlapping `b` most.
fn best_link(links: &[Link], b: [f32; 4]) -> Option<u32> {
    let mut best = None;
    let mut best_area = 0.0f32;
    for (i, l) in links.iter().enumerate() {
        let r = l.rect;
        let w = r[2].min(b[2]) - r[0].max(b[0]);
        let h = r[3].min(b[3]) - r[1].max(b[1]);
        if w > 0.0 && h > 0.0 && w * h > best_area {
            best_area = w * h;
            best = Some(i as u32);
        }
    }
    best
}

fn link_url(l: &Link) -> Option<String> {
    match &l.target {
        Target::Uri(u) => Some(u.clone()),
        _ => None,
    }
}

/// The characters of `texts` whose centres lie in `r`, as text.
fn text_under<'a>(texts: impl IntoIterator<Item = &'a PageText>, r: [f32; 4]) -> String {
    let mut out = String::new();
    for t in texts {
        let mut run = String::new();
        for i in 0..t.len() {
            let b = t.char_box(i);
            let (cx, cy) = (((b.x0 + b.x1) * 0.5) as f32, ((b.y0 + b.y1) * 0.5) as f32);
            let inside = b.area() > 0.0 && cx >= r[0] && cx <= r[2] && cy >= r[1] && cy <= r[3];
            if inside {
                run.push(t.chars()[i]);
            } else if !run.is_empty() && t.chars()[i] == ' ' {
                run.push(' ');
            }
        }
        append(&mut out, &run);
        if out.chars().count() >= 200 {
            break;
        }
    }
    out
}

/// Nodes for the links not in `used`: inside the node whose bounds hold
/// the link's centre (the innermost), else at the end of the page.
fn add_links(m: &mut PageModel, used: &HashSet<u32>, name: impl Fn([f32; 4]) -> String) {
    for li in 0..m.links.len() as u32 {
        if used.contains(&li) {
            continue;
        }
        let l = &m.links[li as usize];
        let r = l.rect;
        let mut item = Item::new(Kind::Link(Some(li)));
        item.text = name(r);
        item.url = link_url(l);
        if item.text.trim().is_empty() {
            item.text = item.url.clone().unwrap_or_default();
        }
        item.bounds = union(None, r);
        let (cx, cy) = ((r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5);
        let holder = (0..m.items.len()).rev().find(|&i| {
            let it = &m.items[i];
            !matches!(it.kind, Kind::Link(_)) && it.bounds.is_some_and(|b| cx >= b[0] && cx <= b[2] && cy >= b[1] && cy <= b[3])
        });
        if m.push(item, holder.map(|h| h as u32)).is_none() {
            break;
        }
    }
}

/// The links of a model in reading order: (link index, node).
#[cfg_attr(not(test), allow(dead_code))]
pub fn link_order(m: &PageModel) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let mut stack: Vec<u32> = m.roots.iter().rev().copied().collect();
    let mut seen = HashSet::new();
    while let Some(n) = stack.pop() {
        if !seen.insert(n) {
            continue;
        }
        let it = &m.items[n as usize];
        if let Kind::Link(Some(li)) = it.kind {
            if !out.iter().any(|&(l, _)| l == li) {
                out.push((li, n));
            }
        }
        stack.extend(it.children.iter().rev().copied());
    }
    out
}

/// Builds the model of `page` of `doc`: from the structure tree when the
/// document has one and it covers the page, else from the text.
pub fn build(doc: &Document, page: usize) -> PageModel {
    let links = doc.page_links(page);
    if let Some(tree) = doc.structure_tree() {
        if let Ok(marked) = doc.marked_text(page) {
            let m = from_structure(&tree, page, tree.page_mcids(page), &marked, links.clone());
            if !m.items.is_empty() {
                return m;
            }
        }
    }
    match doc.page_text(page) {
        Ok(t) => from_text(&t, links),
        Err(e) => {
            log::debug!("a11y: no text for page {page}: {e}");
            from_text(&PageText::default(), links)
        }
    }
}

// ----------------------------------------------------------------- thread

enum Cmd {
    Document(u64, Option<Arc<Document>>),
    Page(u64, usize),
}

enum Event {
    Lang(u64, Option<String>),
    Page(u64, usize, Arc<PageModel>),
}

/// The page models of the shown document, made on a thread of their own
/// (started on the first request, i.e. once an assistive technology asks).
pub struct DocA11y {
    tx: Option<Sender<Cmd>>,
    rx: Option<Receiver<Event>>,
    wake: Arc<dyn Fn() + Send + Sync>,
    doc: Option<Arc<Document>>,
    /// Bumped with every document; answers for another are dropped.
    pub generation: u64,
    pages: HashMap<usize, Arc<PageModel>>,
    order: VecDeque<usize>,
    pending: HashSet<usize>,
    /// The document's `/Lang`.
    pub lang: Option<String>,
    /// Bumped whenever a page model arrives.
    pub change: u64,
}

impl DocA11y {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        DocA11y {
            tx: None,
            rx: None,
            wake,
            doc: None,
            generation: 0,
            pages: HashMap::new(),
            order: VecDeque::new(),
            pending: HashSet::new(),
            lang: None,
            change: 0,
        }
    }

    /// A new document is shown (or none). Costs nothing until pages are
    /// asked for.
    pub fn set_document(&mut self, doc: Option<Arc<Document>>) {
        if doc.as_ref().map(Arc::as_ptr) == self.doc.as_ref().map(Arc::as_ptr) {
            return;
        }
        self.generation += 1;
        self.pages.clear();
        self.order.clear();
        self.pending.clear();
        self.lang = None;
        self.change += 1;
        self.doc = doc;
        if let Some(tx) = &self.tx {
            let _ = tx.send(Cmd::Document(self.generation, self.doc.clone()));
        }
    }

    /// Forget every model (assistive technology gone, text changed).
    pub fn clear(&mut self) {
        let doc = self.doc.take();
        self.set_document(None);
        self.set_document(doc);
    }

    fn ensure_thread(&mut self) -> bool {
        if self.tx.is_some() {
            return true;
        }
        let (tx, cmd_rx) = mpsc::channel();
        let (out_tx, rx) = mpsc::channel();
        let wake = self.wake.clone();
        let started = std::thread::Builder::new().name("pdfrust-a11y".into()).spawn(move || run(cmd_rx, out_tx, wake));
        if let Err(e) = started {
            log::warn!("accessibility: no document text for screen readers: {e}");
            return false;
        }
        let _ = tx.send(Cmd::Document(self.generation, self.doc.clone()));
        self.tx = Some(tx);
        self.rx = Some(rx);
        true
    }

    /// Ask for the models of `pages` not at hand.
    pub fn want(&mut self, pages: impl IntoIterator<Item = usize>) {
        if self.doc.is_none() {
            return;
        }
        for p in pages {
            if self.pending.len() >= MAX_PENDING {
                break;
            }
            if self.pages.contains_key(&p) || self.pending.contains(&p) {
                continue;
            }
            if !self.ensure_thread() {
                return;
            }
            self.pending.insert(p);
            if let Some(tx) = &self.tx {
                let _ = tx.send(Cmd::Page(self.generation, p));
            }
        }
    }

    pub fn get(&self, page: usize) -> Option<&Arc<PageModel>> {
        self.pages.get(&page)
    }

    /// Take what the thread made; returns whether anything arrived.
    pub fn poll(&mut self) -> bool {
        let Some(rx) = &self.rx else { return false };
        let mut any = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                Event::Lang(g, lang) if g == self.generation => {
                    self.lang = lang;
                    any = true;
                }
                Event::Page(g, page, m) if g == self.generation => {
                    self.pending.remove(&page);
                    self.pages.insert(page, m);
                    self.order.retain(|&p| p != page);
                    self.order.push_back(page);
                    while self.order.len() > MAX_PAGES {
                        if let Some(old) = self.order.pop_front() {
                            self.pages.remove(&old);
                        }
                    }
                    any = true;
                }
                _ => {}
            }
        }
        if any {
            self.change += 1;
        }
        any
    }
}

fn run(rx: Receiver<Cmd>, tx: Sender<Event>, wake: Arc<dyn Fn() + Send + Sync>) {
    let mut doc: Option<(u64, Arc<Document>)> = None;
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Document(g, d) => {
                doc = d.map(|d| (g, d));
                if let Some((g, d)) = &doc {
                    let lang = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| d.open_settings().lang)).ok().flatten();
                    let _ = tx.send(Event::Lang(*g, lang));
                    wake();
                }
            }
            Cmd::Page(g, page) => {
                let Some((dg, d)) = &doc else { continue };
                if *dg != g {
                    continue;
                }
                let m = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| build(d, page))).unwrap_or_default();
                if tx.send(Event::Page(g, page, Arc::new(m))).is_err() {
                    return;
                }
                wake();
            }
        }
    }
}

// ------------------------------------------------------------ tree nodes

/// A page in view: where its own space lands in window points.
#[derive(Debug, Clone, PartialEq)]
pub struct PageView {
    pub page: usize,
    /// Page space (points, y down, unturned) to window points.
    pub transform: [f64; 6],
    /// The page's own size (points).
    pub size: (f64, f64),
    /// "Page 4" (its label).
    pub name: String,
}

/// The accessibility id of node `item` of `page`.
pub fn item_id(generation: u64, page: usize, item: u32) -> NodeId {
    egui::Id::unique(("pdfrust-a11y-item", generation, page, item)).accesskit_id()
}

pub fn page_id(generation: u64, page: usize) -> NodeId {
    egui::Id::unique(("pdfrust-a11y-page", generation, page)).accesskit_id()
}

pub fn document_id() -> NodeId {
    egui::Id::unique("pdfrust-a11y-document").accesskit_id()
}

/// The node of a page (its children: the model's top-level nodes, and the
/// form fields `extra` made by the application).
pub fn page_node(generation: u64, v: &PageView, model: Option<&PageModel>, extra: &[NodeId], loading: &str) -> Node {
    let mut n = Node::new(Role::Region);
    n.set_label(if model.is_some() { v.name.clone() } else { format!("{} ({loading})", v.name) });
    n.set_transform(ak::Affine::new(v.transform));
    n.set_bounds(ak::Rect { x0: 0.0, y0: 0.0, x1: v.size.0, y1: v.size.1 });
    let mut kids: Vec<NodeId> = model.map(|m| m.roots.iter().map(|&r| item_id(generation, v.page, r)).collect()).unwrap_or_default();
    kids.extend_from_slice(extra);
    n.set_children(kids);
    n.add_action(Action::ScrollIntoView);
    n
}

/// The nodes of a model's items (ids by [`item_id`]).
pub fn item_nodes(generation: u64, page: usize, m: &PageModel, out: &mut Vec<(NodeId, Node)>) {
    for (i, it) in m.items.iter().enumerate() {
        let mut n = Node::new(it.kind.role());
        let text = it.text.trim();
        if !text.is_empty() {
            n.set_label(text.to_owned());
        }
        if let Kind::Heading(l) = it.kind {
            n.set_level(l as usize);
        }
        if let Some(b) = it.bounds {
            n.set_bounds(ak::Rect { x0: b[0] as f64, y0: b[1] as f64, x1: b[2] as f64, y1: b[3] as f64 });
        }
        if let Some(l) = &it.lang {
            n.set_language(l.clone());
        }
        if let Kind::Link(Some(_)) = it.kind {
            n.add_action(Action::Click);
            n.add_action(Action::Focus);
            if let Some(u) = &it.url {
                n.set_url(u.clone());
            }
        }
        n.add_action(Action::ScrollIntoView);
        if !it.children.is_empty() {
            n.set_children(it.children.iter().map(|&c| item_id(generation, page, c)).collect::<Vec<_>>());
        }
        out.push((item_id(generation, page, i as u32), n));
    }
}

/// What an accessibility id of the document stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target2 {
    Document,
    Page(usize),
    Item(usize, u32),
}

/// Which node of the pages `views` (and the document node) `id` is.
pub fn find(generation: u64, id: NodeId, views: &[PageView], models: &DocA11y) -> Option<Target2> {
    if id == document_id() {
        return Some(Target2::Document);
    }
    for v in views {
        if id == page_id(generation, v.page) {
            return Some(Target2::Page(v.page));
        }
        if let Some(m) = models.get(v.page) {
            for i in 0..m.items.len() as u32 {
                if id == item_id(generation, v.page, i) {
                    return Some(Target2::Item(v.page, i));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_scene::{StructElement, StructKid};

    fn line_text(lines: &[(&str, f32, f32)]) -> PageText {
        // (text, x, y): 10 pt glyphs, 6 pt advance.
        let mut chars = Vec::new();
        let mut boxes = Vec::new();
        for (k, (s, x, y)) in lines.iter().enumerate() {
            if k > 0 {
                chars.push('\n');
                boxes.push([0.0; 4]);
            }
            for (i, c) in s.chars().enumerate() {
                chars.push(c);
                let x0 = x + i as f32 * 6.0;
                boxes.push([x0, *y, x0 + 6.0, y + 10.0]);
            }
        }
        PageText::from_parts(chars, boxes)
    }

    #[test]
    fn roles_follow_the_standard_types() {
        assert_eq!(kind_of("H3", None), Some(Kind::Heading(3)));
        assert_eq!(kind_of("H", None), Some(Kind::Heading(0)));
        assert_eq!(kind_of("P", None), Some(Kind::Paragraph));
        assert_eq!(kind_of("TH", Some("Row")), Some(Kind::RowHeader));
        assert_eq!(kind_of("TH", None), Some(Kind::ColumnHeader));
        assert_eq!(kind_of("Span", None), None, "inline text belongs to its block");
        assert_eq!(kind_of("Em", None), None);
        assert_eq!(kind_of("Figure", None).map(Kind::role), Some(Role::Image));
        assert_eq!(kind_of("LI", None).map(Kind::role), Some(Role::ListItem));
        assert_eq!(kind_of("Link", None), Some(Kind::Link(None)));
        assert_eq!(Kind::Heading(2).role(), Role::Heading);
    }

    #[test]
    fn untagged_text_becomes_paragraphs_with_their_links() {
        let t = line_text(&[
            ("First line of the first", 50.0, 100.0),
            ("paragraph goes on here.", 50.0, 112.0),
            // A gap of a line: a new paragraph.
            ("Second para-", 50.0, 140.0),
            ("graph with a link.", 50.0, 152.0),
        ]);
        let link = Link { rect: [50.0 + 13.0 * 6.0, 150.0, 50.0 + 17.0 * 6.0, 163.0], target: Target::Uri("https://example.com".into()) };
        let m = from_text(&t, vec![link]);
        assert!(!m.tagged);
        let paras: Vec<&Item> = m.roots.iter().map(|&r| &m.items[r as usize]).collect();
        assert_eq!(paras.len(), 2);
        assert_eq!(paras[0].text, "First line of the first paragraph goes on here.");
        assert_eq!(paras[1].text, "Second paragraph with a link.", "a broken word is joined");
        let b = paras[0].bounds.unwrap();
        assert_eq!((b[0], b[1], b[3]), (50.0, 100.0, 122.0));
        // The link sits in the second paragraph, named by its text.
        let kid = &m.items[paras[1].children[0] as usize];
        assert_eq!(kid.kind, Kind::Link(Some(0)));
        assert_eq!(kid.text, "link");
        assert_eq!(kid.url.as_deref(), Some("https://example.com"));
        assert_eq!(link_order(&m), vec![(0, paras[1].children[0])]);
        let mut nodes = Vec::new();
        item_nodes(1, 0, &m, &mut nodes);
        assert_eq!(nodes.len(), m.items.len());
        assert_eq!(nodes[0].1.label(), Some("First line of the first paragraph goes on here."));
        assert!(nodes.iter().any(|(_, n)| n.role() == Role::Link && n.supports_action(Action::Click)));
    }

    #[test]
    fn bounded_work_per_page() {
        let lines: Vec<(String, f32, f32)> = (0..MAX_NODES + 50).map(|i| (format!("line {i}"), 10.0, i as f32 * 40.0)).collect();
        let refs: Vec<(&str, f32, f32)> = lines.iter().map(|(s, x, y)| (s.as_str(), *x, *y)).collect();
        let m = from_text(&line_text(&refs), Vec::new());
        assert_eq!(m.items.len(), MAX_NODES);
        assert!(m.truncated);
        let long = "word ".repeat(MAX_LABEL_CHARS);
        let m = from_text(&line_text(&[(&long, 0.0, 0.0)]), Vec::new());
        assert!(m.items[0].text.chars().count() <= MAX_LABEL_CHARS);
    }

    /// A tagged page: Document > (H1, P with a Link, L > LI, Figure with
    /// Alt, Table > TR > TH TD); an artifact's text is left out.
    #[test]
    fn tagged_pages_follow_the_structure() {
        let el = |t: &str, parent: Option<usize>, kids: Vec<StructKid>| StructElement {
            raw_type: t.into(),
            standard_type: Some(t.into()),
            parent,
            page: Some(0),
            kids,
            ..Default::default()
        };
        let c = |mcid: i64| StructKid::Content { page: Some(0), mcid, in_xobject: false };
        let e = StructKid::Element;
        let mut fig = el("Figure", Some(0), vec![c(5)]);
        fig.alt = Some("A red circle".into());
        let mut h = el("H1", Some(0), vec![c(0)]);
        h.lang = Some("hr-HR".into());
        let elements = vec![
            el("Document", None, vec![e(1), e(2), e(4), e(6), e(7)]), // 0
            h,                                                        // 1
            el("P", Some(0), vec![c(1), e(3)]),                       // 2
            el("Link", Some(2), vec![c(2)]),                          // 3
            el("L", Some(0), vec![e(5)]),                             // 4
            el("LI", Some(4), vec![c(3)]),                            // 5
            fig,                                                      // 6
            el("Table", Some(0), vec![e(8)]),                         // 7
            el("TR", Some(7), vec![e(9), e(10)]),                     // 8
            el("TH", Some(8), vec![c(6)]),                            // 9
            el("TD", Some(8), vec![c(7)]),                            // 10
        ];
        let owners = [(0, 1), (1, 2), (2, 3), (3, 5), (5, 6), (6, 9), (7, 10)];
        let mut tree = StructTree::default();
        tree.elements = elements;
        tree.roots = vec![0];
        let texts = ["Title", "Read the", "manual", "First item", "", "", "Name", "Ana"];
        let mut by_mcid = Vec::new();
        for (i, s) in texts.iter().enumerate() {
            let y = 100.0 + i as f32 * 20.0;
            by_mcid.push((i as i64, line_text(&[(s, 50.0, y)])));
        }
        let marked = MarkedText { by_mcid, unmarked: line_text(&[("page 1 of 9", 50.0, 780.0)]) };
        let link = Link { rect: [40.0, 135.0, 120.0, 155.0], target: Target::Uri("https://x.hr".into()) };
        let m = from_structure(&tree, 0, &owners, &marked, vec![link]);
        assert!(m.tagged);
        let root = &m.items[m.roots[0] as usize];
        assert_eq!(root.kind, Kind::Section);
        let kinds: Vec<Kind> = root.children.iter().map(|&c| m.items[c as usize].kind).collect();
        assert_eq!(kinds, [Kind::Heading(1), Kind::Paragraph, Kind::List, Kind::Figure, Kind::Table]);
        let kid = |i: usize| &m.items[root.children[i] as usize];
        assert_eq!(kid(0).text, "Title");
        assert_eq!(kid(0).lang.as_deref(), Some("hr-HR"));
        assert_eq!(kid(1).text, "Read the manual", "a link's text reads as part of its paragraph");
        let l = &m.items[kid(1).children[0] as usize];
        assert_eq!((l.kind, l.text.as_str(), l.url.as_deref()), (Kind::Link(Some(0)), "manual", Some("https://x.hr")));
        assert_eq!(m.items[kid(2).children[0] as usize].text, "First item");
        assert_eq!(kid(3).text, "A red circle");
        let row = &m.items[kid(4).children[0] as usize];
        let cells: Vec<(Kind, &str)> = row.children.iter().map(|&c| (m.items[c as usize].kind, m.items[c as usize].text.as_str())).collect();
        assert_eq!(cells, [(Kind::ColumnHeader, "Name"), (Kind::Cell, "Ana")]);
        assert!(!m.items.iter().any(|i| i.text.contains("page 1 of 9")), "artifacts are not read");
        assert!(root.bounds.is_some_and(|b| b[1] <= 100.0 && b[3] >= 250.0), "bounds go up to the blocks around");
        assert_eq!(link_order(&m).len(), 1, "the link annotation is not added twice");
    }

    #[test]
    fn page_nodes_carry_the_transform_and_ids_are_stable() {
        let v = PageView { page: 3, transform: [2.0, 0.0, 0.0, 2.0, 10.0, 20.0], size: (612.0, 792.0), name: "Page 4".into() };
        let m = from_text(&line_text(&[("Hello", 0.0, 0.0)]), Vec::new());
        let n = page_node(7, &v, Some(&m), &[], "loading");
        assert_eq!(n.role(), Role::Region);
        assert_eq!(n.label(), Some("Page 4"));
        assert_eq!(n.transform().map(|t| t.as_coeffs()), Some([2.0, 0.0, 0.0, 2.0, 10.0, 20.0]));
        assert_eq!(n.children(), &[item_id(7, 3, 0)]);
        assert_eq!(page_node(7, &v, None, &[], "loading").label(), Some("Page 4 (loading)"));
        assert_eq!(item_id(7, 3, 0), item_id(7, 3, 0));
        assert_ne!(item_id(7, 3, 0), item_id(8, 3, 0), "another document, other ids");
        assert_ne!(page_id(7, 3), document_id());
    }
}
