//! The new catalog and document information (part of `writer.rs`).
//!
//! What is taken over, for every tool (the catalog of `base`: the document
//! of the first page, or the one pages were deleted from or inserted into):
//!
//! - outline items that lead to kept pages (or have such items below them),
//!   with their destinations written out; merged files each get one item
//!   holding their own outline;
//! - named destinations of kept pages, and the other name trees (attached
//!   files, scripts, ...), merged over the files with names that collide
//!   made unique;
//! - the form fields of the widgets on kept pages (their /Kids pruned,
//!   fields of merged files renamed when their names collide), /DR fonts of
//!   all files, /DA, /NeedAppearances;
//! - page labels, renumbered for the new page order;
//! - output intents, XMP metadata (its dates and producer updated together
//!   with the information dictionary), /AF attached files, viewer
//!   preferences, language, open action (when its page is kept), and every
//!   other entry the writer does not know;
//! - the structure tree and /MarkInfo only when the pages are the document's
//!   own, all of them in order (otherwise they go, with the pages'
//!   /StructParents); article threads when every page is kept once.
//!
//! Signatures do not survive a rewrite: their values, /Perms, /DSS and the
//! form's /SigFlags go.

use std::io::{self, Write};

use hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, ObjectIdentifier, Stream};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::source::{tree_kids, TreeVisit};
use super::{name, named_destination, string, Dest, OutPage, Patch, Writer, CATALOG, INFO, PAGES_ROOT};

/// The form fields that stay (worked out before the pages are written).
pub(crate) struct FormPlan {
    /// Top-level fields, in order.
    roots: Vec<(u32, ObjectIdentifier)>,
    /// Every field node and widget that stays.
    alive: FxHashSet<(u32, ObjectIdentifier)>,
    /// Top-level fields that are their own widget, on a page written more
    /// than once: a new field (object number) over their copies (how many),
    /// with its name if it was changed.
    parents: FxHashMap<(u32, ObjectIdentifier), (u32, Vec<u32>, Option<Vec<u8>>)>,
}

/// Entries of a field (not of its widget) in a dictionary that is both.
const FIELD_KEYS: &[&[u8]] = &[b"FT", b"T", b"TU", b"TM", b"Ff", b"V", b"DV", b"Opt", b"TI", b"I", b"MaxLen", b"Lock", b"SV", b"RV"];
/// Field entries a widget keeps too (variable text).
const SHARED_KEYS: &[&[u8]] = &[b"DA", b"Q", b"DS"];

/// What the information dictionary gets new values for (both or neither of
/// it and the XMP metadata).
#[derive(Debug, Clone, Copy)]
pub(crate) struct InfoPlan {
    producer: bool,
    mod_date: bool,
}

impl Default for InfoPlan {
    fn default() -> Self {
        Self { producer: true, mod_date: true }
    }
}

/// An outline item to write.
struct Item {
    /// Its entries (title, colour, style, destination or action).
    body: Vec<u8>,
    open: bool,
    kids: Vec<Item>,
}

/// Catalog entries written here, never copied as they are.
const HANDLED: &[&[u8]] = &[
    b"Type", b"Pages", b"Outlines", b"Names", b"Dests", b"AcroForm", b"PageLabels", b"StructTreeRoot", b"MarkInfo", b"Threads",
    b"OpenAction", b"OCProperties", b"Metadata", b"AF", b"Perms", b"DSS", b"Legal", b"Version",
];

/// Name trees of the /Names dictionary other than /Dests.
const NAME_TREES: &[&[u8]] =
    &[b"EmbeddedFiles", b"JavaScript", b"AP", b"Pages", b"Templates", b"IDS", b"URLS", b"AlternatePresentations", b"Renditions"];

impl<'a, W: Write> Writer<'a, W> {
    /// Which form fields stay, and how they change: before the pages are
    /// written (their widgets reach the fields).
    pub(super) fn prepare_forms(&mut self, pages: &[OutPage], occurrence: &[u32]) {
        self.prepare_extras(pages);
        // Widgets of the kept pages, with how many copies of each.
        let mut widgets: Vec<(u32, ObjectIdentifier)> = Vec::new();
        // The copies (occurrences) of each widget that are written.
        let mut copies: FxHashMap<(u32, ObjectIdentifier), Vec<u32>> = FxHashMap::default();
        for (i, (p, &occ)) in pages.iter().zip(occurrence).enumerate() {
            let d = self.docs[p.doc];
            let Some(annots) = d.pdf().pages()[p.page].raw().get::<Array<'a>>(b"Annots") else { continue };
            for r in annots.raw_iter().filter_map(|i| i.as_obj_ref()) {
                let id: ObjectIdentifier = r.into();
                let Some(a) = d.pdf().xref().get::<Dict<'a>>(id) else { continue };
                if a.get::<Name<'_>>(b"Subtype").as_deref() != Some(b"Widget".as_slice()) || !self.keeps_annot(i, &a) {
                    continue;
                }
                let key = (p.doc as u32, id);
                let occs = copies.entry(key).or_default();
                if occs.is_empty() {
                    widgets.push(key);
                }
                if !occs.contains(&occ) {
                    occs.push(occ);
                }
            }
        }
        if widgets.is_empty() {
            return;
        }
        // Every node from the widgets up to their top-level fields.
        let mut alive: FxHashSet<(u32, ObjectIdentifier)> = FxHashSet::default();
        let mut tops: Vec<(u32, ObjectIdentifier)> = Vec::new();
        for &(doc, widget) in &widgets {
            let xref = self.docs[doc as usize].pdf().xref();
            let mut cur = widget;
            for depth in 0.. {
                if !alive.insert((doc, cur)) {
                    break;
                }
                match xref.get::<Dict<'a>>(cur).and_then(|d| d.get_ref(b"Parent")) {
                    Some(p) if depth < 32 => cur = p.into(),
                    _ => {
                        tops.push((doc, cur));
                        break;
                    }
                }
            }
        }
        // Top-level fields: in each document's /Fields order, then the rest.
        let mut roots: Vec<(u32, ObjectIdentifier)> = Vec::new();
        let mut docs_in_order: Vec<u32> = Vec::new();
        for p in pages {
            if !docs_in_order.contains(&(p.doc as u32)) {
                docs_in_order.push(p.doc as u32);
            }
        }
        for &doc in &docs_in_order {
            let fields = self.docs[doc as usize]
                .catalog()
                .and_then(|c| c.get::<Dict<'a>>(b"AcroForm"))
                .and_then(|f| f.get::<Array<'a>>(b"Fields"));
            if let Some(fields) = fields {
                for r in fields.raw_iter().filter_map(|i| i.as_obj_ref()) {
                    let key = (doc, r.into());
                    if alive.contains(&key) && !roots.contains(&key) {
                        roots.push(key);
                    }
                }
            }
            for &t in tops.iter().filter(|t| t.0 == doc) {
                let named = self.docs[doc as usize].pdf().xref().get::<Dict<'a>>(t.1).is_some_and(|d| d.contains_key(b"T") || d.contains_key(b"FT"));
                if named && !roots.contains(&t) {
                    roots.push(t);
                }
            }
        }

        // The nodes as they are written: kids that stay (each copy of a
        // widget), no signature values, names that collide made unique.
        let mut nodes: Vec<(u32, ObjectIdentifier)> = alive.iter().copied().collect();
        nodes.sort_by_key(|(d, id)| (*d, id.obj_number, id.gen_number));
        for (doc, id) in nodes {
            let xref = self.docs[doc as usize].pdf().xref();
            let Some(dict) = xref.get::<Dict<'a>>(id) else { continue };
            let own: Vec<u32> = copies.get(&(doc, id)).cloned().unwrap_or_else(|| vec![0]);
            let mut patch = Patch::default();
            if dict.contains_key(b"V") && field_type(self.docs[doc as usize], &dict).as_deref() == Some(b"Sig".as_slice()) {
                patch.remove.push(b"V");
            }
            if let Some(kids) = dict.get::<Array<'a>>(b"Kids") {
                let mut list = b"[".to_vec();
                let mut changed = false;
                for item in kids.raw_iter() {
                    let Some(r) = item.as_obj_ref() else {
                        changed = true;
                        continue;
                    };
                    let kid: ObjectIdentifier = r.into();
                    if !alive.contains(&(doc, kid)) {
                        changed = true;
                        continue;
                    }
                    let kid_copies: Vec<u32> = copies.get(&(doc, kid)).cloned().unwrap_or_else(|| vec![0]);
                    changed |= kid_copies != [0];
                    for &occ in &kid_copies {
                        if let Some(n) = self.map_ref(doc, kid, occ) {
                            let _ = write!(list, " {n} 0 R");
                        }
                    }
                }
                list.extend_from_slice(b" ]");
                if changed {
                    patch.set.push((b"Kids", list));
                }
            }
            if !patch.remove.is_empty() || !patch.set.is_empty() {
                for &occ in own.iter().filter(|&&o| o != 0) {
                    let copy = Patch { remove: patch.remove.clone(), set: patch.set.clone() };
                    self.patches.insert((doc, id, occ), copy);
                }
                self.patches.insert((doc, id, 0), patch);
            }
        }
        // A top-level field that is its own widget, on a page written more
        // than once: one field with the copies as its widgets (as when the
        // widget has a field of its own), not fields of the same name.
        let mut parents: FxHashMap<(u32, ObjectIdentifier), (u32, Vec<u32>, Option<Vec<u8>>)> = FxHashMap::default();
        for &(doc, id) in &roots {
            let occs: Vec<u32> = copies.get(&(doc, id)).cloned().unwrap_or_default();
            let Some(dict) = self.docs[doc as usize].pdf().xref().get::<Dict<'a>>(id) else { continue };
            if occs.len() < 2 || dict.get::<Name<'_>>(b"Subtype").as_deref() != Some(b"Widget".as_slice()) {
                continue;
            }
            let num = self.alloc();
            for &occ in &occs {
                let patch = self.patches.entry((doc, id, occ)).or_default();
                patch.remove.extend(FIELD_KEYS.iter().copied().filter(|k| dict.contains_key(k)));
                patch.set.retain(|s| s.0 != b"Parent");
                patch.set.push((b"Parent", format!("{num} 0 R").into_bytes()));
            }
            parents.insert((doc, id), (num, occs, None));
        }
        // Merged files: a top-level field whose name another file's field
        // has already gets a new one.
        let mut taken: FxHashMap<Vec<u8>, u32> = FxHashMap::default();
        for &(doc, id) in &roots {
            let Some(t) = self.docs[doc as usize]
                .pdf()
                .xref()
                .get::<Dict<'a>>(id)
                .and_then(|d| d.get::<hayro_syntax::object::String<'a>>(b"T"))
                .map(|s| s.as_bytes().to_vec())
            else {
                continue;
            };
            match taken.get(&t) {
                Some(&owner) if owner != doc => {
                    let new = (2..).map(|i| suffixed(&t, i)).find(|n| !taken.contains_key(n)).unwrap_or_default();
                    let mut v = Vec::new();
                    string(&mut v, &new);
                    match parents.get_mut(&(doc, id)) {
                        Some(p) => p.2 = Some(new.clone()),
                        None => self.patches.entry((doc, id, 0)).or_default().set.push((b"T", v)),
                    }
                    taken.insert(new, doc);
                }
                Some(_) => {}
                None => {
                    taken.insert(t, doc);
                }
            }
        }
        self.forms = Some(FormPlan { roots, alive, parents });
    }

    /// The catalog of the new document (object 1).
    pub(super) fn catalog(&mut self, base: usize, pages: &[OutPage], page_nums: &[u32]) -> io::Result<()> {
        // The documents of the pages, the base first.
        let mut used = vec![base];
        for p in pages {
            if !used.contains(&p.doc) {
                used.push(p.doc);
            }
        }
        let multi = used.len() > 1 && pages.iter().any(|p| p.doc != base);
        let sources: Vec<usize> = if multi { used.clone() } else { vec![base] };
        let cat = self.docs[base].catalog();
        let mut buf = Vec::new();
        write!(buf, "<< /Type /Catalog /Pages {PAGES_ROOT} 0 R")?;
        if let Some(cat) = &cat {
            for (k, v) in cat.entries() {
                if HANDLED.contains(&&*k) {
                    continue;
                }
                buf.push(b' ');
                name(&mut buf, &k);
                buf.push(b' ');
                self.value(&mut buf, base as u32, 0, &v);
            }
            let keep_mark = self.keep_struct || !cat.contains_key(b"StructTreeRoot");
            for (key, keep) in [(&b"StructTreeRoot"[..], self.keep_struct), (b"MarkInfo", keep_mark), (b"Threads", self.keep_beads)] {
                if let Some(v) = cat.get_raw::<Object<'a>>(key).filter(|_| keep) {
                    buf.push(b' ');
                    name(&mut buf, key);
                    buf.push(b' ');
                    self.value(&mut buf, base as u32, 0, &v);
                }
            }
        }
        self.outlines(&mut buf, base, pages, page_nums)?;
        self.names(&mut buf, &sources)?;
        self.acroform(&mut buf, &used)?;
        self.page_labels(&mut buf, pages)?;
        self.open_action(&mut buf, base)?;
        self.layers(&mut buf, &used)?;
        // Attached files (/AF) of every file.
        let mut af = Vec::new();
        for &d in &sources {
            if let Some(a) = self.docs[d].catalog().and_then(|c| c.get::<Array<'a>>(b"AF")) {
                for item in a.raw_iter() {
                    af.push(b' ');
                    self.value(&mut af, d as u32, 0, &item);
                }
            }
        }
        if !af.is_empty() {
            buf.extend_from_slice(b" /AF [");
            buf.extend_from_slice(&af);
            buf.extend_from_slice(b" ]");
        }
        self.metadata(&mut buf, base)?;
        buf.extend_from_slice(b" >>");
        self.put(CATALOG, &buf)
    }

    /// The information dictionary (object 3): every entry of the base
    /// document's, with PDFRUST as the producer and now as the modification
    /// date (unless its XMP metadata could not be updated the same way).
    pub(super) fn info(&mut self, base: usize) -> io::Result<()> {
        let d = self.docs[base];
        let xref = d.pdf().xref();
        let src = xref.info_id().and_then(|id| xref.get::<Dict<'a>>(id));
        let plan = self.info_plan;
        let mut b = b"<<".to_vec();
        if let Some(src) = &src {
            let mut skip: Vec<&[u8]> = Vec::new();
            if plan.producer {
                skip.push(b"Producer");
            }
            if plan.mod_date {
                skip.push(b"ModDate");
            }
            self.entries(&mut b, base as u32, 0, src, &skip);
        }
        if plan.producer {
            b.extend_from_slice(b" /Producer (Velor)");
        }
        if plan.mod_date {
            b.extend_from_slice(b" /ModDate ");
            string(&mut b, crate::now_date().as_bytes());
        }
        b.extend_from_slice(b" >>");
        self.put(INFO, &b)
    }

    // ------------------------------------------------------- destinations

    /// The output page of page object `id` of `doc`: the one of `segment` if
    /// given, else its first copy.
    fn target(&self, doc: usize, id: ObjectIdentifier, segment: Option<&FxHashMap<ObjectIdentifier, u32>>) -> Option<u32> {
        segment.and_then(|s| s.get(&id).copied()).or_else(|| self.kept[doc].get(&id).map(|c| c[0]))
    }

    /// A destination (explicit, named, or a dictionary with /D) with its
    /// page in the output, written out.
    fn resolve_dest(&mut self, doc: usize, dest: &Object<'a>, segment: Option<&FxHashMap<ObjectIdentifier, u32>>) -> Dest {
        let d = self.docs[doc];
        let explicit = match dest {
            Object::Name(n) => named_destination(d, n),
            Object::String(s) => named_destination(d, s.as_bytes()),
            o => Some(o.clone()),
        };
        let Some(explicit) = explicit else { return Dest::None };
        let explicit = match explicit {
            Object::Dict(dd) => match dd.get::<Object<'a>>(b"D") {
                Some(o) => o,
                None => return Dest::None,
            },
            o => o,
        };
        let Object::Array(arr) = &explicit else { return Dest::None };
        let mut items = arr.raw_iter();
        let page = match items.next() {
            Some(MaybeRef::Ref(r)) => {
                let id: ObjectIdentifier = r.into();
                match self.target(doc, id, segment) {
                    Some(n) => n,
                    None if d.is_page(&id) || d.is_tree_node(&id) => return Dest::Gone,
                    None => return Dest::None,
                }
            }
            // A page number (meant for other files, but seen).
            Some(MaybeRef::NotRef(Object::Number(n))) => match d.page_id(n.as_i64().max(0) as usize) {
                Some(id) => match self.target(doc, id, segment) {
                    Some(n) => n,
                    None => return Dest::Gone,
                },
                None => return Dest::None,
            },
            _ => return Dest::None,
        };
        let mut b = Vec::new();
        let _ = write!(b, "[{page} 0 R");
        if let Some(m) = self.page_transform(page) {
            let rest: Vec<Object<'a>> = items.filter_map(|i| resolve(d, &i)).collect();
            super::extras::dest_tail(&mut b, &rest, &m);
        } else {
            for item in items {
                b.push(b' ');
                self.value(&mut b, doc as u32, 0, &item);
            }
        }
        b.push(b']');
        Dest::To(b)
    }

    fn open_action(&mut self, buf: &mut Vec<u8>, base: usize) -> io::Result<()> {
        let Some(cat) = self.docs[base].catalog() else { return Ok(()) };
        let Some(raw) = cat.get_raw::<Object<'a>>(b"OpenAction") else { return Ok(()) };
        match cat.get::<Object<'a>>(b"OpenAction") {
            Some(o @ (Object::Array(_) | Object::Name(_) | Object::String(_))) => {
                if let Dest::To(b) = self.resolve_dest(base, &o, None) {
                    buf.extend_from_slice(b" /OpenAction ");
                    buf.extend_from_slice(&b);
                }
            }
            Some(Object::Dict(a)) if is_goto(&a) => {
                if let Some(Dest::To(b)) = a.get::<Object<'a>>(b"D").map(|dd| self.resolve_dest(base, &dd, None)) {
                    buf.extend_from_slice(b" /OpenAction << /S /GoTo /D ");
                    buf.extend_from_slice(&b);
                    buf.extend_from_slice(b" >>");
                }
            }
            Some(_) => {
                buf.extend_from_slice(b" /OpenAction ");
                self.value(buf, base as u32, 0, &raw);
            }
            None => {}
        }
        Ok(())
    }

    // ------------------------------------------------------------ outlines

    fn outlines(&mut self, buf: &mut Vec<u8>, base: usize, pages: &[OutPage], page_nums: &[u32]) -> io::Result<()> {
        let first_item = |w: &Self, doc: usize| -> Option<Dict<'a>> {
            w.docs[doc].catalog()?.get::<Dict<'a>>(b"Outlines")?.get::<Dict<'a>>(b"First")
        };
        let mut budget = 200_000usize;
        let segments = std::mem::take(&mut self.layout.segments);
        let replaced = self.extras.as_mut().and_then(|x| x.outline.take());
        let items: Vec<Item> = if let Some(nodes) = replaced {
            self.node_items(&nodes, page_nums)
        } else if segments.len() >= 2 {
            // One item per merged file, over its own outline.
            let mut items = Vec::new();
            for s in &segments {
                let mut map: FxHashMap<ObjectIdentifier, u32> = FxHashMap::default();
                for i in s.start..(s.start + s.len).min(pages.len()) {
                    if let Some(id) = self.docs[s.doc].page_id(pages[i].page) {
                        map.entry(id).or_insert(page_nums[i]);
                    }
                }
                let first = first_item(self, s.doc);
                let kids = self.outline_items(s.doc, first, Some(&map), 0, &mut budget, &mut FxHashSet::default());
                let mut body = b" /Title ".to_vec();
                string(&mut body, &s.title);
                if let Some(&n) = page_nums.get(s.start) {
                    let _ = write!(body, " /Dest [{n} 0 R /Fit]");
                }
                items.push(Item { body, open: false, kids });
            }
            items
        } else {
            let first = first_item(self, base);
            let mut items = self.outline_items(base, first, None, 0, &mut budget, &mut FxHashSet::default());
            // Pages of other files (inserted): one item per file, over its
            // own outline.
            let mut others: Vec<(usize, usize)> = Vec::new();
            for (i, p) in pages.iter().enumerate() {
                if p.doc != base && !others.iter().any(|o| o.0 == p.doc) {
                    others.push((p.doc, i));
                }
            }
            for (doc, at) in others {
                let first = first_item(self, doc);
                let kids = self.outline_items(doc, first, None, 0, &mut budget, &mut FxHashSet::default());
                if kids.is_empty() {
                    continue;
                }
                let mut body = b" /Title ".to_vec();
                string(&mut body, &crate::doc_title(self.docs[doc]));
                let _ = write!(body, " /Dest [{} 0 R /Fit]", page_nums[at]);
                items.push(Item { body, open: false, kids });
            }
            items
        };
        self.layout.segments = segments;
        if items.is_empty() {
            return Ok(());
        }
        let root = self.alloc();
        let total = visible(&items);
        let (first, last) = self.write_items(items, root)?;
        let body = format!("<< /Type /Outlines /First {first} 0 R /Last {last} 0 R /Count {total} >>");
        self.put(root, body.as_bytes())?;
        write!(buf, " /Outlines {root} 0 R")
    }

    /// The items from `first` on (and below them) that stay.
    fn outline_items(
        &mut self,
        doc: usize,
        first: Option<Dict<'a>>,
        segment: Option<&FxHashMap<ObjectIdentifier, u32>>,
        depth: u32,
        budget: &mut usize,
        seen: &mut FxHashSet<ObjectIdentifier>,
    ) -> Vec<Item> {
        let mut out = Vec::new();
        let mut cur = first;
        while let Some(item) = cur {
            if *budget == 0 {
                break;
            }
            *budget -= 1;
            if let Some(id) = item.obj_id() {
                if !seen.insert(id) {
                    break;
                }
            }
            cur = item.get::<Dict<'a>>(b"Next");
            let kids = if depth < 48 {
                self.outline_items(doc, item.get::<Dict<'a>>(b"First"), segment, depth + 1, budget, seen)
            } else {
                Vec::new()
            };
            let action = item.get::<Dict<'a>>(b"A");
            let goto = action.as_ref().is_some_and(is_goto);
            let dest = if item.contains_key(b"Dest") {
                item.get::<Object<'a>>(b"Dest").map(|o| self.resolve_dest(doc, &o, segment))
            } else if goto {
                action.as_ref().and_then(|a| a.get::<Object<'a>>(b"D")).map(|o| self.resolve_dest(doc, &o, segment))
            } else {
                None
            };
            if matches!(dest, Some(Dest::Gone)) && kids.is_empty() {
                continue;
            }
            let mut body = Vec::new();
            let mut skip: Vec<&[u8]> = vec![b"Parent", b"Prev", b"Next", b"First", b"Last", b"Count", b"Dest", b"A", b"Type"];
            if self.strip_struct {
                skip.push(b"SE");
            }
            self.entries(&mut body, doc as u32, 0, &item, &skip);
            match dest {
                Some(Dest::To(b)) => {
                    body.extend_from_slice(b" /Dest ");
                    body.extend_from_slice(&b);
                }
                Some(_) => {}
                None if !goto => {
                    if let Some(a) = item.get_raw::<Object<'a>>(b"A") {
                        body.extend_from_slice(b" /A ");
                        self.value(&mut body, doc as u32, 0, &a);
                    }
                }
                None => {}
            }
            let open = item.get::<Object<'a>>(b"Count").and_then(|o| o.into_number()).is_some_and(|n| n.as_i64() > 0);
            out.push(Item { body, open, kids });
        }
        out
    }

    /// Outline items made by a tool.
    fn node_items(&mut self, nodes: &[super::extras::Node], page_nums: &[u32]) -> Vec<Item> {
        use super::extras::Target;
        let mut out = Vec::new();
        for n in nodes {
            let mut body = b" /Title ".to_vec();
            string(&mut body, &n.title);
            if let Some([r, g, b]) = n.color {
                body.extend_from_slice(b" /C [");
                for (i, v) in [r, g, b].iter().enumerate() {
                    if i > 0 {
                        body.push(b' ');
                    }
                    super::extras::num(&mut body, *v);
                }
                body.push(b']');
            }
            if n.style & 3 != 0 {
                let _ = write!(body, " /F {}", n.style & 3);
            }
            match &n.target {
                Target::None => {}
                Target::Page { page, fit } => {
                    if let Some(num) = page_nums.get(*page) {
                        let _ = write!(body, " /Dest [{num} 0 R");
                        for f in fit {
                            body.push(b' ');
                            self.serialize_extra(&mut body, f);
                        }
                        body.push(b']');
                    }
                }
                Target::Item(doc, id) => {
                    if let Some(item) = self.docs[*doc].pdf().xref().get::<Dict<'a>>(*id) {
                        let action = item.get::<Dict<'a>>(b"A");
                        let goto = action.as_ref().is_some_and(is_goto);
                        let dest = if item.contains_key(b"Dest") {
                            item.get::<Object<'a>>(b"Dest")
                        } else if goto {
                            action.as_ref().and_then(|a| a.get::<Object<'a>>(b"D"))
                        } else {
                            None
                        };
                        match dest.map(|o| self.resolve_dest(*doc, &o, None)) {
                            Some(Dest::To(b)) => {
                                body.extend_from_slice(b" /Dest ");
                                body.extend_from_slice(&b);
                            }
                            Some(_) => {}
                            None if !goto => {
                                if let Some(a) = item.get_raw::<Object<'a>>(b"A") {
                                    body.extend_from_slice(b" /A ");
                                    self.value(&mut body, *doc as u32, 0, &a);
                                }
                            }
                            None => {}
                        }
                    }
                }
            }
            let kids = self.node_items(&n.kids, page_nums);
            out.push(Item { body, open: n.open, kids });
        }
        out
    }

    /// Write `items` (children of `parent`); their first and last object.
    fn write_items(&mut self, items: Vec<Item>, parent: u32) -> io::Result<(u32, u32)> {
        let nums: Vec<u32> = items.iter().map(|_| self.alloc()).collect();
        let count = nums.len();
        for (i, item) in items.into_iter().enumerate() {
            let mut b = b"<<".to_vec();
            b.extend_from_slice(&item.body);
            write!(b, " /Parent {parent} 0 R")?;
            if i > 0 {
                write!(b, " /Prev {} 0 R", nums[i - 1])?;
            }
            if i + 1 < count {
                write!(b, " /Next {} 0 R", nums[i + 1])?;
            }
            if !item.kids.is_empty() {
                let v = visible(&item.kids);
                let (f, l) = self.write_items(item.kids, nums[i])?;
                write!(b, " /First {f} 0 R /Last {l} 0 R /Count {}", if item.open { v } else { -v })?;
            }
            b.extend_from_slice(b" >>");
            self.put(nums[i], &b)?;
        }
        Ok((nums[0], nums[count - 1]))
    }

    // --------------------------------------------------------------- names

    fn names(&mut self, buf: &mut Vec<u8>, sources: &[usize]) -> io::Result<()> {
        let mut trees: Vec<(&'static [u8], Vec<(Vec<u8>, Vec<u8>)>)> = Vec::new();
        // Named destinations of kept pages.
        let mut dests: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut old_dests: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut seen: FxHashSet<Vec<u8>> = FxHashSet::default();
        for &doc in sources {
            let Some(cat) = self.docs[doc].catalog() else { continue };
            if let Some(tree) = cat.get::<Dict<'a>>(b"Names").and_then(|n| n.get::<Dict<'a>>(b"Dests")) {
                let mut pairs = Vec::new();
                name_tree_pairs(self.docs[doc], &tree, &mut pairs, 0);
                for (k, v) in pairs {
                    if seen.contains(&k) {
                        continue;
                    }
                    let Some(v) = resolve(self.docs[doc], &v) else { continue };
                    if let Dest::To(b) = self.resolve_explicit(doc, &v) {
                        seen.insert(k.clone());
                        dests.push((k, b));
                    }
                }
            }
            if let Some(dd) = cat.get::<Dict<'a>>(b"Dests") {
                for (k, v) in dd.entries() {
                    let Some(v) = resolve(self.docs[doc], &v) else { continue };
                    if old_dests.iter().any(|(n, _)| n.as_slice() == &*k) {
                        continue;
                    }
                    if let Dest::To(b) = self.resolve_explicit(doc, &v) {
                        old_dests.push((k.to_vec(), b));
                    }
                }
            }
        }
        if !dests.is_empty() {
            trees.push((b"Dests", dests));
        }
        // The other name trees, merged.
        for &key in NAME_TREES {
            let mut pairs_out: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
            let mut owner: FxHashMap<Vec<u8>, usize> = FxHashMap::default();
            for &doc in sources {
                let Some(tree) = self.docs[doc].catalog().and_then(|c| c.get::<Dict<'a>>(b"Names")).and_then(|n| n.get::<Dict<'a>>(key))
                else {
                    continue;
                };
                let mut pairs = Vec::new();
                name_tree_pairs(self.docs[doc], &tree, &mut pairs, 0);
                for (k, v) in pairs {
                    let k = match owner.get(&k) {
                        None => k,
                        Some(&o) if o == doc => continue,
                        Some(_) => match (2..).map(|i| suffixed(&k, i)).find(|n| !owner.contains_key(n)) {
                            Some(n) => n,
                            None => continue,
                        },
                    };
                    owner.insert(k.clone(), doc);
                    let mut b = Vec::new();
                    self.value(&mut b, doc as u32, 0, &v);
                    pairs_out.push((k, b));
                }
            }
            if !pairs_out.is_empty() {
                trees.push((key, pairs_out));
            }
        }
        if !trees.is_empty() {
            buf.extend_from_slice(b" /Names <<");
            for (key, mut pairs) in trees {
                pairs.sort_by(|a, b| a.0.cmp(&b.0));
                buf.push(b' ');
                name(buf, key);
                buf.extend_from_slice(b" << /Names [");
                for (k, v) in pairs {
                    buf.push(b' ');
                    string(buf, &k);
                    buf.push(b' ');
                    buf.extend_from_slice(&v);
                }
                buf.extend_from_slice(b" ] >>");
            }
            buf.extend_from_slice(b" >>");
        }
        if !old_dests.is_empty() {
            buf.extend_from_slice(b" /Dests <<");
            for (k, v) in old_dests {
                buf.push(b' ');
                name(buf, &k);
                buf.push(b' ');
                buf.extend_from_slice(&v);
            }
            buf.extend_from_slice(b" >>");
        }
        Ok(())
    }

    /// A destination value (explicit, or a dictionary with /D: never a name).
    fn resolve_explicit(&mut self, doc: usize, v: &Object<'a>) -> Dest {
        match v {
            Object::Array(_) | Object::Dict(_) => self.resolve_dest(doc, v, None),
            _ => Dest::None,
        }
    }

    // --------------------------------------------------------------- forms

    fn acroform(&mut self, buf: &mut Vec<u8>, used: &[usize]) -> io::Result<()> {
        let Some(plan) = self.forms.take() else { return Ok(()) };
        if plan.roots.is_empty() {
            return Ok(());
        }
        let forms: Vec<(usize, Dict<'a>)> =
            used.iter().filter_map(|&d| self.docs[d].catalog().and_then(|c| c.get::<Dict<'a>>(b"AcroForm")).map(|f| (d, f))).collect();
        buf.extend_from_slice(b" /AcroForm << /Fields [");
        for &(doc, id) in &plan.roots {
            if let Some(&(n, _, _)) = plan.parents.get(&(doc, id)) {
                write!(buf, " {n} 0 R")?;
            } else if let Some(n) = self.map_ref(doc, id, 0) {
                write!(buf, " {n} 0 R")?;
            }
        }
        self.field_parents(&plan)?;
        buf.extend_from_slice(b" ]");
        if let Some((d, f)) = forms.first() {
            let mut skip: Vec<&[u8]> = vec![b"Fields", b"DR", b"NeedAppearances", b"CO", b"XFA"];
            if self.signatures_removed {
                skip.push(b"SigFlags");
            }
            self.entries(buf, *d as u32, 0, f, &skip);
            if self.keep_struct {
                if let Some(x) = f.get_raw::<Object<'a>>(b"XFA") {
                    buf.extend_from_slice(b" /XFA ");
                    self.value(buf, *d as u32, 0, &x);
                }
            }
        }
        if forms.iter().any(|(_, f)| f.get::<bool>(b"NeedAppearances") == Some(true)) {
            buf.extend_from_slice(b" /NeedAppearances true");
        }
        // Resources of every file's fields (the first file's names win).
        let drs: Vec<(usize, Dict<'a>)> = forms.iter().filter_map(|(d, f)| f.get::<Dict<'a>>(b"DR").map(|r| (*d, r))).collect();
        if drs.len() == 1 {
            let (d, f) = forms.iter().find(|(d, _)| *d == drs[0].0).unwrap();
            if let Some(raw) = f.get_raw::<Object<'a>>(b"DR") {
                buf.extend_from_slice(b" /DR ");
                self.value(buf, *d as u32, 0, &raw);
            }
        } else if let Some((d0, dr0)) = drs.first() {
            buf.extend_from_slice(b" /DR <<");
            self.entries(buf, *d0 as u32, 0, dr0, &[b"Font"]);
            buf.extend_from_slice(b" /Font <<");
            let mut have: FxHashSet<Vec<u8>> = FxHashSet::default();
            for (d, dr) in &drs {
                let Some(fonts) = dr.get::<Dict<'a>>(b"Font") else { continue };
                for (k, v) in fonts.entries() {
                    if !have.insert(k.to_vec()) {
                        continue;
                    }
                    buf.push(b' ');
                    name(buf, &k);
                    buf.push(b' ');
                    self.value(buf, *d as u32, 0, &v);
                }
            }
            buf.extend_from_slice(b" >> >>");
        }
        // Calculation order, of the fields that stay.
        let mut co = Vec::new();
        for (d, f) in &forms {
            if let Some(a) = f.get::<Array<'a>>(b"CO") {
                for r in a.raw_iter().filter_map(|i| i.as_obj_ref()) {
                    if let Some(&(n, _, _)) = plan.parents.get(&(*d as u32, r.into())) {
                        write!(co, " {n} 0 R")?;
                    } else if plan.alive.contains(&(*d as u32, r.into())) {
                        if let Some(n) = self.map_ref(*d as u32, r.into(), 0) {
                            write!(co, " {n} 0 R")?;
                        }
                    }
                }
            }
        }
        if !co.is_empty() {
            buf.extend_from_slice(b" /CO [");
            buf.extend_from_slice(&co);
            buf.extend_from_slice(b" ]");
        }
        buf.extend_from_slice(b" >>");
        Ok(())
    }

    /// The new fields over the copies of a field that is its own widget.
    fn field_parents(&mut self, plan: &FormPlan) -> io::Result<()> {
        let mut list: Vec<(&(u32, ObjectIdentifier), &(u32, Vec<u32>, Option<Vec<u8>>))> = plan.parents.iter().collect();
        list.sort_by_key(|(_, p)| p.0);
        for (&(doc, id), (num, occs, title)) in list {
            let d = self.docs[doc as usize];
            let Some(dict) = d.pdf().xref().get::<Dict<'a>>(id) else { continue };
            let sig = field_type(d, &dict).as_deref() == Some(b"Sig".as_slice());
            let mut b = b"<<".to_vec();
            for (k, v) in dict.entries() {
                let k: &[u8] = &k;
                if !(FIELD_KEYS.contains(&k) || SHARED_KEYS.contains(&k)) || (k == b"T" && title.is_some()) || (k == b"V" && sig) {
                    continue;
                }
                b.push(b' ');
                name(&mut b, k);
                b.push(b' ');
                self.value(&mut b, doc, 0, &v);
            }
            if let Some(t) = title {
                b.extend_from_slice(b" /T ");
                string(&mut b, t);
            }
            b.extend_from_slice(b" /Kids [");
            for &occ in occs {
                if let Some(k) = self.map_ref(doc, id, occ) {
                    write!(b, " {k} 0 R")?;
                }
            }
            b.extend_from_slice(b" ] >>");
            self.put(*num, &b)?;
        }
        Ok(())
    }

    // --------------------------------------------------------- page labels

    fn page_labels(&mut self, buf: &mut Vec<u8>, pages: &[OutPage]) -> io::Result<()> {
        let mut labels: FxHashMap<usize, Vec<(i64, Label)>> = FxHashMap::default();
        for p in pages {
            if labels.contains_key(&p.doc) {
                continue;
            }
            let mut ranges = Vec::new();
            if let Some(tree) = self.docs[p.doc].catalog().and_then(|c| c.get::<Dict<'a>>(b"PageLabels")) {
                number_tree_labels(self.docs[p.doc], &tree, &mut ranges, 0);
                ranges.sort_by_key(|r| r.0);
            }
            labels.insert(p.doc, ranges);
        }
        if labels.values().all(Vec::is_empty) {
            return Ok(());
        }
        let mut out: Vec<(usize, Label)> = Vec::new();
        let mut prev: Option<Label> = None;
        for (i, p) in pages.iter().enumerate() {
            let ranges = &labels[&p.doc];
            let at = p.page as i64;
            let l = match ranges.iter().rev().find(|r| r.0 <= at) {
                Some((start, l)) => Label { start: l.start + (at - start), ..l.clone() },
                None => Label { style: Some(b"D".to_vec()), prefix: None, start: at + 1 },
            };
            let continues = prev
                .as_ref()
                .is_some_and(|q| q.style == l.style && q.prefix == l.prefix && (l.style.is_none() || q.start + 1 == l.start));
            if !continues {
                out.push((i, l.clone()));
            }
            prev = Some(l);
        }
        buf.extend_from_slice(b" /PageLabels << /Nums [");
        for (i, l) in out {
            write!(buf, " {i} <<")?;
            if let Some(s) = &l.style {
                buf.extend_from_slice(b" /S ");
                name(buf, s);
            }
            if let Some(p) = &l.prefix {
                buf.extend_from_slice(b" /P ");
                string(buf, p);
            }
            if l.style.is_some() && l.start != 1 {
                write!(buf, " /St {}", l.start)?;
            }
            buf.extend_from_slice(b" >>");
        }
        buf.extend_from_slice(b" ] >>");
        Ok(())
    }

    // -------------------------------------------------------------- layers

    /// Layers (optional content): pages of one document take its layers as
    /// they are, pages of several documents all their layers.
    fn layers(&mut self, buf: &mut Vec<u8>, used: &[usize]) -> io::Result<()> {
        let new: Vec<usize> = self.extras.as_ref().map(|x| x.layers.clone()).unwrap_or_default();
        if !new.is_empty() {
            // The documents' layers with the tool's new ones.
            self.merged_layers_with(buf, used, &new)?;
            return self.flush_extras();
        }
        if used.len() == 1 {
            if let Some(oc) = self.docs[used[0]].catalog().and_then(|c| c.get_raw::<Object<'a>>(b"OCProperties")) {
                buf.extend_from_slice(b" /OCProperties ");
                self.value(buf, used[0] as u32, 0, &oc);
            }
            return Ok(());
        }
        self.merged_layers(buf, used)
    }

    /// /OCProperties of several documents in one: all their layers, those
    /// hidden by default in their own document hidden, with their radio
    /// button groups, locked layers, automatic states and other
    /// configurations.
    fn merged_layers(&mut self, buf: &mut Vec<u8>, used: &[usize]) -> io::Result<()> {
        self.merged_layers_with(buf, used, &[])
    }

    /// [`Writer::merged_layers`] with new layers (objects of the extras, on,
    /// at the end of the layer list).
    fn merged_layers_with(&mut self, buf: &mut Vec<u8>, used: &[usize], new: &[usize]) -> io::Result<()> {
        let with: Vec<(usize, Dict<'a>)> = used
            .iter()
            .filter_map(|&d| self.docs[d].catalog().and_then(|c| c.get::<Dict<'a>>(b"OCProperties")).map(|oc| (d, oc)))
            .collect();
        if with.is_empty() && new.is_empty() {
            return Ok(());
        }
        let mut ocgs = Vec::new();
        let mut off = Vec::new();
        let mut lists: [(&[u8], Vec<u8>); 4] = [(b"Order", Vec::new()), (b"RBGroups", Vec::new()), (b"Locked", Vec::new()), (b"AS", Vec::new())];
        let mut configs = Vec::new();
        let mut head = Vec::new();
        for (i, (d, oc)) in with.iter().enumerate() {
            let doc = *d as u32;
            let all: Vec<hayro_syntax::object::ObjRef> =
                oc.get::<Array<'a>>(b"OCGs").map(|a| a.raw_iter().filter_map(|i| i.as_obj_ref()).collect()).unwrap_or_default();
            let config = oc.get::<Dict<'a>>(b"D");
            let refs = |key: &[u8]| -> Vec<hayro_syntax::object::ObjRef> {
                config
                    .as_ref()
                    .and_then(|c| c.get::<Array<'a>>(key))
                    .map(|a| a.raw_iter().filter_map(|i| i.as_obj_ref()).collect())
                    .unwrap_or_default()
            };
            let base_off = config.as_ref().and_then(|c| c.get::<Name<'_>>(b"BaseState")).is_some_and(|n| &*n == b"OFF");
            let mut hidden: FxHashSet<hayro_syntax::object::ObjRef> =
                if base_off { all.iter().copied().collect() } else { FxHashSet::default() };
            for r in refs(b"ON") {
                hidden.remove(&r);
            }
            hidden.extend(refs(b"OFF"));
            for r in &all {
                ocgs.push(b' ');
                self.reference(&mut ocgs, doc, *r, 0);
            }
            let mut hidden: Vec<_> = hidden.into_iter().collect();
            hidden.sort_by_key(|r| (r.obj_number, r.gen_number));
            for r in hidden {
                off.push(b' ');
                self.reference(&mut off, doc, r, 0);
            }
            if let Some(c) = &config {
                for (key, list) in lists.iter_mut() {
                    if let Some(a) = c.get::<Array<'a>>(*key) {
                        for item in a.raw_iter() {
                            list.push(b' ');
                            self.value(list, doc, 0, &item);
                        }
                    }
                }
                if i == 0 {
                    self.entries(&mut head, doc, 0, c, &[b"BaseState", b"ON", b"OFF", b"Order", b"RBGroups", b"Locked", b"AS"]);
                }
            }
            if let Some(a) = oc.get::<Array<'a>>(b"Configs") {
                for item in a.raw_iter() {
                    configs.push(b' ');
                    self.value(&mut configs, doc, 0, &item);
                }
            }
        }
        for &k in new {
            let mut r = Vec::new();
            self.serialize_extra(&mut r, &super::extras::Obj::Ref(k));
            ocgs.push(b' ');
            ocgs.extend_from_slice(&r);
            lists[0].1.push(b' ');
            lists[0].1.extend_from_slice(&r);
        }
        buf.extend_from_slice(b" /OCProperties << /OCGs [");
        buf.extend_from_slice(&ocgs);
        buf.extend_from_slice(b" ] /D <<");
        buf.extend_from_slice(&head);
        buf.extend_from_slice(b" /BaseState /ON /OFF [");
        buf.extend_from_slice(&off);
        buf.extend_from_slice(b" ]");
        for (key, list) in &lists {
            if !list.is_empty() {
                buf.push(b' ');
                name(buf, key);
                buf.extend_from_slice(b" [");
                buf.extend_from_slice(list);
                buf.extend_from_slice(b" ]");
            }
        }
        buf.extend_from_slice(b" >>");
        if !configs.is_empty() {
            buf.extend_from_slice(b" /Configs [");
            buf.extend_from_slice(&configs);
            buf.extend_from_slice(b" ]");
        }
        buf.extend_from_slice(b" >>");
        Ok(())
    }

    // ------------------------------------------------------------ metadata

    /// The XMP metadata of the base document, its modification date,
    /// metadata date and producer updated (the information dictionary gets
    /// the same, see [`Writer::info`]).
    fn metadata(&mut self, buf: &mut Vec<u8>, base: usize) -> io::Result<()> {
        let Some(cat) = self.docs[base].catalog() else { return Ok(()) };
        let Some(raw) = cat.get_raw::<Object<'a>>(b"Metadata") else { return Ok(()) };
        let decoded = cat.get::<Stream<'a>>(b"Metadata").and_then(|s| s.decoded().ok().map(|d| d.into_owned()));
        match decoded.as_deref().map(|x| update_xmp(x, &crate::now_iso())) {
            Some(Some(Xmp { data, mod_date, producer })) => {
                self.info_plan = InfoPlan { producer, mod_date };
                let n = self.alloc();
                let dict = format!("<< /Type /Metadata /Subtype /XML /Length {} >>", data.len());
                self.put_stream(n, dict.as_bytes(), &data)?;
                write!(buf, " /Metadata {n} 0 R")?;
            }
            // Nothing to update in it, or it cannot be read: as it is, and
            // the information dictionary keeps its date and producer too.
            Some(None) | None => {
                self.info_plan = InfoPlan { producer: false, mod_date: false };
                buf.extend_from_slice(b" /Metadata ");
                self.value(buf, base as u32, 0, &raw);
            }
        }
        Ok(())
    }
}

/// Number of items shown of `items` (and of the open ones below them).
fn visible(items: &[Item]) -> i64 {
    items.iter().map(|i| 1 + if i.open { visible(&i.kids) } else { 0 }).sum()
}

fn is_goto(a: &Dict<'_>) -> bool {
    a.get::<Name<'_>>(b"S").as_deref() == Some(b"GoTo".as_slice())
}

/// The field type of a field node (inherited from its parents).
fn field_type<'a>(d: &'a crate::source::Doc, node: &Dict<'a>) -> Option<Vec<u8>> {
    let mut cur = node.clone();
    for _ in 0..32 {
        if let Some(ft) = cur.get::<Name<'_>>(b"FT") {
            return Some(ft.to_vec());
        }
        cur = d.pdf().xref().get::<Dict<'a>>(cur.get_ref(b"Parent")?.into())?;
    }
    None
}

/// `s` with " (i)" appended (in the string's own encoding).
fn suffixed(s: &[u8], i: u32) -> Vec<u8> {
    let tail = format!(" ({i})");
    let mut out = s.to_vec();
    if s.starts_with(&[0xFE, 0xFF]) {
        for u in tail.encode_utf16() {
            out.extend_from_slice(&u.to_be_bytes());
        }
    } else {
        out.extend_from_slice(tail.as_bytes());
    }
    out
}

fn resolve<'a>(d: &'a crate::source::Doc, v: &MaybeRef<Object<'a>>) -> Option<Object<'a>> {
    match v {
        MaybeRef::NotRef(o) => Some(o.clone()),
        MaybeRef::Ref(r) => d.pdf().xref().get::<Object<'a>>((*r).into()),
    }
}

/// Every (key, value) of a name tree (each node object once).
fn name_tree_pairs<'a>(d: &'a crate::source::Doc, node: &Dict<'a>, out: &mut Vec<(Vec<u8>, MaybeRef<Object<'a>>)>, depth: u32) {
    name_tree_pairs_in(d, node, out, depth, &mut TreeVisit::new());
}

fn name_tree_pairs_in<'a>(
    d: &'a crate::source::Doc,
    node: &Dict<'a>,
    out: &mut Vec<(Vec<u8>, MaybeRef<Object<'a>>)>,
    depth: u32,
    visit: &mut TreeVisit,
) {
    if depth > 32 || out.len() > 1_000_000 {
        return;
    }
    if let Some(names) = node.get::<Array<'a>>(b"Names") {
        let mut it = names.raw_iter();
        while let (Some(k), Some(v)) = (it.next(), it.next()) {
            if let Some(Object::String(s)) = resolve(d, &k) {
                out.push((s.as_bytes().to_vec(), v));
            }
        }
    }
    for kid in tree_kids(d, node, visit) {
        name_tree_pairs_in(d, &kid, out, depth + 1, visit);
    }
}

/// A page label range: style (/S), prefix (/P), first number (/St).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Label {
    style: Option<Vec<u8>>,
    prefix: Option<Vec<u8>>,
    start: i64,
}

/// The ranges of a /PageLabels number tree: (first page index, label)
/// (each node object once).
fn number_tree_labels<'a>(d: &'a crate::source::Doc, node: &Dict<'a>, out: &mut Vec<(i64, Label)>, depth: u32) {
    number_tree_labels_in(d, node, out, depth, &mut TreeVisit::new());
}

fn number_tree_labels_in<'a>(d: &'a crate::source::Doc, node: &Dict<'a>, out: &mut Vec<(i64, Label)>, depth: u32, visit: &mut TreeVisit) {
    if depth > 32 || out.len() > 1_000_000 {
        return;
    }
    if let Some(nums) = node.get::<Array<'a>>(b"Nums") {
        let mut it = nums.raw_iter();
        while let (Some(k), Some(v)) = (it.next(), it.next()) {
            let Some(Object::Number(k)) = resolve(d, &k) else { continue };
            let Some(Object::Dict(l)) = resolve(d, &v) else { continue };
            let start = l.get::<Object<'a>>(b"St").and_then(|o| o.into_number()).map_or(1, |n| n.as_i64());
            out.push((
                k.as_i64(),
                Label {
                    style: l.get::<Name<'_>>(b"S").map(|n| n.to_vec()),
                    prefix: l.get::<hayro_syntax::object::String<'_>>(b"P").map(|s| s.as_bytes().to_vec()),
                    start,
                },
            ));
        }
    }
    for kid in tree_kids(d, node, visit) {
        number_tree_labels_in(d, &kid, out, depth + 1, visit);
    }
}

/// Updated XMP metadata, and which of its dates and producer were there.
struct Xmp {
    data: Vec<u8>,
    mod_date: bool,
    producer: bool,
}

/// `xmp` with its modification and metadata dates set to `now` (ISO 8601)
/// and its producer to PDFRUST, as elements or attributes of either
/// prefix; `None` if none of them is there.
fn update_xmp(xmp: &[u8], now: &str) -> Option<Xmp> {
    let mut data = xmp.to_vec();
    let mut mod_date = false;
    for tag in ["xmp:ModifyDate", "xap:ModifyDate"] {
        mod_date |= set_xmp_value(&mut data, tag, now);
    }
    let mut meta = false;
    for tag in ["xmp:MetadataDate", "xap:MetadataDate"] {
        meta |= set_xmp_value(&mut data, tag, now);
    }
    let producer = set_xmp_value(&mut data, "pdf:Producer", "Velor");
    (mod_date || meta || producer).then_some(Xmp { data, mod_date, producer })
}

/// Set every `<tag>value</tag>` and `tag="value"` in `data`; whether there
/// was one.
fn set_xmp_value(data: &mut Vec<u8>, tag: &str, value: &str) -> bool {
    let mut found = false;
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut from = 0;
    while let Some(i) = find(&data[from..], open.as_bytes()).map(|i| i + from) {
        let start = i + open.len();
        let Some(end) = find(&data[start..], close.as_bytes()).map(|e| e + start) else { break };
        data.splice(start..end, value.bytes());
        from = start + value.len() + close.len();
        found = true;
    }
    for quote in [b'"', b'\''] {
        let attr = format!("{tag}={}", quote as char);
        let mut from = 0;
        while let Some(i) = find(&data[from..], attr.as_bytes()).map(|i| i + from) {
            // Not the end of a longer name.
            if i > 0 && (data[i - 1].is_ascii_alphanumeric() || data[i - 1] == b':') {
                from = i + attr.len();
                continue;
            }
            let start = i + attr.len();
            let Some(end) = data[start..].iter().position(|&c| c == quote).map(|e| e + start) else { break };
            data.splice(start..end, value.bytes());
            from = start + value.len() + 1;
            found = true;
        }
    }
    found
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The label of every page of `d` as a viewer shows it (its number where
/// the document has no labels).
pub(crate) fn page_label_texts(d: &crate::source::Doc) -> Vec<String> {
    let mut ranges = Vec::new();
    if let Some(tree) = d.catalog().and_then(|c| c.get::<Dict<'_>>(b"PageLabels")) {
        number_tree_labels(d, &tree, &mut ranges, 0);
        ranges.sort_by_key(|r| r.0);
    }
    (0..d.page_count())
        .map(|p| match ranges.iter().rev().find(|r| r.0 <= p as i64) {
            Some((start, l)) => label_text(l, l.start + (p as i64 - start)),
            None => (p + 1).to_string(),
        })
        .collect()
}

/// Label `l` of its page number `n`.
fn label_text(l: &Label, n: i64) -> String {
    let mut s = l.prefix.as_deref().map(super::extras::decode_text).unwrap_or_default();
    let n = n.max(1);
    match l.style.as_deref() {
        Some(b"D") => s.push_str(&n.to_string()),
        Some(b"R") => s.push_str(&roman(n)),
        Some(b"r") => s.push_str(&roman(n).to_lowercase()),
        Some(b"A") | Some(b"a") => {
            let c = (b'A' + ((n - 1) % 26) as u8) as char;
            let t: String = std::iter::repeat_n(c, ((n - 1) / 26 + 1) as usize).collect();
            s.push_str(&if l.style.as_deref() == Some(b"a") { t.to_lowercase() } else { t });
        }
        _ => {}
    }
    s
}

fn roman(mut n: i64) -> String {
    const R: [(i64, &str); 13] =
        [(1000, "M"), (900, "CM"), (500, "D"), (400, "CD"), (100, "C"), (90, "XC"), (50, "L"), (40, "XL"), (10, "X"), (9, "IX"), (5, "V"), (4, "IV"), (1, "I")];
    let mut s = String::new();
    for (v, r) in R {
        while n >= v && s.len() < 64 {
            s.push_str(r);
            n -= v;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xmp_dates_and_producer_are_updated() {
        let x = br#"<x:xmpmeta><rdf:Description xmp:CreateDate="2020-01-01" xmp:ModifyDate="2020-01-02T00:00:00Z">
<pdf:Producer>Word</pdf:Producer><xmp:MetadataDate>2020</xmp:MetadataDate></rdf:Description></x:xmpmeta>"#;
        let u = update_xmp(x, "2026-11-22T10:00:00Z").unwrap();
        let s = String::from_utf8(u.data).unwrap();
        assert!(s.contains(r#"xmp:ModifyDate="2026-11-22T10:00:00Z""#), "{s}");
        assert!(s.contains(r#"xmp:CreateDate="2020-01-01""#));
        assert!(s.contains("<pdf:Producer>Velor</pdf:Producer>"));
        assert!(s.contains("<xmp:MetadataDate>2026-11-22T10:00:00Z</xmp:MetadataDate>"));
        assert!(u.mod_date && u.producer);
        assert!(update_xmp(b"<x:xmpmeta/>", "now").is_none());
    }

    #[test]
    fn labels_read_as_viewers_show_them() {
        let l = |s: &[u8], p: Option<&[u8]>| Label { style: Some(s.to_vec()), prefix: p.map(|p| p.to_vec()), start: 1 };
        assert_eq!(label_text(&l(b"r", None), 4), "iv");
        assert_eq!(label_text(&l(b"R", None), 1994), "MCMXCIV");
        assert_eq!(label_text(&l(b"A", Some(b"App-")), 28), "App-BB");
        assert_eq!(label_text(&l(b"D", Some(b"A-")), 2), "A-2");
    }

    #[test]
    fn suffixes_keep_the_string_encoding() {
        assert_eq!(suffixed(b"Name", 2), b"Name (2)");
        assert_eq!(suffixed(&[0xFE, 0xFF, 0, b'A'], 3), [0xFE, 0xFF, 0, b'A', 0, b' ', 0, b'(', 0, b'3', 0, b')']);
    }
}
