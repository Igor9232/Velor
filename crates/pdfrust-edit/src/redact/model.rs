//! An owned, editable copy of a document's object graph, and a serializer
//! that writes it as a completely new file.
//!
//! Redaction and sanitizing change objects anywhere in a document (content
//! streams, images, annotations, the catalog), which the page-copying writer
//! (`writer.rs`) does not do: it copies objects as they are. Here every
//! object reachable from the catalog and the info dictionary is read once
//! into [`Obj`] values (stream data stays borrowed from the memory-mapped
//! file until it is replaced), changed in place, and written by
//! [`Model::write`]: only what is still reachable from the new catalog and
//! info dictionary, renumbered from 1, with a fresh cross-reference section
//! and file identifier. Nothing of the input file's layout survives: no
//! earlier revision, no unreferenced object, no object stream of the input,
//! no free-list entry.
//!
//! The page tree is flattened: one /Pages node holds every page, and the
//! attributes a page inherited (/Resources, /MediaBox, /CropBox, /Rotate)
//! are written into it.

use std::borrow::Cow;
use std::io::{self, Write};

use hayro_syntax::object::{Array, Dict as HDict, MaybeRef, Name, Object, ObjectIdentifier, Stream};
use hayro_syntax::Filter;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::source::Doc;

/// Deepest nesting of direct dictionaries and arrays that is read (deeper
/// ones become null).
const MAX_DEPTH: u32 = 64;

/// A PDF value. Streams are only ever indirect objects ([`Item::Stream`]).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Obj {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Name(Vec<u8>),
    Str(Vec<u8>),
    Arr(Vec<Obj>),
    Dict(Dict),
    /// An indirect object of the model.
    Ref(u32),
}

/// A dictionary, in the order of its entries.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Dict(pub Vec<(Vec<u8>, Obj)>);

impl Dict {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    pub fn get(&self, key: &[u8]) -> Option<&Obj> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &[u8]) -> Option<&mut Obj> {
        self.0.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn contains(&self, key: &[u8]) -> bool {
        self.0.iter().any(|(k, _)| k == key)
    }

    pub fn set(&mut self, key: &[u8], v: Obj) {
        match self.get_mut(key) {
            Some(slot) => *slot = v,
            None => self.0.push((key.to_vec(), v)),
        }
    }

    pub fn remove(&mut self, key: &[u8]) -> Option<Obj> {
        let i = self.0.iter().position(|(k, _)| k == key)?;
        Some(self.0.remove(i).1)
    }

    pub fn name(&self, key: &[u8]) -> Option<&[u8]> {
        match self.get(key) {
            Some(Obj::Name(n)) => Some(n),
            _ => None,
        }
    }

    pub fn with(mut self, key: &[u8], v: Obj) -> Self {
        self.set(key, v);
        self
    }
}

impl Obj {
    pub fn name(s: &[u8]) -> Obj {
        Obj::Name(s.to_vec())
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Obj::Int(i) => Some(*i as f64),
            Obj::Real(r) => Some(*r),
            _ => None,
        }
    }

    pub fn as_name(&self) -> Option<&[u8]> {
        match self {
            Obj::Name(n) => Some(n),
            _ => None,
        }
    }

    pub fn as_ref_id(&self) -> Option<u32> {
        match self {
            Obj::Ref(r) => Some(*r),
            _ => None,
        }
    }
}

/// A stream: its dictionary (without /Length) and its data as it is
/// filtered by the dictionary's /Filter.
#[derive(Debug, Clone)]
pub(crate) struct StreamObj<'a> {
    pub dict: Dict,
    pub data: Cow<'a, [u8]>,
    /// The input stream this one still is (same data and filters), so that
    /// hayro can decode it; `None` once the data was replaced.
    pub src: Option<ObjectIdentifier>,
}

#[derive(Debug, Clone)]
pub(crate) enum Item<'a> {
    Obj(Obj),
    Stream(StreamObj<'a>),
    /// Deleted (references to it are written as null), or never used.
    Free,
}

/// The editable document.
pub(crate) struct Model<'a> {
    pub doc: &'a Doc,
    /// Index: object number in the model (0 unused).
    pub items: Vec<Item<'a>>,
    /// Model object of each input object read so far.
    map: FxHashMap<ObjectIdentifier, u32>,
    /// Input object of each model object read from the file.
    pub src: FxHashMap<u32, ObjectIdentifier>,
    queue: Vec<(ObjectIdentifier, u32)>,
    pub root: u32,
    pub info: Option<u32>,
    pub pages_root: u32,
    /// The page objects, in order.
    pub pages: Vec<u32>,
}

impl<'a> Model<'a> {
    /// Read every object reachable from the document's catalog and info
    /// dictionary.
    pub fn load(doc: &'a Doc) -> Model<'a> {
        let mut m = Model {
            doc,
            items: vec![Item::Free],
            map: FxHashMap::default(),
            src: FxHashMap::default(),
            queue: Vec::new(),
            root: 0,
            info: None,
            pages_root: 0,
            pages: Vec::new(),
        };
        let xref = doc.pdf().xref();
        m.pages_root = m.alloc();
        m.root = m.alloc();
        m.map.insert(xref.root_id(), m.root);
        // Page objects first, so that references to pages resolve to them.
        let n = doc.page_count();
        for i in 0..n {
            let id = m.alloc();
            if let Some(old) = doc.page_id(i) {
                m.map.insert(old, id);
                m.src.insert(id, old);
            }
            m.pages.push(id);
        }
        let pages = doc.pdf().pages();
        for i in 0..n {
            let page = &pages[i];
            let raw = page.raw();
            let mut d = Dict::new();
            d.set(b"Type", Obj::name(b"Page"));
            d.set(b"Parent", Obj::Ref(m.pages_root));
            for (k, v) in raw.entries() {
                let k: &[u8] = &k;
                if matches!(k, b"Type" | b"Parent" | b"Resources" | b"MediaBox" | b"CropBox" | b"Rotate") {
                    continue;
                }
                let v = m.value(&v, 0);
                d.set(k, v);
            }
            for key in [&b"Resources"[..], b"MediaBox", b"CropBox", b"Rotate"] {
                if let Some(v) = inherited(doc, raw, key) {
                    let v = m.value(&v, 0);
                    d.set(key, v);
                }
            }
            if !d.contains(b"MediaBox") {
                let r = page.media_box();
                d.set(b"MediaBox", rect_obj([r.x0, r.y0, r.x1, r.y1]));
            }
            if !d.contains(b"Resources") {
                d.set(b"Resources", Obj::Dict(Dict::new()));
            }
            m.items[m.pages[i] as usize] = Item::Obj(Obj::Dict(d));
        }
        let kids = m.pages.iter().map(|&p| Obj::Ref(p)).collect();
        m.items[m.pages_root as usize] = Item::Obj(Obj::Dict(
            Dict::new()
                .with(b"Type", Obj::name(b"Pages"))
                .with(b"Kids", Obj::Arr(kids))
                .with(b"Count", Obj::Int(n as i64)),
        ));
        // The catalog, with the new page tree.
        let mut cat = Dict::new();
        if let Some(c) = doc.catalog() {
            for (k, v) in c.entries() {
                let k: &[u8] = &k;
                if k == b"Pages" {
                    continue;
                }
                let v = m.value(&v, 0);
                cat.set(k, v);
            }
        }
        cat.set(b"Type", Obj::name(b"Catalog"));
        cat.set(b"Pages", Obj::Ref(m.pages_root));
        m.items[m.root as usize] = Item::Obj(Obj::Dict(cat));
        if let Some(info) = xref.info_id() {
            m.info = m.reference(info);
        }
        m.drain();
        m
    }

    fn drain(&mut self) {
        while let Some((old, id)) = self.queue.pop() {
            let item = match self.doc.pdf().xref().get::<Object<'a>>(old) {
                Some(Object::Stream(s)) => Item::Stream(self.load_stream(&s, old)),
                Some(o) => Item::Obj(self.object(&o, 0)),
                None => Item::Obj(Obj::Null),
            };
            self.items[id as usize] = item;
        }
    }

    fn load_stream(&mut self, s: &Stream<'a>, old: ObjectIdentifier) -> StreamObj<'a> {
        let mut dict = Dict::new();
        for (k, v) in s.dict().entries() {
            let k: &[u8] = &k;
            if k == b"Length" {
                continue;
            }
            let v = self.value(&v, 1);
            dict.set(k, v);
        }
        // The data is decrypted as it is read: a crypt filter goes.
        if self.doc.is_encrypted() && s.filters().contains(&Filter::Crypt) {
            strip_crypt(&mut dict);
        }
        StreamObj { dict, data: s.raw_data(), src: Some(old) }
    }

    fn value(&mut self, v: &MaybeRef<Object<'a>>, depth: u32) -> Obj {
        match v {
            MaybeRef::Ref(r) => match self.reference((*r).into()) {
                Some(n) => Obj::Ref(n),
                None => Obj::Null,
            },
            MaybeRef::NotRef(o) => self.object(o, depth),
        }
    }

    fn object(&mut self, o: &Object<'a>, depth: u32) -> Obj {
        match o {
            Object::Null(_) => Obj::Null,
            Object::Boolean(b) => Obj::Bool(*b),
            Object::Number(n) => {
                let s = n.to_string();
                if s.bytes().any(|b| matches!(b, b'.' | b'e' | b'E' | b'i' | b'N')) {
                    Obj::Real(n.as_f64())
                } else {
                    Obj::Int(n.as_i64())
                }
            }
            Object::String(s) => Obj::Str(s.as_bytes().to_vec()),
            Object::Name(n) => Obj::Name(n.to_vec()),
            Object::Dict(_) | Object::Array(_) if depth >= MAX_DEPTH => Obj::Null,
            Object::Dict(d) => Obj::Dict(self.load_dict(d, depth + 1)),
            Object::Array(a) => Obj::Arr(self.array(a, depth + 1)),
            Object::Stream(_) => Obj::Null,
        }
    }

    fn load_dict(&mut self, d: &HDict<'a>, depth: u32) -> Dict {
        let mut out = Dict::new();
        for (k, v) in d.entries() {
            let v = self.value(&v, depth);
            out.0.push((k.to_vec(), v));
        }
        out
    }

    fn array(&mut self, a: &Array<'a>, depth: u32) -> Vec<Obj> {
        a.raw_iter().map(|v| self.value(&v, depth)).collect()
    }

    /// Model object for input object `old` (read later), or `None` for the
    /// old page tree.
    fn reference(&mut self, old: ObjectIdentifier) -> Option<u32> {
        if let Some(&n) = self.map.get(&old) {
            return Some(n);
        }
        if self.doc.is_tree_node(&old) {
            return Some(self.pages_root);
        }
        let n = self.alloc();
        self.map.insert(old, n);
        self.src.insert(n, old);
        self.queue.push((old, n));
        Some(n)
    }

    // ------------------------------------------------------------ editing

    pub fn alloc(&mut self) -> u32 {
        self.items.push(Item::Free);
        (self.items.len() - 1) as u32
    }

    pub fn add(&mut self, o: Obj) -> u32 {
        let n = self.alloc();
        self.items[n as usize] = Item::Obj(o);
        n
    }

    pub fn add_stream(&mut self, dict: Dict, data: Vec<u8>) -> u32 {
        let n = self.alloc();
        self.items[n as usize] = Item::Stream(StreamObj { dict, data: Cow::Owned(data), src: None });
        n
    }

    /// A stream whose data is `plain` (unfiltered), compressed.
    pub fn add_flate_stream(&mut self, mut dict: Dict, plain: &[u8]) -> u32 {
        for k in [&b"Filter"[..], b"DecodeParms", b"F", b"FFilter", b"FDecodeParms", b"DP", b"DL"] {
            dict.remove(k);
        }
        match crate::writer::deflate(plain) {
            Some(z) => {
                dict.set(b"Filter", Obj::name(b"FlateDecode"));
                self.add_stream(dict, z)
            }
            None => self.add_stream(dict, plain.to_vec()),
        }
    }

    pub fn delete(&mut self, id: u32) {
        if let Some(slot) = self.items.get_mut(id as usize) {
            *slot = Item::Free;
        }
    }

    pub fn is_live(&self, id: u32) -> bool {
        !matches!(self.items.get(id as usize), None | Some(Item::Free))
    }

    pub fn get(&self, id: u32) -> Option<&Obj> {
        match self.items.get(id as usize)? {
            Item::Obj(o) => Some(o),
            _ => None,
        }
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut Obj> {
        match self.items.get_mut(id as usize)? {
            Item::Obj(o) => Some(o),
            _ => None,
        }
    }

    pub fn stream(&self, id: u32) -> Option<&StreamObj<'a>> {
        match self.items.get(id as usize)? {
            Item::Stream(s) => Some(s),
            _ => None,
        }
    }

    /// The dictionary of object `id` (a dictionary or a stream's).
    pub fn dict(&self, id: u32) -> Option<&Dict> {
        match self.items.get(id as usize)? {
            Item::Obj(Obj::Dict(d)) => Some(d),
            Item::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }

    pub fn dict_mut(&mut self, id: u32) -> Option<&mut Dict> {
        match self.items.get_mut(id as usize)? {
            Item::Obj(Obj::Dict(d)) => Some(d),
            Item::Stream(s) => Some(&mut s.dict),
            _ => None,
        }
    }

    /// `o` with one level of reference followed (`None` for a deleted or
    /// stream object).
    pub fn resolve<'s>(&'s self, o: &'s Obj) -> &'s Obj {
        match o {
            Obj::Ref(r) => self.get(*r).unwrap_or(&Obj::Null),
            o => o,
        }
    }

    /// The dictionary `o` is or refers to (also a stream's dictionary).
    pub fn resolve_dict<'s>(&'s self, o: &'s Obj) -> Option<&'s Dict> {
        match o {
            Obj::Dict(d) => Some(d),
            Obj::Ref(r) => self.dict(*r),
            _ => None,
        }
    }

    pub fn resolve_arr<'s>(&'s self, o: &'s Obj) -> Option<&'s [Obj]> {
        match self.resolve(o) {
            Obj::Arr(a) => Some(a),
            _ => None,
        }
    }

    pub fn page_dict(&self, page: usize) -> Option<&Dict> {
        self.dict(*self.pages.get(page)?)
    }

    pub fn catalog(&self) -> &Dict {
        static EMPTY: Dict = Dict(Vec::new());
        self.dict(self.root).unwrap_or(&EMPTY)
    }

    pub fn catalog_mut(&mut self) -> &mut Dict {
        let root = self.root;
        self.dict_mut(root).expect("catalog")
    }

    /// The unfiltered data of stream `id` (not of images with image
    /// filters).
    pub fn decoded(&self, id: u32) -> Option<Vec<u8>> {
        let s = self.stream(id)?;
        if let Some(src) = s.src {
            let hs = self.doc.pdf().xref().get::<Stream<'a>>(src)?;
            return hs.decoded_data().ok().map(|c| c.into_owned());
        }
        decode_own(&s.dict, &s.data)
    }

    /// The input stream of model stream `id`, while its data is unchanged.
    pub fn source_stream(&self, id: u32) -> Option<Stream<'a>> {
        let src = self.stream(id)?.src?;
        self.doc.pdf().xref().get::<Stream<'a>>(src)
    }

    /// The content of page `page`: its content streams, decoded and joined.
    pub fn page_content(&self, page: usize) -> Option<Vec<u8>> {
        let d = self.page_dict(page)?;
        let mut out = Vec::new();
        let ids: Vec<u32> = match d.get(b"Contents") {
            Some(Obj::Ref(r)) => match self.get(*r) {
                Some(Obj::Arr(a)) => a.iter().filter_map(Obj::as_ref_id).collect(),
                _ => vec![*r],
            },
            Some(Obj::Arr(a)) => a.iter().filter_map(Obj::as_ref_id).collect(),
            _ => Vec::new(),
        };
        for id in ids {
            if self.stream(id).is_none() {
                continue;
            }
            out.extend_from_slice(&self.decoded(id)?);
            out.push(b'\n');
        }
        Some(out)
    }

    // ------------------------------------------------------------ writing

    /// The object numbers reachable from the catalog and the info
    /// dictionary (references to deleted objects are not followed).
    pub fn reachable(&self) -> Vec<u32> {
        let mut seen: FxHashSet<u32> = FxHashSet::default();
        let mut order = Vec::new();
        let mut stack = vec![self.root];
        if let Some(i) = self.info.filter(|&i| self.is_live(i)) {
            stack.push(i);
        }
        while let Some(id) = stack.pop() {
            if !self.is_live(id) || !seen.insert(id) {
                continue;
            }
            order.push(id);
            let mut refs = Vec::new();
            match &self.items[id as usize] {
                Item::Obj(o) => collect_refs(o, &mut refs),
                Item::Stream(s) => collect_dict_refs(&s.dict, &mut refs),
                Item::Free => {}
            }
            refs.reverse();
            stack.extend(refs);
        }
        order
    }

    /// Write the document as a new file: only reachable objects, numbered
    /// from 1; `classic`: a cross-reference table and every object on its
    /// own, otherwise object streams and a cross-reference stream. Returns
    /// the bytes written.
    pub fn write<W: Write>(&self, out: W, classic: bool) -> io::Result<u64> {
        let order = self.reachable();
        let mut num: FxHashMap<u32, u32> = FxHashMap::default();
        for (i, &id) in order.iter().enumerate() {
            num.insert(id, i as u32 + 1);
        }
        let map = |r: u32| num.get(&r).copied();
        let mut w = Out { out, pos: 0 };
        let mut version = version_rank(self.doc.pdf().version()).max(4);
        if !classic {
            version = version.max(5);
        }
        let header = if version >= 20 { "2.0".to_string() } else { format!("1.{}", version % 10) };
        write!(w, "%PDF-{header}\n")?;
        w.write_all(b"%\xE2\xE3\xCF\xD3\n")?;
        let size = order.len() as u32 + 1;
        let mut entries: Vec<Entry> = vec![Entry::Free; size as usize];
        let mut pack: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut next = size;
        let mut buf = Vec::new();
        for &id in &order {
            let n = num[&id];
            match &self.items[id as usize] {
                Item::Stream(s) => {
                    buf.clear();
                    let (dict, data) = stream_parts(s, !classic);
                    buf.extend_from_slice(b"<<");
                    write_entries(&mut buf, &dict, &map);
                    write!(buf, " /Length {} >>", data.len())?;
                    entries[n as usize] = Entry::At(w.pos);
                    write!(w, "{n} 0 obj\n")?;
                    w.write_all(&buf)?;
                    w.write_all(b"\nstream\n")?;
                    w.write_all(&data)?;
                    w.write_all(b"\nendstream\nendobj\n")?;
                }
                Item::Obj(o) => {
                    let mut body = Vec::new();
                    write_obj(&mut body, o, &map);
                    if classic {
                        entries[n as usize] = Entry::At(w.pos);
                        write!(w, "{n} 0 obj\n")?;
                        w.write_all(&body)?;
                        w.write_all(b"\nendobj\n")?;
                    } else {
                        pack.push((n, body));
                    }
                }
                Item::Free => {}
            }
        }
        // Object streams.
        for chunk in pack.chunks(200) {
            let stm = next;
            next += 1;
            entries.push(Entry::Free);
            let mut head = Vec::new();
            let mut body = Vec::new();
            for (n, b) in chunk {
                write!(head, "{n} {} ", body.len())?;
                body.extend_from_slice(b);
                body.push(b'\n');
            }
            let first = head.len();
            head.extend_from_slice(&body);
            let (data, filter) = match crate::writer::deflate(&head) {
                Some(z) => (z, " /Filter /FlateDecode"),
                None => (head, ""),
            };
            entries[stm as usize] = Entry::At(w.pos);
            write!(
                w,
                "{stm} 0 obj\n<< /Type /ObjStm /N {} /First {first}{filter} /Length {} >>\nstream\n",
                chunk.len(),
                data.len()
            )?;
            w.write_all(&data)?;
            w.write_all(b"\nendstream\nendobj\n")?;
            for (i, (n, _)) in chunk.iter().enumerate() {
                entries[*n as usize] = Entry::Packed(stm, i as u32);
            }
        }
        let root = num[&self.root];
        let info = self.info.and_then(|i| num.get(&i).copied());
        let info_entry = info.map_or(String::new(), |i| format!(" /Info {i} 0 R"));
        let id = new_file_id(&entries, w.pos);
        if classic {
            let xref_at = w.pos;
            let mut table = Vec::with_capacity(20 * entries.len() + 64);
            write!(table, "xref\n0 {}\n0000000000 65535 f\r\n", entries.len())?;
            for e in &entries[1..] {
                match e {
                    Entry::At(off) => write!(table, "{off:010} 00000 n\r\n")?,
                    _ => table.extend_from_slice(b"0000000000 65535 f\r\n"),
                }
            }
            write!(
                table,
                "trailer\n<< /Size {} /Root {root} 0 R{info_entry} /ID [<{id}> <{id}>] >>\nstartxref\n{xref_at}\n%%EOF\n",
                entries.len()
            )?;
            w.write_all(&table)?;
        } else {
            let xnum = next;
            entries.push(Entry::Free);
            let at = w.pos;
            entries[xnum as usize] = Entry::At(at);
            let largest = entries
                .iter()
                .map(|e| match e {
                    Entry::At(o) => *o,
                    Entry::Packed(s, _) => u64::from(*s),
                    Entry::Free => 0,
                })
                .max()
                .unwrap_or(0);
            let mut wd = 1usize;
            while wd < 8 && largest >> (8 * wd) != 0 {
                wd += 1;
            }
            let mut rows = Vec::with_capacity(entries.len() * (3 + wd));
            let field = |rows: &mut Vec<u8>, v: u64, width: usize| rows.extend_from_slice(&v.to_be_bytes()[8 - width..]);
            for (n, e) in entries.iter().enumerate() {
                match *e {
                    Entry::Free => {
                        rows.push(0);
                        field(&mut rows, 0, wd);
                        field(&mut rows, if n == 0 { 65535 } else { 0 }, 2);
                    }
                    Entry::At(o) => {
                        rows.push(1);
                        field(&mut rows, o, wd);
                        field(&mut rows, 0, 2);
                    }
                    Entry::Packed(s, i) => {
                        rows.push(2);
                        field(&mut rows, u64::from(s), wd);
                        field(&mut rows, u64::from(i), 2);
                    }
                }
            }
            let (data, filter) = match crate::writer::deflate(&rows) {
                Some(z) => (z, " /Filter /FlateDecode"),
                None => (rows, ""),
            };
            write!(
                w,
                "{xnum} 0 obj\n<< /Type /XRef /Size {} /W [1 {wd} 2] /Root {root} 0 R{info_entry} /ID [<{id}> <{id}>]{filter} /Length {} >>\nstream\n",
                entries.len(),
                data.len()
            )?;
            w.write_all(&data)?;
            write!(w, "\nendstream\nendobj\nstartxref\n{at}\n%%EOF\n")?;
        }
        w.flush()?;
        Ok(w.pos)
    }

    /// [`Model::write`] into memory.
    pub fn to_bytes(&self, classic: bool) -> Vec<u8> {
        let mut v = Vec::new();
        let _ = self.write(&mut v, classic);
        v
    }
}

/// The stream's dictionary and data as written: data without a filter is
/// compressed (not XMP metadata, which stays readable to tools that look
/// for it, unless it is gone anyway).
fn stream_parts<'s>(s: &'s StreamObj<'_>, compress: bool) -> (Cow<'s, Dict>, Cow<'s, [u8]>) {
    let filtered = [&b"Filter"[..], b"F", b"FFilter", b"DecodeParms", b"DP"].iter().any(|k| s.dict.contains(k));
    let metadata = s.dict.name(b"Type") == Some(b"Metadata") || s.dict.name(b"Subtype") == Some(b"XML");
    if compress && !filtered && !metadata && s.data.len() >= 64 {
        if let Some(z) = crate::writer::deflate(&s.data).filter(|z| z.len() < s.data.len()) {
            let mut d = s.dict.clone();
            d.set(b"Filter", Obj::name(b"FlateDecode"));
            return (Cow::Owned(d), Cow::Owned(z));
        }
    }
    (Cow::Borrowed(&s.dict), Cow::Borrowed(&s.data))
}

/// Decode a stream this module wrote (no filter or FlateDecode without
/// parameters).
fn decode_own(dict: &Dict, data: &[u8]) -> Option<Vec<u8>> {
    let filters: Vec<&[u8]> = match dict.get(b"Filter") {
        None => Vec::new(),
        Some(Obj::Name(n)) => vec![n.as_slice()],
        Some(Obj::Arr(a)) => a.iter().filter_map(Obj::as_name).collect(),
        Some(_) => return None,
    };
    if dict.contains(b"DecodeParms") {
        return None;
    }
    let mut cur = data.to_vec();
    for f in filters {
        if f != b"FlateDecode" && f != b"Fl" {
            return None;
        }
        cur = inflate(&cur)?;
    }
    Some(cur)
}

pub(crate) fn inflate(data: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(data).read_to_end(&mut out).ok()?;
    Some(out)
}

fn strip_crypt(dict: &mut Dict) {
    let key: &[u8] = if dict.contains(b"Filter") { b"Filter" } else { b"F" };
    let pkey: &[u8] = if dict.contains(b"DecodeParms") { b"DecodeParms" } else { b"DP" };
    match dict.get(key).cloned() {
        Some(Obj::Name(n)) if n == b"Crypt" => {
            dict.remove(key);
            dict.remove(pkey);
        }
        Some(Obj::Arr(a)) => {
            let params = match dict.get(pkey) {
                Some(Obj::Arr(p)) => Some(p.clone()),
                _ => None,
            };
            let keep: Vec<usize> = (0..a.len()).filter(|&i| a[i].as_name() != Some(b"Crypt")).collect();
            if keep.is_empty() {
                dict.remove(key);
                dict.remove(pkey);
            } else {
                dict.set(key, Obj::Arr(keep.iter().map(|&i| a[i].clone()).collect()));
                if let Some(p) = params {
                    dict.set(pkey, Obj::Arr(keep.iter().map(|&i| p.get(i).cloned().unwrap_or(Obj::Null)).collect()));
                }
            }
        }
        _ => {}
    }
}

/// The page's own value of an inheritable attribute, or the nearest one in
/// the page tree above it. Null counts as absent.
fn inherited<'a>(d: &'a Doc, page: &HDict<'a>, key: &[u8]) -> Option<MaybeRef<Object<'a>>> {
    let not_null = |v: &MaybeRef<Object<'a>>| match v {
        MaybeRef::NotRef(Object::Null(_)) => false,
        MaybeRef::NotRef(_) => true,
        MaybeRef::Ref(r) => !matches!(d.pdf().xref().get::<Object<'_>>((*r).into()), None | Some(Object::Null(_))),
    };
    if let Some(v) = page.get_raw::<Object<'a>>(key).filter(not_null) {
        return Some(v);
    }
    let xref = d.pdf().xref();
    let mut parent = page.get_ref(b"Parent");
    for _ in 0..64 {
        let node = xref.get::<HDict<'a>>(parent?.into())?;
        if let Some(v) = node.get_raw::<Object<'a>>(key).filter(not_null) {
            return Some(v);
        }
        parent = node.get_ref(b"Parent");
    }
    None
}

pub(crate) fn rect_obj(r: [f64; 4]) -> Obj {
    Obj::Arr(r.iter().map(|&v| Obj::Real(v)).collect())
}

fn collect_refs(o: &Obj, out: &mut Vec<u32>) {
    match o {
        Obj::Ref(r) => out.push(*r),
        Obj::Arr(a) => a.iter().for_each(|v| collect_refs(v, out)),
        Obj::Dict(d) => collect_dict_refs(d, out),
        _ => {}
    }
}

fn collect_dict_refs(d: &Dict, out: &mut Vec<u32>) {
    for (_, v) in &d.0 {
        collect_refs(v, out);
    }
}

// -------------------------------------------------------------- serializing

pub(crate) fn write_obj(buf: &mut Vec<u8>, o: &Obj, map: &dyn Fn(u32) -> Option<u32>) {
    match o {
        Obj::Null => buf.extend_from_slice(b"null"),
        Obj::Bool(b) => buf.extend_from_slice(if *b { b"true" } else { b"false" }),
        Obj::Int(i) => {
            let _ = write!(buf, "{i}");
        }
        Obj::Real(r) => real(buf, *r),
        Obj::Name(n) => crate::writer::name(buf, n),
        Obj::Str(s) => write_string(buf, s),
        Obj::Arr(a) => {
            buf.push(b'[');
            for (i, v) in a.iter().enumerate() {
                if i > 0 {
                    buf.push(b' ');
                }
                write_obj(buf, v, map);
            }
            buf.push(b']');
        }
        Obj::Dict(d) => {
            buf.extend_from_slice(b"<<");
            write_entries(buf, d, map);
            buf.extend_from_slice(b" >>");
        }
        Obj::Ref(r) => match map(*r) {
            Some(n) => {
                let _ = write!(buf, "{n} 0 R");
            }
            None => buf.extend_from_slice(b"null"),
        },
    }
}

fn write_entries(buf: &mut Vec<u8>, d: &Dict, map: &dyn Fn(u32) -> Option<u32>) {
    for (k, v) in &d.0 {
        buf.push(b' ');
        crate::writer::name(buf, k);
        buf.push(b' ');
        write_obj(buf, v, map);
    }
}

/// A string: literal when it is printable text, hexadecimal otherwise.
pub(crate) fn write_string(buf: &mut Vec<u8>, s: &[u8]) {
    let printable = s.iter().all(|&c| (0x20..0x7f).contains(&c) || c == b'\n' || c == b'\t');
    if printable {
        crate::writer::string(buf, s);
    } else {
        buf.push(b'<');
        for c in s {
            let _ = write!(buf, "{c:02X}");
        }
        buf.push(b'>');
    }
}

pub(crate) fn real(buf: &mut Vec<u8>, v: f64) {
    if !v.is_finite() {
        buf.push(b'0');
        return;
    }
    if v.fract() == 0.0 && v.abs() < 1e15 {
        let _ = write!(buf, "{}", v as i64);
        return;
    }
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" || s.is_empty() {
        buf.push(b'0');
    } else {
        buf.extend_from_slice(s.as_bytes());
    }
}

#[derive(Debug, Clone, Copy)]
enum Entry {
    Free,
    At(u64),
    Packed(u32, u32),
}

struct Out<W: Write> {
    out: W,
    pos: u64,
}

impl<W: Write> Write for Out<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.out.write(buf)?;
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// A new file identifier: the time and the layout of what was written.
fn new_file_id(entries: &[Entry], len: u64) -> String {
    let mut a: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut b: u64 = 0xcbf2_9ce4_8422_2325;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let c = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let vals = entries.iter().map(|e| match e {
        Entry::At(o) => *o,
        Entry::Packed(s, i) => (u64::from(*s) << 32) | u64::from(*i),
        Entry::Free => 0,
    });
    for v in vals.chain([len, nanos, c, std::process::id() as u64]) {
        for byte in v.to_le_bytes() {
            a = (a ^ byte as u64).wrapping_mul(0x0100_0000_01b3);
            b = (b ^ byte as u64).wrapping_mul(0x0000_0100_0000_01b3 ^ 0x5bd1);
        }
    }
    format!("{a:016X}{b:016X}")
}

fn version_rank(v: hayro_syntax::PdfVersion) -> u32 {
    use hayro_syntax::PdfVersion::*;
    match v {
        Pdf10 => 0,
        Pdf11 => 1,
        Pdf12 => 2,
        Pdf13 => 3,
        Pdf14 => 4,
        Pdf15 => 5,
        Pdf16 => 6,
        Pdf17 => 7,
        Pdf20 => 20,
    }
}

/// Name helper for hayro names compared with byte strings.
#[allow(dead_code)]
pub(crate) fn hname(n: &Name<'_>) -> Vec<u8> {
    n.to_vec()
}
