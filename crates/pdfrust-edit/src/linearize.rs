//! Linearized files ("Fast Web View", ISO 32000-1 Annex F): the first page
//! can be shown before the rest of the file has arrived.
//!
//! Layout, in file order: the header; the linearization parameter
//! dictionary; the first-page cross-reference table and trailer (its
//! `/Prev` is the main table; the `startxref` at the very end points here);
//! the catalog and the objects only the opening of the document needs
//! (`/ViewerPreferences`, `/OpenAction`, `/AcroForm`, `/Threads`, the
//! outline when `/PageMode /UseOutlines`), and the encryption dictionary;
//! the primary hint stream (page offset and shared object hint tables); the
//! first page (its page object first, then its content streams, then
//! everything else it uses); every other page with the objects only it
//! uses; the objects several pages share; everything else; the main
//! cross-reference table (objects 1 to m-1), its trailer.
//!
//! Objects are numbered in file order within each cross-reference section
//! (the first-page section holds the higher numbers), so that each page's
//! objects are consecutive and start at its page object, as the hint
//! tables require. Every shared object is a group of its own; the objects
//! of the first page are the first groups of the shared object table (as
//! Acrobat and qpdf write them), and the first page's entry in the page
//! offset table lists no shared objects. Fractional positions are not
//! given (0 bits), and no MD5 signatures. Content stream offsets and
//! lengths are those of the page's content streams.
//!
//! No object streams (classic tables only). [`check`] reads a file back and
//! compares the linearization dictionary, both cross-reference sections and
//! every hint table entry with the actual bytes and with what each page
//! references; [`write`] runs it on its own output and fails rather than
//! returning a file that claims linearization and is inconsistent.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;

use hayro_syntax::Pdf;
use hayro_syntax::object::{Dict as HDict, FromBytes, MaybeRef, Object, ObjectIdentifier, Stream as HStream};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::encrypt::Encryptor;
use crate::optimize::model::{self, Item, Model, Obj};
use crate::source::Doc;
use crate::{Options, Outcome, Output, ProcessError, Progress};

/// What [`check`] found in a linearized file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Linearization {
    pub pages: usize,
    pub file_length: u64,
    /// Offset of the end of the first page (`/E`).
    pub first_page_end: u64,
    /// The first page's page object.
    pub first_page_object: u32,
    pub hint_offset: u64,
    pub hint_length: u64,
    pub shared_objects: usize,
}

/// `doc` written linearized into `out` (every page, the whole catalog;
/// encrypted as `output` says, optimized too if it says so).
pub fn linearize(doc: Doc, out: &Path, opts: &Options, output: &Output, progress: &Progress) -> Result<Outcome, ProcessError> {
    let output = Output { linearize: true, ..output.clone() };
    crate::rewrite_doc_with(doc, out, opts, &output, progress, None)
}

/// Whether `data` (opened with `password`, if it is encrypted) is a
/// correctly linearized file; what is wrong with it otherwise.
pub fn check(data: &[u8], password: &str) -> Result<Linearization, Vec<String>> {
    Checker::new(data, password).map_err(|e| vec![e])?.run()
}

// ------------------------------------------------------------- writing

/// Objects that only open the document (part 4 of Annex F).
const OPEN_KEYS: [&[u8]; 4] = [b"ViewerPreferences", b"OpenAction", b"AcroForm", b"Threads"];

/// What each page uses: page `i`'s objects (reached from its page object,
/// not through /Parent, not into other pages or the page tree).
fn uses(m: &Model, start: &[u32], stop: &FxHashSet<u32>) -> Vec<u32> {
    let mut seen = FxHashSet::default();
    let mut order = Vec::new();
    let mut stack: Vec<u32> = start.iter().rev().copied().collect();
    let mut refs = Vec::new();
    while let Some(n) = stack.pop() {
        if !seen.insert(n) {
            continue;
        }
        order.push(n);
        let Some(item) = m.get(n) else { continue };
        refs.clear();
        match item.dict() {
            Some(d) => {
                for (k, v) in &d.0 {
                    if k != b"Parent" {
                        v.refs(&mut refs);
                    }
                }
            }
            None => item.refs(&mut refs),
        }
        for r in refs.iter().rev() {
            if !seen.contains(r) && !stop.contains(r) && m.get(*r).is_some() {
                stack.push(*r);
            }
        }
    }
    order
}

fn contents_of(m: &Model, page: u32) -> Vec<u32> {
    match m.dict(page).and_then(|d| d.get(b"Contents")) {
        Some(Obj::Ref(c)) => match m.get(*c) {
            Some(Item::Obj(Obj::Array(a))) => a.iter().filter_map(Obj::as_ref).collect(),
            Some(_) => vec![*c],
            None => Vec::new(),
        },
        Some(Obj::Array(a)) => a.iter().filter_map(Obj::as_ref).collect(),
        _ => Vec::new(),
    }
}

/// A page's own objects in their order: the page, its contents, the rest.
fn page_section(m: &Model, page: u32, objs: &[u32]) -> Vec<u32> {
    let set: FxHashSet<u32> = objs.iter().copied().collect();
    let mut out = vec![page];
    for c in contents_of(m, page) {
        if set.contains(&c) && !out.contains(&c) {
            out.push(c);
        }
    }
    for &o in objs {
        if !out.contains(&o) {
            out.push(o);
        }
    }
    out
}

struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self { out: Vec::new(), acc: 0, n: 0 }
    }

    fn put(&mut self, v: u64, bits: u32) {
        for i in (0..bits).rev() {
            self.acc = (self.acc << 1) | ((v >> i) & 1);
            self.n += 1;
            if self.n == 8 {
                self.out.push(self.acc as u8);
                self.acc = 0;
                self.n = 0;
            }
        }
    }

    /// To the next byte boundary.
    fn align(&mut self) {
        if self.n > 0 {
            let pad = 8 - self.n;
            self.put(0, pad);
        }
    }
}

fn bits_for(v: u64) -> u32 {
    64 - v.leading_zeros()
}

/// Sizes and places the hint tables describe.
struct Plan {
    /// Per page: object count, length, shared group indices, content
    /// offset and length.
    pages: Vec<(u64, u64, Vec<u64>, u64, u64)>,
    first_page_offset: u64,
    first_shared_obj: u64,
    first_shared_offset: u64,
    first_page_groups: u64,
    /// Length of every group (each one object).
    groups: Vec<u64>,
}

fn hint_data(p: &Plan) -> (Vec<u8>, usize) {
    let mut w = BitWriter::new();
    let min_obj = p.pages.iter().map(|x| x.0).min().unwrap_or(0);
    let max_obj = p.pages.iter().map(|x| x.0).max().unwrap_or(0);
    let min_len = p.pages.iter().map(|x| x.1).min().unwrap_or(0);
    let max_len = p.pages.iter().map(|x| x.1).max().unwrap_or(0);
    let min_co = p.pages.iter().map(|x| x.3).min().unwrap_or(0);
    let max_co = p.pages.iter().map(|x| x.3).max().unwrap_or(0);
    let min_cl = p.pages.iter().map(|x| x.4).min().unwrap_or(0);
    let max_cl = p.pages.iter().map(|x| x.4).max().unwrap_or(0);
    let max_shared = p.pages.iter().map(|x| x.2.len() as u64).max().unwrap_or(0);
    let max_id = p.pages.iter().flat_map(|x| x.2.iter().copied()).max().unwrap_or(0);
    let (b_obj, b_len, b_co, b_cl, b_ns, b_id) = (
        bits_for(max_obj - min_obj),
        bits_for(max_len - min_len),
        bits_for(max_co - min_co),
        bits_for(max_cl - min_cl),
        bits_for(max_shared),
        bits_for(max_id),
    );
    w.put(min_obj, 32);
    w.put(p.first_page_offset, 32);
    w.put(u64::from(b_obj), 16);
    w.put(min_len, 32);
    w.put(u64::from(b_len), 16);
    w.put(min_co, 32);
    w.put(u64::from(b_co), 16);
    w.put(min_cl, 32);
    w.put(u64::from(b_cl), 16);
    w.put(u64::from(b_ns), 16);
    w.put(u64::from(b_id), 16);
    w.put(0, 16); // numerator bits
    w.put(1, 16); // denominator
    for x in &p.pages {
        w.put(x.0 - min_obj, b_obj);
    }
    w.align();
    for x in &p.pages {
        w.put(x.1 - min_len, b_len);
    }
    w.align();
    for x in &p.pages {
        w.put(x.2.len() as u64, b_ns);
    }
    w.align();
    for x in &p.pages {
        for &id in &x.2 {
            w.put(id, b_id);
        }
    }
    w.align();
    // Numerators: 0 bits each.
    for x in &p.pages {
        w.put(x.3 - min_co, b_co);
    }
    w.align();
    for x in &p.pages {
        w.put(x.4 - min_cl, b_cl);
    }
    w.align();
    let shared_at = w.out.len();
    let min_g = p.groups.iter().copied().min().unwrap_or(0);
    let max_g = p.groups.iter().copied().max().unwrap_or(0);
    let b_g = bits_for(max_g - min_g);
    w.put(p.first_shared_obj, 32);
    w.put(p.first_shared_offset, 32);
    w.put(p.first_page_groups, 32);
    w.put(p.groups.len() as u64, 32);
    w.put(0, 16); // bits for objects per group: always one
    w.put(min_g, 32);
    w.put(u64::from(b_g), 16);
    for g in &p.groups {
        w.put(g - min_g, b_g);
    }
    w.align();
    for _ in &p.groups {
        w.put(0, 1); // no MD5 signature
    }
    w.align();
    // Objects per group minus one: 0 bits each.
    (w.out, shared_at)
}

/// Width the linearization dictionary and the first-page trailer are padded
/// to (so that their numbers do not move what follows).
const LIN_DICT: usize = 160;
const TRAILER_PAD: usize = 64;

/// The model as a linearized file, checked by [`check`].
pub(crate) fn write(m: &Model, enc: Option<Arc<Encryptor>>) -> Result<Vec<u8>, String> {
    let pages = m.pages();
    if pages.is_empty() {
        return Err("the document has no pages".into());
    }
    let reach = m.reachable();
    let page_set: FxHashSet<u32> = pages.iter().copied().collect();
    let mut stop: FxHashSet<u32> = page_set.clone();
    stop.insert(m.root);
    // Page tree nodes.
    for n in &reach {
        if m.dict(*n).is_some_and(|d| d.name(b"Type") == Some(b"Pages")) {
            stop.insert(*n);
        }
    }
    let mut users: FxHashMap<u32, Vec<usize>> = FxHashMap::default();
    let mut used: Vec<Vec<u32>> = Vec::with_capacity(pages.len());
    for (i, &p) in pages.iter().enumerate() {
        let mut s = stop.clone();
        s.remove(&p);
        let u = uses(m, &[p], &s);
        for &o in &u {
            users.entry(o).or_default().push(i);
        }
        used.push(u);
    }
    // Part 4: the catalog, and what only opening the document needs.
    let cat = m.catalog().ok_or("no catalog")?;
    let mut open_roots: Vec<u32> = Vec::new();
    for k in OPEN_KEYS {
        if let Some(v) = cat.get(k) {
            v.refs(&mut open_roots);
        }
    }
    if cat.name(b"PageMode") == Some(b"UseOutlines") {
        if let Some(v) = cat.get(b"Outlines") {
            v.refs(&mut open_roots);
        }
    }
    let mut part4 = vec![m.root];
    for o in uses(m, &open_roots, &stop) {
        if !users.contains_key(&o) && !part4.contains(&o) {
            part4.push(o);
        }
    }
    let part4_set: FxHashSet<u32> = part4.iter().copied().collect();
    let part6 = page_section(m, pages[0], &used[0]);
    let part6_set: FxHashSet<u32> = part6.iter().copied().collect();
    let mut part7: Vec<Vec<u32>> = Vec::new();
    let mut part8: Vec<u32> = Vec::new();
    let mut part8_set: FxHashSet<u32> = FxHashSet::default();
    for (i, &p) in pages.iter().enumerate().skip(1) {
        let own: Vec<u32> = used[i]
            .iter()
            .copied()
            .filter(|o| !part6_set.contains(o) && !part4_set.contains(o) && users.get(o).is_some_and(|u| u.len() == 1))
            .collect();
        part7.push(page_section(m, p, &own));
        for &o in &used[i] {
            if !part6_set.contains(&o) && !part4_set.contains(&o) && users.get(&o).is_some_and(|u| u.len() > 1) && part8_set.insert(o) {
                part8.push(o);
            }
        }
    }
    let mut placed: FxHashSet<u32> = part4_set.iter().chain(&part6_set).chain(&part8_set).copied().collect();
    placed.extend(part7.iter().flatten().copied());
    let mut part9: Vec<u32> = reach.iter().copied().filter(|n| !placed.contains(n) && m.get(*n).is_some()).collect();
    part9.sort_unstable();

    // Numbers: the main section (parts 7, 8, 9) from 1, then the first-page
    // section: linearization dictionary, part 4, hint stream, part 6.
    let main: Vec<u32> = part7.iter().flatten().chain(&part8).chain(&part9).copied().collect();
    let first_count = 1 + part4.len() + 1 + part6.len() + usize::from(enc.is_some());
    let msize = main.len() as u32 + 1;
    let total = msize + first_count as u32;
    let mut num: FxHashMap<u32, u32> = FxHashMap::default();
    for (i, &o) in main.iter().enumerate() {
        num.insert(o, i as u32 + 1);
    }
    let lin_num = msize;
    let mut next = msize + 1;
    for &o in &part4 {
        num.insert(o, next);
        next += 1;
    }
    let enc_num = enc.as_ref().map(|_| {
        next += 1;
        next - 1
    });
    let hint_num = next;
    next += 1;
    for &o in &part6 {
        num.insert(o, next);
        next += 1;
    }
    debug_assert_eq!(next, total);
    let bytes_of = |o: u32| -> Vec<u8> {
        let mut it = m.get(o).cloned().unwrap_or(Item::Obj(Obj::Null));
        it.map_refs(&mut |r| num.get(&r).map_or(Obj::Null, |&x| Obj::Ref(x)));
        model::object_bytes(num[&o], &it, enc.as_deref(), false)
    };
    let b4: Vec<Vec<u8>> = part4.iter().map(|&o| bytes_of(o)).collect();
    let b6: Vec<Vec<u8>> = part6.iter().map(|&o| bytes_of(o)).collect();
    let b7: Vec<Vec<Vec<u8>>> = part7.iter().map(|sec| sec.iter().map(|&o| bytes_of(o)).collect()).collect();
    let b8: Vec<Vec<u8>> = part8.iter().map(|&o| bytes_of(o)).collect();
    let b9: Vec<Vec<u8>> = part9.iter().map(|&o| bytes_of(o)).collect();
    let enc_bytes = enc.as_ref().map(|e| {
        let mut b = Vec::new();
        let _ = write!(b, "{} 0 obj\n", enc_num.unwrap());
        b.extend_from_slice(e.dict());
        b.extend_from_slice(b"\nendobj\n");
        b
    });
    let id = match &enc {
        Some(e) => e.id(),
        None => {
            let i = model::random_id();
            format!("[<{i}> <{i}>]")
        }
    };
    let version = m.version.max(4).max(enc.as_ref().map_or(0, |e| e.min_version()));
    let mut header = format!("%PDF-{}\n", model::version_header(version)).into_bytes();
    header.extend_from_slice(b"%\xE2\xE3\xCF\xD3\n");
    let xref1_len = format!("xref\n{lin_num} {first_count}\n").len() + 20 * first_count;
    let trailer1_len = "trailer\n".len() + TRAILER_PAD + 120 + id.len() + "\nstartxref\n0\n%%EOF\n".len();
    let lin_at = header.len();
    let xref1_at = lin_at + LIN_DICT;
    let part4_at = xref1_at + xref1_len + trailer1_len;
    let len4: usize = b4.iter().map(Vec::len).sum::<usize>() + enc_bytes.as_ref().map_or(0, Vec::len);
    let hint_at = part4_at + len4;

    let mut slot = 64usize;
    for _ in 0..8 {
        // Offsets with a hint slot of `slot` bytes.
        let p6_at = hint_at + slot;
        let mut offsets: FxHashMap<u32, u64> = FxHashMap::default();
        let mut pos = p6_at;
        for (o, b) in part6.iter().zip(&b6) {
            offsets.insert(*o, pos as u64);
            pos += b.len();
        }
        let e_end = pos;
        let mut page_spans = vec![(p6_at, e_end)];
        for (sec, bs) in part7.iter().zip(&b7) {
            let start = pos;
            for (o, b) in sec.iter().zip(bs) {
                offsets.insert(*o, pos as u64);
                pos += b.len();
            }
            page_spans.push((start, pos));
        }
        let p8_at = pos;
        for (o, b) in part8.iter().zip(&b8) {
            offsets.insert(*o, pos as u64);
            pos += b.len();
        }
        let mut lens: FxHashMap<u32, u64> = FxHashMap::default();
        for (o, b) in part6.iter().zip(&b6).chain(part8.iter().zip(&b8)) {
            lens.insert(*o, b.len() as u64);
        }
        for (o, b) in part9.iter().zip(&b9) {
            offsets.insert(*o, pos as u64);
            pos += b.len();
        }
        let main_xref_at = pos;
        // Hint tables.
        let group_index: FxHashMap<u32, u64> =
            part6.iter().chain(&part8).enumerate().map(|(i, o)| (*o, i as u64)).collect();
        let mut plan_pages = Vec::new();
        for (i, &p) in pages.iter().enumerate() {
            let (start, end) = page_spans[i];
            let section: &[u32] = if i == 0 { &part6 } else { &part7[i - 1] };
            let shared: Vec<u64> = if i == 0 {
                Vec::new()
            } else {
                let own: FxHashSet<u32> = section.iter().copied().collect();
                used[i].iter().filter(|o| !own.contains(o)).filter_map(|o| group_index.get(o).copied()).collect()
            };
            let cs: Vec<u32> = contents_of(m, p).into_iter().filter(|c| section.contains(c)).collect();
            let (co, cl) = match (cs.first(), cs.last()) {
                (Some(f), Some(l)) => {
                    let fo = offsets[f];
                    let lo = offsets[l];
                    let llen = if i == 0 { b6[part6.iter().position(|x| x == l).unwrap()].len() } else {
                        b7[i - 1][part7[i - 1].iter().position(|x| x == l).unwrap()].len()
                    } as u64;
                    (fo - start as u64, lo + llen - fo)
                }
                _ => (0, 0),
            };
            plan_pages.push((section.len() as u64, (end - start) as u64, shared, co, cl));
        }
        let plan = Plan {
            pages: plan_pages,
            first_page_offset: p6_at as u64,
            first_shared_obj: part8.first().map_or(0, |o| u64::from(num[o])),
            first_shared_offset: if part8.is_empty() { 0 } else { p8_at as u64 },
            first_page_groups: part6.len() as u64,
            groups: part6.iter().chain(&part8).map(|o| lens[o]).collect(),
        };
        let (data, shared_at) = hint_data(&plan);
        let mut hd = model::Dict::default();
        hd.set(b"S", Obj::Int(shared_at as i64));
        let hint_item = Item::Stream(model::Stream { dict: hd, data });
        let hint_bytes = model::object_bytes(hint_num, &hint_item, enc.as_deref(), false);
        if hint_bytes.len() > slot {
            slot = hint_bytes.len() + 16;
            continue;
        }
        // Everything is known: write it.
        let mut out = Vec::with_capacity(main_xref_at + 64 + 20 * msize as usize);
        out.extend_from_slice(&header);
        let t = main_xref_at + format!("xref\n0 {msize}\n").len() - 1;
        let lin_body = format!("{lin_num} 0 obj\n<< /Linearized 1 /L {{L}} /H [{hint_at} {slot}] /O {} /E {e_end} /N {} /T {t} >>", num[&pages[0]], pages.len());
        // The file length goes in last; reserved at its widest.
        let lin_tail = "\nendobj\n";
        let mut first_xref_rows = Vec::new();
        let mut row = |off: usize| {
            let _ = write!(first_xref_rows, "{off:010} 00000 n\r\n");
        };
        row(lin_at);
        let mut pos4 = part4_at;
        let mut offs4 = Vec::new();
        for b in &b4 {
            offs4.push(pos4);
            pos4 += b.len();
        }
        for &o in &offs4 {
            row(o);
        }
        if let Some(eb) = &enc_bytes {
            row(pos4);
            pos4 += eb.len();
        }
        let _ = pos4;
        row(hint_at);
        for o in &part6 {
            row(offsets[o] as usize);
        }
        let mut trailer = format!("trailer\n<< /Size {total} /Root {} 0 R", num[&m.root]);
        if let Some(i) = m.info.and_then(|i| num.get(&i)) {
            let _ = write!(trailer, " /Info {i} 0 R");
        }
        if let Some(e) = enc_num {
            let _ = write!(trailer, " /Encrypt {e} 0 R");
        }
        let _ = write!(trailer, " /ID {id} /Prev {main_xref_at} >>");
        let trailer_room = trailer1_len - "\nstartxref\n0\n%%EOF\n".len();
        if trailer.len() > trailer_room {
            return Err("the first-page trailer does not fit".into());
        }
        let total_len_guess = {
            // Everything after the linearization dictionary has a fixed size.
            let main_xref_len = format!("xref\n0 {msize}\n").len() + 20 * msize as usize;
            let tail = format!("trailer\n<< /Size {msize} >>\nstartxref\n{xref1_at}\n%%EOF\n");
            main_xref_at + main_xref_len + tail.len()
        };
        let lin = lin_body.replace("{L}", &total_len_guess.to_string());
        if lin.len() + lin_tail.len() > LIN_DICT {
            return Err("the linearization dictionary does not fit".into());
        }
        out.extend_from_slice(lin.as_bytes());
        out.extend(std::iter::repeat_n(b' ', LIN_DICT - lin.len() - lin_tail.len()));
        out.extend_from_slice(lin_tail.as_bytes());
        debug_assert_eq!(out.len(), xref1_at);
        let _ = write!(out, "xref\n{lin_num} {first_count}\n");
        out.extend_from_slice(&first_xref_rows);
        out.extend_from_slice(trailer.as_bytes());
        out.extend(std::iter::repeat_n(b' ', trailer_room - trailer.len()));
        out.extend_from_slice(b"\nstartxref\n0\n%%EOF\n");
        debug_assert_eq!(out.len(), part4_at);
        for b in &b4 {
            out.extend_from_slice(b);
        }
        if let Some(eb) = &enc_bytes {
            out.extend_from_slice(eb);
        }
        out.extend_from_slice(&hint_bytes);
        out.extend(std::iter::repeat_n(b'\n', slot - hint_bytes.len()));
        for b in &b6 {
            out.extend_from_slice(b);
        }
        for sec in &b7 {
            for b in sec {
                out.extend_from_slice(b);
            }
        }
        for b in b8.iter().chain(&b9) {
            out.extend_from_slice(b);
        }
        if out.len() != main_xref_at {
            return Err("the layout did not come out as planned".into());
        }
        let _ = write!(out, "xref\n0 {msize}\n0000000000 65535 f\r\n");
        for o in &main {
            let _ = write!(out, "{:010} 00000 n\r\n", offsets[o]);
        }
        let _ = write!(out, "trailer\n<< /Size {msize} >>\nstartxref\n{xref1_at}\n%%EOF\n");
        if out.len() != total_len_guess {
            return Err("the file length came out other than planned".into());
        }
        return Ok(out);
    }
    Err("the hint stream did not settle".into())
}

/// [`write`] and [`check`] its result: a file that claims linearization
/// and is not right is never returned. An encrypted one is opened with
/// the password the encryptor knows opens it.
pub(crate) fn write_checked(m: &Model, enc: Option<Arc<Encryptor>>) -> Result<Vec<u8>, String> {
    let password = match &enc {
        None => String::new(),
        Some(e) => e
            .open_password()
            .ok_or("an encrypted linearized file can only be checked with a password readers take as UTF-8 (AES-256, or an ASCII password)")?
            .to_owned(),
    };
    let out = write(m, enc)?;
    check(&out, &password).map_err(|e| format!("the linearized file does not check: {}", e.join("; ")))?;
    Ok(out)
}

// ------------------------------------------------------------ checking

struct BitReader<'a> {
    data: &'a [u8],
    bit: usize,
}

impl BitReader<'_> {
    fn get(&mut self, bits: u32) -> Option<u64> {
        let mut v = 0u64;
        for _ in 0..bits {
            let byte = *self.data.get(self.bit / 8)?;
            v = (v << 1) | u64::from((byte >> (7 - self.bit % 8)) & 1);
            self.bit += 1;
        }
        Some(v)
    }

    fn align(&mut self) {
        self.bit = self.bit.div_ceil(8) * 8;
    }
}

struct Checker<'a> {
    data: &'a [u8],
    pdf: Pdf,
}

fn skip_ws(d: &[u8], mut i: usize) -> usize {
    while i < d.len() && matches!(d[i], b' ' | b'\n' | b'\r' | b'\t' | b'\x0C' | 0) {
        i += 1;
    }
    i
}

fn number_at(d: &[u8], i: usize) -> Option<(u64, usize)> {
    let mut j = i;
    while j < d.len() && d[j].is_ascii_digit() {
        j += 1;
    }
    (j > i).then(|| (std::str::from_utf8(&d[i..j]).ok()?.parse().ok()).map(|v| (v, j)))?
}

/// A classic cross-reference section at `at`: (first number, offsets of
/// objects in use), and the trailer dictionary's offset.
fn read_xref(d: &[u8], at: usize) -> Option<(FxHashMap<u32, u64>, usize)> {
    if !d.get(at..)?.starts_with(b"xref") {
        return None;
    }
    let mut i = skip_ws(d, at + 4);
    let mut map = FxHashMap::default();
    loop {
        if d.get(i..)?.starts_with(b"trailer") {
            return Some((map, skip_ws(d, i + 7)));
        }
        let (first, j) = number_at(d, i)?;
        let (count, j) = number_at(d, skip_ws(d, j))?;
        i = skip_ws(d, j);
        for k in 0..count {
            let row = d.get(i..i + 20)?;
            let off: u64 = std::str::from_utf8(&row[..10]).ok()?.parse().ok()?;
            if row[17] == b'n' {
                map.insert((first + k) as u32, off);
            }
            i += 20;
        }
        i = skip_ws(d, i);
    }
}

impl<'a> Checker<'a> {
    fn new(data: &'a [u8], password: &str) -> Result<Self, String> {
        let pdf = Pdf::new_with_password(Arc::new(data.to_vec()), password).map_err(|_| "the file does not open".to_owned())?;
        Ok(Self { data, pdf })
    }

    fn run(&self) -> Result<Linearization, Vec<String>> {
        let mut errors = Vec::new();
        let d = self.data;
        macro_rules! fail {
            ($($t:tt)*) => {{ errors.push(format!($($t)*)); }};
        }
        // The linearization dictionary: the first object.
        let first = d.iter().position(|&c| c == b'\n').map(|i| i + 1).unwrap_or(0);
        let mut i = first;
        while d.get(i) == Some(&b'%') {
            i = d[i..].iter().position(|&c| c == b'\n').map_or(d.len(), |p| i + p + 1);
        }
        let obj_at = i;
        let Some(dict_at) = d[i..d.len().min(i + 1024)].windows(2).position(|w| w == b"<<").map(|p| i + p) else {
            return Err(vec!["no linearization dictionary".into()]);
        };
        if obj_at > 1024 {
            fail!("the linearization dictionary is not in the first 1024 bytes");
        }
        let Some(lin) = HDict::from_bytes(&d[dict_at..]) else { return Err(vec!["unreadable linearization dictionary".into()]) };
        let int = |k: &[u8]| -> Option<u64> {
            match lin.get::<Object<'_>>(k) {
                Some(Object::Number(n)) => Some(n.as_i64().max(0) as u64),
                _ => None,
            }
        };
        if !lin.contains_key(b"Linearized") {
            return Err(vec!["the first object is not a linearization dictionary".into()]);
        }
        let (Some(l), Some(o), Some(e), Some(n), Some(t)) = (int(b"L"), int(b"O"), int(b"E"), int(b"N"), int(b"T")) else {
            return Err(vec!["an entry of the linearization dictionary is missing".into()]);
        };
        let h: Vec<u64> = lin
            .get::<hayro_syntax::object::Array<'_>>(b"H")
            .map(|a| a.iter::<Object<'_>>().filter_map(|x| x.into_number()).map(|x| x.as_i64().max(0) as u64).collect())
            .unwrap_or_default();
        if h.len() != 2 && h.len() != 4 {
            return Err(vec!["/H is not two or four numbers".into()]);
        }
        if l != d.len() as u64 {
            fail!("/L is {l}, the file has {} bytes", d.len());
        }
        // Cross-reference sections: the one startxref names (first page),
        // then its /Prev (main).
        let Some(sx) = d.windows(9).rposition(|w| w == b"startxref") else { return Err(vec!["no startxref".into()]) };
        let Some((x1, _)) = number_at(d, skip_ws(d, sx + 9)) else { return Err(vec!["unreadable startxref".into()]) };
        let Some((first_map, t1)) = read_xref(d, x1 as usize) else { return Err(vec!["the first-page cross-reference table cannot be read".into()]) };
        if x1 as usize >= d.len() / 2 + 2048 && d.len() > 8192 {
            fail!("the cross-reference table startxref names is not at the start of the file");
        }
        let Some(tr1) = HDict::from_bytes(&d[t1..]) else { return Err(vec!["unreadable first-page trailer".into()]) };
        let prev = match tr1.get::<Object<'_>>(b"Prev") {
            Some(Object::Number(p)) => p.as_i64() as usize,
            _ => return Err(vec!["the first-page trailer has no /Prev".into()]),
        };
        let Some((main_map, _)) = read_xref(d, prev) else { return Err(vec!["the main cross-reference table cannot be read".into()]) };
        let first_row = {
            let j = skip_ws(d, prev + 4);
            let (_, j) = number_at(d, j).unwrap_or((0, j));
            let (_, j) = number_at(d, skip_ws(d, j)).unwrap_or((0, j));
            skip_ws(d, j)
        };
        if t as usize + 1 != first_row || !matches!(d.get(t as usize), Some(b' ' | b'\n' | b'\r')) {
            fail!("/T is {t}, the main table's first entry is at {first_row}");
        }
        if !d[first_row..].starts_with(b"0000000000 65535 f") {
            fail!("the main table does not start with object 0");
        }
        let mut offsets: FxHashMap<u32, u64> = main_map.clone();
        for (k, v) in &first_map {
            offsets.insert(*k, *v);
        }
        for (num, off) in &offsets {
            let tag = format!("{num} 0 obj");
            if !d[*off as usize..].starts_with(tag.as_bytes()) {
                fail!("object {num} is not at {off}");
            }
        }
        // Lengths: from each object to the next thing in the file.
        let mut starts: Vec<u64> = offsets.values().copied().collect();
        starts.push(x1);
        starts.push(prev as u64);
        starts.sort_unstable();
        let length = |num: u32| -> Option<u64> {
            let off = *offsets.get(&num)?;
            let k = starts.partition_point(|&s| s <= off);
            starts.get(k).map(|&nx| nx - off)
        };
        // Pages.
        let pages: Vec<u32> = self.pdf.pages().iter().filter_map(|p| p.raw().obj_id().map(|id| id.obj_number)).collect();
        if pages.len() as u64 != n {
            fail!("/N is {n}, the document has {} pages", pages.len());
        }
        if pages.first().map(|&p| u64::from(p)) != Some(o) {
            fail!("/O is {o}, the first page is object {:?}", pages.first());
        }
        // The hint stream.
        let hint_num = first_map.iter().find(|(_, &off)| off == h[0]).map(|(k, _)| *k);
        let Some(hint_num) = hint_num else { return Err(vec![format!("no object at the hint stream offset {}", h[0])]) };
        let hs = self.pdf.xref().get::<HStream<'_>>(ObjectIdentifier::new(hint_num, 0));
        let Some(hs) = hs else { return Err(vec!["the hint stream cannot be read".into()]) };
        if length(hint_num) != Some(h[1]) {
            fail!("/H gives the hint stream {} bytes, it has {:?}", h[1], length(hint_num));
        }
        let shared_at = match hs.dict().get::<Object<'_>>(b"S") {
            Some(Object::Number(s)) => s.as_i64() as usize,
            _ => return Err(vec!["the hint stream has no /S".into()]),
        };
        let Ok(hint) = hs.decoded() else { return Err(vec!["the hint stream does not decode".into()]) };
        let mut r = BitReader { data: &hint, bit: 0 };
        let g = |r: &mut BitReader<'_>, b: u32| r.get(b).unwrap_or(0);
        let min_obj = g(&mut r, 32);
        let first_page_offset = g(&mut r, 32);
        let b_obj = g(&mut r, 16) as u32;
        let min_len = g(&mut r, 32);
        let b_len = g(&mut r, 16) as u32;
        let min_co = g(&mut r, 32);
        let b_co = g(&mut r, 16) as u32;
        let min_cl = g(&mut r, 32);
        let b_cl = g(&mut r, 16) as u32;
        let b_ns = g(&mut r, 16) as u32;
        let b_id = g(&mut r, 16) as u32;
        let b_num = g(&mut r, 16) as u32;
        let _denominator = g(&mut r, 16);
        let np = pages.len();
        let read_vec = |r: &mut BitReader<'_>, bits: u32, base: u64| -> Vec<u64> {
            let v = (0..np).map(|_| r.get(bits).unwrap_or(0) + base).collect();
            r.align();
            v
        };
        let nobj = read_vec(&mut r, b_obj, min_obj);
        let plen = read_vec(&mut r, b_len, min_len);
        let nshared = read_vec(&mut r, b_ns, 0);
        let ids: Vec<Vec<u64>> = nshared.iter().map(|&k| (0..k).map(|_| r.get(b_id).unwrap_or(0)).collect()).collect();
        r.align();
        for &k in &nshared {
            for _ in 0..k {
                r.get(b_num);
            }
        }
        r.align();
        let coff = read_vec(&mut r, b_co, min_co);
        let clen = read_vec(&mut r, b_cl, min_cl);
        if r.bit / 8 > shared_at {
            fail!("the page offset table runs into the shared object table");
        }
        let mut s = BitReader { data: &hint, bit: shared_at * 8 };
        let first_shared_obj = g(&mut s, 32);
        let first_shared_offset = g(&mut s, 32);
        let n_first = g(&mut s, 32);
        let n_total = g(&mut s, 32);
        let b_gobj = g(&mut s, 16) as u32;
        let min_g = g(&mut s, 32);
        let b_g = g(&mut s, 16) as u32;
        let glen: Vec<u64> = (0..n_total).map(|_| s.get(b_g).unwrap_or(0) + min_g).collect();
        s.align();
        let sig: Vec<u64> = (0..n_total).map(|_| s.get(1).unwrap_or(0)).collect();
        s.align();
        if sig.iter().any(|&x| x != 0) {
            fail!("MD5 signatures in the shared object table (not written by this crate)");
        }
        let gobj: Vec<u64> = (0..n_total).map(|_| s.get(b_gobj).unwrap_or(0) + 1).collect();

        // The groups: objects first_page.. then first_shared_obj..
        let mut group_objs: Vec<Vec<u32>> = Vec::new();
        let mut cursor = o as u32;
        for k in 0..n_total as usize {
            if k as u64 == n_first {
                cursor = first_shared_obj as u32;
                if offsets.get(&cursor).copied() != Some(first_shared_offset) {
                    fail!("the first shared object {cursor} is not at {first_shared_offset}");
                }
            }
            let objs: Vec<u32> = (0..gobj[k] as u32).map(|j| cursor + j).collect();
            let len: Option<u64> = objs.iter().map(|&x| length(x)).sum();
            if len != Some(glen[k]) {
                fail!("shared object group {k}: length {} in the hint table, {:?} in the file", glen[k], len);
            }
            cursor += gobj[k] as u32;
            group_objs.push(objs);
        }
        if offsets.get(&(o as u32)).copied() != Some(first_page_offset) {
            fail!("the hint table puts the first page at {first_page_offset}");
        }
        if n_first != nobj.first().copied().unwrap_or(0) {
            fail!("the shared object table has {n_first} first-page entries, the first page {} objects", nobj[0]);
        }
        let shared_obj_set: FxHashSet<u32> = group_objs.iter().flatten().copied().collect();
        // Each page's objects: consecutive, starting at its page object, of
        // the length the table gives; its shared objects those it uses.
        let page_set: FxHashSet<u32> = pages.iter().copied().collect();
        for (i, &p) in pages.iter().enumerate() {
            let objs: Vec<u32> = (0..nobj[i] as u32).map(|j| p + j).collect();
            let len: Option<u64> = objs.iter().map(|&x| length(x)).sum();
            if len != Some(plen[i]) {
                fail!("page {}: length {} in the hint table, {:?} in the file", i + 1, plen[i], len);
            }
            let mut pos = offsets.get(&p).copied().unwrap_or(0);
            for &x in &objs {
                if offsets.get(&x) != Some(&pos) {
                    fail!("page {}: object {x} does not follow the one before", i + 1);
                    break;
                }
                pos += length(x).unwrap_or(0);
            }
            if i == 0 && pos != e {
                fail!("/E is {e}, the first page ends at {pos}");
            }
            let used = self.used(p, &page_set);
            let own: FxHashSet<u32> = objs.iter().copied().collect();
            for x in &own {
                if !used.contains(x) {
                    fail!("page {}: object {x} is in its section but not used by it", i + 1);
                }
            }
            if i > 0 {
                let want: FxHashSet<u32> = used.iter().copied().filter(|x| !own.contains(x) && shared_obj_set.contains(x)).collect();
                let mut got: FxHashSet<u32> = FxHashSet::default();
                for &id in &ids[i] {
                    match group_objs.get(id as usize) {
                        Some(g) => got.extend(g.iter().copied()),
                        None => fail!("page {}: shared group {id} does not exist", i + 1),
                    }
                }
                if want != got {
                    fail!("page {}: uses shared objects {:?}, the hint table lists {:?}", i + 1, sorted(&want), sorted(&got));
                }
                // Objects the page uses that are neither its own nor in a
                // shared group must not be in another page's section.
                for (j, &q) in pages.iter().enumerate() {
                    if j == i {
                        continue;
                    }
                    for x in (0..nobj[j] as u32).map(|k| q + k) {
                        if used.contains(&x) && !shared_obj_set.contains(&x) {
                            fail!("page {}: uses object {x} of page {}'s section", i + 1, j + 1);
                        }
                    }
                }
            } else if !ids[0].is_empty() {
                fail!("the first page lists shared objects");
            }
            // Content streams.
            let cs = self.contents(p);
            let start = offsets.get(&p).copied().unwrap_or(0);
            let want = match (cs.first(), cs.last()) {
                (Some(f), Some(l)) if own.contains(f) && own.contains(l) => {
                    let fo = offsets[f];
                    (fo - start, offsets[l] + length(*l).unwrap_or(0) - fo)
                }
                _ => (0, 0),
            };
            if (coff[i], clen[i]) != want {
                fail!("page {}: content stream at +{} ({} bytes) in the hint table, +{} ({}) in the file", i + 1, coff[i], clen[i], want.0, want.1);
            }
        }
        if errors.is_empty() {
            Ok(Linearization {
                pages: np,
                file_length: l,
                first_page_end: e,
                first_page_object: o as u32,
                hint_offset: h[0],
                hint_length: h[1],
                shared_objects: (n_total - n_first) as usize,
            })
        } else {
            Err(errors)
        }
    }

    fn refs_of(&self, num: u32) -> Vec<u32> {
        fn walk(o: &Object<'_>, out: &mut Vec<u32>, depth: u32) {
            if depth > 64 {
                return;
            }
            match o {
                Object::Dict(d) => dict(d, out, depth),
                Object::Stream(s) => dict(s.dict(), out, depth),
                Object::Array(a) => {
                    for v in a.raw_iter() {
                        match v {
                            MaybeRef::Ref(r) => out.push(ObjectIdentifier::from(r).obj_number),
                            MaybeRef::NotRef(o) => walk(&o, out, depth + 1),
                        }
                    }
                }
                _ => {}
            }
        }
        fn dict(d: &HDict<'_>, out: &mut Vec<u32>, depth: u32) {
            for (k, v) in d.entries() {
                if &*k == b"Parent" {
                    continue;
                }
                match v {
                    MaybeRef::Ref(r) => out.push(ObjectIdentifier::from(r).obj_number),
                    MaybeRef::NotRef(o) => walk(&o, out, depth + 1),
                }
            }
        }
        let mut out = Vec::new();
        if let Some(o) = self.pdf.xref().get::<Object<'_>>(ObjectIdentifier::new(num, 0)) {
            walk(&o, &mut out, 0);
        }
        out
    }

    /// Objects page `p` uses (not through /Parent, not into other pages,
    /// the catalog or page tree nodes).
    fn used(&self, p: u32, pages: &FxHashSet<u32>) -> FxHashSet<u32> {
        let root = self.pdf.xref().root_id().obj_number;
        let mut seen = FxHashSet::default();
        let mut stack = vec![p];
        while let Some(n) = stack.pop() {
            if !seen.insert(n) {
                continue;
            }
            for r in self.refs_of(n) {
                if seen.contains(&r) || r == root || (pages.contains(&r) && r != p) {
                    continue;
                }
                let is_tree = self
                    .pdf
                    .xref()
                    .get::<HDict<'_>>(ObjectIdentifier::new(r, 0))
                    .is_some_and(|d| d.get::<hayro_syntax::object::Name<'_>>(b"Type").as_deref() == Some(b"Pages".as_slice()));
                if !is_tree {
                    stack.push(r);
                }
            }
        }
        seen
    }

    fn contents(&self, p: u32) -> Vec<u32> {
        let Some(d) = self.pdf.xref().get::<HDict<'_>>(ObjectIdentifier::new(p, 0)) else { return Vec::new() };
        match d.get_raw::<Object<'_>>(b"Contents") {
            Some(MaybeRef::Ref(r)) => {
                let id = ObjectIdentifier::from(r);
                match self.pdf.xref().get::<Object<'_>>(id) {
                    Some(Object::Array(a)) => a.raw_iter().filter_map(|v| v.as_obj_ref()).map(|r| ObjectIdentifier::from(r).obj_number).collect(),
                    Some(_) => vec![id.obj_number],
                    None => Vec::new(),
                }
            }
            Some(MaybeRef::NotRef(Object::Array(a))) => a.raw_iter().filter_map(|v| v.as_obj_ref()).map(|r| ObjectIdentifier::from(r).obj_number).collect(),
            _ => Vec::new(),
        }
    }
}

fn sorted(s: &FxHashSet<u32>) -> Vec<u32> {
    let mut v: Vec<u32> = s.iter().copied().collect();
    v.sort_unstable();
    v
}
