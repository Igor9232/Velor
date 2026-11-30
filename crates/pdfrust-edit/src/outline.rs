//! Bookmarks (the document outline): read them as a tree of [`Bookmark`]s,
//! change the tree (add, rename, delete, move and nest items, set their
//! destination, style, colour and open state; helpers address items by
//! their path of indexes), and write the document with it
//! ([`write_outline`]). Bookmarks can also be made from the page labels or
//! from a list of (title, page, level).

use std::path::Path;

use hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, ObjectIdentifier};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::writer::extras::{decode_text, text_bytes, Extras, Node, Obj, Target};
use crate::writer::{CatalogFrom, OutPage};
use crate::{Doc, EditError, Options, Outcome, Progress};

/// How a destination shows its page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fit {
    /// The whole page.
    Page,
    /// The page's width, `top` at the top of the window.
    Width { top: Option<f64> },
    /// The page's height, `left` at the left of the window.
    Height { left: Option<f64> },
    /// Point (left, top) at the top left of the window at `zoom` (1 = 100 %;
    /// `None`s keep what the viewer has).
    Xyz { left: Option<f64>, top: Option<f64>, zoom: Option<f64> },
    /// This rectangle (default user space).
    Rect([f64; 4]),
    /// The page's contents (/FitB, /FitBH, /FitBV).
    Bounds,
    BoundsWidth { top: Option<f64> },
    BoundsHeight { left: Option<f64> },
}

impl Fit {
    fn objects(&self) -> Vec<Obj> {
        let o = |v: Option<f64>| v.map_or(Obj::Null, Obj::Real);
        match *self {
            Fit::Page => vec![Obj::name("Fit")],
            Fit::Width { top } => vec![Obj::name("FitH"), o(top)],
            Fit::Height { left } => vec![Obj::name("FitV"), o(left)],
            Fit::Xyz { left, top, zoom } => vec![Obj::name("XYZ"), o(left), o(top), o(zoom)],
            Fit::Rect(r) => vec![Obj::name("FitR"), Obj::Real(r[0]), Obj::Real(r[1]), Obj::Real(r[2]), Obj::Real(r[3])],
            Fit::Bounds => vec![Obj::name("FitB")],
            Fit::BoundsWidth { top } => vec![Obj::name("FitBH"), o(top)],
            Fit::BoundsHeight { left } => vec![Obj::name("FitBV"), o(left)],
        }
    }

    fn read(fit: &[u8], args: &[Option<f64>]) -> Fit {
        let a = |i: usize| args.get(i).copied().flatten();
        match fit {
            b"FitH" => Fit::Width { top: a(0) },
            b"FitV" => Fit::Height { left: a(0) },
            b"XYZ" => Fit::Xyz { left: a(0), top: a(1), zoom: a(2).filter(|z| *z != 0.0) },
            b"FitR" => Fit::Rect([a(0).unwrap_or(0.0), a(1).unwrap_or(0.0), a(2).unwrap_or(0.0), a(3).unwrap_or(0.0)]),
            b"FitB" => Fit::Bounds,
            b"FitBH" => Fit::BoundsWidth { top: a(0) },
            b"FitBV" => Fit::BoundsHeight { left: a(0) },
            _ => Fit::Page,
        }
    }
}

/// Where a bookmark leads.
#[derive(Debug, Clone, PartialEq)]
pub enum BookmarkTarget {
    /// Nowhere (a heading for the items below it).
    None,
    /// A page (0-based) of the document.
    Page { page: usize, fit: Fit },
    /// What the bookmark of the document did (a web link, another file, a
    /// script ...): kept as it is.
    Action,
}

/// One bookmark (outline item).
#[derive(Debug, Clone, PartialEq)]
pub struct Bookmark {
    pub title: String,
    pub target: BookmarkTarget,
    /// Its items are shown.
    pub open: bool,
    pub bold: bool,
    pub italic: bool,
    /// Colour of its title (RGB, 0..1).
    pub color: Option<[f32; 3]>,
    pub kids: Vec<Bookmark>,
    /// The item it was read from (for [`BookmarkTarget::Action`]).
    source: Option<ObjectIdentifier>,
}

impl Bookmark {
    /// A bookmark to `page` (the whole page).
    pub fn new(title: impl Into<String>, page: usize) -> Self {
        Self::with_target(title, BookmarkTarget::Page { page, fit: Fit::Page })
    }

    pub fn with_target(title: impl Into<String>, target: BookmarkTarget) -> Self {
        Self { title: title.into(), target, open: false, bold: false, italic: false, color: None, kids: Vec::new(), source: None }
    }

    /// The page it leads to.
    pub fn page(&self) -> Option<usize> {
        match self.target {
            BookmarkTarget::Page { page, .. } => Some(page),
            _ => None,
        }
    }

    /// Set the destination (a page and how to show it).
    pub fn set_destination(&mut self, page: usize, fit: Fit) {
        self.target = BookmarkTarget::Page { page, fit };
    }
}

/// The document's bookmarks.
pub fn read_outline(doc: &Doc) -> Vec<Bookmark> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let pages: FxHashMap<ObjectIdentifier, usize> = (0..doc.page_count()).filter_map(|i| doc.page_id(i).map(|id| (id, i))).collect();
        let first = doc.catalog().and_then(|c| c.get::<Dict<'_>>(b"Outlines")).and_then(|o| o.get::<Dict<'_>>(b"First"));
        let mut seen = FxHashSet::default();
        let mut budget = 200_000usize;
        items(doc, &pages, first, 0, &mut seen, &mut budget)
    }))
    .unwrap_or_default()
}

fn items<'a>(
    doc: &'a Doc,
    pages: &FxHashMap<ObjectIdentifier, usize>,
    first: Option<Dict<'a>>,
    depth: u32,
    seen: &mut FxHashSet<ObjectIdentifier>,
    budget: &mut usize,
) -> Vec<Bookmark> {
    let mut out = Vec::new();
    let mut cur = first;
    while let Some(item) = cur {
        if *budget == 0 || depth > 48 {
            break;
        }
        *budget -= 1;
        if let Some(id) = item.obj_id() {
            if !seen.insert(id) {
                break;
            }
        }
        cur = item.get::<Dict<'a>>(b"Next");
        let title = item.get::<hayro_syntax::object::String<'_>>(b"Title").map(|s| decode_text(s.as_bytes())).unwrap_or_default();
        let action = item.get::<Dict<'a>>(b"A");
        let goto = action.as_ref().is_some_and(|a| a.get::<Name<'_>>(b"S").as_deref() == Some(b"GoTo".as_slice()));
        let dest = if item.contains_key(b"Dest") {
            item.get::<Object<'a>>(b"Dest")
        } else if goto {
            action.as_ref().and_then(|a| a.get::<Object<'a>>(b"D"))
        } else {
            None
        };
        let target = match dest {
            Some(d) => resolve(doc, pages, &d).map_or(BookmarkTarget::None, |(page, fit)| BookmarkTarget::Page { page, fit }),
            None if action.is_some() => BookmarkTarget::Action,
            None => BookmarkTarget::None,
        };
        let flags = item.get::<Object<'a>>(b"F").and_then(|o| o.into_number()).map_or(0, |n| n.as_i64());
        let color = item.get::<Array<'a>>(b"C").and_then(|c| {
            let v: Vec<f32> = c.iter::<Object<'a>>().filter_map(|o| o.into_number().map(|n| n.as_f64() as f32)).collect();
            (v.len() == 3).then(|| [v[0], v[1], v[2]])
        });
        let open = item.get::<Object<'a>>(b"Count").and_then(|o| o.into_number()).is_some_and(|n| n.as_i64() > 0);
        let kids = items(doc, pages, item.get::<Dict<'a>>(b"First"), depth + 1, seen, budget);
        out.push(Bookmark { title, target, open, bold: flags & 2 != 0, italic: flags & 1 != 0, color, kids, source: item.obj_id() });
    }
    out
}

/// A destination (explicit, named, or a dictionary with /D): its page and
/// how it shows it.
pub(crate) fn resolve(doc: &Doc, pages: &FxHashMap<ObjectIdentifier, usize>, dest: &Object<'_>) -> Option<(usize, Fit)> {
    let explicit = match dest {
        Object::Name(n) => named(doc, n)?,
        Object::String(s) => named(doc, s.as_bytes())?,
        o => o.clone(),
    };
    let explicit = match explicit {
        Object::Dict(d) => d.get::<Object<'_>>(b"D")?,
        o => o,
    };
    let Object::Array(arr) = explicit else { return None };
    let page = match arr.raw_iter().next()? {
        MaybeRef::Ref(r) => *pages.get(&r.into())?,
        MaybeRef::NotRef(Object::Number(n)) => usize::try_from(n.as_i64()).ok().filter(|&p| p < doc.page_count())?,
        _ => return None,
    };
    let rest: Vec<Object<'_>> = arr.iter::<Object<'_>>().skip(1).collect();
    let fit = match rest.first() {
        Some(Object::Name(n)) => n.to_vec(),
        _ => Vec::new(),
    };
    let args: Vec<Option<f64>> = rest.iter().skip(1).map(|o| o.clone().into_number().map(|n| n.as_f64())).collect();
    Some((page, Fit::read(&fit, &args)))
}

/// A named destination: the catalog's /Dests or the /Dests name tree.
fn named<'a>(doc: &'a Doc, key: &[u8]) -> Option<Object<'a>> {
    let cat = doc.catalog()?;
    if let Some(o) = cat.get::<Dict<'a>>(b"Dests").and_then(|d| d.get::<Object<'a>>(key)) {
        return Some(o);
    }
    let mut stack = vec![(cat.get::<Dict<'a>>(b"Names")?.get::<Dict<'a>>(b"Dests")?, 0u32)];
    // Each node object once (a DAG of shared nodes is not walked per path).
    let mut visit = crate::source::TreeVisit::new();
    while let Some((node, depth)) = stack.pop() {
        if depth > 32 {
            continue;
        }
        if let Some(names) = node.get::<Array<'a>>(b"Names") {
            let list: Vec<Object<'a>> = names.iter::<Object<'a>>().collect();
            for pair in list.chunks(2) {
                if let [Object::String(k), v] = pair {
                    if k.as_bytes() == key {
                        return Some(v.clone());
                    }
                }
            }
        }
        let kids = crate::source::tree_kids(doc, &node, &mut visit);
        stack.extend(kids.into_iter().map(|k| (k, depth + 1)));
    }
    None
}

// ------------------------------------------------------------- the tree

/// The bookmark at `path` (indexes from the top level down).
pub fn bookmark_at<'b>(tree: &'b [Bookmark], path: &[usize]) -> Option<&'b Bookmark> {
    let (&first, rest) = path.split_first()?;
    let b = tree.get(first)?;
    if rest.is_empty() { Some(b) } else { bookmark_at(&b.kids, rest) }
}

pub fn bookmark_at_mut<'b>(tree: &'b mut [Bookmark], path: &[usize]) -> Option<&'b mut Bookmark> {
    let (&first, rest) = path.split_first()?;
    let b = tree.get_mut(first)?;
    if rest.is_empty() { Some(b) } else { bookmark_at_mut(&mut b.kids, rest) }
}

fn list_at_mut<'b>(tree: &'b mut Vec<Bookmark>, parent: &[usize]) -> Option<&'b mut Vec<Bookmark>> {
    if parent.is_empty() {
        return Some(tree);
    }
    Some(&mut bookmark_at_mut(tree, parent)?.kids)
}

/// Insert `b` as item `index` (clamped) below the bookmark at `parent`
/// (`&[]`: the top level). Returns its path.
pub fn insert_bookmark(tree: &mut Vec<Bookmark>, parent: &[usize], index: usize, b: Bookmark) -> Option<Vec<usize>> {
    let list = list_at_mut(tree, parent)?;
    let i = index.min(list.len());
    list.insert(i, b);
    let mut path = parent.to_vec();
    path.push(i);
    Some(path)
}

/// Remove the bookmark at `path` (with the items below it).
pub fn remove_bookmark(tree: &mut Vec<Bookmark>, path: &[usize]) -> Option<Bookmark> {
    let (&last, parent) = path.split_last()?;
    let list = list_at_mut(tree, parent)?;
    (last < list.len()).then(|| list.remove(last))
}

/// Move the bookmark at `from` (with its items) to be item `index` below
/// the bookmark at `to_parent` (given as it is before the move; not into
/// itself). Returns its new path.
pub fn move_bookmark(tree: &mut Vec<Bookmark>, from: &[usize], to_parent: &[usize], index: usize) -> Option<Vec<usize>> {
    if to_parent.starts_with(from) {
        return None;
    }
    bookmark_at(tree, from)?;
    bookmark_at(tree, to_parent).map(|_| ()).or(to_parent.is_empty().then_some(()))?;
    let (&last, from_parent) = from.split_last()?;
    // Where the target is once the item is out.
    let mut parent = to_parent.to_vec();
    let mut index = index;
    if parent.len() > from_parent.len() && parent.starts_with(from_parent) && parent[from_parent.len()] > last {
        parent[from_parent.len()] -= 1;
    }
    if parent == from_parent && index > last {
        index -= 1;
    }
    let b = remove_bookmark(tree, from)?;
    insert_bookmark(tree, &parent, index, b)
}

/// Make the bookmark at `path` an item of the one before it (Tab in an
/// outline editor). Returns its new path.
pub fn indent_bookmark(tree: &mut Vec<Bookmark>, path: &[usize]) -> Option<Vec<usize>> {
    let (&last, parent) = path.split_last()?;
    if last == 0 {
        return None;
    }
    let mut prev = parent.to_vec();
    prev.push(last - 1);
    let n = bookmark_at(tree, &prev)?.kids.len();
    move_bookmark(tree, path, &prev, n)
}

/// Make the bookmark at `path` follow its parent (Shift+Tab).
pub fn outdent_bookmark(tree: &mut Vec<Bookmark>, path: &[usize]) -> Option<Vec<usize>> {
    let (_, parent) = path.split_last()?;
    let (&p, grand) = parent.split_last()?;
    move_bookmark(tree, path, grand, p + 1)
}

/// One bookmark per page, titled with its page label ("Page 3" style when
/// the document has none: `page_word` and the number).
pub fn bookmarks_from_labels(doc: &Doc, page_word: &str) -> Vec<Bookmark> {
    let labels = crate::writer::extras::page_label_texts(doc);
    let has = doc.catalog().is_some_and(|c| c.contains_key(b"PageLabels"));
    (0..doc.page_count())
        .map(|p| {
            let title = if has { labels.get(p).cloned().unwrap_or_default() } else { format!("{page_word} {}", p + 1) };
            Bookmark::new(title, p)
        })
        .collect()
}

/// Bookmarks from (title, page, level) in reading order: level 0 is the top
/// level; an item one level deeper than the one before goes below it (a
/// deeper jump is taken as one level deeper).
pub fn bookmarks_from_list(list: &[(String, usize, usize)]) -> Vec<Bookmark> {
    let mut tree: Vec<Bookmark> = Vec::new();
    let mut path: Vec<usize> = Vec::new();
    for (title, page, level) in list {
        let level = (*level).min(path.len());
        path.truncate(level);
        let at = insert_bookmark(&mut tree, &path, usize::MAX, Bookmark::new(title.clone(), *page)).expect("parent exists");
        path = at;
    }
    tree
}

/// The bookmarks as the writer writes them.
fn nodes(tree: &[Bookmark], count: usize) -> Vec<Node> {
    tree.iter()
        .map(|b| Node {
            title: text_bytes(&b.title),
            target: match &b.target {
                BookmarkTarget::None => Target::None,
                BookmarkTarget::Page { page, .. } if *page >= count => Target::None,
                BookmarkTarget::Page { page, fit } => Target::Page { page: *page, fit: fit.objects() },
                BookmarkTarget::Action => b.source.map_or(Target::None, |id| Target::Item(0, id)),
            },
            open: b.open,
            color: b.color.map(|c| [f64::from(c[0]), f64::from(c[1]), f64::from(c[2])]),
            style: u8::from(b.italic) | (u8::from(b.bold) << 1),
            kids: nodes(&b.kids, count),
        })
        .collect()
}

/// `doc` with `tree` as its outline (every page kept; an empty tree removes
/// the outline). `out` may be the document itself.
pub fn write_outline(doc: Doc, tree: &[Bookmark], out: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    crate::legacy(write_outline_out(doc, tree, out, opts, &crate::Output::default(), progress), out)
}

/// [`write_outline`] writing the file as `output` says.
pub fn write_outline_out(
    doc: Doc,
    tree: &[Bookmark],
    out: &Path,
    opts: &Options,
    output: &crate::Output,
    progress: &Progress,
) -> Result<Outcome, crate::ProcessError> {
    let n = doc.page_count();
    let mut extras = Extras::default();
    extras.outline = Some(nodes(tree, n));
    let plan: Vec<OutPage> = (0..n).map(|page| OutPage { doc: 0, page, rotate: None }).collect();
    crate::organize::run_x_out(vec![doc], plan, CatalogFrom::Full(0), extras, out, opts, output, progress)
}

/// Bookmarks as indented text: one line per item, two spaces per level,
/// the page number (1-based) after a tab.
pub fn outline_text(tree: &[Bookmark]) -> String {
    fn walk(tree: &[Bookmark], depth: usize, out: &mut String) {
        for b in tree {
            out.push_str(&"  ".repeat(depth));
            out.push_str(&b.title.replace(['\n', '\r', '\t'], " "));
            if let Some(p) = b.page() {
                out.push('\t');
                out.push_str(&(p + 1).to_string());
            }
            out.push('\n');
            walk(&b.kids, depth + 1, out);
        }
    }
    let mut s = String::new();
    walk(tree, 0, &mut s);
    s
}

/// Bookmarks as JSON: `[{"title": ..., "page": 1-based or null, "open":
/// bool, "kids": [...]}, ...]`.
pub fn outline_json(tree: &[Bookmark]) -> String {
    fn walk(tree: &[Bookmark], out: &mut String) {
        out.push('[');
        for (i, b) in tree.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"title\":");
            json_str(out, &b.title);
            out.push_str(",\"page\":");
            match b.page() {
                Some(p) => out.push_str(&(p + 1).to_string()),
                None => out.push_str("null"),
            }
            out.push_str(if b.open { ",\"open\":true" } else { ",\"open\":false" });
            out.push_str(",\"kids\":");
            walk(&b.kids, out);
            out.push('}');
        }
        out.push(']');
    }
    let mut s = String::new();
    walk(tree, &mut s);
    s
}

pub(crate) fn json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(t: &[Bookmark]) -> String {
        t.iter().map(|b| if b.kids.is_empty() { b.title.clone() } else { format!("{}({})", b.title, titles(&b.kids)) }).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn the_tree_is_edited_by_paths() {
        let list: Vec<(String, usize, usize)> =
            [("A", 0, 0), ("A1", 1, 1), ("A2", 2, 1), ("B", 3, 0), ("B1", 4, 3)].iter().map(|(t, p, l)| (t.to_string(), *p, *l)).collect();
        let mut t = bookmarks_from_list(&list);
        assert_eq!(titles(&t), "A(A1 A2) B(B1)");
        assert_eq!(move_bookmark(&mut t, &[0, 1], &[], 2), Some(vec![2]));
        assert_eq!(titles(&t), "A(A1) B(B1) A2");
        assert_eq!(indent_bookmark(&mut t, &[2]), Some(vec![1, 1]));
        assert_eq!(titles(&t), "A(A1) B(B1 A2)");
        assert_eq!(outdent_bookmark(&mut t, &[1, 0]), Some(vec![2]));
        assert_eq!(titles(&t), "A(A1) B(A2) B1");
        // Moving forward within one list, and not into itself.
        assert_eq!(move_bookmark(&mut t, &[0], &[], 2), Some(vec![1]));
        assert_eq!(titles(&t), "B(A2) A(A1) B1");
        assert_eq!(move_bookmark(&mut t, &[1], &[1], 0), None);
        assert_eq!(remove_bookmark(&mut t, &[0, 0]).unwrap().title, "A2");
        bookmark_at_mut(&mut t, &[0]).unwrap().title = "Renamed".into();
        assert_eq!(titles(&t), "Renamed A(A1) B1");
        assert_eq!(outline_json(&t[..1]), r#"[{"title":"Renamed","page":4,"open":false,"kids":[]}]"#);
        assert_eq!(outline_text(&t[1..2]), "A\t1\n  A1\t2\n");
    }
}
