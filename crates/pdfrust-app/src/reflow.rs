//! The reflow reading view's text (View → Reflow; the interface is
//! `reflow_ui.rs`): each page turned into blocks — headings, paragraphs,
//! list items, tables, figures — to be set again at the window's width.
//!
//! A tagged document gives them through its structure tree (headings by
//! level, `L`/`LI`/`Lbl`/`LBody`, `Table`/`TR`/`TH`/`TD`, figures by their
//! `/Alt`). Any other page is rebuilt from its text lines: a paragraph ends
//! at a larger gap, an indented first line, a short line ending a sentence,
//! a change of type size, a bullet or a column; words hyphenated across
//! lines are joined; lines repeated at the top or bottom of the pages around
//! (running headers, footers) and page numbers are dropped. The text keeps
//! the extraction's reading order (columns one after the other).
//!
//! Every block keeps the page and the place of each of its source lines,
//! so a click in the reflowed text finds the place on the page.
//!
//! Built page by page on a thread ([`Builder`]), newest request first.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use pdfrust_core::PageSource;
use pdfrust_scene::{Document, MarkedText, PageText, StructKid, StructTree};

/// What a block is.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// Level 1 (largest) to 6.
    Heading(u8),
    Paragraph,
    /// A list item: its label ("•", "2.", "b)") and nesting (0 outermost).
    Item { label: String, depth: u8 },
    /// Rows of cells (`text` is the cells joined, for searching).
    Table(Vec<Vec<String>>),
    /// A figure's alternate description (`text`; empty: none given).
    Figure,
}

/// A run of reflowed text.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub kind: Kind,
    pub text: String,
    /// Where each source line starts in `text` (bytes) and its place on the
    /// page (page space: x0, y0, x1, y1).
    pub lines: Vec<(usize, [f32; 4])>,
}

impl Block {
    fn new(kind: Kind, text: String, rect: Option<[f32; 4]>) -> Self {
        Self { kind, text, lines: rect.map(|r| vec![(0, r)]).unwrap_or_default() }
    }

    /// The place on the page of the text at byte `at` (its source line).
    pub fn place(&self, at: usize) -> Option<[f32; 4]> {
        self.lines.iter().rev().find(|(s, _)| *s <= at).or(self.lines.first()).map(|(_, r)| *r)
    }
}

/// The blocks of one page.
#[derive(Debug, Clone, PartialEq)]
pub struct ReflowPage {
    pub page: usize,
    pub label: String,
    pub blocks: Vec<Block>,
}

impl ReflowPage {
    pub fn chars(&self) -> usize {
        self.blocks.iter().map(|b| b.text.len()).sum()
    }
}

// ------------------------------------------------------ untagged pages

/// A text line of a page.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub text: String,
    pub rect: [f32; 4],
}

impl Line {
    fn h(&self) -> f32 {
        self.rect[3] - self.rect[1]
    }
}

/// The lines of a page text (empty ones left out).
pub fn lines_of(t: &PageText) -> Vec<Line> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut rect: Option<[f32; 4]> = None;
    let flush = |text: &mut String, rect: &mut Option<[f32; 4]>, out: &mut Vec<Line>| {
        let s = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if let (false, Some(r)) = (s.is_empty(), *rect) {
            out.push(Line { text: s, rect: r });
        }
        text.clear();
        *rect = None;
    };
    for (i, &c) in t.chars().iter().enumerate() {
        if c == '\n' {
            flush(&mut text, &mut rect, &mut out);
            continue;
        }
        text.push(c);
        let b = t.char_box(i);
        if b.width() > 0.0 && b.height() > 0.0 {
            let b = [b.x0 as f32, b.y0 as f32, b.x1 as f32, b.y1 as f32];
            rect = Some(match rect {
                Some(r) => [r[0].min(b[0]), r[1].min(b[1]), r[2].max(b[2]), r[3].max(b[3])],
                None => b,
            });
        }
    }
    flush(&mut text, &mut rect, &mut out);
    out
}

/// A line's text as running headers are matched: lower case, digit runs
/// as `#`.
pub fn shape(s: &str) -> String {
    let mut out = String::new();
    let mut digit = false;
    for c in s.chars() {
        if c.is_ascii_digit() {
            if !digit {
                out.push('#');
            }
            digit = true;
        } else {
            digit = false;
            out.extend(c.to_lowercase());
        }
    }
    out
}

/// The top (`Some(true)`) or bottom (`Some(false)`) eighth of a page.
pub fn zone(rect: [f32; 4], page_height: f32) -> Option<bool> {
    let h = page_height.max(1.0);
    if rect[3] <= h * 0.12 {
        Some(true)
    } else if rect[1] >= h * 0.88 {
        Some(false)
    } else {
        None
    }
}

/// The shapes of a page's top and bottom lines.
pub fn zone_shapes(lines: &[Line], page_height: f32) -> Vec<(bool, String)> {
    lines.iter().filter_map(|l| Some((zone(l.rect, page_height)?, shape(&l.text)))).collect()
}

/// Leave out page numbers, and lines whose shape is among `running` (in the
/// same zone), from the top and bottom of a page.
pub fn drop_running(lines: Vec<Line>, page_height: f32, running: &HashSet<(bool, String)>) -> Vec<Line> {
    lines
        .into_iter()
        .filter(|l| match zone(l.rect, page_height) {
            Some(z) => !pdfrust_scene::compare::is_page_number(&l.text) && !running.contains(&(z, shape(&l.text))),
            None => true,
        })
        .collect()
}

fn median(mut v: Vec<f32>) -> f32 {
    if v.is_empty() {
        return 10.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

const BULLETS: &[char] = &['•', '◦', '▪', '‣', '·', '–', '-', '*', '●', '○', '■', '□', '►', '✓'];

/// A list item's label at the start of a line ("•", "3.", "b)", "iv."),
/// and where the text after it starts (bytes).
pub fn list_label(s: &str) -> Option<(String, usize)> {
    let first = s.chars().next()?;
    if BULLETS.contains(&first) {
        let rest = &s[first.len_utf8()..];
        if rest.starts_with(' ') && rest.trim().chars().next().is_some() {
            return Some((first.to_string(), first.len_utf8() + 1));
        }
        return None;
    }
    let (word, rest) = s.split_once(' ')?;
    if rest.trim().is_empty() || word.len() > 6 {
        return None;
    }
    let body = word.strip_suffix('.').or_else(|| word.strip_suffix(')'))?;
    let numeric = !body.is_empty() && body.bytes().all(|b| b.is_ascii_digit()) && body.len() <= 3;
    let letter = body.chars().count() == 1 && body.chars().all(|c| c.is_alphabetic() && c.is_lowercase());
    let roman = !body.is_empty() && body.len() <= 5 && body.chars().all(|c| matches!(c, 'i' | 'v' | 'x'));
    (numeric || letter || roman).then(|| (word.to_owned(), word.len() + 1))
}

/// Append `line` to `text`: a word hyphenated at the end of the text is
/// joined with the line's first word, else a space goes between. Returns
/// where the line starts in `text`.
fn join(text: &mut String, line: &str) -> usize {
    if text.is_empty() {
        text.push_str(line);
        return 0;
    }
    let ends_hyphen = text.ends_with('-') && text[..text.len() - 1].chars().last().is_some_and(char::is_alphabetic);
    let next_lower = line.chars().next().is_some_and(|c| c.is_lowercase());
    if ends_hyphen && next_lower {
        text.pop();
    } else {
        text.push(' ');
    }
    let at = text.len();
    text.push_str(line);
    at
}

/// Paragraphs, headings and list items from a page's lines (headers and
/// footers already dropped).
pub fn blocks_from_lines(lines: &[Line]) -> Vec<Block> {
    let long: Vec<f32> = lines.iter().filter(|l| l.text.chars().count() > 20).map(Line::h).collect();
    let body = if long.is_empty() { median(lines.iter().map(Line::h).collect()) } else { median(long) }.max(1.0);
    let min_x = lines.iter().map(|l| l.rect[0]).fold(f32::INFINITY, f32::min);
    // The right edge of the text column a line belongs to.
    let right_of = |l: &Line| lines.iter().filter(|o| (o.rect[0] - l.rect[0]).abs() < 4.0 * body).map(|o| o.rect[2]).fold(l.rect[2], f32::max);
    let mut out: Vec<Block> = Vec::new();
    let mut cur: Option<(Block, usize, f32, f32)> = None; // block, lines, its left edge, its line height
    let finish = |cur: &mut Option<(Block, usize, f32, f32)>, out: &mut Vec<Block>| {
        if let Some((mut b, n, _, h)) = cur.take() {
            if b.kind == Kind::Paragraph && n <= 3 && h >= body * 1.25 {
                let r = h / body;
                b.kind = Kind::Heading(if r >= 1.8 { 1 } else if r >= 1.45 { 2 } else { 3 });
            }
            out.push(b);
        }
    };
    let mut prev: Option<&Line> = None;
    for l in lines {
        let label = list_label(&l.text);
        let new = match (prev, &cur) {
            (Some(p), Some((_, _, left, h))) => {
                let gap = l.rect[1] - p.rect[3];
                let up = l.rect[1] < p.rect[1] - 1.0;
                let size = (l.h() - h).abs() > 0.2 * body;
                let indent = l.rect[0] > p.rect[0] + 1.0 * body && l.rect[0] > *left + 1.0 * body;
                let short = p.rect[2] < right_of(p) - 3.0 * body && p.text.ends_with(['.', ':', '!', '?', '"', '\u{201d}']);
                gap > 0.8 * body.max(*h) || up || size || indent || short || label.is_some()
            }
            _ => true,
        };
        if new {
            finish(&mut cur, &mut out);
            let (kind, text) = match &label {
                Some((lab, at)) => {
                    let depth = ((l.rect[0] - min_x) / (2.0 * body)).round().clamp(0.0, 6.0) as u8;
                    (Kind::Item { label: lab.clone(), depth }, l.text[*at..].trim().to_owned())
                }
                None => (Kind::Paragraph, l.text.clone()),
            };
            cur = Some((Block { kind, text, lines: vec![(0, l.rect)] }, 1, l.rect[0], l.h()));
        } else if let Some((b, n, _, _)) = &mut cur {
            let at = join(&mut b.text, &l.text);
            b.lines.push((at, l.rect));
            *n += 1;
        }
        prev = Some(l);
    }
    finish(&mut cur, &mut out);
    out
}

// -------------------------------------------------------- tagged pages

const MAX_DEPTH: usize = 64;

/// A marked content's text on one line (line breaks as spaces, hyphenated
/// words joined) and the place of its first character.
fn marked_text(t: &PageText) -> (String, Option<[f32; 4]>) {
    let lines = lines_of(t);
    let mut s = String::new();
    for l in &lines {
        join(&mut s, &l.text);
    }
    (s, lines.first().map(|l| l.rect))
}

struct Walk<'a> {
    tree: &'a StructTree,
    page: usize,
    marked: &'a MarkedText,
    used: HashSet<i64>,
    out: Vec<Block>,
}

impl Walk<'_> {
    fn has_content(&self, e: usize, depth: usize) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        self.tree.elements[e].kids.iter().any(|k| match k {
            StructKid::Element(c) => self.has_content(*c, depth + 1),
            StructKid::Content { page: Some(p), in_xobject: false, .. } => *p == self.page,
            _ => false,
        })
    }

    /// The text of `e` on the page (its `/ActualText` if it has one) and
    /// where it starts.
    fn text(&mut self, e: usize, depth: usize) -> (String, Option<[f32; 4]>) {
        let mut s = String::new();
        let mut first = None;
        self.text_into(e, depth, &mut s, &mut first);
        (s.split_whitespace().collect::<Vec<_>>().join(" "), first)
    }

    fn text_into(&mut self, e: usize, depth: usize, s: &mut String, first: &mut Option<[f32; 4]>) {
        if depth > MAX_DEPTH {
            return;
        }
        let tree = self.tree;
        let el = &tree.elements[e];
        if el.kind() == "Artifact" {
            return;
        }
        if let Some(t) = el.actual_text.clone().or_else(|| if el.is_figure() { el.alt.clone() } else { None }) {
            if self.has_content(e, 0) {
                self.mark_used(e, 0);
                if first.is_none() {
                    *first = self.first_place(e, 0);
                }
                join(s, t.trim());
            }
            return;
        }
        for k in &el.kids {
            match k {
                StructKid::Element(c) => self.text_into(*c, depth + 1, s, first),
                StructKid::Content { page: Some(p), mcid, in_xobject: false } if *p == self.page => {
                    if !self.used.insert(*mcid) {
                        continue;
                    }
                    if let Some(t) = self.marked.get(*mcid) {
                        let (text, place) = marked_text(t);
                        if first.is_none() {
                            *first = place;
                        }
                        if !text.is_empty() {
                            join(s, &text);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn first_place(&self, e: usize, depth: usize) -> Option<[f32; 4]> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.tree.elements[e].kids.iter().find_map(|k| match k {
            StructKid::Element(c) => self.first_place(*c, depth + 1),
            StructKid::Content { page: Some(p), mcid, in_xobject: false } if *p == self.page => self.marked.get(*mcid).and_then(|t| marked_text(t).1),
            _ => None,
        })
    }

    fn mark_used(&mut self, e: usize, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let kids = self.tree.elements[e].kids.clone();
        for k in kids {
            match k {
                StructKid::Element(c) => self.mark_used(c, depth + 1),
                StructKid::Content { page: Some(p), mcid, in_xobject: false } if p == self.page => {
                    self.used.insert(mcid);
                }
                _ => {}
            }
        }
    }

    fn push(&mut self, kind: Kind, text: String, place: Option<[f32; 4]>) {
        if !text.is_empty() || matches!(kind, Kind::Figure | Kind::Table(_)) {
            self.out.push(Block::new(kind, text, place));
        }
    }

    fn element(&mut self, e: usize, list_depth: u8, depth: usize) {
        if depth > MAX_DEPTH || !self.has_content(e, 0) {
            return;
        }
        let tree = self.tree;
        let el = &tree.elements[e];
        let kind = el.kind().to_owned();
        if kind == "Artifact" {
            return;
        }
        if let Some(level) = el.heading_level() {
            let (t, p) = self.text(e, depth);
            let level = if level == 0 { 2 } else { level.min(6) as u8 };
            self.push(Kind::Heading(level), t, p);
            return;
        }
        if el.is_figure() {
            let alt = el.alt.clone().or_else(|| el.actual_text.clone()).unwrap_or_default();
            let place = self.first_place(e, 0);
            self.mark_used(e, 0);
            self.push(Kind::Figure, alt.trim().to_owned(), place);
            return;
        }
        if el.is_list() {
            for k in el.kids.clone() {
                if let StructKid::Element(c) = k {
                    if tree.elements[c].is_list_item() {
                        self.item(c, list_depth, depth + 1);
                    } else {
                        self.element(c, list_depth, depth + 1);
                    }
                }
            }
            return;
        }
        if el.is_list_item() {
            self.item(e, list_depth, depth);
            return;
        }
        if el.is_table() {
            let mut rows = Vec::new();
            let place = self.first_place(e, 0);
            self.rows(e, &mut rows, depth);
            let text = rows.iter().map(|r: &Vec<String>| r.join(" ")).collect::<Vec<_>>().join(" ");
            self.push(Kind::Table(rows), text, place);
            return;
        }
        let grouping = matches!(
            kind.as_str(),
            "Document" | "DocumentFragment" | "Part" | "Art" | "Sect" | "Div" | "Aside" | "NonStruct" | "Private" | "TOC" | "Index" | "Form"
        ) || el.raw_type.is_empty();
        let has_elements = el.kids.iter().any(|k| matches!(k, StructKid::Element(_)));
        let block_kids = el.kids.iter().any(|k| matches!(k, StructKid::Element(c) if !tree.elements[*c].is_inline()));
        if grouping || (has_elements && block_kids && !el.kids.iter().any(|k| matches!(k, StructKid::Content { .. }))) {
            for k in el.kids.clone() {
                match k {
                    StructKid::Element(c) => self.element(c, list_depth, depth + 1),
                    StructKid::Content { page: Some(p), mcid, in_xobject: false } if p == self.page => {
                        // Loose content of a grouping element.
                        if self.used.insert(mcid) {
                            if let Some(t) = self.marked.get(mcid) {
                                let (text, place) = marked_text(t);
                                self.push(Kind::Paragraph, text, place);
                            }
                        }
                    }
                    _ => {}
                }
            }
            return;
        }
        // Any other block (P, Caption, BlockQuote, TOCI, Note ...).
        let (t, p) = self.text(e, depth);
        self.push(Kind::Paragraph, t, p);
    }

    fn item(&mut self, e: usize, list_depth: u8, depth: usize) {
        if depth > MAX_DEPTH || !self.has_content(e, 0) {
            return;
        }
        let tree = self.tree;
        let mut label = String::new();
        let mut body = String::new();
        let mut place = None;
        let mut nested = Vec::new();
        for k in tree.elements[e].kids.clone() {
            let c = match k {
                StructKid::Element(c) => c,
                StructKid::Content { page: Some(p), mcid, in_xobject: false } if p == self.page => {
                    // Content right in the item.
                    if self.used.insert(mcid) {
                        if let Some(t) = self.marked.get(mcid) {
                            let (text, pl) = marked_text(t);
                            join(&mut body, &text);
                            place = place.or(pl);
                        }
                    }
                    continue;
                }
                _ => continue,
            };
            match tree.elements[c].kind() {
                "Lbl" => label = self.text(c, depth + 1).0,
                "LBody" => {
                    // A list inside the body is an inner list.
                    for kk in tree.elements[c].kids.clone() {
                        match kk {
                            StructKid::Element(x) if tree.elements[x].is_list() => nested.push(x),
                            StructKid::Element(x) => {
                                let mut first = None;
                                self.text_into(x, depth + 2, &mut body, &mut first);
                                place = place.or(first);
                            }
                            StructKid::Content { page: Some(p), mcid, in_xobject: false } if p == self.page => {
                                if self.used.insert(mcid) {
                                    if let Some(t) = self.marked.get(mcid) {
                                        let (text, pl) = marked_text(t);
                                        join(&mut body, &text);
                                        place = place.or(pl);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ if tree.elements[c].is_list() => nested.push(c),
                _ => {
                    let mut first = None;
                    self.text_into(c, depth + 1, &mut body, &mut first);
                    place = place.or(first);
                }
            }
        }
        let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
        if label.is_empty() {
            if let Some((l, at)) = list_label(&body) {
                label = l;
                let rest = body[at..].trim().to_owned();
                self.push(Kind::Item { label, depth: list_depth }, rest, place);
            } else {
                self.push(Kind::Item { label: "•".into(), depth: list_depth }, body, place);
            }
        } else {
            self.push(Kind::Item { label, depth: list_depth }, body, place);
        }
        for n in nested {
            self.element(n, list_depth.saturating_add(1).min(6), depth + 1);
        }
    }

    fn rows(&mut self, e: usize, rows: &mut Vec<Vec<String>>, depth: usize) {
        if depth > MAX_DEPTH || rows.len() >= 2000 {
            return;
        }
        let tree = self.tree;
        for k in tree.elements[e].kids.clone() {
            let StructKid::Element(c) = k else { continue };
            let el = &tree.elements[c];
            if el.kind() == "TR" {
                let mut row = Vec::new();
                for kk in el.kids.clone() {
                    if let StructKid::Element(cell) = kk {
                        if tree.elements[cell].is_table_cell() {
                            row.push(self.text(cell, depth + 2).0);
                        }
                    }
                }
                if row.iter().any(|c| !c.is_empty()) {
                    rows.push(row);
                }
            } else if self.has_content(c, 0) {
                // THead, TBody, TFoot.
                self.rows(c, rows, depth + 1);
            }
        }
    }
}

/// The blocks of page `page` of a tagged document: the structure tree's
/// elements on it in order, then marked content no element refers to.
pub fn blocks_from_structure(tree: &StructTree, page: usize, marked: &MarkedText) -> Vec<Block> {
    let mut w = Walk { tree, page, marked, used: HashSet::new(), out: Vec::new() };
    for &r in &tree.roots {
        w.element(r, 0, 0);
    }
    for (mcid, t) in &marked.by_mcid {
        if !w.used.contains(mcid) && tree.element_for_mcid(page, *mcid).is_none() {
            let (text, place) = marked_text(t);
            w.push(Kind::Paragraph, text, place);
        }
    }
    w.out
}

// ---------------------------------------------------------------- finding

/// The places of `needle` in `text`, ignoring case (byte ranges of `text`).
pub fn find_all(text: &str, needle: &str) -> Vec<Range<usize>> {
    let fold = |c: char| c.to_lowercase().next().unwrap_or(c);
    let n: Vec<char> = needle.chars().map(fold).collect();
    if n.is_empty() {
        return Vec::new();
    }
    let hay: Vec<(usize, char)> = text.char_indices().map(|(i, c)| (i, fold(c))).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + n.len() <= hay.len() {
        if hay[i..i + n.len()].iter().map(|x| x.1).eq(n.iter().copied()) {
            let end = hay.get(i + n.len()).map_or(text.len(), |x| x.0);
            out.push(hay[i].0..end);
            i += n.len();
        } else {
            i += 1;
        }
    }
    out
}

// ------------------------------------------------------------- the thread

/// Pages of the document kept for the running-header check (their top and
/// bottom line shapes).
const NEIGHBOURS: usize = 2;

/// Makes [`ReflowPage`]s on a thread of its own, the latest list of wanted
/// pages first. Ends when dropped.
pub struct Builder {
    tx: Sender<Vec<usize>>,
    pub rx: Receiver<ReflowPage>,
}

impl Builder {
    pub fn spawn(doc: Arc<Document>, wake: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let (tx, jobs) = mpsc::channel::<Vec<usize>>();
        let (out, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("pdfrust-reflow".into())
            .spawn(move || {
                let tree = doc.structure_tree().filter(|t| !t.elements.is_empty());
                let mut shapes: HashMap<usize, Vec<(bool, String)>> = HashMap::new();
                let mut shape_order: VecDeque<usize> = VecDeque::new();
                let mut list: VecDeque<usize> = VecDeque::new();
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
                    let Some(page) = list.pop_front() else { continue };
                    if page >= doc.page_count() {
                        continue;
                    }
                    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        build_page(&doc, tree.as_deref(), page, &mut shapes, &mut shape_order)
                    }));
                    let p = built.unwrap_or_else(|_| ReflowPage { page, label: doc.page_label(page), blocks: Vec::new() });
                    if out.send(p).is_err() {
                        return;
                    }
                    wake();
                }
            })
            .ok()?;
        Some(Self { tx, rx })
    }

    pub fn want(&self, pages: Vec<usize>) {
        let _ = self.tx.send(pages);
    }
}

/// The top and bottom line shapes of `page` (cached, a few pages kept).
fn shapes_of<'a>(doc: &Document, page: usize, cache: &'a mut HashMap<usize, Vec<(bool, String)>>, order: &mut VecDeque<usize>) -> &'a [(bool, String)] {
    if !cache.contains_key(&page) {
        let h = doc.page_size(page).height as f32;
        let s = doc.page_text(page).map(|t| zone_shapes(&lines_of(&t), h)).unwrap_or_default();
        cache.insert(page, s);
        order.push_back(page);
        while order.len() > 4 * NEIGHBOURS + 8 {
            if let Some(old) = order.pop_front() {
                cache.remove(&old);
            }
        }
    }
    cache.get(&page).map_or(&[], |v| v.as_slice())
}

fn build_page(
    doc: &Document,
    tree: Option<&StructTree>,
    page: usize,
    shapes: &mut HashMap<usize, Vec<(bool, String)>>,
    order: &mut VecDeque<usize>,
) -> ReflowPage {
    let label = doc.page_label(page);
    if let Some(tree) = tree {
        if let Ok(marked) = doc.marked_text(page) {
            let blocks = blocks_from_structure(tree, page, &marked);
            if !blocks.is_empty() {
                return ReflowPage { page, label, blocks };
            }
        }
    }
    let Ok(text) = doc.page_text(page) else { return ReflowPage { page, label, blocks: Vec::new() } };
    let h = doc.page_size(page).height as f32;
    let lines = lines_of(&text);
    // Running lines: a top or bottom line whose shape is on a page around.
    let own = zone_shapes(&lines, h);
    let mut running = HashSet::new();
    if !own.is_empty() {
        let n = doc.page_count();
        let around: Vec<usize> = (page.saturating_sub(NEIGHBOURS)..(page + NEIGHBOURS + 1).min(n)).filter(|&p| p != page).collect();
        let mut counts: HashMap<(bool, String), usize> = HashMap::new();
        for p in &around {
            let mut seen: Vec<(bool, String)> = shapes_of(doc, *p, shapes, order).to_vec();
            seen.sort();
            seen.dedup();
            for s in seen {
                *counts.entry(s).or_default() += 1;
            }
        }
        let needed = if around.len() >= 3 { 2 } else { 1 };
        for s in own {
            if counts.get(&s).is_some_and(|&c| c >= needed) {
                running.insert(s);
            }
        }
    }
    let lines = drop_running(lines, h, &running);
    ReflowPage { page, label, blocks: blocks_from_lines(&lines) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, x: f32, y: f32, h: f32) -> Line {
        Line { text: text.into(), rect: [x, y, x + text.chars().count() as f32 * h * 0.5, y + h] }
    }

    #[test]
    fn paragraphs_headings_and_hyphenation() {
        let lines = vec![
            line("Uvod u temu", 50.0, 60.0, 20.0),
            line("Ovo je prvi odlomak koji se nastavlja u sljede-", 50.0, 100.0, 10.0),
            line("ćem retku bez prekida, i završava ovdje.", 50.0, 112.0, 10.0),
            line("Drugi odlomak počinje uvlakom i ima više teksta", 70.0, 130.0, 10.0),
            line("koji se proteže preko dva retka u stupcu.", 50.0, 142.0, 10.0),
        ];
        let b = blocks_from_lines(&lines);
        assert_eq!(b.len(), 3, "{b:#?}");
        assert_eq!(b[0].kind, Kind::Heading(1));
        assert_eq!(b[1].kind, Kind::Paragraph);
        assert_eq!(b[1].text, "Ovo je prvi odlomak koji se nastavlja u sljedećem retku bez prekida, i završava ovdje.");
        assert_eq!(b[1].lines.len(), 2);
        // The second source line starts at "ćem".
        let at = b[1].lines[1].0;
        assert!(b[1].text[at..].starts_with("ćem"), "{at}");
        assert_eq!(b[1].place(at), Some(lines[2].rect));
        assert!(b[2].text.starts_with("Drugi odlomak"));
    }

    #[test]
    fn list_items_and_labels() {
        assert_eq!(list_label("• first point"), Some(("•".into(), "•".len() + 1)));
        assert_eq!(list_label("2. second"), Some(("2.".into(), 3)));
        assert_eq!(list_label("b) letter"), Some(("b)".into(), 3)));
        assert_eq!(list_label("iv. roman"), Some(("iv.".into(), 4)));
        assert_eq!(list_label("2024. was a year"), None);
        assert_eq!(list_label("Word. Another"), None);
        assert_eq!(list_label("-5 degrees"), None);
        let lines = vec![line("• jabuke i kruške", 60.0, 100.0, 10.0), line("• šljive", 60.0, 112.0, 10.0), line("◦ unutra", 80.0, 124.0, 10.0)];
        let b = blocks_from_lines(&lines);
        assert_eq!(b.len(), 3, "{b:#?}");
        assert_eq!(b[2].kind, Kind::Item { label: "◦".into(), depth: 1 });
        assert_eq!(b[0].kind, Kind::Item { label: "•".into(), depth: 0 });
        assert_eq!(b[0].text, "jabuke i kruške");
    }

    #[test]
    fn running_lines_and_page_numbers_are_dropped() {
        let lines = vec![
            line("Izvješće 2024", 50.0, 20.0, 10.0),
            line("Tekst stranice.", 50.0, 300.0, 10.0),
            line("- 7 -", 50.0, 820.0, 10.0),
        ];
        let running: HashSet<(bool, String)> = [(true, shape("Izvješće 2025"))].into_iter().collect();
        let kept = drop_running(lines, 842.0, &running);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].text, "Tekst stranice.");
        assert_eq!(shape("Page 12 of 40"), "page # of #");
    }

    #[test]
    fn lines_from_page_text() {
        let chars: Vec<char> = "ab cd\nef".chars().collect();
        let boxes: Vec<[f32; 4]> = (0..chars.len()).map(|i| [i as f32 * 5.0, 10.0, i as f32 * 5.0 + 5.0, 20.0]).collect();
        let t = PageText::from_parts(chars, boxes);
        let l = lines_of(&t);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].text, "ab cd");
        assert_eq!(l[0].rect, [0.0, 10.0, 25.0, 20.0]);
    }

    #[test]
    fn finding_ignores_case() {
        let t = "Čaša vode i ČAŠA mlijeka";
        let hits = find_all(t, "čaša");
        assert_eq!(hits.len(), 2);
        assert_eq!(&t[hits[1].clone()], "ČAŠA");
        assert!(find_all(t, "").is_empty());
        assert!(find_all(t, "pivo").is_empty());
    }

    /// The repository's test documents (skipped where they are missing):
    /// every page gives blocks holding (nearly) all of its words.
    #[test]
    fn real_documents_keep_their_words() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata");
        for name in ["text.pdf", "long.pdf", "rotated.pdf"] {
            let Ok(doc) = Document::open(dir.join(name)) else { continue };
            let mut shapes = HashMap::new();
            let mut order = VecDeque::new();
            for page in 0..doc.page_count().min(6) {
                let p = build_page(&doc, doc.structure_tree().as_deref(), page, &mut shapes, &mut order);
                let words: Vec<String> = lines_of(&doc.page_text(page).unwrap()).iter().flat_map(|l| l.text.split_whitespace().map(str::to_owned).collect::<Vec<_>>()).collect();
                let text: String = p.blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>().join(" ");
                let kept = words.iter().filter(|w| text.contains(w.trim_end_matches('-'))).count();
                assert!(kept * 10 >= words.len() * 9, "{name} page {page}: {kept} of {} words\n{text}", words.len());
                assert!(words.is_empty() || !p.blocks.is_empty());
                assert!(p.blocks.iter().all(|b| b.place(0).is_some()), "{name} page {page}");
            }
        }
    }

    #[test]
    fn a_tagged_document_gives_its_structure() {
        use pdfrust_scene::testpdf::{Builder, V};
        // H1, P, L with two LI, Figure with Alt.
        let mut b = Builder::new();
        b.add(1, V::dict(&[("Type", V::name("Catalog")), ("Pages", V::Ref(2)), ("StructTreeRoot", V::Ref(20)), ("MarkInfo", V::dict(&[("Marked", V::Bool(true))]))]));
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
                ("StructParents", V::Int(0)),
            ]),
        );
        let content = "/H1 <</MCID 0>> BDC BT /F1 20 Tf 40 550 Td (Naslov) Tj ET EMC \
            /P <</MCID 1>> BDC BT /F1 10 Tf 40 500 Td (Prvi odlomak teksta.) Tj ET EMC \
            /LI <</MCID 2>> BDC BT /F1 10 Tf 40 480 Td (Jedan) Tj ET EMC \
            /LI <</MCID 3>> BDC BT /F1 10 Tf 40 465 Td (Dva) Tj ET EMC \
            /Figure <</MCID 4>> BDC 0 0 1 rg 40 300 100 100 re f EMC";
        b.stream(4, &[], content.as_bytes());
        let mc = |m: i64| V::Int(m);
        b.add(20, V::dict(&[("Type", V::name("StructTreeRoot")), ("K", V::Ref(21))]));
        b.add(21, V::dict(&[("Type", V::name("StructElem")), ("S", V::name("Document")), ("P", V::Ref(20)), ("K", V::Arr(vec![V::Ref(22), V::Ref(23), V::Ref(24), V::Ref(27)]))]));
        b.add(22, V::dict(&[("S", V::name("H1")), ("P", V::Ref(21)), ("Pg", V::Ref(3)), ("K", mc(0))]));
        b.add(23, V::dict(&[("S", V::name("P")), ("P", V::Ref(21)), ("Pg", V::Ref(3)), ("K", mc(1))]));
        b.add(24, V::dict(&[("S", V::name("L")), ("P", V::Ref(21)), ("Pg", V::Ref(3)), ("K", V::Arr(vec![V::Ref(25), V::Ref(26)]))]));
        b.add(25, V::dict(&[("S", V::name("LI")), ("P", V::Ref(24)), ("Pg", V::Ref(3)), ("K", mc(2))]));
        b.add(26, V::dict(&[("S", V::name("LI")), ("P", V::Ref(24)), ("Pg", V::Ref(3)), ("K", mc(3))]));
        b.add(27, V::dict(&[("S", V::name("Figure")), ("P", V::Ref(21)), ("Pg", V::Ref(3)), ("Alt", V::text("Plavi kvadrat")), ("K", mc(4))]));
        let doc = Document::from_bytes(Arc::new(b.finish(1))).unwrap();
        let tree = doc.structure_tree().expect("tagged");
        let marked = doc.marked_text(0).unwrap();
        let blocks = blocks_from_structure(&tree, 0, &marked);
        let kinds: Vec<&Kind> = blocks.iter().map(|b| &b.kind).collect();
        assert_eq!(
            kinds,
            vec![
                &Kind::Heading(1),
                &Kind::Paragraph,
                &Kind::Item { label: "•".into(), depth: 0 },
                &Kind::Item { label: "•".into(), depth: 0 },
                &Kind::Figure
            ],
            "{blocks:#?}"
        );
        assert_eq!(blocks[0].text, "Naslov");
        assert_eq!(blocks[1].text, "Prvi odlomak teksta.");
        assert_eq!(blocks[4].text, "Plavi kvadrat");
        assert!(blocks[0].place(0).is_some());
    }
}
