//! Writes a new PDF from pages of opened documents.
//!
//! Every object a kept page needs is copied once: the page dictionary (with
//! the attributes it inherits from the old page tree written into it, as
//! they are written there), and whatever it references, followed reference
//! by reference (contents, resources, fonts, images, annotations and their
//! appearances). Objects are renumbered; an object reached from several
//! pages (a font, a shared resource dictionary, an image) is written once,
//! and objects of different documents that are the same (the same font
//! program in two merged files) are written once as well. References to
//! pages that are not kept become `null`, references into the old page tree
//! are never followed, and a fresh page tree is built. Only what is reached
//! from the kept pages and the new catalog is written.
//!
//! A page that is written more than once ("1, 1", a file merged with
//! itself) gets annotations of its own in each copy; their references to
//! pages and to each other (/P, /Popup, /IRT, link destinations) stay in
//! that copy.
//!
//! The catalog keeps what still holds for the new document (`catalog.rs`):
//! outlines and named destinations to kept pages, the form fields of the
//! kept widgets, page labels renumbered, output intents, XMP metadata,
//! attached files, viewer settings; the structure tree only when the pages
//! are the document's own, in order.
//!
//! Stream data is copied as it is in the file (still compressed; decrypted
//! if the file is encrypted), straight from the memory-mapped input; data
//! that has no filter is compressed. Other objects go into compressed object
//! streams with a cross-reference stream (or, `classic`, are written one by
//! one with a cross-reference table).

use std::io::{self, Write};

use hayro_syntax::object::{Array, Dict, MaybeRef, Name, Number, ObjRef, Object, ObjectIdentifier, Stream};
use hayro_syntax::page::Page;
use hayro_syntax::Filter;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::source::Doc;

#[path = "catalog.rs"]
mod catalog;
// Pages and objects tools add or change (organize, boxes, stamps).
#[path = "extras.rs"]
pub(crate) mod extras;

/// One page of the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutPage {
    /// Index into the documents given to the writer.
    pub doc: usize,
    /// 0-based page of that document.
    pub page: usize,
    /// New /Rotate (0, 90, 180, 270) instead of the page's own.
    pub rotate: Option<i32>,
}

/// Which document's catalog the new one is made from. Whatever no longer
/// holds for the new document (outline items, named destinations and form
/// fields of pages that are gone, a structure tree of other pages) is left
/// out in every case; see `catalog.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogFrom {
    /// This document's (all its pages are kept, in order).
    Full(usize),
    /// This document's, with pages removed or added.
    Base(usize),
    /// The document of the first page's (merged with the others' outlines,
    /// names, form fields and layers when there are several).
    Minimal,
}

/// How the output is laid out.
#[derive(Debug, Clone, Default)]
pub(crate) struct Layout {
    /// A cross-reference table and every object on its own (no object
    /// streams, streams copied as they are).
    pub classic: bool,
    /// Merged files: each gets a top-level outline item over its own.
    pub segments: Vec<Segment>,
}

/// Pages `start..start + len` of the output are the pages of one input file.
#[derive(Debug, Clone)]
pub(crate) struct Segment {
    pub doc: usize,
    pub start: usize,
    pub len: usize,
    /// Title of its outline item (a PDF text string).
    pub title: Vec<u8>,
}

/// The result of [`Writer::write`].
pub(crate) struct Written<W> {
    pub bytes: u64,
    pub signatures_removed: bool,
    pub out: W,
}

/// Pages per node of the new page tree.
const TREE_FANOUT: usize = 64;

/// Object number of the catalog, the page tree root and the info dictionary.
const CATALOG: u32 = 1;
const PAGES_ROOT: u32 = 2;
const INFO: u32 = 3;
const FIRST_PAGE: u32 = 4;

/// Deepest nesting of direct dictionaries and arrays that is copied (deeper
/// ones are written as null): the copy is recursive.
const MAX_DEPTH: u32 = 64;

/// Objects per object stream, and its largest size.
const PACK_OBJECTS: usize = 200;
const PACK_BYTES: usize = 1 << 18;

/// Key of an input object: document, object, and for an annotation of a
/// page that is written more than once, which copy.
type Key = (u32, ObjectIdentifier, u32);

/// Counts output bytes.
struct Counted<W: Write> {
    inner: W,
    pos: u64,
}

impl<W: Write> Write for Counted<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Where an output object is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entry {
    Free,
    At(u64),
    /// In object stream `.0`, at index `.1`.
    Packed(u32, u32),
}

/// What a page's annotation becomes in the output.
enum Fate<'a> {
    Keep,
    Drop,
    /// A link whose (named) destination is written out explicitly.
    Retarget(Object<'a>),
}

/// A destination as it is written in the output.
enum Dest {
    /// Its page is kept: the destination, written out.
    To(Vec<u8>),
    /// Its page is not kept.
    Gone,
    /// Not a destination that could be read.
    None,
}

/// Changes to one input dictionary as it is copied.
#[derive(Default)]
struct Patch {
    remove: Vec<&'static [u8]>,
    /// Entries written instead (already serialized).
    set: Vec<(&'static [u8], Vec<u8>)>,
}

/// Objects waiting for an object stream.
#[derive(Default)]
struct Packer {
    nums: Vec<u32>,
    offsets: Vec<usize>,
    data: Vec<u8>,
}

pub(crate) struct Writer<'a, W: Write> {
    out: Counted<W>,
    docs: &'a [&'a Doc],
    layout: Layout,
    entries: Vec<Entry>,
    map: FxHashMap<Key, u32>,
    /// Objects allocated but not written yet: document, object, number, copy.
    queue: Vec<(u32, ObjectIdentifier, u32, u32)>,
    /// New page objects of each kept input page, one per copy.
    kept: Vec<FxHashMap<ObjectIdentifier, Vec<u32>>>,
    /// Annotations of the pages of documents that have pages written more
    /// than once: copied once per copy of their page.
    annots: Vec<FxHashSet<ObjectIdentifier>>,
    patches: FxHashMap<Key, Patch>,
    next: u32,
    scratch: Vec<u8>,
    depth: u32,
    /// The structure tree is not kept: /StructParent(s) go.
    strip_struct: bool,
    keep_struct: bool,
    /// Article beads (/B) and threads are kept.
    keep_beads: bool,
    signatures_removed: bool,
    pack: Option<Packer>,
    dedupe: Option<Dedupe>,
    forms: Option<catalog::FormPlan>,
    info_plan: catalog::InfoPlan,
    /// Page changes and new objects of a tool (`extras.rs`).
    extras: Option<extras::Extras>,
    /// The new file is encrypted (`encrypt.rs`); the number of its
    /// encryption dictionary once written.
    enc: Option<std::sync::Arc<crate::encrypt::Encryptor>>,
    enc_dict: Option<u32>,
}

impl<'a, W: Write> Writer<'a, W> {
    /// Encrypt the new file (`None`: not encrypted, as by default).
    pub(crate) fn encrypt_with(mut self, enc: Option<std::sync::Arc<crate::encrypt::Encryptor>>) -> Self {
        self.enc = enc;
        self
    }

    /// The trailer entries of the encryption, if any: " /Encrypt n 0 R",
    /// and the /ID value to write.
    fn trailer_security(&self, id: &str) -> (String, String) {
        match (&self.enc, self.enc_dict) {
            (Some(e), Some(n)) => (format!(" /Encrypt {n} 0 R"), e.id()),
            _ => (String::new(), format!("[<{id}> <{id}>]")),
        }
    }

    pub(crate) fn new(out: W, docs: &'a [&'a Doc], layout: Layout) -> Self {
        let pack = (!layout.classic).then(Packer::default);
        Self {
            out: Counted { inner: out, pos: 0 },
            docs,
            layout,
            entries: Vec::new(),
            map: FxHashMap::default(),
            queue: Vec::new(),
            kept: vec![FxHashMap::default(); docs.len()],
            annots: vec![FxHashSet::default(); docs.len()],
            patches: FxHashMap::default(),
            next: FIRST_PAGE,
            scratch: Vec::with_capacity(1 << 16),
            depth: 0,
            strip_struct: false,
            keep_struct: false,
            keep_beads: false,
            signatures_removed: false,
            pack,
            dedupe: (docs.len() > 1).then(Dedupe::default),
            forms: None,
            info_plan: catalog::InfoPlan::default(),
            extras: None,
            enc: None,
            enc_dict: None,
        }
    }

    /// Write the whole file. `progress(done)` is called after each page;
    /// returning `false` stops (the result is then `Err(Interrupted)`).
    pub(crate) fn write(
        mut self,
        pages: &[OutPage],
        catalog: CatalogFrom,
        mut progress: impl FnMut(usize) -> bool,
    ) -> io::Result<Written<W>> {
        let mut version = self.docs.iter().map(|d| version_rank(d.pdf().version())).max().unwrap_or(4).max(4);
        if self.pack.is_some() {
            // Object and cross-reference streams.
            version = version.max(5);
        }
        if let Some(e) = &self.enc {
            version = version.max(e.min_version());
        }
        let header = if version >= 20 { "2.0".to_string() } else { format!("1.{}", version % 10) };
        write!(self.out, "%PDF-{header}\n")?;
        self.out.write_all(b"%\xE2\xE3\xCF\xD3\n")?;

        // Page objects first, so that references to kept pages resolve
        // before the pages are written.
        let page_nums: Vec<u32> = (0..pages.len() as u32).map(|i| FIRST_PAGE + i).collect();
        self.next = FIRST_PAGE + pages.len() as u32;
        let mut occurrence = Vec::with_capacity(pages.len());
        let mut copies: FxHashMap<(usize, usize), u32> = FxHashMap::default();
        for (p, &num) in pages.iter().zip(&page_nums) {
            let copy = copies.entry((p.doc, p.page)).or_insert(0);
            occurrence.push(*copy);
            *copy += 1;
            if let Some(id) = self.docs[p.doc].page_id(p.page) {
                self.kept[p.doc].entry(id).or_default().push(num);
            }
        }
        // Annotations of documents with pages written more than once.
        let repeated: FxHashSet<usize> = copies.iter().filter(|(_, &n)| n > 1).map(|(&(d, _), _)| d).collect();
        for p in pages.iter().filter(|p| repeated.contains(&p.doc)) {
            let d: &'a Doc = self.docs[p.doc];
            if let Some(a) = d.pdf().pages()[p.page].raw().get::<Array<'a>>(b"Annots") {
                self.annots[p.doc].extend(a.raw_iter().filter_map(|i| i.as_obj_ref()).map(ObjectIdentifier::from));
            }
        }
        let tree = PageTree::new(&page_nums, &mut self.next);

        // What of the catalog still holds.
        let mut used: Vec<usize> = Vec::new();
        for p in pages {
            if !used.contains(&p.doc) {
                used.push(p.doc);
            }
        }
        let single = (used.len() == 1).then(|| used[0]);
        let whole = single.is_some_and(|d| {
            let n = self.docs[d].page_count();
            pages.len() == n && copies.len() == n
        });
        self.keep_beads = whole;
        self.keep_struct = whole && pages.iter().enumerate().all(|(i, p)| p.page == i);
        self.strip_struct =
            !self.keep_struct && used.iter().any(|&d| self.docs[d].catalog().is_some_and(|c| c.contains_key(b"StructTreeRoot")));
        self.signatures_removed = used.iter().any(|&d| self.docs[d].is_signed());
        self.prepare_forms(pages, &occurrence);

        for (i, p) in pages.iter().enumerate() {
            self.page(page_nums[i], tree.parent[i], p, occurrence[i])?;
            self.drain()?;
            if !progress(i + 1) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
        }

        let base = match catalog {
            CatalogFrom::Full(d) | CatalogFrom::Base(d) => d,
            CatalogFrom::Minimal => pages[0].doc,
        };
        self.catalog(base, pages, &page_nums)?;
        self.drain()?;
        for node in &tree.nodes {
            let mut buf = std::mem::take(&mut self.scratch);
            buf.clear();
            buf.extend_from_slice(b"<< /Type /Pages");
            if let Some(parent) = node.parent {
                write!(buf, " /Parent {parent} 0 R")?;
            }
            buf.extend_from_slice(b" /Kids [");
            for (k, kid) in node.kids.iter().enumerate() {
                if k > 0 {
                    buf.push(b' ');
                }
                write!(buf, "{kid} 0 R")?;
            }
            write!(buf, "] /Count {} >>", node.count)?;
            let r = self.put(node.num, &buf);
            self.scratch = buf;
            r?;
        }
        self.info(base)?;
        self.drain()?;
        self.flush_pack()?;
        if let Some(e) = self.enc.clone() {
            // Never in an object stream, never encrypted.
            let n = self.alloc();
            self.begin(n)?;
            self.out.write_all(e.dict())?;
            self.out.write_all(b"\nendobj\n")?;
            self.enc_dict = Some(n);
        }
        if self.pack.is_some() {
            self.xref_stream()?;
        } else {
            self.xref_table()?;
        }
        self.out.flush()?;
        Ok(Written { bytes: self.out.pos, signatures_removed: self.signatures_removed, out: self.out.inner })
    }

    fn xref_table(&mut self) -> io::Result<()> {
        let size = self.next as usize;
        self.entries.resize(size, Entry::Free);
        let xref_at = self.out.pos;
        let mut table = Vec::with_capacity(20 * size + 64);
        write!(table, "xref\n0 {size}\n0000000000 65535 f\r\n")?;
        for e in &self.entries[1..] {
            match e {
                Entry::At(off) => write!(table, "{off:010} 00000 n\r\n")?,
                _ => table.extend_from_slice(b"0000000000 65535 f\r\n"),
            }
        }
        let id = self.file_id();
        let (encrypt, id) = self.trailer_security(&id);
        write!(
            table,
            "trailer\n<< /Size {size} /Root {CATALOG} 0 R /Info {INFO} 0 R{encrypt} /ID {id} >>\nstartxref\n{xref_at}\n%%EOF\n"
        )?;
        self.out.write_all(&table)
    }

    fn xref_stream(&mut self) -> io::Result<()> {
        let num = self.alloc();
        let size = self.next as usize;
        self.entries.resize(size, Entry::Free);
        let at = self.out.pos;
        self.entries[num as usize] = Entry::At(at);
        let largest = self
            .entries
            .iter()
            .map(|e| match e {
                Entry::At(o) => *o,
                Entry::Packed(s, _) => u64::from(*s),
                Entry::Free => 0,
            })
            .max()
            .unwrap_or(0);
        let mut w = 1usize;
        while w < 8 && largest >> (8 * w) != 0 {
            w += 1;
        }
        let mut rows = Vec::with_capacity(size * (3 + w));
        let field = |rows: &mut Vec<u8>, v: u64, width: usize| rows.extend_from_slice(&v.to_be_bytes()[8 - width..]);
        for (n, e) in self.entries.iter().enumerate() {
            match *e {
                Entry::Free => {
                    rows.push(0);
                    field(&mut rows, 0, w);
                    field(&mut rows, if n == 0 { 65535 } else { 0 }, 2);
                }
                Entry::At(o) => {
                    rows.push(1);
                    field(&mut rows, o, w);
                    field(&mut rows, 0, 2);
                }
                Entry::Packed(s, i) => {
                    rows.push(2);
                    field(&mut rows, u64::from(s), w);
                    field(&mut rows, u64::from(i), 2);
                }
            }
        }
        let id = self.file_id();
        let (encrypt, id) = self.trailer_security(&id);
        let (data, filter) = match deflate(&rows) {
            Some(z) => (z, " /Filter /FlateDecode"),
            None => (rows, ""),
        };
        write!(
            self.out,
            "{num} 0 obj\n<< /Type /XRef /Size {size} /W [1 {w} 2] /Root {CATALOG} 0 R /Info {INFO} 0 R{encrypt} /ID {id}{filter} /Length {} >>\nstream\n",
            data.len()
        )?;
        self.out.write_all(&data)?;
        write!(self.out, "\nendstream\nendobj\nstartxref\n{at}\n%%EOF\n")
    }

    fn file_id(&self) -> String {
        let offsets: Vec<u64> = self
            .entries
            .iter()
            .map(|e| match e {
                Entry::At(o) => *o,
                Entry::Packed(s, i) => (u64::from(*s) << 32) | u64::from(*i),
                Entry::Free => 0,
            })
            .collect();
        file_id(&offsets, self.out.pos)
    }

    fn alloc(&mut self) -> u32 {
        let n = self.next;
        self.next += 1;
        n
    }

    fn set_entry(&mut self, num: u32, e: Entry) {
        let n = num as usize;
        if self.entries.len() <= n {
            self.entries.resize(n + 1, Entry::Free);
        }
        self.entries[n] = e;
    }

    fn begin(&mut self, num: u32) -> io::Result<()> {
        self.set_entry(num, Entry::At(self.out.pos));
        write!(self.out, "{num} 0 obj\n")
    }

    /// Output object `num` (not a stream): `body` is the object itself.
    fn put(&mut self, num: u32, body: &[u8]) -> io::Result<()> {
        if let Some(p) = &mut self.pack {
            p.nums.push(num);
            p.offsets.push(p.data.len());
            p.data.extend_from_slice(body);
            p.data.push(b'\n');
            if p.nums.len() >= PACK_OBJECTS || p.data.len() >= PACK_BYTES {
                self.flush_pack()?;
            }
            return Ok(());
        }
        if let Some(e) = self.enc.clone() {
            let body = e.body(num, body);
            self.begin(num)?;
            self.out.write_all(&body)?;
            return self.out.write_all(b"\nendobj\n");
        }
        self.begin(num)?;
        self.out.write_all(body)?;
        self.out.write_all(b"\nendobj\n")
    }

    /// Output stream `num`: `dict` is its dictionary (with /Length).
    fn put_stream(&mut self, num: u32, dict: &[u8], data: &[u8]) -> io::Result<()> {
        if let Some(e) = self.enc.clone() {
            // Strings of the dictionary and the data, encrypted (metadata
            // unless /EncryptMetadata false); /Length is that of the
            // encrypted data.
            let metadata = crate::encrypt::find_name_pair(dict, b"/Type", b"/Metadata");
            let data = if metadata && !e.encrypts_metadata() { data.to_vec() } else { e.stream(num, data) };
            let dict = crate::encrypt::set_length(&e.body(num, dict), data.len());
            self.begin(num)?;
            self.out.write_all(&dict)?;
            self.out.write_all(b"\nstream\n")?;
            self.out.write_all(&data)?;
            return self.out.write_all(b"\nendstream\nendobj\n");
        }
        self.begin(num)?;
        self.out.write_all(dict)?;
        self.out.write_all(b"\nstream\n")?;
        self.out.write_all(data)?;
        self.out.write_all(b"\nendstream\nendobj\n")
    }

    /// Write the objects waiting for an object stream.
    fn flush_pack(&mut self) -> io::Result<()> {
        let Some(mut p) = self.pack.take() else { return Ok(()) };
        if p.nums.is_empty() {
            self.pack = Some(p);
            return Ok(());
        }
        let stm = self.alloc();
        let mut head = Vec::with_capacity(p.nums.len() * 12);
        for (n, o) in p.nums.iter().zip(&p.offsets) {
            write!(head, "{n} {o} ")?;
        }
        let first = head.len();
        head.extend_from_slice(&p.data);
        let (data, filter) = match deflate(&head) {
            Some(z) => (z, " /Filter /FlateDecode"),
            None => (head, ""),
        };
        let dict = format!("<< /Type /ObjStm /N {} /First {first}{filter} /Length {} >>", p.nums.len(), data.len());
        self.put_stream(stm, dict.as_bytes(), &data)?;
        for (i, &n) in p.nums.iter().enumerate() {
            self.set_entry(n, Entry::Packed(stm, i as u32));
        }
        p.nums.clear();
        p.offsets.clear();
        p.data.clear();
        self.pack = Some(p);
        Ok(())
    }

    /// Write every object that was referenced but not written yet (and what
    /// they reference in turn).
    fn drain(&mut self) -> io::Result<()> {
        while let Some((doc, id, num, occ)) = self.queue.pop() {
            let obj = self.docs[doc as usize].pdf().xref().get::<Object<'a>>(id);
            self.emit(num, doc, id, occ, obj.as_ref())?;
        }
        Ok(())
    }

    /// Write input object `obj` (`id`) of `doc` as object `num` (`None`:
    /// missing, written as null).
    fn emit(&mut self, num: u32, doc: u32, id: ObjectIdentifier, occ: u32, obj: Option<&Object<'a>>) -> io::Result<()> {
        let patch = self.patches.remove(&(doc, id, occ));
        let mut buf = std::mem::take(&mut self.scratch);
        buf.clear();
        let r = match obj {
            Some(Object::Stream(s)) => self.stream(num, doc, occ, s, patch.as_ref(), &mut buf),
            Some(Object::Dict(d)) => {
                buf.extend_from_slice(b"<<");
                self.entries_patched(&mut buf, doc, occ, d, &[], patch.as_ref());
                buf.extend_from_slice(b" >>");
                self.put(num, &buf)
            }
            Some(o) => {
                self.object(&mut buf, doc, occ, o);
                self.put(num, &buf)
            }
            None => self.put(num, b"null"),
        };
        self.scratch = buf;
        r
    }

    fn stream(&mut self, num: u32, doc: u32, occ: u32, s: &Stream<'a>, patch: Option<&Patch>, buf: &mut Vec<u8>) -> io::Result<()> {
        let data = s.raw_data();
        let dict = s.dict();
        buf.extend_from_slice(b"<<");
        // The data is written decrypted: a crypt filter goes (with its
        // parameters).
        let crypt = self.docs[doc as usize].is_encrypted() && s.filters().contains(&Filter::Crypt);
        let mut skip: Vec<&[u8]> = vec![b"Length"];
        if crypt {
            skip.extend_from_slice(&[b"Filter", b"DecodeParms", b"F", b"DP"]);
        }
        self.entries_patched(buf, doc, occ, dict, &skip, patch);
        let filtered = if crypt {
            self.filters_without_crypt(buf, doc, dict)
        } else {
            [&b"Filter"[..], b"F", b"FFilter", b"DecodeParms", b"DP"].iter().any(|k| dict.contains_key(k))
        };
        let metadata = dict.get::<Name<'_>>(b"Type").as_deref() == Some(b"Metadata".as_slice())
            || dict.get::<Name<'_>>(b"Subtype").as_deref() == Some(b"XML".as_slice());
        let packed;
        let data: &[u8] = if self.pack.is_some() && !filtered && !metadata && data.len() >= 64 {
            match deflate(&data).filter(|z| z.len() < data.len()) {
                Some(z) => {
                    buf.extend_from_slice(b" /Filter /FlateDecode");
                    packed = z;
                    &packed
                }
                None => &data,
            }
        } else {
            &data
        };
        write!(buf, " /Length {} >>", data.len())?;
        self.put_stream(num, buf, data)
    }

    /// /Filter and /DecodeParms of an encrypted stream without its /Crypt
    /// filter; whether any filter is left.
    fn filters_without_crypt(&mut self, buf: &mut Vec<u8>, doc: u32, dict: &Dict<'a>) -> bool {
        let filters: Vec<Name<'a>> = match dict.get::<Object<'a>>(b"Filter").or_else(|| dict.get::<Object<'a>>(b"F")) {
            Some(Object::Name(n)) => vec![n],
            Some(Object::Array(a)) => a.iter::<Name<'a>>().collect(),
            _ => Vec::new(),
        };
        let params: Vec<Object<'a>> = match dict.get::<Object<'a>>(b"DecodeParms").or_else(|| dict.get::<Object<'a>>(b"DP")) {
            Some(Object::Array(a)) => a.iter::<Object<'a>>().collect(),
            Some(o) => vec![o],
            None => Vec::new(),
        };
        let keep: Vec<usize> = (0..filters.len()).filter(|&i| &*filters[i] != b"Crypt").collect();
        if keep.is_empty() {
            return false;
        }
        buf.extend_from_slice(b" /Filter [");
        for &i in &keep {
            buf.push(b' ');
            name(buf, &filters[i]);
        }
        buf.extend_from_slice(b" ]");
        if !params.is_empty() {
            buf.extend_from_slice(b" /DecodeParms [");
            for &i in &keep {
                buf.push(b' ');
                match params.get(i) {
                    Some(p) => self.object(buf, doc, 0, p),
                    None => buf.extend_from_slice(b"null"),
                }
            }
            buf.extend_from_slice(b" ]");
        }
        true
    }

    // ---------------------------------------------------------- serializing

    fn object(&mut self, buf: &mut Vec<u8>, doc: u32, occ: u32, o: &Object<'a>) {
        match o {
            Object::Null(_) => buf.extend_from_slice(b"null"),
            Object::Boolean(b) => buf.extend_from_slice(if *b { b"true" } else { b"false" }),
            Object::Number(n) => number(buf, n),
            Object::String(s) => string(buf, s.as_bytes()),
            Object::Name(n) => name(buf, n),
            Object::Dict(_) | Object::Array(_) if self.depth >= MAX_DEPTH => buf.extend_from_slice(b"null"),
            Object::Dict(d) => {
                self.depth += 1;
                buf.extend_from_slice(b"<<");
                self.entries(buf, doc, occ, d, &[]);
                buf.extend_from_slice(b" >>");
                self.depth -= 1;
            }
            Object::Array(a) => {
                self.depth += 1;
                self.array(buf, doc, occ, a);
                self.depth -= 1;
            }
            // A stream can only be an indirect object.
            Object::Stream(_) => buf.extend_from_slice(b"null"),
        }
    }

    fn array(&mut self, buf: &mut Vec<u8>, doc: u32, occ: u32, a: &Array<'a>) {
        buf.push(b'[');
        for (i, item) in a.raw_iter().enumerate() {
            if i > 0 {
                buf.push(b' ');
            }
            self.value(buf, doc, occ, &item);
        }
        buf.push(b']');
    }

    fn entries(&mut self, buf: &mut Vec<u8>, doc: u32, occ: u32, d: &Dict<'a>, skip: &[&[u8]]) {
        self.entries_patched(buf, doc, occ, d, skip, None);
    }

    fn entries_patched(&mut self, buf: &mut Vec<u8>, doc: u32, occ: u32, d: &Dict<'a>, skip: &[&[u8]], patch: Option<&Patch>) {
        for (k, v) in d.entries() {
            let k: &[u8] = &k;
            if skip.contains(&k) {
                continue;
            }
            if self.strip_struct && (k == b"StructParent" || k == b"StructParents") {
                continue;
            }
            if patch.is_some_and(|p| p.remove.contains(&k) || p.set.iter().any(|s| s.0 == k)) {
                continue;
            }
            buf.push(b' ');
            name(buf, k);
            buf.push(b' ');
            self.value(buf, doc, occ, &v);
        }
        if let Some(p) = patch {
            for (k, v) in &p.set {
                buf.push(b' ');
                name(buf, k);
                buf.push(b' ');
                buf.extend_from_slice(v);
            }
        }
    }

    fn value(&mut self, buf: &mut Vec<u8>, doc: u32, occ: u32, v: &MaybeRef<Object<'a>>) {
        match v {
            MaybeRef::Ref(r) => self.reference(buf, doc, *r, occ),
            MaybeRef::NotRef(o) => self.object(buf, doc, occ, o),
        }
    }

    fn reference(&mut self, buf: &mut Vec<u8>, doc: u32, r: ObjRef, occ: u32) {
        match self.map_ref(doc, r.into(), occ) {
            Some(n) => {
                let _ = write!(buf, "{n} 0 R");
            }
            None => buf.extend_from_slice(b"null"),
        }
    }

    /// New object number for input object `id` of `doc` (allocated and
    /// queued on first use); `None` for pages that are not kept and for the
    /// old page tree. `occ`: the copy of the page this is reached from.
    fn map_ref(&mut self, doc: u32, id: ObjectIdentifier, occ: u32) -> Option<u32> {
        let d = self.docs[doc as usize];
        if let Some(copies) = self.kept[doc as usize].get(&id) {
            return Some(*copies.get(occ as usize).unwrap_or(&copies[0]));
        }
        if d.is_page(&id) || d.is_tree_node(&id) {
            return None;
        }
        if id == d.pdf().xref().root_id() {
            return Some(CATALOG);
        }
        let occ = if occ > 0 && self.annots[doc as usize].contains(&id) { occ } else { 0 };
        let key = (doc, id, occ);
        if let Some(&n) = self.map.get(&key) {
            return Some(n);
        }
        // The same object of another document, written already.
        let hash = match &mut self.dedupe {
            Some(dd) if occ == 0 => dd.canon(self.docs, doc, id, &mut Vec::new()),
            _ => None,
        };
        if let (Some(h), Some(dd)) = (hash, &self.dedupe) {
            if let Some(&n) = dd.by_hash.get(&h) {
                self.map.insert(key, n);
                return Some(n);
            }
        }
        let n = self.alloc();
        self.map.insert(key, n);
        if let (Some(h), Some(dd)) = (hash, &mut self.dedupe) {
            dd.by_hash.insert(h, n);
        }
        self.queue.push((doc, id, n, occ));
        Some(n)
    }

    // --------------------------------------------------------------- pages

    fn page(&mut self, num: u32, parent: u32, p: &OutPage, occ: u32) -> io::Result<()> {
        if let Some(edit) = self.edited(num) {
            return self.extra_page(num, parent, p, occ, edit);
        }
        let doc = p.doc as u32;
        let d: &'a Doc = self.docs[p.doc];
        let pages = d.pdf().pages();
        let page: &'a Page<'a> = &pages[p.page];
        let raw = page.raw();

        let mut annots = Vec::new();
        self.annotations(&mut annots, doc, page, occ)?;

        let mut buf = std::mem::take(&mut self.scratch);
        buf.clear();
        write!(buf, "<< /Type /Page /Parent {parent} 0 R")?;
        let mut skip: Vec<&[u8]> = vec![b"Type", b"Parent", b"Annots", b"Resources", b"MediaBox", b"CropBox", b"Rotate"];
        if !self.keep_beads {
            skip.push(b"B");
        }
        self.entries(&mut buf, doc, occ, raw, &skip);
        // Attributes the page may inherit from the old page tree, as they
        // are written there (an explicit null inherits too).
        if let Some(res) = attribute(d, raw, b"Resources") {
            buf.extend_from_slice(b" /Resources ");
            self.value(&mut buf, doc, occ, &res);
        }
        buf.extend_from_slice(b" /MediaBox ");
        match attribute(d, raw, b"MediaBox") {
            Some(m) => self.value(&mut buf, doc, occ, &m),
            None => rect(&mut buf, page.media_box()),
        }
        if let Some(c) = attribute(d, raw, b"CropBox") {
            buf.extend_from_slice(b" /CropBox ");
            self.value(&mut buf, doc, occ, &c);
        }
        match p.rotate {
            Some(r) => write!(buf, " /Rotate {}", r.rem_euclid(360))?,
            None => {
                if let Some(r) = attribute(d, raw, b"Rotate") {
                    buf.extend_from_slice(b" /Rotate ");
                    self.value(&mut buf, doc, occ, &r);
                }
            }
        }
        if !annots.is_empty() {
            buf.extend_from_slice(b" /Annots [");
            buf.extend_from_slice(&annots);
            buf.extend_from_slice(b" ]");
        }
        buf.extend_from_slice(b" >>");
        let r = self.put(num, &buf);
        self.scratch = buf;
        r
    }

    /// The page's /Annots entries that stay, into `out` (" 12 0 R ...").
    /// Links to pages that are not kept are left out.
    fn annotations(&mut self, out: &mut Vec<u8>, doc: u32, page: &'a Page<'a>, occ: u32) -> io::Result<()> {
        let d: &'a Doc = self.docs[doc as usize];
        let Some(annots) = page.raw().get::<Array<'a>>(b"Annots") else { return Ok(()) };
        for item in annots.raw_iter() {
            match item {
                MaybeRef::Ref(r) => {
                    let id: ObjectIdentifier = r.into();
                    let occ = if occ > 0 && self.annots[doc as usize].contains(&id) { occ } else { 0 };
                    let key = (doc, id, occ);
                    if let Some(&n) = self.map.get(&key) {
                        write!(out, " {n} 0 R")?;
                        continue;
                    }
                    let Some(dict) = d.pdf().xref().get::<Dict<'a>>(id) else { continue };
                    match self.fate(doc, occ, &dict) {
                        Fate::Drop => {}
                        Fate::Keep => {
                            let n = self.allocate(key);
                            self.queue.push((doc, id, n, occ));
                            write!(out, " {n} 0 R")?;
                        }
                        Fate::Retarget(dest) => {
                            let n = self.allocate(key);
                            let mut buf = Vec::new();
                            self.retargeted(&mut buf, doc, occ, &dict, &dest);
                            self.put(n, &buf)?;
                            write!(out, " {n} 0 R")?;
                        }
                    }
                }
                MaybeRef::NotRef(Object::Dict(dict)) => {
                    let mut buf = Vec::new();
                    match self.fate(doc, occ, &dict) {
                        Fate::Drop => continue,
                        Fate::Keep => self.object(&mut buf, doc, occ, &Object::Dict(dict)),
                        Fate::Retarget(dest) => self.retargeted(&mut buf, doc, occ, &dict, &dest),
                    }
                    out.push(b' ');
                    out.extend_from_slice(&buf);
                }
                MaybeRef::NotRef(_) => {}
            }
        }
        Ok(())
    }

    fn allocate(&mut self, key: Key) -> u32 {
        let n = self.alloc();
        self.map.insert(key, n);
        n
    }

    /// A link annotation with `dest` as its explicit /Dest.
    fn retargeted(&mut self, buf: &mut Vec<u8>, doc: u32, occ: u32, dict: &Dict<'a>, dest: &Object<'a>) {
        buf.extend_from_slice(b"<<");
        self.entries(buf, doc, occ, dict, &[b"Dest", b"A"]);
        buf.extend_from_slice(b" /Dest ");
        self.object(buf, doc, occ, dest);
        buf.extend_from_slice(b" >>");
    }

    /// Whether an annotation stays: a link to a page that is not kept goes;
    /// a link to a named destination gets that destination written out.
    fn fate(&self, doc: u32, _occ: u32, annot: &Dict<'a>) -> Fate<'a> {
        let d: &'a Doc = self.docs[doc as usize];
        if annot.get::<Name<'_>>(b"Subtype").as_deref() != Some(b"Link".as_slice()) {
            return Fate::Keep;
        }
        let dest = if annot.contains_key(b"Dest") {
            annot.get::<Object<'a>>(b"Dest")
        } else if let Some(action) = annot.get::<Dict<'a>>(b"A") {
            if action.get::<Name<'_>>(b"S").as_deref() != Some(b"GoTo".as_slice()) {
                return Fate::Keep;
            }
            action.get::<Object<'a>>(b"D")
        } else {
            return Fate::Keep;
        };
        let Some(dest) = dest else { return Fate::Keep };
        let (explicit, named) = match dest {
            Object::Name(n) => (named_destination(d, &n), true),
            Object::String(s) => (named_destination(d, s.as_bytes()), true),
            other => (Some(other), false),
        };
        let Some(explicit) = explicit else {
            // A named destination the document does not have: the link
            // goes nowhere already.
            return Fate::Keep;
        };
        let explicit = match explicit {
            Object::Dict(dd) => match dd.get::<Object<'a>>(b"D") {
                Some(o) => o,
                None => return Fate::Keep,
            },
            o => o,
        };
        let Object::Array(arr) = &explicit else { return Fate::Keep };
        let target = arr.raw_iter().next();
        let kept = match target {
            Some(MaybeRef::Ref(r)) => {
                let id: ObjectIdentifier = r.into();
                self.kept[doc as usize].contains_key(&id) || !d.is_page(&id)
            }
            _ => true,
        };
        match (kept, named) {
            (false, _) => Fate::Drop,
            (true, true) => Fate::Retarget(explicit),
            (true, false) => Fate::Keep,
        }
    }
}

/// Whether `v` is null (written so, or a reference to nothing).
fn is_null(d: &Doc, v: &MaybeRef<Object<'_>>) -> bool {
    match v {
        MaybeRef::NotRef(Object::Null(_)) => true,
        MaybeRef::NotRef(_) => false,
        MaybeRef::Ref(r) => matches!(d.pdf().xref().get::<Object<'_>>((*r).into()), None | Some(Object::Null(_))),
    }
}

/// The page's own value of an inheritable attribute, or the nearest one in
/// the page tree above it (as written there, so a shared resource
/// dictionary stays shared). Null counts as absent.
fn attribute<'a>(d: &'a Doc, page: &Dict<'a>, key: &[u8]) -> Option<MaybeRef<Object<'a>>> {
    if let Some(v) = page.get_raw::<Object<'a>>(key).filter(|v| !is_null(d, v)) {
        return Some(v);
    }
    let xref = d.pdf().xref();
    let mut parent = page.get_ref(b"Parent");
    for _ in 0..64 {
        let node = xref.get::<Dict<'a>>(parent?.into())?;
        if let Some(v) = node.get_raw::<Object<'a>>(key).filter(|v| !is_null(d, v)) {
            return Some(v);
        }
        parent = node.get_ref(b"Parent");
    }
    None
}

/// Look up a named destination: the catalog's /Dests dictionary (PDF 1.1)
/// or the /Dests name tree.
fn named_destination<'a>(d: &'a Doc, name: &[u8]) -> Option<Object<'a>> {
    let cat = d.catalog()?;
    if let Some(dests) = cat.get::<Dict<'a>>(b"Dests") {
        if let Some(o) = dests.get::<Object<'a>>(name) {
            return Some(o);
        }
    }
    let tree = cat.get::<Dict<'a>>(b"Names")?.get::<Dict<'a>>(b"Dests")?;
    name_tree_get(d, &tree, name, 0, &mut crate::source::TreeVisit::new())
}

/// The value of `key` in a name tree (each node object visited once).
fn name_tree_get<'a>(d: &'a Doc, node: &Dict<'a>, key: &[u8], depth: u32, visit: &mut crate::source::TreeVisit) -> Option<Object<'a>> {
    if depth > 32 {
        return None;
    }
    if let Some(names) = node.get::<Array<'a>>(b"Names") {
        let mut it = names.raw_iter();
        while let (Some(k), Some(v)) = (it.next(), it.next()) {
            let k = match k {
                MaybeRef::NotRef(o) => o,
                MaybeRef::Ref(r) => d.pdf().xref().get::<Object<'a>>(r.into())?,
            };
            if let Object::String(s) = k {
                if s.as_bytes() == key {
                    return match v {
                        MaybeRef::NotRef(o) => Some(o),
                        MaybeRef::Ref(r) => d.pdf().xref().get::<Object<'a>>(r.into()),
                    };
                }
            }
        }
    }
    // Kids outside their /Limits are skipped before they count as visited.
    let kids = node.get::<Array<'a>>(b"Kids")?;
    for k in kids.raw_iter() {
        let (id, kid) = match k {
            MaybeRef::Ref(r) => {
                let id: ObjectIdentifier = r.into();
                (Some(id), d.pdf().xref().get::<Dict<'a>>(id))
            }
            MaybeRef::NotRef(o) => (None, o.into_dict()),
        };
        let Some(kid) = kid else { continue };
        if let Some(limits) = kid.get::<Array<'a>>(b"Limits") {
            let l: Vec<Vec<u8>> = limits.iter::<hayro_syntax::object::String<'a>>().map(|s| s.as_bytes().to_vec()).collect();
            if l.len() == 2 && (key < l[0].as_slice() || key > l[1].as_slice()) {
                continue;
            }
        }
        if !visit.enter(id) {
            continue;
        }
        if let Some(o) = name_tree_get(d, &kid, key, depth + 1, visit) {
            return Some(o);
        }
    }
    None
}

// ------------------------------------------------------------ duplicates

/// Finds objects of different documents that are the same: an object's
/// fingerprint covers its contents and, through references, the contents of
/// everything it references. Only self-contained resources take part (no
/// pages, annotations, form fields, structure, layers or anything with a
/// /Parent), and nothing in a reference cycle.
#[derive(Default)]
struct Dedupe {
    memo: FxHashMap<(u32, ObjectIdentifier), Option<u128>>,
    by_hash: FxHashMap<u128, u32>,
}

/// Two independent SipHash states: a 128-bit fingerprint.
#[allow(deprecated)]
struct Fingerprint(#[allow(deprecated)] std::hash::SipHasher, #[allow(deprecated)] std::hash::SipHasher);

#[allow(deprecated)]
impl Fingerprint {
    fn new() -> Self {
        Self(
            std::hash::SipHasher::new_with_keys(0x7064_6672_7573_7431, 0x0123_4567_89ab_cdef),
            std::hash::SipHasher::new_with_keys(0x5eed_cafe_f00d_beef, 0x7064_6672_7573_7432),
        )
    }

    fn bytes(&mut self, b: &[u8]) {
        use std::hash::Hasher;
        self.0.write_usize(b.len());
        self.0.write(b);
        self.1.write_usize(b.len());
        self.1.write(b);
    }

    fn tag(&mut self, t: u8) {
        use std::hash::Hasher;
        self.0.write_u8(t);
        self.1.write_u8(t);
    }

    fn finish(&self) -> u128 {
        use std::hash::Hasher;
        (u128::from(self.0.finish()) << 64) | u128::from(self.1.finish())
    }
}

impl Dedupe {
    fn canon(&mut self, docs: &[&Doc], doc: u32, id: ObjectIdentifier, stack: &mut Vec<(u32, ObjectIdentifier)>) -> Option<u128> {
        if let Some(m) = self.memo.get(&(doc, id)) {
            return *m;
        }
        if stack.len() > 16 || stack.contains(&(doc, id)) {
            return None;
        }
        let d = docs[doc as usize];
        if d.is_page(&id) || d.is_tree_node(&id) || id == d.pdf().xref().root_id() {
            self.memo.insert((doc, id), None);
            return None;
        }
        let obj = d.pdf().xref().get::<Object<'_>>(id);
        stack.push((doc, id));
        let mut h = Fingerprint::new();
        let ok = obj.is_some_and(|o| self.hash_object(docs, doc, &o, &mut h, stack, 0));
        stack.pop();
        let r = ok.then(|| h.finish());
        self.memo.insert((doc, id), r);
        r
    }

    fn hash_object(
        &mut self,
        docs: &[&Doc],
        doc: u32,
        o: &Object<'_>,
        h: &mut Fingerprint,
        stack: &mut Vec<(u32, ObjectIdentifier)>,
        depth: u32,
    ) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        match o {
            Object::Null(_) => h.tag(0),
            Object::Boolean(b) => {
                h.tag(1);
                h.tag(u8::from(*b));
            }
            Object::Number(n) => {
                h.tag(2);
                let mut b = Vec::new();
                number(&mut b, n);
                h.bytes(&b);
            }
            Object::String(s) => {
                h.tag(3);
                h.bytes(s.as_bytes());
            }
            Object::Name(n) => {
                h.tag(4);
                h.bytes(n);
            }
            Object::Dict(d) => {
                if !shareable(d) {
                    return false;
                }
                h.tag(5);
                return self.hash_entries(docs, doc, d, &[], h, stack, depth);
            }
            Object::Array(a) => {
                h.tag(6);
                for item in a.raw_iter() {
                    if !self.hash_value(docs, doc, &item, h, stack, depth + 1) {
                        return false;
                    }
                }
                h.tag(7);
            }
            Object::Stream(s) => {
                if !shareable(s.dict()) {
                    return false;
                }
                h.tag(8);
                if !self.hash_entries(docs, doc, s.dict(), &[b"Length"], h, stack, depth) {
                    return false;
                }
                // Encrypted data loses its crypt filter when written.
                h.tag(u8::from(docs[doc as usize].is_encrypted()));
                h.bytes(&s.raw_data());
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn hash_entries(
        &mut self,
        docs: &[&Doc],
        doc: u32,
        d: &Dict<'_>,
        skip: &[&[u8]],
        h: &mut Fingerprint,
        stack: &mut Vec<(u32, ObjectIdentifier)>,
        depth: u32,
    ) -> bool {
        let mut entries: Vec<_> = d.entries().filter(|(k, _)| !skip.contains(&&**k)).collect();
        entries.sort_by(|a, b| (*a.0).cmp(&*b.0));
        for (k, v) in &entries {
            h.bytes(k);
            if !self.hash_value(docs, doc, v, h, stack, depth + 1) {
                return false;
            }
        }
        h.tag(9);
        true
    }

    fn hash_value(
        &mut self,
        docs: &[&Doc],
        doc: u32,
        v: &MaybeRef<Object<'_>>,
        h: &mut Fingerprint,
        stack: &mut Vec<(u32, ObjectIdentifier)>,
        depth: u32,
    ) -> bool {
        match v {
            MaybeRef::NotRef(o) => self.hash_object(docs, doc, o, h, stack, depth),
            MaybeRef::Ref(r) => match self.canon(docs, doc, (*r).into(), stack) {
                Some(x) => {
                    h.tag(10);
                    h.bytes(&x.to_le_bytes());
                    true
                }
                None => false,
            },
        }
    }
}

/// Whether a dictionary may be shared by objects of different documents.
fn shareable(d: &Dict<'_>) -> bool {
    const OWN: &[&[u8]] = &[
        b"Parent", b"P", b"Kids", b"FT", b"T", b"IRT", b"Popup", b"StructParent", b"StructParents", b"Pg", b"Rect", b"First", b"Last",
        b"Next", b"Prev",
    ];
    const TYPES: &[&[u8]] = &[
        b"Annot", b"OCG", b"OCMD", b"Page", b"Pages", b"Catalog", b"StructElem", b"StructTreeRoot", b"Sig", b"Outlines", b"Bead",
        b"Thread", b"ObjStm", b"XRef",
    ];
    if OWN.iter().any(|k| d.contains_key(k)) {
        return false;
    }
    !d.get::<Name<'_>>(b"Type").is_some_and(|t| TYPES.contains(&&*t))
}

/// zlib-compressed `data`.
pub(crate) fn deflate(data: &[u8]) -> Option<Vec<u8>> {
    use flate2::write::ZlibEncoder;
    let mut e = ZlibEncoder::new(Vec::with_capacity(data.len() / 3 + 64), flate2::Compression::default());
    e.write_all(data).ok()?;
    e.finish().ok()
}

/// The new page tree: pages in nodes of at most `TREE_FANOUT` kids.
struct PageTree {
    /// Parent node of each page.
    parent: Vec<u32>,
    nodes: Vec<TreeNode>,
}

struct TreeNode {
    num: u32,
    parent: Option<u32>,
    kids: Vec<u32>,
    count: usize,
}

impl PageTree {
    fn new(pages: &[u32], next: &mut u32) -> Self {
        // Bottom up: (object, page count) per element of the current level.
        let mut level: Vec<(u32, usize)> = pages.iter().map(|&p| (p, 1)).collect();
        let mut nodes: Vec<TreeNode> = Vec::new();
        let mut parent_of: FxHashMap<u32, u32> = FxHashMap::default();
        while level.len() > TREE_FANOUT {
            let mut up = Vec::new();
            for chunk in level.chunks(TREE_FANOUT) {
                let num = *next;
                *next += 1;
                for (kid, _) in chunk {
                    parent_of.insert(*kid, num);
                }
                let count = chunk.iter().map(|c| c.1).sum();
                nodes.push(TreeNode { num, parent: None, kids: chunk.iter().map(|c| c.0).collect(), count });
                up.push((num, count));
            }
            level = up;
        }
        for (kid, _) in &level {
            parent_of.insert(*kid, PAGES_ROOT);
        }
        nodes.push(TreeNode { num: PAGES_ROOT, parent: None, kids: level.iter().map(|c| c.0).collect(), count: pages.len() });
        for n in &mut nodes {
            n.parent = parent_of.get(&n.num).copied();
        }
        let parent = pages.iter().map(|p| parent_of[p]).collect();
        Self { parent, nodes }
    }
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

/// A file identifier from what was written (FNV-1a over the offsets).
fn file_id(offsets: &[u64], len: u64) -> String {
    let mut a: u64 = 0xcbf2_9ce4_8422_2325;
    let mut b: u64 = 0x8422_2325_cbf2_9ce4;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    for v in offsets.iter().copied().chain([len, nanos]) {
        for byte in v.to_le_bytes() {
            a = (a ^ byte as u64).wrapping_mul(0x0100_0000_01b3);
            b = (b ^ byte as u64).wrapping_mul(0x0000_0100_0000_01b3 ^ 0x9e37);
        }
    }
    format!("{a:016X}{b:016X}")
}

// ------------------------------------------------------------- primitives

pub(crate) fn number(buf: &mut Vec<u8>, n: &Number) {
    // hayro prints integers as integers and reals with `{:?}`, which keeps
    // "3.0" a real but may use an exponent; PDF has none.
    let s = n.to_string();
    if s.bytes().any(|b| matches!(b, b'e' | b'E' | b'i' | b'N')) {
        let f = n.as_f64();
        if f.is_finite() {
            let t = format!("{f}");
            buf.extend_from_slice(t.as_bytes());
            if !t.contains('.') {
                buf.extend_from_slice(b".0");
            }
        } else {
            buf.push(b'0');
        }
    } else {
        buf.extend_from_slice(s.as_bytes());
    }
}

fn real(buf: &mut Vec<u8>, v: f64) {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        let _ = write!(buf, "{}", v as i64);
    } else if v.is_finite() {
        let _ = write!(buf, "{v}");
    } else {
        buf.push(b'0');
    }
}

fn rect(buf: &mut Vec<u8>, r: hayro_syntax::object::Rect) {
    buf.push(b'[');
    for (i, v) in [r.x0, r.y0, r.x1, r.y1].into_iter().enumerate() {
        if i > 0 {
            buf.push(b' ');
        }
        real(buf, v);
    }
    buf.push(b']');
}

pub(crate) fn string(buf: &mut Vec<u8>, s: &[u8]) {
    buf.push(b'(');
    for &c in s {
        match c {
            b'(' | b')' | b'\\' => {
                buf.push(b'\\');
                buf.push(c);
            }
            b'\r' => buf.extend_from_slice(b"\\r"),
            _ => buf.push(c),
        }
    }
    buf.push(b')');
}

pub(crate) fn name(buf: &mut Vec<u8>, n: &[u8]) {
    buf.push(b'/');
    for &c in n {
        if (0x21..=0x7e).contains(&c) && !b"()<>[]{}/%#".contains(&c) {
            buf.push(c);
        } else {
            let _ = write!(buf, "#{c:02X}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitives_are_written_as_pdf() {
        let mut b = Vec::new();
        name(&mut b, b"A B#(x)");
        assert_eq!(b, b"/A#20B#23#28x#29");
        let mut b = Vec::new();
        string(&mut b, b"a(b)\\c\rd\n");
        assert_eq!(b, b"(a\\(b\\)\\\\c\\rd\n)");
        let mut b = Vec::new();
        real(&mut b, 595.0);
        b.push(b' ');
        real(&mut b, 841.89);
        assert_eq!(b, b"595 841.89");
        let n = |s: &str| {
            let mut b = Vec::new();
            let v = <Number as hayro_syntax::object::FromBytes>::from_bytes(s.as_bytes()).unwrap();
            number(&mut b, &v);
            String::from_utf8(b).unwrap()
        };
        assert_eq!(n("12"), "12");
        assert_eq!(n("3.0"), "3.0");
        assert_eq!(n("0.5"), "0.5");
        assert_eq!(n("0.0000001"), "0.0000001");
        assert_eq!(n("-4"), "-4");
        assert_eq!(n("841.8898"), "841.8898");
    }

    #[test]
    fn page_tree_nodes_hold_at_most_the_fanout() {
        let pages: Vec<u32> = (4..4 + 5000).collect();
        let mut next = 5004;
        let t = PageTree::new(&pages, &mut next);
        let root = t.nodes.iter().find(|n| n.num == PAGES_ROOT).unwrap();
        assert_eq!(root.count, 5000);
        assert!(root.parent.is_none());
        assert!(t.nodes.iter().all(|n| n.kids.len() <= TREE_FANOUT));
        // Every page's parent is a node listing it.
        for (p, parent) in pages.iter().zip(&t.parent) {
            assert!(t.nodes.iter().find(|n| n.num == *parent).unwrap().kids.contains(p));
        }
        let small = PageTree::new(&[4, 5, 6], &mut next);
        assert_eq!(small.parent, vec![PAGES_ROOT; 3]);
        assert_eq!(small.nodes.len(), 1);
    }

    #[test]
    fn deflate_round_trips() {
        let data: Vec<u8> = (0..10_000u32).flat_map(|i| (i % 251).to_le_bytes()).collect();
        let z = deflate(&data).unwrap();
        assert!(z.len() < data.len());
        let mut back = Vec::new();
        use std::io::Read;
        flate2::read::ZlibDecoder::new(&z[..]).read_to_end(&mut back).unwrap();
        assert_eq!(back, data);
    }
}
