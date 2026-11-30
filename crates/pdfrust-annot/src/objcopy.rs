//! Objects with their stream data, copied deeply: an annotation with its
//! appearance (and everything that refers to) into a self-contained
//! clipboard blob and back into any page of any document, and objects of
//! another PDF (a page to stamp with) into the session.

use std::collections::{BTreeMap, BTreeSet};

use hayro_syntax::object::{Object, Stream};
use pdfrust_core::kurbo::{Affine, Point};

use crate::incr::pdf_date_now;
use crate::obj::{from_dict, from_object, ident, Dict, Id, Obj};
use crate::session::{refs_of, EditSession};

/// A reference to the `i`-th object of a copied set (generation -1 never
/// occurs in a file).
const LOCAL: i32 = -1;

/// The full object `o` of a hayro document: streams with their (decrypted,
/// still encoded) data.
pub(crate) fn full_object(o: Object<'_>) -> Obj {
    match o {
        Object::Stream(s) => stream_obj(&s),
        o => from_object(o, 0),
    }
}

pub(crate) fn stream_obj(s: &Stream<'_>) -> Obj {
    let mut d = from_dict(s.dict(), 0);
    d.remove("Length");
    // Data of an encrypted file is decrypted here; a crypt filter would
    // decrypt it again.
    if d.name("Filter") == Some(b"Crypt") {
        d.remove("Filter");
        d.remove("DecodeParms");
    }
    Obj::Stream(d, s.raw_data().into_owned())
}

/// Copy the object graph reachable from `root` (with `get` reading the
/// objects): the root with references to the copies as `Ref(i, LOCAL)`,
/// and the copies. Pages, page trees and the catalog are not followed (a
/// reference to them becomes `null`).
pub(crate) fn collect(get: &dyn Fn(Id) -> Option<Obj>, root: &Obj) -> Result<(Obj, Vec<Obj>), String> {
    let mut map: BTreeMap<Id, u32> = BTreeMap::new();
    let mut objects: Vec<Obj> = Vec::new();
    let mut todo: Vec<Id> = Vec::new();
    let rewrite = |o: &Obj, map: &mut BTreeMap<Id, u32>, todo: &mut Vec<Id>, objects_len: &mut u32| -> Obj {
        fn walk(o: &Obj, f: &mut dyn FnMut(Id) -> Option<u32>) -> Obj {
            match o {
                Obj::Ref(n, g) => match f((*n, *g)) {
                    Some(i) => Obj::Ref(i, LOCAL),
                    None => Obj::Null,
                },
                Obj::Array(a) => Obj::Array(a.iter().map(|v| walk(v, f)).collect()),
                Obj::Dict(d) => Obj::Dict(Dict(d.0.iter().map(|(k, v)| (k.clone(), walk(v, f))).collect())),
                Obj::Stream(d, data) => Obj::Stream(Dict(d.0.iter().map(|(k, v)| (k.clone(), walk(v, f))).collect()), data.clone()),
                o => o.clone(),
            }
        }
        walk(o, &mut |id| {
            if let Some(&i) = map.get(&id) {
                return Some(i);
            }
            let i = *objects_len;
            *objects_len += 1;
            map.insert(id, i);
            todo.push(id);
            Some(i)
        })
    };
    let mut count = 0u32;
    let root = rewrite(root, &mut map, &mut todo, &mut count);
    let mut slots: BTreeMap<u32, Obj> = BTreeMap::new();
    while let Some(id) = todo.pop() {
        if map.len() > 50_000 {
            return Err("the annotation refers to too many objects to be copied".into());
        }
        let i = map[&id];
        let o = match get(id) {
            Some(o) => {
                let skip = o.as_dict().is_some_and(|d| matches!(d.name("Type"), Some(b"Page") | Some(b"Pages") | Some(b"Catalog")));
                if skip {
                    Obj::Null
                } else {
                    o
                }
            }
            None => Obj::Null,
        };
        let o = rewrite(&o, &mut map, &mut todo, &mut count);
        slots.insert(i, o);
    }
    objects.extend((0..count).map(|i| slots.remove(&i).unwrap_or(Obj::Null)));
    Ok((root, objects))
}

/// Replace `Ref(i, LOCAL)` by references to `ids[i]`.
pub(crate) fn relink(o: &Obj, ids: &[Id]) -> Obj {
    match o {
        Obj::Ref(i, LOCAL) => ids.get(*i as usize).map_or(Obj::Null, |&id| Obj::reference(id)),
        Obj::Array(a) => Obj::Array(a.iter().map(|v| relink(v, ids)).collect()),
        Obj::Dict(d) => Obj::Dict(Dict(d.0.iter().map(|(k, v)| (k.clone(), relink(v, ids))).collect())),
        Obj::Stream(d, data) => Obj::Stream(Dict(d.0.iter().map(|(k, v)| (k.clone(), relink(v, ids))).collect()), data.clone()),
        o => o.clone(),
    }
}

// ------------------------------------------------------------- the blob

const MAGIC: &[u8] = b"PDFRUST-ANNOT\x01";

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_u32(out, b.len() as u32);
    out.extend_from_slice(b);
}

pub(crate) fn encode_obj(out: &mut Vec<u8>, o: &Obj) {
    match o {
        Obj::Null => out.push(0),
        Obj::Bool(b) => {
            out.push(1);
            out.push(*b as u8);
        }
        Obj::Int(i) => {
            out.push(2);
            out.extend_from_slice(&i.to_le_bytes());
        }
        Obj::Real(r) => {
            out.push(3);
            out.extend_from_slice(&r.to_le_bytes());
        }
        Obj::Str(s) => {
            out.push(4);
            put_bytes(out, s);
        }
        Obj::Name(n) => {
            out.push(5);
            put_bytes(out, n);
        }
        Obj::Array(a) => {
            out.push(6);
            put_u32(out, a.len() as u32);
            a.iter().for_each(|v| encode_obj(out, v));
        }
        Obj::Dict(d) => {
            out.push(7);
            encode_dict(out, d);
        }
        Obj::Ref(n, g) => {
            out.push(8);
            put_u32(out, *n);
            out.extend_from_slice(&g.to_le_bytes());
        }
        Obj::Stream(d, data) => {
            out.push(9);
            encode_dict(out, d);
            put_bytes(out, data);
        }
    }
}

fn encode_dict(out: &mut Vec<u8>, d: &Dict) {
    put_u32(out, d.0.len() as u32);
    for (k, v) in &d.0 {
        put_bytes(out, k);
        encode_obj(out, v);
    }
}

pub(crate) struct Reader<'a> {
    pub b: &'a [u8],
    pub i: usize,
}

impl Reader<'_> {
    pub fn bytes_n(&mut self, n: usize) -> Result<&[u8], String> {
        self.take(n)
    }

    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let end = self.i.checked_add(n).filter(|&e| e <= self.b.len()).ok_or("the clipboard data is damaged")?;
        let s = &self.b[self.i..end];
        self.i = end;
        Ok(s)
    }

    pub fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub fn f64(&mut self) -> Result<f64, String> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    pub fn bytes(&mut self) -> Result<Vec<u8>, String> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }

    pub fn obj(&mut self, depth: u32) -> Result<Obj, String> {
        if depth > 64 {
            return Err("the clipboard data is nested too deeply".into());
        }
        Ok(match self.take(1)?[0] {
            0 => Obj::Null,
            1 => Obj::Bool(self.take(1)?[0] != 0),
            2 => Obj::Int(i64::from_le_bytes(self.take(8)?.try_into().unwrap())),
            3 => Obj::Real(self.f64()?),
            4 => Obj::Str(self.bytes()?),
            5 => Obj::Name(self.bytes()?),
            6 => {
                let n = self.u32()? as usize;
                let mut a = Vec::with_capacity(n.min(4096));
                for _ in 0..n {
                    a.push(self.obj(depth + 1)?);
                }
                Obj::Array(a)
            }
            7 => Obj::Dict(self.dict(depth)?),
            8 => {
                let n = self.u32()?;
                let g = i32::from_le_bytes(self.take(4)?.try_into().unwrap());
                Obj::Ref(n, g)
            }
            9 => {
                let d = self.dict(depth)?;
                Obj::Stream(d, self.bytes()?)
            }
            _ => return Err("the clipboard data is damaged".into()),
        })
    }

    fn dict(&mut self, depth: u32) -> Result<Dict, String> {
        let n = self.u32()? as usize;
        let mut d = Dict(Vec::with_capacity(n.min(4096)));
        for _ in 0..n {
            let k = self.bytes()?;
            let v = self.obj(depth + 1)?;
            d.0.push((k, v));
        }
        Ok(d)
    }
}

/// What a clipboard blob holds (for showing a paste preview).
#[derive(Debug, Clone, PartialEq)]
pub struct ClipInfo {
    pub subtype: String,
    /// The page space of the page it was copied from (user space -> page).
    pub source_to_page: Affine,
}

/// Read the head of a clipboard blob.
pub fn clip_info(blob: &[u8]) -> Option<ClipInfo> {
    let (m, root, _) = decode_blob(blob).ok()?;
    let subtype = root.as_dict().and_then(|d| d.name("Subtype")).map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_default();
    Some(ClipInfo { subtype, source_to_page: m })
}

fn decode_blob(blob: &[u8]) -> Result<(Affine, Obj, Vec<Obj>), String> {
    if !blob.starts_with(MAGIC) {
        return Err("not an annotation on the clipboard".into());
    }
    let mut r = Reader { b: blob, i: MAGIC.len() };
    let mut c = [0.0; 6];
    for v in &mut c {
        *v = r.f64()?;
    }
    let root = r.obj(0)?;
    let n = r.u32()? as usize;
    if n > 100_000 {
        return Err("the clipboard data is damaged".into());
    }
    let mut objects = Vec::with_capacity(n.min(4096));
    for _ in 0..n {
        objects.push(r.obj(0)?);
    }
    Ok((Affine::new(c), root, objects))
}

impl EditSession {
    /// An object as it is now, streams with their data (also streams of the
    /// file, which [`EditSession::get`] gives as `null`).
    pub(crate) fn get_full(&self, id: Id) -> Option<Obj> {
        if let Some((g, o)) = self.store.get(&id.0) {
            return (*g == id.1).then(|| o.clone());
        }
        let o = self.base.pdf().xref().get::<Object<'_>>(ident(id))?;
        Some(full_object(o))
    }

    /// The dictionary of stream `id` (new or of the file).
    pub(crate) fn ap_stream_dict(&self, id: Id) -> Option<Dict> {
        if let Some((g, o)) = self.store.get(&id.0) {
            return match o {
                Obj::Stream(d, _) if *g == id.1 => Some(d.clone()),
                _ => None,
            };
        }
        let s = self.base.pdf().xref().get::<Stream<'_>>(ident(id))?;
        Some(from_dict(s.dict(), 0))
    }

    /// Forget the new objects of `old` (an appearance replaced) that
    /// nothing in `keep` still uses.
    pub(crate) fn drop_replaced(&mut self, old: &[Id], keep: &[Id]) {
        let mut used: BTreeSet<Id> = BTreeSet::new();
        let mut todo: Vec<Id> = keep.to_vec();
        while let Some(i) = todo.pop() {
            if !used.insert(i) {
                continue;
            }
            if let Some((g, o)) = self.store.get(&i.0) {
                if *g == i.1 {
                    refs_of(o, &mut todo);
                }
            }
        }
        let mut todo: Vec<Id> = old.to_vec();
        let mut seen = BTreeSet::new();
        while let Some(i) = todo.pop() {
            if used.contains(&i) || !seen.insert(i) || !self.is_new(i) {
                continue;
            }
            let Some((g, o)) = self.store.get(&i.0) else { continue };
            if *g != i.1 {
                continue;
            }
            // Not when another annotation of this session still uses it.
            refs_of(o, &mut todo);
            self.store.remove(&i.0);
        }
    }

    /// Add copied objects (from [`collect`]) to the session; their ids.
    pub(crate) fn add_copies(&mut self, objects: &[Obj]) -> Vec<Id> {
        let ids: Vec<Id> = objects.iter().map(|_| self.alloc()).collect();
        for (o, &id) in objects.iter().zip(&ids) {
            let o = relink(o, &ids);
            self.put(id, o);
        }
        ids
    }

    /// Annotation `id` of `page` as a self-contained clipboard blob: the
    /// annotation and everything its appearance needs (fonts, images),
    /// without its page, popup or replies. Paste it on any page of any
    /// document with [`EditSession::paste_annotation`].
    pub fn copy_annotation(&self, page: usize, id: Id) -> Result<Vec<u8>, String> {
        let geo = *self.page_count_check(page)?;
        let mut d = self.get_dict(id).ok_or("the annotation is missing")?;
        for k in ["P", "Popup", "IRT", "RT", "Parent", "StructParent", "OC"] {
            d.remove(k);
        }
        let (root, objects) = collect(&|i| self.get_full(i), &Obj::Dict(d))?;
        let mut out = MAGIC.to_vec();
        for c in geo.to_page.as_coeffs() {
            out.extend_from_slice(&c.to_le_bytes());
        }
        encode_obj(&mut out, &root);
        put_u32(&mut out, objects.len() as u32);
        for o in &objects {
            encode_obj(&mut out, o);
        }
        Ok(out)
    }

    /// Paste a clipboard blob on `page`, its geometry centred on `at`
    /// (page space; `None`: where it was on its page). A new annotation,
    /// with a new name, appearance and modification date.
    pub fn paste_annotation(&mut self, page: usize, blob: &[u8], at: Option<Point>) -> Result<Id, String> {
        self.check_annotate()?;
        let geo = *self.page_count_check(page)?;
        let (src_to_page, root, objects) = decode_blob(blob)?;
        let ids = self.add_copies(&objects);
        let Obj::Dict(mut d) = relink(&root, &ids) else { return Err("not an annotation on the clipboard".into()) };
        self.seq += 1;
        let now = pdf_date_now();
        d.set("P", Obj::reference(geo.id));
        d.set("NM", Obj::text(&format!("pdfrust-{}-{}", now.trim_start_matches("D:"), self.seq)));
        d.set("M", Obj::text(&now));
        let id = self.add(Obj::Dict(d));
        let mut annots = self.page_annots(page);
        annots.push(Obj::reference(id));
        self.set_page_annots(page, annots);
        // Read on this page, the geometry is where the source page's user
        // space puts it here; bring it to where it was shown there, then to
        // `at`.
        let a = self.annotation(page, id).ok_or("the pasted annotation is missing")?;
        let back = src_to_page * geo.to_page.inverse();
        let shown_center = back * a.geometry_bounds().center();
        let shift = at.map_or(pdfrust_core::kurbo::Vec2::ZERO, |p| p - shown_center);
        let m = Affine::translate(shift) * back;
        let mut moved = a.clone();
        moved.apply(&crate::model::AnnotEdit::Transform(m))?;
        // Drawn again even when nothing moved (a new appearance of its own).
        let mut stale = a.clone();
        stale.rect = pdfrust_core::kurbo::Rect::ZERO;
        self.store_annotation(&stale, &moved)?;
        Ok(id)
    }
}
