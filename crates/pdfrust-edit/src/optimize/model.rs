//! A whole document as owned objects, for the tools that change it as a
//! whole (optimize, linearize, PDF/A fixups): loaded from a parsed file
//! (decrypted by hayro-syntax), changed, written again (`write`).
//!
//! Objects are numbered from 1 in the order they are reached from the
//! trailer (/Root, then /Info); generation numbers are always 0. Stream
//! data is held as it is in the file (still compressed); `origin` gives the
//! object each came from, so that hayro-syntax can decode it.

use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::Arc;

use hayro_syntax::object::{Dict as HDict, MaybeRef, Object, ObjectIdentifier, Stream as HStream};
use hayro_syntax::{Filter, Pdf};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::encrypt::Encryptor;
use crate::writer::{name as write_name, number as write_number, string as write_string};

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Obj {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Str(Vec<u8>),
    Name(Vec<u8>),
    Array(Vec<Obj>),
    Dict(Dict),
    Ref(u32),
}

impl Obj {
    pub fn name(n: &str) -> Obj {
        Obj::Name(n.as_bytes().to_vec())
    }

    pub fn as_name(&self) -> Option<&[u8]> {
        match self {
            Obj::Name(n) => Some(n),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Obj::Int(i) => Some(*i as f64),
            Obj::Real(r) => Some(*r),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Obj::Int(i) => Some(*i),
            Obj::Real(r) => Some(*r as i64),
            _ => None,
        }
    }

    pub fn as_ref(&self) -> Option<u32> {
        match self {
            Obj::Ref(n) => Some(*n),
            _ => None,
        }
    }

    /// Every reference in this object (deeply).
    pub fn refs(&self, out: &mut Vec<u32>) {
        match self {
            Obj::Ref(n) => out.push(*n),
            Obj::Array(a) => a.iter().for_each(|o| o.refs(out)),
            Obj::Dict(d) => d.0.iter().for_each(|(_, o)| o.refs(out)),
            _ => {}
        }
    }

    /// Replace references as `f` says (deeply).
    pub fn map_refs(&mut self, f: &mut impl FnMut(u32) -> Obj) {
        match self {
            Obj::Ref(n) => *self = f(*n),
            Obj::Array(a) => a.iter_mut().for_each(|o| o.map_refs(f)),
            Obj::Dict(d) => d.0.iter_mut().for_each(|(_, o)| o.map_refs(f)),
            _ => {}
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Dict(pub Vec<(Vec<u8>, Obj)>);

impl Dict {
    pub fn get(&self, k: &[u8]) -> Option<&Obj> {
        self.0.iter().find(|(key, _)| key == k).map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, k: &[u8]) -> Option<&mut Obj> {
        self.0.iter_mut().find(|(key, _)| key == k).map(|(_, v)| v)
    }

    pub fn set(&mut self, k: &[u8], v: Obj) {
        match self.get_mut(k) {
            Some(slot) => *slot = v,
            None => self.0.push((k.to_vec(), v)),
        }
    }

    pub fn remove(&mut self, k: &[u8]) -> Option<Obj> {
        let i = self.0.iter().position(|(key, _)| key == k)?;
        Some(self.0.remove(i).1)
    }

    pub fn contains(&self, k: &[u8]) -> bool {
        self.get(k).is_some()
    }

    pub fn name(&self, k: &[u8]) -> Option<&[u8]> {
        self.get(k).and_then(Obj::as_name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Stream {
    /// Without /Length (written from the data).
    pub dict: Dict,
    /// As in the file: filtered, not encrypted.
    pub data: Vec<u8>,
}

impl Stream {
    /// The stream's filters, in order.
    pub fn filters(&self) -> Vec<Vec<u8>> {
        match self.dict.get(b"Filter") {
            Some(Obj::Name(n)) => vec![n.clone()],
            Some(Obj::Array(a)) => a.iter().filter_map(|o| o.as_name().map(<[u8]>::to_vec)).collect(),
            _ => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Item {
    Obj(Obj),
    Stream(Stream),
}

impl Item {
    pub fn dict(&self) -> Option<&Dict> {
        match self {
            Item::Obj(Obj::Dict(d)) => Some(d),
            Item::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }

    pub fn dict_mut(&mut self) -> Option<&mut Dict> {
        match self {
            Item::Obj(Obj::Dict(d)) => Some(d),
            Item::Stream(s) => Some(&mut s.dict),
            _ => None,
        }
    }

    pub fn refs(&self, out: &mut Vec<u32>) {
        match self {
            Item::Obj(o) => o.refs(out),
            Item::Stream(s) => s.dict.0.iter().for_each(|(_, o)| o.refs(out)),
        }
    }

    pub fn map_refs(&mut self, f: &mut impl FnMut(u32) -> Obj) {
        match self {
            Item::Obj(o) => o.map_refs(f),
            Item::Stream(s) => s.dict.0.iter_mut().for_each(|(_, o)| o.map_refs(f)),
        }
    }
}

/// The document.
#[derive(Debug, Clone)]
pub(crate) struct Model {
    /// Index: object number (0 unused).
    pub objects: Vec<Option<Item>>,
    pub root: u32,
    pub info: Option<u32>,
    /// PDF version: 1.x as x, 2.0 as 20.
    pub version: u32,
    /// The object of the parsed file each one was loaded from (`None` for
    /// objects added since).
    pub origin: Vec<Option<ObjectIdentifier>>,
}

impl Model {
    pub fn get(&self, n: u32) -> Option<&Item> {
        self.objects.get(n as usize).and_then(Option::as_ref)
    }

    pub fn get_mut(&mut self, n: u32) -> Option<&mut Item> {
        self.objects.get_mut(n as usize).and_then(Option::as_mut)
    }

    pub fn dict(&self, n: u32) -> Option<&Dict> {
        self.get(n).and_then(Item::dict)
    }

    pub fn dict_mut(&mut self, n: u32) -> Option<&mut Dict> {
        self.get_mut(n).and_then(Item::dict_mut)
    }

    pub fn stream(&self, n: u32) -> Option<&Stream> {
        match self.get(n) {
            Some(Item::Stream(s)) => Some(s),
            _ => None,
        }
    }

    pub fn add(&mut self, item: Item) -> u32 {
        self.objects.push(Some(item));
        self.origin.push(None);
        (self.objects.len() - 1) as u32
    }

    /// `o`, or what it refers to.
    pub fn resolve<'m>(&'m self, o: &'m Obj) -> Option<&'m Obj> {
        match o {
            Obj::Ref(n) => match self.get(*n)? {
                Item::Obj(o) => Some(o),
                Item::Stream(_) => None,
            },
            o => Some(o),
        }
    }

    /// The dictionary `o` is or refers to (a stream's dictionary too).
    pub fn resolve_dict<'m>(&'m self, o: &'m Obj) -> Option<&'m Dict> {
        match o {
            Obj::Ref(n) => self.dict(*n),
            Obj::Dict(d) => Some(d),
            _ => None,
        }
    }

    pub fn catalog(&self) -> Option<&Dict> {
        self.dict(self.root)
    }

    pub fn catalog_mut(&mut self) -> Option<&mut Dict> {
        let r = self.root;
        self.dict_mut(r)
    }

    /// The page objects in order (from the page tree).
    pub fn pages(&self) -> Vec<u32> {
        let mut out = Vec::new();
        let Some(root) = self.catalog().and_then(|c| c.get(b"Pages")).and_then(Obj::as_ref) else { return out };
        let mut seen = FxHashSet::default();
        self.page_walk(root, &mut out, &mut seen, 0);
        out
    }

    fn page_walk(&self, n: u32, out: &mut Vec<u32>, seen: &mut FxHashSet<u32>, depth: u32) {
        if depth > 64 || !seen.insert(n) {
            return;
        }
        let Some(d) = self.dict(n) else { return };
        match d.name(b"Type") {
            Some(b"Pages") | None if d.contains(b"Kids") => {
                if let Some(Obj::Array(kids)) = d.get(b"Kids") {
                    for k in kids.iter().filter_map(Obj::as_ref) {
                        self.page_walk(k, out, seen, depth + 1);
                    }
                }
            }
            _ => out.push(n),
        }
    }

    /// The decoded data of stream `n` (through hayro-syntax, which knows
    /// every filter), for a stream that has not been changed since loading
    /// (or that has no filter, or only FlateDecode).
    pub fn decoded(&self, pdf: &Pdf, n: u32) -> Option<Vec<u8>> {
        let s = self.stream(n)?;
        let f = s.filters();
        if f.is_empty() {
            return Some(s.data.clone());
        }
        if f == [b"FlateDecode".to_vec()] && s.dict.get(b"DecodeParms").is_none() {
            return inflate(&s.data);
        }
        let id = (*self.origin.get(n as usize)?)?;
        let hs = pdf.xref().get::<HStream<'_>>(id)?;
        hs.decoded().ok().map(|c| c.into_owned())
    }

    /// The samples of image stream `n` whose data is a JPEG (decoded by
    /// hayro-syntax, which needs the image's size and components), for a
    /// stream not changed since loading.
    pub fn decoded_jpeg(&self, pdf: &Pdf, n: u32, width: u32, height: u32, components: u8) -> Option<Vec<u8>> {
        let id = (*self.origin.get(n as usize)?)?;
        let hs = pdf.xref().get::<HStream<'_>>(id)?;
        let params = hayro_syntax::object::stream::ImageDecodeParams { width, height, bpc: Some(8), num_components: Some(components), ..Default::default() };
        let r = hs.decoded_image(&params).ok()?;
        let d = r.image_data?;
        (d.width == width && d.height == height && d.bits_per_component == 8).then(|| r.data.into_owned())
    }

    /// Every object reachable from the trailer.
    pub fn reachable(&self) -> FxHashSet<u32> {
        let mut seen = FxHashSet::default();
        let mut stack: Vec<u32> = vec![self.root];
        stack.extend(self.info);
        let mut refs = Vec::new();
        while let Some(n) = stack.pop() {
            if !seen.insert(n) {
                continue;
            }
            if let Some(item) = self.get(n) {
                refs.clear();
                item.refs(&mut refs);
                stack.extend(refs.iter().copied().filter(|r| !seen.contains(r)));
            }
        }
        seen
    }

    /// Drop what cannot be reached from the trailer.
    pub fn collect_garbage(&mut self) -> usize {
        let keep = self.reachable();
        let mut dropped = 0;
        for (n, slot) in self.objects.iter_mut().enumerate() {
            if slot.is_some() && !keep.contains(&(n as u32)) {
                *slot = None;
                dropped += 1;
            }
        }
        dropped
    }

    /// Replace every reference to `from` by `to`.
    pub fn redirect(&mut self, map: &FxHashMap<u32, u32>) {
        if map.is_empty() {
            return;
        }
        let mut f = |n: u32| Obj::Ref(*map.get(&n).unwrap_or(&n));
        for item in self.objects.iter_mut().flatten() {
            item.map_refs(&mut f);
        }
        if let Some(&r) = map.get(&self.root) {
            self.root = r;
        }
        if let Some(i) = self.info {
            self.info = Some(*map.get(&i).unwrap_or(&i));
        }
    }

    /// Number of references to each object (from objects and the trailer).
    pub fn ref_counts(&self) -> FxHashMap<u32, usize> {
        let mut counts: FxHashMap<u32, usize> = FxHashMap::default();
        let mut refs = Vec::new();
        for item in self.objects.iter().flatten() {
            refs.clear();
            item.refs(&mut refs);
            for r in &refs {
                *counts.entry(*r).or_default() += 1;
            }
        }
        *counts.entry(self.root).or_default() += 1;
        if let Some(i) = self.info {
            *counts.entry(i).or_default() += 1;
        }
        counts
    }
}

// ------------------------------------------------------------- loading

/// Load every object reachable from the trailer of `pdf` (decrypted).
pub(crate) fn load(pdf: &Pdf) -> Model {
    let xref = pdf.xref();
    let mut map: FxHashMap<ObjectIdentifier, u32> = FxHashMap::default();
    let mut order: Vec<ObjectIdentifier> = Vec::new();
    let mut objects: Vec<Option<Item>> = vec![None];
    let mut origin: Vec<Option<ObjectIdentifier>> = vec![None];
    let mut number = |id: ObjectIdentifier, map: &mut FxHashMap<ObjectIdentifier, u32>, order: &mut Vec<ObjectIdentifier>| -> u32 {
        if let Some(&n) = map.get(&id) {
            return n;
        }
        let n = map.len() as u32 + 1;
        map.insert(id, n);
        order.push(id);
        n
    };
    let root = number(xref.root_id(), &mut map, &mut order);
    let info = xref.info_id().filter(|id| xref.get::<HDict<'_>>(*id).is_some()).map(|id| number(id, &mut map, &mut order));
    let mut i = 0;
    while i < order.len() {
        let id = order[i];
        i += 1;
        let item = match xref.get::<Object<'_>>(id) {
            Some(Object::Stream(s)) => {
                let mut ctx = Ctx { map: &mut map, order: &mut order, number: &mut number };
                Item::Stream(load_stream(&s, &mut ctx, pdf.xref().is_encrypted()))
            }
            Some(o) => {
                let mut ctx = Ctx { map: &mut map, order: &mut order, number: &mut number };
                Item::Obj(convert(&o, &mut ctx, 0))
            }
            None => Item::Obj(Obj::Null),
        };
        objects.push(Some(item));
        origin.push(Some(id));
    }
    let version = version_rank(pdf.version());
    Model { objects, root, info, version, origin }
}

struct Ctx<'c, F: FnMut(ObjectIdentifier, &mut FxHashMap<ObjectIdentifier, u32>, &mut Vec<ObjectIdentifier>) -> u32> {
    map: &'c mut FxHashMap<ObjectIdentifier, u32>,
    order: &'c mut Vec<ObjectIdentifier>,
    number: &'c mut F,
}

impl<F: FnMut(ObjectIdentifier, &mut FxHashMap<ObjectIdentifier, u32>, &mut Vec<ObjectIdentifier>) -> u32> Ctx<'_, F> {
    fn reference(&mut self, id: ObjectIdentifier) -> u32 {
        (self.number)(id, self.map, self.order)
    }
}

fn convert<F>(o: &Object<'_>, ctx: &mut Ctx<'_, F>, depth: u32) -> Obj
where
    F: FnMut(ObjectIdentifier, &mut FxHashMap<ObjectIdentifier, u32>, &mut Vec<ObjectIdentifier>) -> u32,
{
    if depth > 64 {
        return Obj::Null;
    }
    match o {
        Object::Null(_) => Obj::Null,
        Object::Boolean(b) => Obj::Bool(*b),
        Object::Number(n) => {
            let mut b = Vec::new();
            write_number(&mut b, n);
            let s = std::str::from_utf8(&b).unwrap_or("0");
            if s.contains('.') {
                Obj::Real(s.parse().unwrap_or(0.0))
            } else {
                s.parse().map(Obj::Int).unwrap_or_else(|_| Obj::Real(n.as_f64()))
            }
        }
        Object::String(s) => Obj::Str(s.as_bytes().to_vec()),
        Object::Name(n) => Obj::Name(n.to_vec()),
        Object::Array(a) => Obj::Array(a.raw_iter().map(|v| value(&v, ctx, depth + 1)).collect()),
        Object::Dict(d) => Obj::Dict(dict(d, ctx, depth + 1, &[])),
        Object::Stream(_) => Obj::Null,
    }
}

fn value<F>(v: &MaybeRef<Object<'_>>, ctx: &mut Ctx<'_, F>, depth: u32) -> Obj
where
    F: FnMut(ObjectIdentifier, &mut FxHashMap<ObjectIdentifier, u32>, &mut Vec<ObjectIdentifier>) -> u32,
{
    match v {
        MaybeRef::Ref(r) => Obj::Ref(ctx.reference((*r).into())),
        MaybeRef::NotRef(o) => convert(o, ctx, depth),
    }
}

fn dict<F>(d: &HDict<'_>, ctx: &mut Ctx<'_, F>, depth: u32, skip: &[&[u8]]) -> Dict
where
    F: FnMut(ObjectIdentifier, &mut FxHashMap<ObjectIdentifier, u32>, &mut Vec<ObjectIdentifier>) -> u32,
{
    Dict(d.entries().filter(|(k, _)| !skip.contains(&&**k)).map(|(k, v)| (k.to_vec(), value(&v, ctx, depth))).collect())
}

fn load_stream<F>(s: &HStream<'_>, ctx: &mut Ctx<'_, F>, encrypted: bool) -> Stream
where
    F: FnMut(ObjectIdentifier, &mut FxHashMap<ObjectIdentifier, u32>, &mut Vec<ObjectIdentifier>) -> u32,
{
    let crypt = encrypted && s.filters().contains(&Filter::Crypt);
    let mut skip: Vec<&[u8]> = vec![b"Length"];
    if crypt {
        skip.extend_from_slice(&[b"Filter", b"DecodeParms", b"F", b"DP"]);
    }
    let mut d = dict(s.dict(), ctx, 1, &skip);
    if crypt {
        // The data is held decrypted: the crypt filter goes.
        let filters: Vec<Obj> = match s.dict().get::<Object<'_>>(b"Filter") {
            Some(Object::Name(n)) => vec![Obj::Name(n.to_vec())],
            Some(Object::Array(a)) => a.iter::<hayro_syntax::object::Name<'_>>().map(|n| Obj::Name(n.to_vec())).collect(),
            _ => Vec::new(),
        };
        let params: Vec<Obj> = match s.dict().get_raw::<Object<'_>>(b"DecodeParms") {
            Some(MaybeRef::NotRef(Object::Array(a))) => a.raw_iter().map(|v| value(&v, ctx, 2)).collect(),
            Some(v) => vec![value(&v, ctx, 2)],
            None => Vec::new(),
        };
        let keep: Vec<usize> = (0..filters.len()).filter(|&i| filters[i].as_name() != Some(b"Crypt")).collect();
        if !keep.is_empty() {
            d.set(b"Filter", Obj::Array(keep.iter().map(|&i| filters[i].clone()).collect()));
            if !params.is_empty() {
                d.set(b"DecodeParms", Obj::Array(keep.iter().map(|&i| params.get(i).cloned().unwrap_or(Obj::Null)).collect()));
            }
        }
    }
    Stream { dict: d, data: s.raw_data().into_owned() }
}

pub(crate) fn version_rank(v: hayro_syntax::PdfVersion) -> u32 {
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

pub(crate) fn version_header(v: u32) -> String {
    if v >= 20 { "2.0".to_owned() } else { format!("1.{}", v % 10) }
}

// --------------------------------------------------------- serializing

pub(crate) fn real(buf: &mut Vec<u8>, v: f64) {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        let _ = write!(buf, "{}", v as i64);
    } else if v.is_finite() {
        // Rust's shortest form, which never has an exponent.
        let _ = write!(buf, "{v}");
    } else {
        buf.push(b'0');
    }
}

/// `o` written as PDF.
pub(crate) fn ser(buf: &mut Vec<u8>, o: &Obj) {
    match o {
        Obj::Null => buf.extend_from_slice(b"null"),
        Obj::Bool(b) => buf.extend_from_slice(if *b { b"true" } else { b"false" }),
        Obj::Int(i) => {
            let _ = write!(buf, "{i}");
        }
        Obj::Real(r) => real(buf, *r),
        Obj::Str(s) => write_string(buf, s),
        Obj::Name(n) => write_name(buf, n),
        Obj::Array(a) => {
            buf.push(b'[');
            for (i, v) in a.iter().enumerate() {
                if i > 0 {
                    buf.push(b' ');
                }
                ser(buf, v);
            }
            buf.push(b']');
        }
        Obj::Dict(d) => ser_dict(buf, d, None),
        Obj::Ref(n) => {
            let _ = write!(buf, "{n} 0 R");
        }
    }
}

/// `d` written as PDF, with `/Length length` last if given.
pub(crate) fn ser_dict(buf: &mut Vec<u8>, d: &Dict, length: Option<usize>) {
    buf.extend_from_slice(b"<<");
    for (k, v) in &d.0 {
        if length.is_some() && k == b"Length" {
            continue;
        }
        buf.push(b' ');
        write_name(buf, k);
        buf.push(b' ');
        ser(buf, v);
    }
    if let Some(n) = length {
        let _ = write!(buf, " /Length {n}");
    }
    buf.extend_from_slice(b" >>");
}

/// The bytes of indirect object `num` (`N 0 obj ... endobj\n`), encrypted
/// with `enc` unless `plain`.
pub(crate) fn object_bytes(num: u32, item: &Item, enc: Option<&Encryptor>, plain: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let _ = write!(out, "{num} 0 obj\n");
    match item {
        Item::Obj(o) => {
            let mut b = Vec::new();
            ser(&mut b, o);
            match enc.filter(|_| !plain) {
                Some(e) => out.extend_from_slice(&e.body(num, &b)),
                None => out.extend_from_slice(&b),
            }
            out.extend_from_slice(b"\nendobj\n");
        }
        Item::Stream(s) => {
            let e = enc.filter(|_| !plain);
            let metadata = s.dict.name(b"Type") == Some(b"Metadata");
            let data: std::borrow::Cow<'_, [u8]> = match e {
                Some(e) if !(metadata && !e.encrypts_metadata()) => e.stream(num, &s.data).into(),
                _ => (&s.data[..]).into(),
            };
            let mut d = Vec::new();
            ser_dict(&mut d, &s.dict, Some(data.len()));
            match e {
                Some(e) => out.extend_from_slice(&e.body(num, &d)),
                None => out.extend_from_slice(&d),
            }
            out.extend_from_slice(b"\nstream\n");
            out.extend_from_slice(&data);
            out.extend_from_slice(b"\nendstream\nendobj\n");
        }
    }
    out
}

/// How [`write`] lays the file out.
#[derive(Clone, Default)]
pub(crate) struct WriteOptions {
    /// Objects in compressed object streams and a cross-reference stream
    /// (otherwise every object on its own and a classic table).
    pub object_streams: bool,
    pub enc: Option<Arc<Encryptor>>,
    /// The order objects are written (and packed) in; others follow.
    pub order: Vec<u32>,
    /// Compression of object and cross-reference streams.
    pub level: u32,
}

/// Objects per object stream.
const PACK_OBJECTS: usize = 100;

/// The model as a PDF file: objects renumbered from 1 in the order written
/// (reachable ones only).
pub(crate) fn write(m: &Model, o: &WriteOptions) -> Vec<u8> {
    let reach = m.reachable();
    // Order: as asked, then the rest by number.
    let mut order: Vec<u32> = Vec::with_capacity(reach.len());
    let mut placed: FxHashSet<u32> = FxHashSet::default();
    for &n in &o.order {
        if reach.contains(&n) && m.get(n).is_some() && placed.insert(n) {
            order.push(n);
        }
    }
    let mut rest: Vec<u32> = reach.iter().copied().filter(|n| !placed.contains(n) && m.get(*n).is_some()).collect();
    rest.sort_unstable();
    order.extend(rest);
    // Renumber.
    let mut map: FxHashMap<u32, u32> = FxHashMap::default();
    for (i, &n) in order.iter().enumerate() {
        map.insert(n, i as u32 + 1);
    }
    let mut renum = |n: u32| match map.get(&n) {
        Some(&x) => Obj::Ref(x),
        None => Obj::Null,
    };
    let items: Vec<Item> = order
        .iter()
        .map(|&n| {
            let mut it = m.get(n).cloned().unwrap_or(Item::Obj(Obj::Null));
            it.map_refs(&mut renum);
            it
        })
        .collect();
    let root = map[&m.root];
    let info = m.info.and_then(|i| map.get(&i).copied());

    let mut version = m.version.max(4);
    if o.object_streams {
        version = version.max(5);
    }
    if let Some(e) = &o.enc {
        version = version.max(e.min_version());
    }
    let mut out = Vec::with_capacity(1 << 16);
    let _ = write!(out, "%PDF-{}\n", version_header(version));
    out.extend_from_slice(b"%\xE2\xE3\xCF\xD3\n");

    let total = items.len() as u32 + 1;
    // 0: free, 1: offset, 2: (stream, index).
    let mut entries: Vec<(u8, u64, u32)> = vec![(0, 0, 65535); total as usize];
    let enc = o.enc.as_deref();
    let level = if o.level == 0 { 6 } else { o.level };
    let mut next = total;
    let mut pack: Vec<(u32, Vec<u8>)> = Vec::new();
    let flush = |pack: &mut Vec<(u32, Vec<u8>)>, out: &mut Vec<u8>, entries: &mut Vec<(u8, u64, u32)>, next: &mut u32| {
        if pack.is_empty() {
            return;
        }
        let stm = *next;
        *next += 1;
        let mut head = Vec::new();
        let mut body = Vec::new();
        for (num, b) in pack.iter() {
            let _ = write!(head, "{num} {} ", body.len());
            body.extend_from_slice(b);
            body.push(b'\n');
        }
        let first = head.len();
        head.extend_from_slice(&body);
        let data = deflate_level(&head, level);
        let mut d = Dict::default();
        d.set(b"Type", Obj::name("ObjStm"));
        d.set(b"N", Obj::Int(pack.len() as i64));
        d.set(b"First", Obj::Int(first as i64));
        d.set(b"Filter", Obj::name("FlateDecode"));
        let item = Item::Stream(Stream { dict: d, data });
        if entries.len() <= stm as usize {
            entries.resize(stm as usize + 1, (0, 0, 0));
        }
        entries[stm as usize] = (1, out.len() as u64, 0);
        out.extend_from_slice(&object_bytes(stm, &item, enc, false));
        for (i, (num, _)) in pack.iter().enumerate() {
            entries[*num as usize] = (2, u64::from(stm), i as u32);
        }
        pack.clear();
    };
    for (i, item) in items.iter().enumerate() {
        let num = i as u32 + 1;
        let packable = o.object_streams && matches!(item, Item::Obj(_));
        if packable {
            let mut b = Vec::new();
            if let Item::Obj(ob) = item {
                ser(&mut b, ob);
            }
            pack.push((num, b));
            if pack.len() >= PACK_OBJECTS {
                flush(&mut pack, &mut out, &mut entries, &mut next);
            }
        } else {
            entries[num as usize] = (1, out.len() as u64, 0);
            out.extend_from_slice(&object_bytes(num, item, enc, false));
        }
    }
    flush(&mut pack, &mut out, &mut entries, &mut next);
    let mut trailer = String::new();
    let _ = write!(trailer, " /Root {root} 0 R");
    if let Some(i) = info {
        let _ = write!(trailer, " /Info {i} 0 R");
    }
    if let Some(e) = enc {
        let n = next;
        next += 1;
        entries.resize(next as usize, (0, 0, 0));
        entries[n as usize] = (1, out.len() as u64, 0);
        let _ = write!(out, "{n} 0 obj\n");
        out.extend_from_slice(e.dict());
        out.extend_from_slice(b"\nendobj\n");
        let _ = write!(trailer, " /Encrypt {n} 0 R /ID {}", e.id());
    } else {
        let id = random_id();
        let _ = write!(trailer, " /ID [<{id}> <{id}>]");
    }
    if o.object_streams {
        let xref = next;
        next += 1;
        entries.resize(next as usize, (0, 0, 0));
        let at = out.len() as u64;
        entries[xref as usize] = (1, at, 0);
        let largest = entries.iter().map(|e| e.1).max().unwrap_or(0);
        let mut w = 1usize;
        while w < 8 && largest >> (8 * w) != 0 {
            w += 1;
        }
        let mut rows = Vec::new();
        for e in &entries {
            rows.push(e.0);
            rows.extend_from_slice(&e.1.to_be_bytes()[8 - w..]);
            rows.extend_from_slice(&(e.2 as u16).to_be_bytes());
        }
        let data = deflate_level(&rows, level);
        let _ = write!(
            out,
            "{xref} 0 obj\n<< /Type /XRef /Size {next} /W [1 {w} 2]{trailer} /Filter /FlateDecode /Length {} >>\nstream\n",
            data.len()
        );
        out.extend_from_slice(&data);
        let _ = write!(out, "\nendstream\nendobj\nstartxref\n{at}\n%%EOF\n");
    } else {
        let at = out.len();
        let _ = write!(out, "xref\n0 {next}\n");
        for (n, e) in entries.iter().enumerate() {
            match e.0 {
                1 => {
                    let _ = write!(out, "{:010} 00000 n\r\n", e.1);
                }
                _ => {
                    let _ = write!(out, "0000000000 {:05} f\r\n", if n == 0 { 65535 } else { 0 });
                }
            }
        }
        let _ = write!(out, "trailer\n<< /Size {next}{trailer} >>\nstartxref\n{at}\n%%EOF\n");
    }
    out
}

/// A new random file identifier (hex), or one from the time if the
/// generator fails.
pub(crate) fn random_id() -> String {
    let b = crate::encrypt::random::<16>().unwrap_or_else(|_| {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        pdfrust_annot::crypto_primitives::md5(&t.to_le_bytes())
    });
    b.iter().map(|x| format!("{x:02X}")).collect()
}

pub(crate) fn deflate_level(data: &[u8], level: u32) -> Vec<u8> {
    use flate2::write::ZlibEncoder;
    let mut e = ZlibEncoder::new(Vec::with_capacity(data.len() / 3 + 64), flate2::Compression::new(level.min(9)));
    let _ = e.write_all(data);
    e.finish().unwrap_or_default()
}

pub(crate) fn inflate(data: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::with_capacity(data.len() * 3);
    let mut d = flate2::read::ZlibDecoder::new(data);
    match d.read_to_end(&mut out) {
        Ok(_) => Some(out),
        // Damaged tails are common; what decoded is kept only when it is
        // something (a reader shows as much).
        Err(_) if !out.is_empty() => None,
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects_are_written_and_read_back() {
        let mut d = Dict::default();
        d.set(b"Type", Obj::name("Catalog"));
        d.set(b"A", Obj::Array(vec![Obj::Int(1), Obj::Real(2.5), Obj::Str(b"x(y)".to_vec()), Obj::Ref(2)]));
        let mut b = Vec::new();
        ser(&mut b, &Obj::Dict(d));
        assert_eq!(String::from_utf8_lossy(&b), "<< /Type /Catalog /A [1 2.5 (x\\(y\\)) 2 0 R] >>");
        let mut r = Vec::new();
        real(&mut r, 0.0000001);
        assert_eq!(r, b"0.0000001");
    }
}
