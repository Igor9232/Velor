//! Subsetting embedded TrueType fonts to the glyphs a document shows.
//!
//! Only where the glyphs used can be told completely and the mapping from
//! the content's codes to glyphs is fixed by the specification:
//!
//! - a Type 0 font with `/Encoding /Identity-H` (two-byte codes that are
//!   the CIDs) whose one descendant is a `CIDFontType2` with a `FontFile2`
//!   program, `/CIDToGIDMap /Identity` (or none) or a map stream, and a
//!   `/BaseFont` without a subset tag (a font that is already a subset is
//!   left alone);
//! - every reference to the font comes from a `/Font` resource dictionary
//!   of content that was read completely (pages, form XObjects, annotation
//!   appearances, tiling patterns, soft mask groups, Type 3 glyphs), every
//!   such resource dictionary (and `/Font` dictionary) is referenced only
//!   by content that was read, the content streams decode, every string
//!   shown has an even number of bytes;
//! - the font is not reachable from the interactive form (its default
//!   resources `/DR` and the fields' appearances: text typed later needs
//!   every glyph), and its program, descriptor and CIDFont are not shared.
//!
//! The program keeps every table and every glyph id (so `/W`, the widths
//! and the `/CIDToGIDMap` stay right as they are); the outlines of the
//! glyphs not used (and not parts of a used composite glyph) are emptied,
//! `loca` rewritten in the long format, the checksums recomputed. The
//! names get a subset tag. Simple TrueType fonts (one-byte codes mapped
//! through `cmap` subtables, encodings and glyph names, which viewers
//! resolve differently), CFF and Type 1 programs are not subset.

use std::collections::BTreeSet;

use hayro_syntax::content::UntypedIter;
use hayro_syntax::object::Object;
use hayro_syntax::Pdf;
use rustc_hash::{FxHashMap, FxHashSet};

use super::model::{self, Dict, Item, Model, Obj};
use super::FontSubset;

/// A Type 0 font that may be subset.
struct Candidate {
    font: u32,
    cid_font: u32,
    descriptor: u32,
    program: u32,
    /// `None`: Identity.
    map: Option<u32>,
    name: Vec<u8>,
}

fn is_tagged(name: &[u8]) -> bool {
    name.len() > 7 && name[6] == b'+' && name[..6].iter().all(u8::is_ascii_uppercase)
}

fn candidate(m: &Model, n: u32) -> Result<Option<Candidate>, String> {
    let Some(d) = m.dict(n) else { return Ok(None) };
    if d.name(b"Type") != Some(b"Font") || d.name(b"Subtype") != Some(b"Type0") {
        return Ok(None);
    }
    let name = d.name(b"BaseFont").unwrap_or(b"").to_vec();
    let label = String::from_utf8_lossy(&name).into_owned();
    let Some(Obj::Array(desc)) = d.get(b"DescendantFonts").and_then(|o| m.resolve(o)) else { return Ok(None) };
    let Some(cid_font) = desc.first().and_then(Obj::as_ref) else { return Ok(None) };
    let Some(cd) = m.dict(cid_font) else { return Ok(None) };
    let Some(descriptor) = cd.get(b"FontDescriptor").and_then(Obj::as_ref) else { return Ok(None) };
    let Some(fd) = m.dict(descriptor) else { return Ok(None) };
    if cd.name(b"Subtype") != Some(b"CIDFontType2") {
        return Err(format!("{label}: not a TrueType CID font (CFF and Type 1 programs are not subset)"));
    }
    let Some(program) = fd.get(b"FontFile2").and_then(Obj::as_ref) else {
        return Err(format!("{label}: no embedded TrueType program"));
    };
    if is_tagged(&name) {
        return Err(format!("{label}: already a subset"));
    }
    if d.name(b"Encoding") != Some(b"Identity-H") {
        return Err(format!("{label}: an encoding other than Identity-H"));
    }
    let map = match cd.get(b"CIDToGIDMap") {
        None => None,
        Some(Obj::Name(n)) if n == b"Identity" => None,
        Some(Obj::Ref(r)) if m.stream(*r).is_some() => Some(*r),
        _ => return Err(format!("{label}: an unusual CIDToGIDMap")),
    };
    Ok(Some(Candidate { font: n, cid_font, descriptor, program, map, name }))
}

/// What reading the content found.
#[derive(Default)]
struct Usage {
    /// CIDs shown, per Type 0 font.
    cids: FxHashMap<u32, FxHashSet<u16>>,
    /// Fonts whose use is not fully known.
    unknown: FxHashSet<u32>,
    /// (font dictionary, key) entries through which fonts were found.
    entries: FxHashMap<u32, FxHashSet<(DictKey, Vec<u8>)>>,
    /// Content owners read (pages, forms, appearances, patterns, soft mask
    /// groups, Type 3 fonts).
    owners: FxHashSet<u32>,
    /// Objects holding the resource dictionaries of content read: an
    /// indirect resource dictionary, or the owner a dictionary is written
    /// into.
    holders: FxHashSet<u32>,
    /// The holders that are resource dictionaries of their own.
    resource_objs: FxHashSet<u32>,
    /// Holders of content that could not be read.
    tainted: FxHashSet<u32>,
    /// Type 3 fonts whose glyphs were read.
    type3: FxHashSet<u32>,
}

/// Where a /Font dictionary lives: an object of its own, or inside the
/// resource dictionary held by an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum DictKey {
    Obj(u32),
    In(u32),
}

/// The resources of a content: the object holding the dictionary, and
/// the dictionary.
#[derive(Clone, Copy)]
struct Res<'m> {
    holder: u32,
    indirect: bool,
    dict: &'m Dict,
}

fn res_of<'m>(m: &'m Model, owner: u32, inherited: Option<Res<'m>>) -> Option<Res<'m>> {
    match m.dict(owner).and_then(|d| d.get(b"Resources")) {
        Some(Obj::Ref(r)) => m.dict(*r).map(|dict| Res { holder: *r, indirect: true, dict }),
        Some(Obj::Dict(dict)) => Some(Res { holder: owner, indirect: false, dict }),
        _ => inherited,
    }
}

/// The page's resources, inherited through the page tree.
fn page_res(m: &Model, page: u32) -> Option<Res<'_>> {
    let mut cur = page;
    for _ in 0..32 {
        if let Some(r) = res_of(m, cur, None) {
            return Some(r);
        }
        cur = m.dict(cur)?.get(b"Parent")?.as_ref()?;
    }
    None
}

struct Reader<'m> {
    m: &'m Model,
    pdf: &'m Pdf,
    u: Usage,
    visiting: Vec<u32>,
}

impl<'m> Reader<'m> {
    fn note_res(&mut self, r: Option<Res<'m>>, owner: u32, ok: bool) {
        self.u.owners.insert(owner);
        let Some(r) = r else { return };
        self.u.holders.insert(r.holder);
        if r.indirect {
            self.u.resource_objs.insert(r.holder);
        }
        if !ok {
            self.u.tainted.insert(r.holder);
            // Every font of these resources is of unknown use.
            if let Some(fonts) = r.dict.get(b"Font").and_then(|o| self.m.resolve_dict(o)) {
                for (_, v) in &fonts.0 {
                    if let Some(f) = v.as_ref() {
                        self.u.unknown.insert(f);
                    }
                }
            }
        }
    }

    /// The font named `name` in `r`, noting the entry it was found through.
    fn font(&mut self, r: Option<Res<'m>>, name: &[u8]) -> Option<u32> {
        let r = r?;
        let (key, fonts) = match r.dict.get(b"Font")? {
            Obj::Ref(n) => (DictKey::Obj(*n), self.m.dict(*n)?),
            Obj::Dict(d) => (DictKey::In(r.holder), d),
            _ => return None,
        };
        let f = fonts.get(name)?.as_ref()?;
        self.u.entries.entry(f).or_default().insert((key, name.to_vec()));
        Some(f)
    }

    fn stream(&mut self, n: u32, inherited: Option<Res<'m>>, depth: u32) {
        if depth > 24 || self.visiting.contains(&n) {
            return;
        }
        let Some(_) = self.m.stream(n) else { return };
        let res = res_of(self.m, n, inherited);
        let data = self.m.decoded(self.pdf, n);
        self.note_res(res, n, data.is_some());
        let Some(data) = data else { return };
        self.visiting.push(n);
        self.content(&data, res, depth);
        self.visiting.pop();
    }

    fn content(&mut self, data: &[u8], res: Option<Res<'m>>, depth: u32) {
        let mut font: Option<u32> = None;
        let mut stack: Vec<Option<u32>> = Vec::new();
        let mut iter = UntypedIter::new(data);
        while let Some(ins) = iter.next() {
            let op: &[u8] = ins.operator;
            let ops: Vec<Object<'_>> = ins.operands().cloned().collect();
            let name_at = |i: usize| match ops.get(i) {
                Some(Object::Name(n)) => Some(n.to_vec()),
                _ => None,
            };
            match op {
                b"q" => stack.push(font),
                b"Q" => font = stack.pop().unwrap_or(None),
                b"Tf" => {
                    font = name_at(0).and_then(|n| self.font(res, &n));
                    if let Some(f) = font {
                        self.type3(f, res, depth);
                    }
                }
                b"Tj" | b"'" | b"\"" | b"TJ" => {
                    let Some(f) = font else { continue };
                    let mut strings: Vec<Vec<u8>> = Vec::new();
                    for o in &ops {
                        match o {
                            Object::String(s) => strings.push(s.as_bytes().to_vec()),
                            Object::Array(a) => {
                                for x in a.iter::<Object<'_>>() {
                                    if let Object::String(s) = x {
                                        strings.push(s.as_bytes().to_vec());
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    let set = self.u.cids.entry(f).or_default();
                    for s in strings {
                        if s.len() % 2 != 0 {
                            self.u.unknown.insert(f);
                        }
                        for c in s.chunks_exact(2) {
                            set.insert(u16::from_be_bytes([c[0], c[1]]));
                        }
                    }
                }
                b"gs" => {
                    let Some(n) = name_at(0) else { continue };
                    let Some(g) = res.and_then(|r| r.dict.get(b"ExtGState")).and_then(|o| self.m.resolve_dict(o)).and_then(|d| d.get(&n)) else { continue };
                    let Some(gd) = self.m.resolve_dict(g) else { continue };
                    if let Some(Obj::Array(a)) = gd.get(b"Font") {
                        // A font set by a graphics state: its use is not
                        // followed (the reference makes the count differ).
                        if let Some(f) = a.first().and_then(Obj::as_ref) {
                            self.u.unknown.insert(f);
                        }
                    }
                    if let Some(sm) = gd.get(b"SMask").and_then(|o| self.m.resolve_dict(o)) {
                        if let Some(gf) = sm.get(b"G").and_then(Obj::as_ref) {
                            self.stream(gf, None, depth + 1);
                        }
                    }
                }
                b"scn" | b"SCN" => {
                    let Some(Object::Name(n)) = ops.last() else { continue };
                    let Some(p) = res.and_then(|r| r.dict.get(b"Pattern")).and_then(|o| self.m.resolve_dict(o)).and_then(|d| d.get(n)).and_then(Obj::as_ref) else {
                        continue;
                    };
                    if self.m.stream(p).is_some() {
                        self.stream(p, None, depth + 1);
                    }
                }
                b"Do" => {
                    let Some(n) = name_at(0) else { continue };
                    let Some(x) = res.and_then(|r| r.dict.get(b"XObject")).and_then(|o| self.m.resolve_dict(o)).and_then(|d| d.get(&n)).and_then(Obj::as_ref) else {
                        continue;
                    };
                    if self.m.stream(x).is_some_and(|s| s.dict.name(b"Subtype") == Some(b"Form")) {
                        self.stream(x, res, depth + 1);
                    }
                }
                _ => {}
            }
        }
    }

    /// The glyph procedures of a Type 3 font (they may show text).
    fn type3(&mut self, f: u32, res: Option<Res<'m>>, depth: u32) {
        let Some(d) = self.m.dict(f) else { return };
        if d.name(b"Subtype") != Some(b"Type3") || !self.u.type3.insert(f) {
            return;
        }
        let own = res_of(self.m, f, res);
        let procs: Vec<u32> = d.get(b"CharProcs").and_then(|o| self.m.resolve_dict(o)).map(|cp| cp.0.iter().filter_map(|(_, v)| v.as_ref()).collect()).unwrap_or_default();
        for p in procs {
            let data = self.m.decoded(self.pdf, p);
            self.note_res(own, f, data.is_some());
            if let Some(data) = data {
                self.content(&data, own, depth + 1);
            }
        }
    }
}

fn read_usage(m: &Model, pdf: &Pdf) -> Usage {
    let mut r = Reader { m, pdf, u: Usage::default(), visiting: Vec::new() };
    for p in m.pages() {
        let Some(d) = m.dict(p) else { continue };
        let res = page_res(m, p);
        let mut contents: Vec<u32> = Vec::new();
        match d.get(b"Contents") {
            Some(Obj::Ref(c)) => match m.get(*c) {
                Some(Item::Stream(_)) => contents.push(*c),
                Some(Item::Obj(Obj::Array(a))) => contents.extend(a.iter().filter_map(Obj::as_ref)),
                _ => {}
            },
            Some(Obj::Array(a)) => contents.extend(a.iter().filter_map(Obj::as_ref)),
            _ => {}
        }
        let mut data = Vec::new();
        let mut ok = true;
        for c in contents {
            match m.decoded(pdf, c) {
                Some(b) => {
                    data.extend_from_slice(&b);
                    data.push(b'\n');
                }
                None => ok = false,
            }
        }
        r.note_res(res, p, ok);
        r.content(&data, res, 0);
        if let Some(Obj::Array(annots)) = d.get(b"Annots").and_then(|o| m.resolve(o)) {
            for a in annots {
                let Some(ad) = m.resolve_dict(a) else { continue };
                let Some(ap) = ad.get(b"AP").and_then(|o| m.resolve_dict(o)) else { continue };
                for key in [&b"N"[..], b"R", b"D"] {
                    let Some(v) = ap.get(key) else { continue };
                    match v {
                        Obj::Ref(s) if m.stream(*s).is_some() => r.stream(*s, None, 0),
                        other => {
                            if let Some(states) = m.resolve_dict(other) {
                                for s in states.0.iter().filter_map(|(_, x)| x.as_ref()) {
                                    r.stream(s, None, 0);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    r.u
}

/// Objects reachable from the interactive form (not through pages).
fn form_objects(m: &Model) -> FxHashSet<u32> {
    let mut seen = FxHashSet::default();
    let Some(af) = m.catalog().and_then(|c| c.get(b"AcroForm")) else { return seen };
    let mut stack = Vec::new();
    af.refs(&mut stack);
    if let Obj::Dict(d) = af {
        for (_, v) in &d.0 {
            v.refs(&mut stack);
        }
    }
    let mut refs = Vec::new();
    while let Some(n) = stack.pop() {
        if !seen.insert(n) {
            continue;
        }
        let Some(item) = m.get(n) else { continue };
        if item.dict().is_some_and(|d| matches!(d.name(b"Type"), Some(b"Page" | b"Pages" | b"Catalog"))) {
            continue;
        }
        refs.clear();
        match item.dict() {
            Some(d) => {
                for (k, v) in &d.0 {
                    if !matches!(&k[..], b"P" | b"Parent") {
                        v.refs(&mut refs);
                    }
                }
            }
            None => item.refs(&mut refs),
        }
        stack.extend(refs.iter().copied());
    }
    seen
}

// ------------------------------------------------------------- TrueType

fn u16_at(d: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(o..o + 2)?.try_into().ok()?))
}

fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(o..o + 4)?.try_into().ok()?))
}

fn checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    for c in data.chunks(4) {
        let mut w = [0u8; 4];
        w[..c.len()].copy_from_slice(c);
        sum = sum.wrapping_add(u32::from_be_bytes(w));
    }
    sum
}

/// The components of composite glyph data.
fn components(g: &[u8], out: &mut Vec<u16>) -> Option<()> {
    if g.len() < 10 || (u16_at(g, 0)? as i16) >= 0 {
        return Some(());
    }
    let mut o = 10;
    for _ in 0..256 {
        let flags = u16_at(g, o)?;
        out.push(u16_at(g, o + 2)?);
        o += 4 + if flags & 1 != 0 { 4 } else { 2 };
        o += if flags & 0x08 != 0 {
            2
        } else if flags & 0x40 != 0 {
            4
        } else if flags & 0x80 != 0 {
            8
        } else {
            0
        };
        if flags & 0x20 == 0 {
            return Some(());
        }
    }
    None
}

/// `font` with the outlines of every glyph not in `keep` (nor a part of a
/// kept composite glyph, nor glyph 0) emptied: the same glyph ids and
/// tables, `loca` in the long format. Returns the program and the glyphs
/// kept; `None` for a program this does not handle (collections, CFF,
/// damaged tables).
pub(crate) fn subset_truetype(font: &[u8], keep: &BTreeSet<u16>) -> Option<(Vec<u8>, usize, usize)> {
    let version = u32_at(font, 0)?;
    if version != 0x0001_0000 && version != u32::from_be_bytes(*b"true") {
        return None;
    }
    let n = usize::from(u16_at(font, 4)?);
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(n);
    for i in 0..n {
        let r = 12 + i * 16;
        let tag: [u8; 4] = font.get(r..r + 4)?.try_into().ok()?;
        let off = u32_at(font, r + 8)? as usize;
        let len = u32_at(font, r + 12)? as usize;
        tables.push((tag, font.get(off..off.checked_add(len)?)?.to_vec()));
    }
    let get = |t: &[u8; 4]| tables.iter().position(|x| &x.0 == t);
    let (hi, mi, li, gi) = (get(b"head")?, get(b"maxp")?, get(b"loca")?, get(b"glyf")?);
    let long = u16_at(&tables[hi].1, 50)? != 0;
    let count = usize::from(u16_at(&tables[mi].1, 4)?);
    let loca = &tables[li].1;
    let glyf = &tables[gi].1;
    let offset = |g: usize| -> Option<usize> { if long { u32_at(loca, g * 4).map(|v| v as usize) } else { u16_at(loca, g * 2).map(|v| v as usize * 2) } };
    let range = |g: usize| -> Option<(usize, usize)> {
        let (a, b) = (offset(g)?, offset(g + 1)?);
        (a <= b && b <= glyf.len()).then_some((a, b))
    };
    // The glyphs kept: those asked for, glyph 0, and the parts of kept
    // composite glyphs.
    let mut kept: BTreeSet<u16> = BTreeSet::new();
    let mut todo: Vec<u16> = keep.iter().copied().filter(|&g| usize::from(g) < count).collect();
    todo.push(0);
    while let Some(g) = todo.pop() {
        if usize::from(g) < count && kept.insert(g) {
            let (a, b) = range(usize::from(g))?;
            let mut parts = Vec::new();
            components(&glyf[a..b], &mut parts)?;
            todo.extend(parts);
        }
    }
    let mut new_glyf = Vec::with_capacity(glyf.len() / 4);
    let mut new_loca = Vec::with_capacity((count + 1) * 4);
    for g in 0..count {
        new_loca.extend_from_slice(&(new_glyf.len() as u32).to_be_bytes());
        if kept.contains(&(g as u16)) {
            let (a, b) = range(g)?;
            new_glyf.extend_from_slice(&glyf[a..b]);
            while new_glyf.len() % 4 != 0 {
                new_glyf.push(0);
            }
        }
    }
    new_loca.extend_from_slice(&(new_glyf.len() as u32).to_be_bytes());
    tables[gi].1 = new_glyf;
    tables[li].1 = new_loca;
    let head = &mut tables[hi].1;
    head.get_mut(8..12)?.copy_from_slice(&[0; 4]);
    head.get_mut(50..52)?.copy_from_slice(&1u16.to_be_bytes());
    // Write: the directory in the same tag order, tables 4-byte aligned.
    let nt = tables.len();
    let mut out = Vec::with_capacity(font.len());
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&(nt as u16).to_be_bytes());
    let mut p = 1u16;
    let mut e = 0u16;
    while usize::from(p) * 2 <= nt {
        p *= 2;
        e += 1;
    }
    out.extend_from_slice(&(p * 16).to_be_bytes());
    out.extend_from_slice(&e.to_be_bytes());
    out.extend_from_slice(&((nt as u16) * 16 - p * 16).to_be_bytes());
    let mut offset = 12 + 16 * nt;
    let mut body = Vec::new();
    let mut head_at = 0;
    for (tag, data) in &tables {
        if tag == b"head" {
            head_at = offset;
        }
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum(data).to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        body.extend_from_slice(data);
        while body.len() % 4 != 0 {
            body.push(0);
        }
        offset = 12 + 16 * nt + body.len();
    }
    out.extend_from_slice(&body);
    let adjust = 0xB1B0_AFBAu32.wrapping_sub(checksum(&out));
    out.get_mut(head_at + 8..head_at + 12)?.copy_from_slice(&adjust.to_be_bytes());
    Some((out, kept.len(), count))
}

/// A subset tag of six capital letters from `glyphs`.
fn tag(glyphs: &BTreeSet<u16>, salt: u32) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ u64::from(salt);
    for g in glyphs {
        for b in g.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    (0..6).map(|i| (b'A' + ((h >> (i * 8)) % 26) as u8) as char).collect()
}

/// Subset what can be subset; the fonts subset and why others were not.
pub(super) fn subset_fonts(m: &mut Model, pdf: &Pdf) -> (Vec<FontSubset>, Vec<String>) {
    let mut cands = Vec::new();
    let mut skipped = Vec::new();
    for n in 0..m.objects.len() as u32 {
        match candidate(m, n) {
            Ok(Some(c)) => cands.push(c),
            Ok(None) => {}
            Err(why) => skipped.push(why),
        }
    }
    if cands.is_empty() {
        return (Vec::new(), skipped);
    }
    let usage = read_usage(m, pdf);
    let counts = m.ref_counts();
    let form = form_objects(m);
    // Who refers to what.
    let mut referrers: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
    let mut refs = Vec::new();
    for (k, item) in m.objects.iter().enumerate() {
        let Some(item) = item else { continue };
        refs.clear();
        item.refs(&mut refs);
        for &r in &refs {
            referrers.entry(r).or_default().push(k as u32);
        }
    }
    let (root, info) = (m.root, m.info);
    let referred_only_by = |o: u32, ok: &dyn Fn(u32) -> bool| {
        o != root && Some(o) != info && referrers.get(&o).is_some_and(|rs| rs.iter().all(|&x| ok(x)))
    };
    // A resource holder all of whose content was read: an owner's own
    // dictionary, or a resource dictionary only owners read refer to.
    let holder_known = |h: u32| {
        usage.holders.contains(&h)
            && !usage.tainted.contains(&h)
            && (!usage.resource_objs.contains(&h) || referred_only_by(h, &|x| usage.owners.contains(&x)))
    };
    let mut done = Vec::new();
    for c in cands {
        let label = String::from_utf8_lossy(&c.name).into_owned();
        let shared = [c.cid_font, c.descriptor, c.program].iter().chain(c.map.as_ref()).any(|o| counts.get(o).copied().unwrap_or(0) != 1);
        let why: Option<&str> = if form.contains(&c.font) {
            Some("used by the interactive form (text typed later needs every glyph)")
        } else if usage.unknown.contains(&c.font) {
            Some("its use cannot be told completely")
        } else if shared {
            Some("its program or descriptor is shared")
        } else {
            let entries = usage.entries.get(&c.font);
            let found = entries.map_or(0, FxHashSet::len);
            let containers_known = entries.is_some_and(|e| {
                e.iter().all(|(k, _)| match *k {
                    // A /Font dictionary of its own: referred to only by
                    // resource holders that are known.
                    DictKey::Obj(d) => referred_only_by(d, &|x| holder_known(x)),
                    DictKey::In(h) => holder_known(h),
                })
            });
            if found == 0 {
                Some("it is not shown by any content that was read")
            } else if found != counts.get(&c.font).copied().unwrap_or(0) || !containers_known {
                Some("it is referenced from somewhere other than content that was read")
            } else {
                None
            }
        };
        if let Some(w) = why {
            skipped.push(format!("{label}: {w}"));
            continue;
        }
        let cids = usage.cids.get(&c.font).cloned().unwrap_or_default();
        // CIDs to glyph ids.
        let gids: BTreeSet<u16> = match c.map {
            None => cids.iter().copied().collect(),
            Some(map) => {
                let Some(data) = m.decoded(pdf, map) else {
                    skipped.push(format!("{label}: its CIDToGIDMap does not decode"));
                    continue;
                };
                cids.iter().map(|&cid| u16_at(&data, usize::from(cid) * 2).unwrap_or(0)).collect()
            }
        };
        let Some(program) = m.decoded(pdf, c.program) else {
            skipped.push(format!("{label}: its program does not decode"));
            continue;
        };
        let Some((sub, kept, total)) = subset_truetype(&program, &gids) else {
            skipped.push(format!("{label}: a TrueType program this cannot subset"));
            continue;
        };
        if sub.len() >= program.len() {
            skipped.push(format!("{label}: subsetting would not make it smaller"));
            continue;
        }
        let base = String::from_utf8_lossy(&c.name).into_owned();
        let tagged = format!("{}+{base}", tag(&gids, c.font));
        let data = model::deflate_level(&sub, 9);
        if let Some(Item::Stream(s)) = m.get_mut(c.program) {
            s.data = data;
            s.dict.set(b"Filter", Obj::name("FlateDecode"));
            s.dict.remove(b"DecodeParms");
            s.dict.remove(b"DL");
            s.dict.set(b"Length1", Obj::Int(sub.len() as i64));
        }
        let rename = |d: Option<&mut Dict>, key: &[u8]| {
            if let Some(d) = d {
                if let Some(Obj::Name(old)) = d.get(key) {
                    let new = format!("{}+{}", &tagged[..6], String::from_utf8_lossy(old));
                    d.set(key, Obj::Name(new.into_bytes()));
                }
            }
        };
        rename(m.dict_mut(c.font), b"BaseFont");
        rename(m.dict_mut(c.cid_font), b"BaseFont");
        rename(m.dict_mut(c.descriptor), b"FontName");
        done.push(FontSubset { name: tagged, glyphs_kept: kept, glyphs_total: total, old_bytes: program.len() as u64, new_bytes: sub.len() as u64 });
    }
    (done, skipped)
}
