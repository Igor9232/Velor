//! Text-oriented export: the text of pages as a sequence of blocks
//! (headings, paragraphs, list items, tables, figures, page breaks) and
//! that sequence as Markdown, HTML, CSV (tables) or, with `docx.rs`, a
//! Word document.
//!
//! The blocks come from the structure tree of a tagged document (its
//! headings, paragraphs, lists, tables with their spans, figures with
//! their alternate descriptions, `/ActualText` instead of the content it
//! stands for, artifacts left out), or, for an untagged one, from the
//! extracted text of each page: lines joined into paragraphs where the gap
//! to the next line is not larger than usual and the left edge does not
//! jump, hyphenated words at line ends joined, a line set notably larger
//! than the body text of the document taken as a heading (three levels by
//! size), lines starting with a bullet or a number taken as list items.
//! This is a text and structure export, not a layout-faithful conversion:
//! positions, fonts, colours and images of the pages are not kept.
//!
//! Tables to CSV: the tables of the structure tree, or the characters of a
//! rectangle of a page split into rows by their lines and into columns
//! where a vertical gap runs through every row (a histogram of the
//! character coverage across the rectangle).

use pdfrust_scene::{PageText, StructElement, StructKid, StructTree};
use rustc_hash::FxHashMap;

use crate::EditError;

/// A cell of a table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cell {
    pub text: String,
    pub header: bool,
    pub col_span: u32,
    pub row_span: u32,
}

/// A block of text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// Level 1 to 6.
    Heading { level: u8, text: String },
    Paragraph(String),
    /// `depth` 0 for a top-level list; `label` as written ("1.", "•").
    ListItem { depth: usize, ordered: bool, label: Option<String>, text: String },
    Table(Vec<Vec<Cell>>),
    /// A figure: its alternate description.
    Figure { alt: Option<String> },
    /// Page `n` (1-based) starts.
    PageBreak(usize),
}

/// The blocks of some pages.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextDoc {
    pub title: Option<String>,
    pub lang: Option<String>,
    pub blocks: Vec<Block>,
    /// The blocks come from the structure tree.
    pub tagged: bool,
}

// ------------------------------------------------------------- extraction

/// Lines of a page text: (text, box) of each, in drawing order.
struct Line {
    text: String,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl Line {
    fn height(&self) -> f64 {
        (self.y1 - self.y0).max(0.0)
    }
}

fn lines_of(t: &PageText) -> Vec<Line> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    let flush = |cur: &mut String, b: &mut [f64; 4], out: &mut Vec<Line>| {
        let text = cur.trim().to_owned();
        if !text.is_empty() && b[0] <= b[2] {
            out.push(Line { text, x0: b[0], y0: b[1], x1: b[2], y1: b[3] });
        }
        cur.clear();
        *b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    };
    for (i, &c) in t.chars().iter().enumerate() {
        if c == '\n' {
            flush(&mut cur, &mut b, &mut out);
            continue;
        }
        cur.push(c);
        let r = t.char_box(i);
        if r.width() > 0.0 || r.height() > 0.0 {
            b = [b[0].min(r.x0), b[1].min(r.y0), b[2].max(r.x1), b[3].max(r.y1)];
        }
    }
    flush(&mut cur, &mut b, &mut out);
    out
}

/// `a` followed by `b` in running text: a hyphenated word at the end of
/// `a` joined, else a space between them.
fn join_text(a: &mut String, b: &str) {
    let b = b.trim();
    if b.is_empty() {
        return;
    }
    if a.is_empty() {
        a.push_str(b);
        return;
    }
    let ends_hyphen = a.ends_with('-') && a.chars().rev().nth(1).is_some_and(char::is_alphabetic);
    if ends_hyphen && b.chars().next().is_some_and(char::is_lowercase) {
        a.pop();
        a.push_str(b);
        return;
    }
    if !a.ends_with(char::is_whitespace) {
        a.push(' ');
    }
    a.push_str(b);
}

/// A list label at the start of `s`: (label, ordered, rest).
fn list_label(s: &str) -> Option<(String, bool, String)> {
    let mut it = s.char_indices();
    let (_, first) = it.next()?;
    if matches!(first, '•' | '◦' | '▪' | '■' | '‣' | '–' | '—' | '-' | '*' | '·' | '\u{f0b7}' | '\u{f0a7}') {
        let rest = s[first.len_utf8()..].trim_start();
        if rest.len() < s.len() - first.len_utf8() && !rest.is_empty() {
            return Some((first.to_string(), false, rest.to_owned()));
        }
        return None;
    }
    // "1." "12)" "a)" "iv."
    let end = s.find(|c: char| c == '.' || c == ')')?;
    let head = &s[..end];
    let numeric = !head.is_empty() && head.len() <= 3 && head.bytes().all(|b| b.is_ascii_digit());
    let letter = head.len() == 1 && head.bytes().all(|b| b.is_ascii_lowercase()) && s.as_bytes().get(end) == Some(&b')');
    if !(numeric || letter) {
        return None;
    }
    let rest = &s[end + 1..];
    if !rest.starts_with(' ') || rest.trim().is_empty() {
        return None;
    }
    Some((s[..=end].to_owned(), true, rest.trim_start().to_owned()))
}

/// The body text height of `pages` (the most common line height, by
/// characters).
fn body_height(pages: &[Vec<Line>]) -> f64 {
    let mut hist: FxHashMap<i64, usize> = FxHashMap::default();
    for l in pages.iter().flatten() {
        *hist.entry((l.height() * 4.0).round() as i64).or_default() += l.text.chars().count();
    }
    hist.into_iter().max_by_key(|&(h, n)| (n, -h)).map_or(10.0, |(h, _)| h as f64 / 4.0).max(1.0)
}

/// Blocks of an untagged page's lines (`body`: the body text height).
fn blocks_of_lines(lines: &[Line], body: f64, out: &mut Vec<Block>) {
    let mut para: Option<(String, &Line, f64)> = None; // text, last line, left edge
    let mut item: Option<(String, bool, String, f64)> = None; // label, ordered, text, text x
    let flush = |para: &mut Option<(String, &Line, f64)>, item: &mut Option<(String, bool, String, f64)>, out: &mut Vec<Block>| {
        if let Some((t, _, _)) = para.take() {
            out.push(Block::Paragraph(t));
        }
        if let Some((label, ordered, text, _)) = item.take() {
            out.push(Block::ListItem { depth: 0, ordered, label: Some(label), text });
        }
    };
    let mut prev: Option<&Line> = None;
    for l in lines {
        let h = l.height();
        let ratio = h / body;
        let gap = prev.map(|p| l.y0 - p.y1);
        let near = |p: &Line| gap.is_some_and(|g| g >= -0.5 * body && g <= 0.8 * body.max(p.height()));
        if ratio >= 1.15 && l.text.chars().count() <= 200 {
            // A heading: one or more lines of the same size close together.
            let level = if ratio >= 1.6 {
                1
            } else if ratio >= 1.3 {
                2
            } else {
                3
            };
            if let (Some(Block::Heading { level: pl, text }), Some(p)) = (out.last_mut(), prev) {
                if *pl == level && near(p) && para.is_none() && item.is_none() && (p.height() - h).abs() < 0.1 * h {
                    join_text(text, &l.text);
                    prev = Some(l);
                    continue;
                }
            }
            flush(&mut para, &mut item, out);
            out.push(Block::Heading { level, text: l.text.clone() });
            prev = Some(l);
            continue;
        }
        if let Some((label, ordered, rest)) = list_label(&l.text) {
            flush(&mut para, &mut item, out);
            let text_x = l.x0 + (l.x1 - l.x0) * (label.chars().count() as f64 + 1.0) / l.text.chars().count().max(1) as f64;
            item = Some((label, ordered, rest, text_x));
            prev = Some(l);
            continue;
        }
        // A continuation of the list item (indented under its text).
        if let (Some((_, _, text, x)), Some(p)) = (&mut item, prev) {
            if near(p) && l.x0 >= *x - body {
                join_text(text, &l.text);
                prev = Some(l);
                continue;
            }
        }
        if let Some((text, last, left)) = &mut para {
            let same_edge = (l.x0 - *left).abs() <= 1.5 * body || (l.x0 - last.x0).abs() <= 1.5 * body;
            if near(last) && same_edge && (last.height() - h).abs() <= 0.25 * body {
                join_text(text, &l.text);
                *last = l;
                prev = Some(l);
                continue;
            }
        }
        flush(&mut para, &mut item, out);
        para = Some((l.text.clone(), l, l.x0));
        prev = Some(l);
    }
    flush(&mut para, &mut item, out);
}

/// Blocks of untagged pages from their extracted text (`texts[i]` the
/// text of page `pages[i]`).
pub fn blocks_from_text(pages: &[usize], texts: &[PageText]) -> Vec<Block> {
    let lines: Vec<Vec<Line>> = texts.iter().map(lines_of).collect();
    let body = body_height(&lines);
    let mut out = Vec::new();
    for (k, (&p, l)) in pages.iter().zip(&lines).enumerate() {
        if k > 0 {
            out.push(Block::PageBreak(p + 1));
        }
        blocks_of_lines(l, body, &mut out);
    }
    out
}

/// Normalized text of marked content: line breaks as spaces, hyphens at
/// line ends joined.
fn flat(s: &str) -> String {
    let mut out = String::new();
    for l in s.split('\n') {
        join_text(&mut out, l);
    }
    out
}

/// Reads the structure tree for a set of pages.
struct TreeReader<'a> {
    tree: &'a StructTree,
    marked: &'a FxHashMap<usize, pdfrust_scene::MarkedText>,
    /// The pages exported, in order.
    pages: &'a [usize],
    out: Vec<Block>,
    page: Option<usize>,
}

impl TreeReader<'_> {
    fn el(&self, e: usize) -> &StructElement {
        &self.tree.elements[e]
    }

    /// The first exported page element `e` has content on.
    fn first_page(&self, e: usize, depth: usize) -> Option<usize> {
        if depth > 64 {
            return None;
        }
        for k in &self.el(e).kids {
            match k {
                StructKid::Element(c) => {
                    if let Some(p) = self.first_page(*c, depth + 1) {
                        return Some(p);
                    }
                }
                StructKid::Content { page: Some(p), in_xobject: false, .. } if self.pages.contains(p) => return Some(*p),
                _ => {}
            }
        }
        None
    }

    /// The text of element `e` on the exported pages.
    fn text(&self, e: usize, depth: usize) -> String {
        let el = self.el(e);
        if depth > 64 || el.kind() == "Artifact" {
            return String::new();
        }
        if let Some(t) = &el.actual_text {
            return if self.first_page(e, 0).is_some() { t.clone() } else { String::new() };
        }
        let mut s = String::new();
        for k in &el.kids {
            match k {
                StructKid::Element(c) => {
                    let t = self.text(*c, depth + 1);
                    if self.el(*c).is_inline() && !s.ends_with(' ') {
                        s.push_str(&t);
                    } else {
                        join_text(&mut s, &t);
                    }
                }
                StructKid::Content { page: Some(p), mcid, in_xobject: false } => {
                    if let Some(t) = self.marked.get(p).and_then(|m| m.get(*mcid)) {
                        // Runs of one element follow each other directly (a
                        // span may split a word); the extraction put the
                        // spaces between words.
                        s.push_str(&flat(&t.text()));
                    }
                }
                _ => {}
            }
        }
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn page_break(&mut self, e: usize) {
        if let Some(p) = self.first_page(e, 0) {
            match self.page {
                Some(cur) if cur != p => {
                    // Breaks for every exported page that starts here.
                    let (a, b) = (self.pages.iter().position(|&x| x == cur), self.pages.iter().position(|&x| x == p));
                    if let (Some(a), Some(b)) = (a, b) {
                        for &q in self.pages.iter().take(b + 1).skip(a + 1) {
                            self.out.push(Block::PageBreak(q + 1));
                        }
                    }
                    self.page = Some(p);
                }
                None => self.page = Some(p),
                _ => {}
            }
        }
    }

    fn element(&mut self, e: usize, list_depth: usize, depth: usize) {
        if depth > 64 {
            return;
        }
        let el = self.el(e).clone();
        if el.kind() == "Artifact" || self.first_page(e, 0).is_none() {
            return;
        }
        if let Some(level) = el.heading_level() {
            self.page_break(e);
            let level = if level == 0 { (depth as u32).clamp(1, 6) } else { level.clamp(1, 6) };
            let t = self.text(e, 0);
            if !t.is_empty() {
                self.out.push(Block::Heading { level: level as u8, text: t });
            }
            return;
        }
        if el.is_figure() {
            self.page_break(e);
            self.out.push(Block::Figure { alt: el.alt.clone().or(el.actual_text.clone()).filter(|a| !a.trim().is_empty()) });
            return;
        }
        if el.is_table() {
            self.page_break(e);
            let rows = self.table_rows(e);
            if !rows.is_empty() {
                self.out.push(Block::Table(rows));
            }
            return;
        }
        if el.is_list() {
            let ordered = el.attributes.list_numbering.as_deref().is_some_and(|n| {
                matches!(n, "Decimal" | "UpperRoman" | "LowerRoman" | "UpperAlpha" | "LowerAlpha" | "Ordered")
            });
            for k in &el.kids {
                let StructKid::Element(c) = k else { continue };
                let c = *c;
                let kid = self.el(c).clone();
                if kid.is_list_item() {
                    self.list_item(c, ordered, list_depth, depth + 1);
                } else if kid.is_list() {
                    self.element(c, list_depth + 1, depth + 1);
                } else if kid.kind() != "Caption" {
                    self.element(c, list_depth, depth + 1);
                } else {
                    self.page_break(c);
                    let t = self.text(c, 0);
                    if !t.is_empty() {
                        self.out.push(Block::Paragraph(t));
                    }
                }
            }
            return;
        }
        let container = matches!(
            el.kind(),
            "Document" | "DocumentFragment" | "Part" | "Art" | "Sect" | "Div" | "Aside" | "TOC" | "Index" | "NonStruct" | "Private" | "Form"
        ) || el.kids.iter().any(|k| matches!(k, StructKid::Element(c) if !self.el(*c).is_inline()));
        if container {
            // Content directly in a container: paragraphs of its own.
            let mut pending = String::new();
            for k in &el.kids {
                match k {
                    StructKid::Element(c) if !self.el(*c).is_inline() => {
                        if !pending.trim().is_empty() {
                            self.out.push(Block::Paragraph(std::mem::take(&mut pending).trim().to_owned()));
                        }
                        pending.clear();
                        self.element(*c, list_depth, depth + 1);
                    }
                    StructKid::Element(c) => {
                        self.page_break(*c);
                        join_text(&mut pending, &self.text(*c, depth + 1));
                    }
                    StructKid::Content { page: Some(p), mcid, in_xobject: false } if self.pages.contains(p) => {
                        if let Some(t) = self.marked.get(p).and_then(|m| m.get(*mcid)) {
                            if let Some(&q) = self.pages.iter().find(|&&q| q == *p) {
                                if self.page != Some(q) && self.page.is_some() {
                                    if !pending.trim().is_empty() {
                                        self.out.push(Block::Paragraph(std::mem::take(&mut pending).trim().to_owned()));
                                    }
                                    self.page_break(e);
                                }
                                self.page.get_or_insert(q);
                            }
                            join_text(&mut pending, &flat(&t.text()));
                        }
                    }
                    _ => {}
                }
            }
            if !pending.trim().is_empty() {
                self.out.push(Block::Paragraph(pending.trim().to_owned()));
            }
            return;
        }
        self.page_break(e);
        let t = self.text(e, 0);
        if !t.is_empty() {
            self.out.push(Block::Paragraph(t));
        }
    }

    fn list_item(&mut self, e: usize, ordered: bool, list_depth: usize, depth: usize) {
        self.page_break(e);
        let el = self.el(e).clone();
        let mut label = None;
        let mut text = String::new();
        let mut nested = Vec::new();
        for k in &el.kids {
            match k {
                StructKid::Element(c) => {
                    let kid = self.el(*c);
                    if kid.kind() == "Lbl" {
                        label = Some(self.text(*c, 0)).filter(|l| !l.is_empty());
                    } else if kid.is_list() {
                        nested.push(*c);
                    } else if kid.kind() == "LBody" {
                        // A list inside the body is nested.
                        for kk in &kid.kids {
                            match kk {
                                StructKid::Element(x) if self.el(*x).is_list() => nested.push(*x),
                                StructKid::Element(x) => join_text(&mut text, &self.text(*x, 0)),
                                StructKid::Content { page: Some(p), mcid, in_xobject: false } => {
                                    if let Some(t) = self.marked.get(p).and_then(|m| m.get(*mcid)) {
                                        join_text(&mut text, &flat(&t.text()));
                                    }
                                }
                                _ => {}
                            }
                        }
                    } else {
                        join_text(&mut text, &self.text(*c, 0));
                    }
                }
                StructKid::Content { page: Some(p), mcid, in_xobject: false } => {
                    if let Some(t) = self.marked.get(p).and_then(|m| m.get(*mcid)) {
                        join_text(&mut text, &flat(&t.text()));
                    }
                }
                _ => {}
            }
        }
        // A label written into the text ("1. First") when there is no Lbl.
        let (label, text) = match label {
            Some(l) => (Some(l), text),
            None => match list_label(&text) {
                Some((l, _, rest)) => (Some(l), rest),
                None => (None, text),
            },
        };
        if !text.is_empty() || label.is_some() {
            self.out.push(Block::ListItem { depth: list_depth, ordered, label, text });
        }
        for n in nested {
            self.element(n, list_depth + 1, depth + 1);
        }
    }

    /// The rows of table `e` (through THead, TBody, TFoot).
    fn table_rows(&self, e: usize) -> Vec<Vec<Cell>> {
        let mut rows = Vec::new();
        let mut order = Vec::new();
        // Rows in tree order.
        fn walk(r: &TreeReader<'_>, e: usize, out: &mut Vec<usize>, depth: usize) {
            if depth > 16 {
                return;
            }
            for k in &r.el(e).kids {
                if let StructKid::Element(c) = k {
                    match r.el(*c).kind() {
                        "TR" => out.push(*c),
                        "THead" | "TBody" | "TFoot" => walk(r, *c, out, depth + 1),
                        _ => {}
                    }
                }
            }
        }
        walk(self, e, &mut order, 0);
        for tr in order {
            let mut row = Vec::new();
            for k in &self.el(tr).kids {
                if let StructKid::Element(c) = k {
                    let cell = self.el(*c);
                    if cell.is_table_cell() {
                        row.push(Cell {
                            text: self.text(*c, 0),
                            header: cell.kind() == "TH",
                            col_span: cell.attributes.col_span.unwrap_or(1).max(1),
                            row_span: cell.attributes.row_span.unwrap_or(1).max(1),
                        });
                    }
                }
            }
            if !row.is_empty() {
                rows.push(row);
            }
        }
        rows
    }
}

/// Blocks of `pages` from the structure tree `tree` (`marked`: the text of
/// each page split by marked content).
pub fn blocks_from_tree(tree: &StructTree, pages: &[usize], marked: &FxHashMap<usize, pdfrust_scene::MarkedText>) -> Vec<Block> {
    let mut r = TreeReader { tree, marked, pages, out: Vec::new(), page: None };
    for &root in &tree.roots {
        r.element(root, 0, 0);
    }
    r.out
}

/// The blocks of `pages` of `doc`: from its structure tree when it is
/// tagged (and the tree gives text for these pages), else from the
/// extracted text. `cancelled` is asked between pages.
pub fn text_document(doc: &pdfrust_scene::Document, pages: &[usize], cancelled: &dyn Fn() -> bool) -> Result<TextDoc, EditError> {
    let info = doc.document_info();
    let title = info.title().filter(|t| !t.trim().is_empty());
    let lang = info.lang.clone().filter(|l| !l.trim().is_empty());
    if let Some(tree) = doc.structure_tree() {
        let mut marked = FxHashMap::default();
        for &p in pages {
            if cancelled() {
                return Err(EditError::Cancelled);
            }
            if let Ok(m) = doc.marked_text(p) {
                marked.insert(p, m);
            }
        }
        let blocks = blocks_from_tree(&tree, pages, &marked);
        if blocks.iter().any(|b| !matches!(b, Block::PageBreak(_))) {
            return Ok(TextDoc { title, lang, blocks, tagged: true });
        }
    }
    let mut texts = Vec::with_capacity(pages.len());
    for &p in pages {
        if cancelled() {
            return Err(EditError::Cancelled);
        }
        texts.push(doc.page_text(p).unwrap_or_default());
    }
    Ok(TextDoc { title, lang, blocks: blocks_from_text(pages, &texts), tagged: false })
}

// ---------------------------------------------------------------- writers

fn md_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '*' | '_' | '`' | '[' | ']' | '<' | '>' | '|') {
            out.push('\\');
        }
        out.push(c);
    }
    // Text that would start a heading, a list or a quote.
    let t = out.trim_start();
    let starts_block = t.starts_with('#')
        || t.starts_with("- ")
        || t.starts_with("+ ")
        || t.split_once(". ").is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if starts_block {
        let k = out.len() - t.len();
        let first = t.find(|c: char| !c.is_ascii_digit()).filter(|&i| i > 0).unwrap_or(0);
        out.insert(k + first, '\\');
    }
    out
}

/// A table with its spans resolved into a grid (spanned positions empty).
fn grid(rows: &[Vec<Cell>]) -> Vec<Vec<Option<&Cell>>> {
    let mut g: Vec<Vec<Option<&Cell>>> = Vec::new();
    let mut taken: Vec<Vec<bool>> = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        while g.len() <= r {
            g.push(Vec::new());
            taken.push(Vec::new());
        }
        let mut c = 0;
        for cell in row {
            while taken[r].get(c).copied().unwrap_or(false) {
                c += 1;
            }
            for dr in 0..cell.row_span.clamp(1, 1000) as usize {
                let rr = r + dr;
                while g.len() <= rr {
                    g.push(Vec::new());
                    taken.push(Vec::new());
                }
                for dc in 0..cell.col_span.clamp(1, 1000) as usize {
                    let cc = c + dc;
                    if g[rr].len() <= cc {
                        g[rr].resize(cc + 1, None);
                        taken[rr].resize(cc + 1, false);
                    }
                    taken[rr][cc] = true;
                    if dr == 0 && dc == 0 {
                        g[rr][cc] = Some(cell);
                    }
                }
            }
            c += cell.col_span.max(1) as usize;
        }
    }
    let width = g.iter().map(Vec::len).max().unwrap_or(0);
    for row in &mut g {
        row.resize(width, None);
    }
    g
}

/// GitHub-flavoured Markdown.
pub fn to_markdown(d: &TextDoc) -> String {
    let mut s = String::new();
    if let Some(t) = &d.title {
        if !matches!(d.blocks.first(), Some(Block::Heading { level: 1, .. })) {
            s.push_str(&format!("# {}\n\n", md_escape(t)));
        }
    }
    let mut counters: Vec<usize> = Vec::new();
    for (i, b) in d.blocks.iter().enumerate() {
        if !matches!(b, Block::ListItem { .. }) {
            counters.clear();
        }
        match b {
            Block::Heading { level, text } => s.push_str(&format!("{} {}\n\n", "#".repeat(usize::from(*level).clamp(1, 6)), md_escape(text))),
            Block::Paragraph(t) => s.push_str(&format!("{}\n\n", md_escape(t))),
            Block::ListItem { depth, ordered, text, .. } => {
                counters.resize(depth + 1, 0);
                counters[*depth] += 1;
                let indent = "   ".repeat(*depth);
                if *ordered {
                    s.push_str(&format!("{indent}{}. {}\n", counters[*depth], md_escape(text)));
                } else {
                    s.push_str(&format!("{indent}- {}\n", md_escape(text)));
                }
                if !matches!(d.blocks.get(i + 1), Some(Block::ListItem { .. })) {
                    s.push('\n');
                }
            }
            Block::Table(rows) => {
                let g = grid(rows);
                if g.is_empty() || g[0].is_empty() {
                    continue;
                }
                let cell = |c: &Option<&Cell>| c.map_or(String::new(), |c| md_escape(&c.text));
                for (r, row) in g.iter().enumerate() {
                    s.push('|');
                    for c in row {
                        s.push_str(&format!(" {} |", cell(c)));
                    }
                    s.push('\n');
                    if r == 0 {
                        s.push('|');
                        for _ in row {
                            s.push_str(" --- |");
                        }
                        s.push('\n');
                    }
                }
                s.push('\n');
            }
            Block::Figure { alt } => match alt {
                Some(a) => s.push_str(&format!("*[{}]*\n\n", md_escape(a))),
                None => s.push_str("*[figure]*\n\n"),
            },
            Block::PageBreak(n) => s.push_str(&format!("<!-- page {n} -->\n\n")),
        }
    }
    let t = s.trim_end().to_owned();
    t + "\n"
}

pub(crate) fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => out.push(c),
            // Not allowed in XML 1.0.
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
    out
}

/// A complete HTML5 page.
pub fn to_html(d: &TextDoc) -> String {
    let e = xml_escape;
    let mut s = String::from("<!DOCTYPE html>\n");
    match &d.lang {
        Some(l) => s.push_str(&format!("<html lang=\"{}\">\n", e(l))),
        None => s.push_str("<html>\n"),
    }
    s.push_str("<head>\n<meta charset=\"utf-8\">\n<meta name=\"generator\" content=\"Velor\">\n");
    s.push_str(&format!("<title>{}</title>\n", e(d.title.as_deref().unwrap_or(""))));
    s.push_str("<style>\nbody { max-width: 46em; margin: 2em auto; padding: 0 1em; font-family: sans-serif; line-height: 1.5; }\ntable { border-collapse: collapse; margin: 1em 0; }\nth, td { border: 1px solid #999; padding: 0.2em 0.5em; vertical-align: top; }\nhr.page { border: 0; border-top: 1px dashed #bbb; margin: 2em 0; break-after: page; }\nfigure { font-style: italic; color: #555; }\n</style>\n</head>\n<body>\n");
    // Open lists: (depth, ordered).
    let mut open: Vec<bool> = Vec::new();
    let close_to = |s: &mut String, open: &mut Vec<bool>, depth: usize| {
        while open.len() > depth {
            let o = open.pop().unwrap();
            s.push_str(if o { "</li>\n</ol>\n" } else { "</li>\n</ul>\n" });
        }
    };
    for b in &d.blocks {
        match b {
            Block::ListItem { depth, ordered, text, .. } => {
                let depth = *depth;
                if open.len() > depth + 1 {
                    close_to(&mut s, &mut open, depth + 1);
                }
                if open.len() == depth + 1 {
                    if open[depth] != *ordered {
                        close_to(&mut s, &mut open, depth);
                    } else {
                        s.push_str("</li>\n");
                    }
                }
                while open.len() < depth + 1 {
                    s.push_str(if *ordered { "<ol>\n" } else { "<ul>\n" });
                    open.push(*ordered);
                }
                s.push_str(&format!("<li>{}", e(text)));
            }
            _ => {
                close_to(&mut s, &mut open, 0);
                match b {
                    Block::Heading { level, text } => {
                        let l = (*level).clamp(1, 6);
                        s.push_str(&format!("<h{l}>{}</h{l}>\n", e(text)));
                    }
                    Block::Paragraph(t) => s.push_str(&format!("<p>{}</p>\n", e(t))),
                    Block::Table(rows) => {
                        s.push_str("<table>\n");
                        for row in rows {
                            s.push_str("<tr>");
                            for c in row {
                                let tag = if c.header { "th" } else { "td" };
                                let mut attrs = String::new();
                                if c.col_span > 1 {
                                    attrs.push_str(&format!(" colspan=\"{}\"", c.col_span));
                                }
                                if c.row_span > 1 {
                                    attrs.push_str(&format!(" rowspan=\"{}\"", c.row_span));
                                }
                                s.push_str(&format!("<{tag}{attrs}>{}</{tag}>", e(&c.text)));
                            }
                            s.push_str("</tr>\n");
                        }
                        s.push_str("</table>\n");
                    }
                    Block::Figure { alt } => s.push_str(&format!("<figure>{}</figure>\n", e(alt.as_deref().unwrap_or("")))),
                    Block::PageBreak(n) => s.push_str(&format!("<hr class=\"page\" id=\"page-{n}\">\n")),
                    Block::ListItem { .. } => unreachable!(),
                }
            }
        }
    }
    close_to(&mut s, &mut open, 0);
    s.push_str("</body>\n</html>\n");
    s
}

/// The field separator of CSV files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Delimiter {
    #[default]
    Comma,
    Semicolon,
    Tab,
}

impl Delimiter {
    fn char(self) -> char {
        match self {
            Delimiter::Comma => ',',
            Delimiter::Semicolon => ';',
            Delimiter::Tab => '\t',
        }
    }
}

/// Rows as CSV (RFC 4180: fields with the separator, quotes or line
/// breaks quoted, quotes doubled; lines ended by CRLF).
pub fn to_csv(rows: &[Vec<String>], d: Delimiter) -> String {
    let sep = d.char();
    let mut s = String::new();
    for row in rows {
        for (i, f) in row.iter().enumerate() {
            if i > 0 {
                s.push(sep);
            }
            if f.contains(sep) || f.contains('"') || f.contains('\n') || f.contains('\r') || f.starts_with(' ') || f.ends_with(' ') {
                s.push('"');
                s.push_str(&f.replace('"', "\"\""));
                s.push('"');
            } else {
                s.push_str(f);
            }
        }
        s.push_str("\r\n");
    }
    s
}

/// The tables of `d` as rows of text (spans resolved, spanned positions
/// empty); tables separated by an empty row.
pub fn table_rows(d: &TextDoc) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    for b in &d.blocks {
        if let Block::Table(rows) = b {
            if !out.is_empty() {
                out.push(Vec::new());
            }
            for row in grid(rows) {
                out.push(row.iter().map(|c| c.map_or(String::new(), |c| c.text.clone())).collect());
            }
        }
    }
    out
}

/// The characters of `t` inside `area` (page space, y down: x0, y0, x1,
/// y1) as a table:
/// rows by lines, columns where a vertical gap of at least `min_gap`
/// points (or, `None`, the width of a space of the text) runs through
/// every row. `None` if no character lies inside.
pub fn table_in_area(t: &PageText, area: [f64; 4], min_gap: Option<f64>) -> Option<Vec<Vec<String>>> {
    struct Ch {
        c: char,
        x0: f64,
        x1: f64,
        y0: f64,
        y1: f64,
    }
    let mut chars: Vec<Ch> = Vec::new();
    for (i, &c) in t.chars().iter().enumerate() {
        if c.is_whitespace() {
            continue;
        }
        let b = t.char_box(i);
        if b.width() <= 0.0 && b.height() <= 0.0 {
            continue;
        }
        let (cx, cy) = ((b.x0 + b.x1) / 2.0, (b.y0 + b.y1) / 2.0);
        let [ax0, ay0, ax1, ay1] = area;
        if cx >= ax0.min(ax1) && cx <= ax0.max(ax1) && cy >= ay0.min(ay1) && cy <= ay0.max(ay1) {
            chars.push(Ch { c, x0: b.x0, x1: b.x1, y0: b.y0, y1: b.y1 });
        }
    }
    if chars.is_empty() {
        return None;
    }
    // Rows: characters whose vertical centres lie within half a line of a
    // row's centre.
    chars.sort_by(|a, b| (a.y0 + a.y1).total_cmp(&(b.y0 + b.y1)));
    let mut rows: Vec<Vec<Ch>> = Vec::new();
    for ch in chars {
        let cy = (ch.y0 + ch.y1) / 2.0;
        let h = (ch.y1 - ch.y0).max(1.0);
        match rows.last_mut() {
            Some(r) if {
                let (ry0, ry1) = r.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), c| (a.min(c.y0), b.max(c.y1)));
                (cy - (ry0 + ry1) / 2.0).abs() < 0.5 * h.min(ry1 - ry0).max(1.0)
            } =>
            {
                r.push(ch)
            }
            _ => rows.push(vec![ch]),
        }
    }
    for r in &mut rows {
        r.sort_by(|a, b| a.x0.total_cmp(&b.x0));
    }
    let heights: Vec<f64> = rows.iter().flatten().map(|c| c.y1 - c.y0).collect();
    let mut hs = heights.clone();
    hs.sort_by(f64::total_cmp);
    let h = hs[hs.len() / 2].max(1.0);
    // A gap between words is about a quarter to a third of the size; a
    // column gutter wider than a space and a half.
    let min_gap = min_gap.unwrap_or(0.5 * h).max(0.1);
    // Coverage histogram across the area, in steps of a tenth of a point.
    let x0 = rows.iter().flatten().map(|c| c.x0).fold(f64::INFINITY, f64::min);
    let x1 = rows.iter().flatten().map(|c| c.x1).fold(f64::NEG_INFINITY, f64::max);
    let step = 0.1;
    let n = (((x1 - x0) / step).ceil() as usize).clamp(1, 200_000);
    let mut covered = vec![false; n + 1];
    for c in rows.iter().flatten() {
        let a = (((c.x0 - x0) / step).floor().max(0.0) as usize).min(n);
        let b = (((c.x1 - x0) / step).ceil().max(0.0) as usize).min(n);
        covered[a..=b].iter_mut().for_each(|v| *v = true);
    }
    // Column boundaries: the middle of every uncovered stretch at least
    // `min_gap` wide.
    let mut cuts: Vec<f64> = Vec::new();
    let mut i = 0;
    while i <= n {
        if covered[i] {
            i += 1;
            continue;
        }
        let s = i;
        while i <= n && !covered[i] {
            i += 1;
        }
        if (i - s) as f64 * step >= min_gap {
            cuts.push(x0 + (s + i) as f64 / 2.0 * step);
        }
    }
    let cols = cuts.len() + 1;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let mut cells = vec![String::new(); cols];
        let mut last: Vec<Option<f64>> = vec![None; cols];
        for c in r {
            let cx = (c.x0 + c.x1) / 2.0;
            let k = cuts.iter().take_while(|&&x| x < cx).count();
            if let Some(prev) = last[k] {
                if c.x0 - prev > 0.15 * h {
                    cells[k].push(' ');
                }
            }
            cells[k].push(c.c);
            last[k] = Some(c.x1);
        }
        out.push(cells);
    }
    Some(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A page text of lines: (x, top, size, text) each, characters 0.5
    /// size wide.
    pub(crate) fn page_text(lines: &[(f64, f64, f64, &str)]) -> PageText {
        let (mut chars, mut boxes) = (Vec::new(), Vec::new());
        for (k, &(x, y, size, text)) in lines.iter().enumerate() {
            if k > 0 {
                chars.push('\n');
                boxes.push([0.0; 4]);
            }
            let mut cx = x;
            for c in text.chars() {
                chars.push(c);
                if c == ' ' {
                    boxes.push([0.0; 4]);
                } else {
                    boxes.push([cx as f32, y as f32, (cx + size * 0.5) as f32, (y + size) as f32]);
                }
                cx += size * 0.5;
            }
        }
        PageText::from_parts(chars, boxes)
    }

    #[test]
    fn untagged_text_becomes_paragraphs_headings_and_lists() {
        let t = page_text(&[
            (72.0, 60.0, 20.0, "Izvješće o radu"),
            (72.0, 100.0, 10.0, "Ovo je prvi odlomak koji se nastav-"),
            (72.0, 112.0, 10.0, "lja u drugom retku."),
            (72.0, 140.0, 10.0, "Drugi odlomak, nakon razmaka."),
            (72.0, 160.0, 10.0, "• prva stavka"),
            (72.0, 172.0, 10.0, "2. druga stavka"),
            (72.0, 200.0, 13.0, "Manji naslov"),
            (72.0, 220.0, 10.0, "Kraj."),
        ]);
        let b = blocks_from_text(&[0], &[t]);
        assert_eq!(
            b,
            vec![
                Block::Heading { level: 1, text: "Izvješće o radu".into() },
                Block::Paragraph("Ovo je prvi odlomak koji se nastavlja u drugom retku.".into()),
                Block::Paragraph("Drugi odlomak, nakon razmaka.".into()),
                Block::ListItem { depth: 0, ordered: false, label: Some("•".into()), text: "prva stavka".into() },
                Block::ListItem { depth: 0, ordered: true, label: Some("2.".into()), text: "druga stavka".into() },
                Block::Heading { level: 2, text: "Manji naslov".into() },
                Block::Paragraph("Kraj.".into()),
            ]
        );
    }

    #[test]
    fn page_breaks_between_pages() {
        let a = page_text(&[(72.0, 72.0, 10.0, "Jedan.")]);
        let c = page_text(&[(72.0, 72.0, 10.0, "Tri.")]);
        let b = blocks_from_text(&[0, 2], &[a, c]);
        assert_eq!(b, vec![Block::Paragraph("Jedan.".into()), Block::PageBreak(3), Block::Paragraph("Tri.".into())]);
    }

    pub(crate) fn sample() -> TextDoc {
        TextDoc {
            title: Some("Naslov & <dokument>".into()),
            lang: Some("hr".into()),
            tagged: true,
            blocks: vec![
                Block::Heading { level: 1, text: "Čćžšđ naslov".into() },
                Block::Paragraph("Odlomak s *zvjezdicom* i <oznakom>.".into()),
                Block::ListItem { depth: 0, ordered: false, label: None, text: "a".into() },
                Block::ListItem { depth: 1, ordered: true, label: None, text: "b".into() },
                Block::ListItem { depth: 1, ordered: true, label: None, text: "c".into() },
                Block::ListItem { depth: 0, ordered: false, label: None, text: "d".into() },
                Block::Table(vec![
                    vec![Cell { text: "Ime".into(), header: true, col_span: 2, row_span: 1 }, Cell { text: "Grad".into(), header: true, col_span: 1, row_span: 1 }],
                    vec![
                        Cell { text: "Ana".into(), header: false, col_span: 1, row_span: 2 },
                        Cell { text: "Horvat".into(), header: false, col_span: 1, row_span: 1 },
                        Cell { text: "Zagreb, Split".into(), header: false, col_span: 1, row_span: 1 },
                    ],
                    vec![Cell { text: "Kovač".into(), header: false, col_span: 1, row_span: 1 }, Cell { text: "Osijek \"centar\"".into(), header: false, col_span: 1, row_span: 1 }],
                ]),
                Block::PageBreak(2),
                Block::Figure { alt: Some("Graf prihoda".into()) },
            ],
        }
    }

    #[test]
    fn markdown_and_html() {
        let d = sample();
        let md = to_markdown(&d);
        assert!(md.starts_with("# Čćžšđ naslov\n\nOdlomak s \\*zvjezdicom\\* i \\<oznakom\\>.\n\n- a\n   1. b\n   2. c\n- d\n\n"), "{md}");
        assert!(md.contains("| Ime |  | Grad |\n| --- | --- | --- |\n| Ana | Horvat | Zagreb, Split |\n|  | Kovač | Osijek \"centar\" |\n"), "{md}");
        assert!(md.contains("<!-- page 2 -->") && md.contains("*[Graf prihoda]*"));
        let html = to_html(&d);
        assert!(html.contains("<html lang=\"hr\">") && html.contains("<title>Naslov &amp; &lt;dokument&gt;</title>"));
        assert!(html.contains("<ul>\n<li>a<ol>\n<li>b</li>\n<li>c</li>\n</ol>\n</li>\n<li>d</li>\n</ul>\n"), "{html}");
        assert!(html.contains("<th colspan=\"2\">Ime</th>") && html.contains("<td rowspan=\"2\">Ana</td>"));
        assert!(crate::docx::tests::well_formed(&html.replace("<!DOCTYPE html>\n", "").replace("<meta charset=\"utf-8\">", "").replace("<meta name=\"generator\" content=\"Velor\">", "").replace("<hr class=\"page\" id=\"page-2\">", "")));
    }

    #[test]
    fn csv_quotes_and_resolves_spans() {
        let rows = table_rows(&sample());
        assert_eq!(rows[0], ["Ime", "", "Grad"]);
        assert_eq!(rows[2], ["", "Kovač", "Osijek \"centar\""]);
        let csv = to_csv(&rows, Delimiter::Comma);
        assert!(csv.contains("Ana,Horvat,\"Zagreb, Split\"\r\n,Kovač,\"Osijek \"\"centar\"\"\"\r\n"), "{csv}");
        let semi = to_csv(&rows, Delimiter::Semicolon);
        assert!(semi.contains("Ana;Horvat;Zagreb, Split\r\n"));
        assert!(to_csv(&rows, Delimiter::Tab).contains("Ime\t\tGrad\r\n"));
    }

    #[test]
    fn columns_are_found_in_an_area() {
        // Three columns at x 72, 200, 330; the second holds two words.
        let t = page_text(&[
            (40.0, 50.0, 10.0, "Naslov izvan"),
            (72.0, 100.0, 10.0, "Šifra"),
            (200.0, 100.0, 10.0, "Naziv artikla"),
            (330.0, 100.0, 10.0, "Cijena"),
            (72.0, 115.0, 10.0, "A-1"),
            (200.0, 115.0, 10.0, "Čaša"),
            (330.0, 115.0, 10.0, "3,50"),
            (72.0, 130.0, 10.0, "B-22"),
            (200.0, 130.0, 10.0, "Tanjur duboki"),
            (330.0, 130.0, 10.0, "12,00"),
        ]);
        let area = [60.0, 90.0, 400.0, 145.0];
        let rows = table_in_area(&t, area, None).unwrap();
        assert_eq!(rows, vec![vec!["Šifra", "Naziv artikla", "Cijena"], vec!["A-1", "Čaša", "3,50"], vec!["B-22", "Tanjur duboki", "12,00"]]);
        assert!(table_in_area(&t, [500.0, 500.0, 600.0, 600.0], None).is_none());
    }
}
