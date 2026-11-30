//! The searchable PDF: recognized text written into the document as an
//! invisible text layer (render mode 3), word by word over the scan, as an
//! incremental update (`pdfrust_annot::incr`: the original bytes stay as
//! they are, so signatures over them stay intact).
//!
//! Per page the update rewrites the page dictionary only: its `/Contents`
//! becomes `[q-stream, original contents..., layer stream]` (the original
//! content wrapped in `q`/`Q`, so whatever state it leaves cannot move the
//! layer) and its `/Resources` a copy of the page's (inherited ones
//! included) with the layer's font added. The layer stream is
//! `/PdfrustOCR BMC q BT 3 Tr ... ET Q EMC`; both added streams carry the
//! key `/PdfrustOCR` in their dictionaries, which is how a layer is found
//! again ([`has_text_layer`]) to be replaced or removed
//! ([`remove_text_layers`]).
//!
//! The font is one Type0 font (`/Identity-H`, a CIDFontType2 descendant
//! with the outline-less font of `glyphless.rs`, every code drawn as one
//! empty glyph 500/1000 em wide): a character's code is its Unicode value
//! (characters outside the Basic Multilingual Plane get private-use codes),
//! and `/ToUnicode` maps every code used back to its text, so any reader
//! can search and copy it, Croatian diacritics and all. Each word gets a
//! text matrix that stretches its characters over the recognized box (and
//! turns them with a deskewed or rotated page); a space glyph spans the gap
//! to the next word of the line.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Write as _;

use hayro_interpret::hayro_syntax::object::{Array, Dict as HDict, Object, ObjectIdentifier, Stream};
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::kurbo::Affine;
use hayro_interpret::TransformExt;
use pdfrust_annot::incr;
use pdfrust_annot::obj::{from_array, from_dict, Dict, Id, Obj};
use pdfrust_scene::Document;

use crate::error::{OcrError, Result};
use crate::geom::{add, len, scale, sub, Quad};
use crate::glyphless;
use crate::layer::OcrPage;
use crate::page::Heuristic;

/// The marked-content tag of the layer, and the key that marks the streams
/// the layer adds.
pub const LAYER_MARKER: &str = "PdfrustOCR";
/// Resource name of the layer's font.
const FONT_KEY: &str = "PdfrustOCR";

/// How the layer is written.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LayerOptions {
    /// Also pages that have text of their own (a layer of ours is always
    /// replaced).
    pub force: bool,
    /// When a page counts as having text ([`Heuristic::max_text_chars`]).
    pub heuristic: Heuristic,
}

/// What [`text_layer_update`] did, by page index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LayerReport {
    /// Pages that got a layer (where there was none).
    pub written: Vec<usize>,
    /// Pages whose layer of ours was replaced.
    pub replaced: Vec<usize>,
    /// Pages left alone because they have text of their own.
    pub skipped_text: Vec<usize>,
    /// Pages without recognized words.
    pub skipped_empty: Vec<usize>,
}

fn pdf_err(s: impl Into<String>) -> OcrError {
    OcrError::Pdf(s.into())
}

fn ident(id: Id) -> ObjectIdentifier {
    ObjectIdentifier::new(id.0, id.1)
}

/// The `/Contents` entries of a page dictionary (references, an array
/// object read through).
fn contents(dict: &Dict, pdf: &Pdf) -> Vec<Obj> {
    match dict.get("Contents") {
        Some(Obj::Ref(n, g)) => match pdf.xref().get::<Array<'_>>(ident((*n, *g))) {
            Some(a) => match from_array(&a, 0) {
                Obj::Array(v) => v,
                _ => Vec::new(),
            },
            None => vec![Obj::Ref(*n, *g)],
        },
        Some(Obj::Array(a)) => a.clone(),
        _ => Vec::new(),
    }
}

/// Whether `o` refers to a stream the layer added.
fn is_layer_stream(o: &Obj, pdf: &Pdf) -> bool {
    match o {
        Obj::Ref(n, g) => pdf.xref().get::<Stream<'_>>(ident((*n, *g))).is_some_and(|s| s.dict().contains_key(LAYER_MARKER)),
        _ => false,
    }
}

fn page_dict(page: &Page<'_>) -> Dict {
    from_dict(page.raw(), 0)
}

/// Whether page `index` has a text layer written by this crate.
pub fn has_text_layer(doc: &Document, index: usize) -> bool {
    let pdf = doc.pdf();
    let pages = pdf.pages();
    let Some(page) = pages.get(index) else { return false };
    contents(&page_dict(page), pdf).iter().any(|o| is_layer_stream(o, pdf))
}

/// The page's resources (its own or inherited from the page tree).
fn resources<'a>(page: &Page<'a>) -> Option<HDict<'a>> {
    let mut d = page.raw().clone();
    for _ in 0..64 {
        if let Some(r) = d.get::<HDict<'a>>(b"Resources") {
            return Some(r);
        }
        d = d.get::<HDict<'a>>(b"Parent")?;
    }
    None
}

/// Codes of the characters (see the module documentation).
struct Codes {
    map: BTreeMap<char, u16>,
}

impl Codes {
    fn new(chars: &BTreeSet<char>) -> Self {
        let mut map = BTreeMap::new();
        let mut private = 0xE000u32;
        for &c in chars {
            let u = c as u32;
            let code = if u <= 0xFFFF {
                u as u16
            } else {
                while private <= 0xF8FF && chars.contains(&char::from_u32(private).expect("private use")) {
                    private += 1;
                }
                if private > 0xF8FF {
                    continue;
                }
                private += 1;
                (private - 1) as u16
            };
            map.insert(c, code);
        }
        Self { map }
    }

    fn hex(&self, text: &str) -> String {
        let mut s = String::from("<");
        for c in text.chars() {
            if let Some(code) = self.map.get(&c) {
                let _ = write!(s, "{code:04X}");
            }
        }
        s.push('>');
        s
    }

    /// The `/ToUnicode` CMap.
    fn to_unicode(&self) -> Vec<u8> {
        let mut s = String::from(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
             /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
             /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
             1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
        );
        let entries: Vec<(&char, &u16)> = self.map.iter().collect();
        for chunk in entries.chunks(100) {
            let _ = writeln!(s, "{} beginbfchar", chunk.len());
            for (c, code) in chunk {
                let mut utf16 = [0u16; 2];
                let units: String = c.encode_utf16(&mut utf16).iter().map(|u| format!("{u:04X}")).collect();
                let _ = writeln!(s, "<{code:04X}> <{units}>");
            }
            s.push_str("endbfchar\n");
        }
        s.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
        s.into_bytes()
    }
}

/// A number for a content stream (at most 4 decimals, no exponent).
fn num(v: f64) -> String {
    if !v.is_finite() {
        return "0".into();
    }
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" || s.is_empty() {
        "0".into()
    } else {
        s.to_string()
    }
}

/// The text matrix (page space) that puts `advance` text-space units of
/// glyphs (size 1) over `quad`: baseline along its bottom edge, the font
/// size its height less the descent, up towards its top edge.
fn word_matrix(quad: &Quad, advance: f32) -> Option<Affine> {
    let [tl, _, br, bl] = *quad;
    let base = sub(br, bl);
    let up = sub(tl, bl);
    let (w, h) = (len(base), len(up));
    if !(w > 1e-3 && h > 1e-3 && advance > 0.0) {
        return None;
    }
    let u = scale(base, 1.0 / w);
    let v = scale(up, 1.0 / h);
    let extent = (glyphless::ASCENT - glyphless::DESCENT) as f32 / glyphless::UNITS as f32;
    let size = h / extent;
    let origin = add(bl, scale(v, size * -(glyphless::DESCENT as f32) / glyphless::UNITS as f32));
    let sx = w / advance;
    Some(Affine::new([
        (u[0] * sx) as f64,
        (u[1] * sx) as f64,
        (v[0] * size) as f64,
        (v[1] * size) as f64,
        origin[0] as f64,
        origin[1] as f64,
    ]))
}

fn is_text_char(c: char) -> bool {
    !c.is_control()
}

/// The content of the layer of `page` (words in page space; `to_user` maps
/// page space to the page's user space), with the font as `/font`.
fn layer_content(page: &OcrPage, to_user: Affine, font: &str, codes: &Codes) -> Vec<u8> {
    let em = glyphless::ADVANCE as f32 / glyphless::UNITS as f32;
    let mut s = format!("/{LAYER_MARKER} BMC\nq\nBT\n3 Tr\n/{font} 1 Tf\n");
    let show = |s: &mut String, m: Affine, hex: &str| {
        let c = (to_user * m).as_coeffs();
        let _ = writeln!(s, "{} {} {} {} {} {} Tm {hex} Tj", num(c[0]), num(c[1]), num(c[2]), num(c[3]), num(c[4]), num(c[5]));
    };
    for line in &page.lines {
        for (i, w) in line.words.iter().enumerate() {
            let text: String = w.text.chars().filter(|&c| is_text_char(c)).collect();
            let n = text.chars().count();
            if n == 0 {
                continue;
            }
            if let Some(m) = word_matrix(&w.quad, n as f32 * em) {
                show(&mut s, m, &codes.hex(&text));
            }
            if let Some(next) = line.words.get(i + 1) {
                let gap: Quad = [w.quad[1], next.quad[0], next.quad[3], w.quad[2]];
                if let Some(m) = word_matrix(&gap, em) {
                    show(&mut s, m, &codes.hex(" "));
                }
            }
        }
    }
    s.push_str("ET\nQ\nEMC\n");
    s.into_bytes()
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    let _ = e.write_all(data);
    e.finish().unwrap_or_default()
}

/// Allocates object numbers above every number the file uses.
struct Numbers(u32);

impl Numbers {
    fn new(pdf: &Pdf, trailer: &incr::Trailer) -> Self {
        let mut next = trailer.next_free.max(1);
        for _ in 0..4096 {
            if !(0..4).any(|g| pdf.xref().get::<Object<'_>>(ObjectIdentifier::new(next, g)).is_some()) {
                break;
            }
            next += 1;
        }
        Self(next)
    }

    fn take(&mut self) -> Id {
        self.0 += 1;
        (self.0 - 1, 0)
    }
}

/// The page-space-to-user-space map of `page`.
fn to_user(page: &Page<'_>) -> Affine {
    let uu = page.user_unit() as f64;
    let uu = if uu.is_finite() && uu > 0.0 { uu } else { 1.0 };
    (Affine::scale(uu) * page.initial_transform(true).to_kurbo()).inverse()
}

/// The font objects; returns the Type0 font's id.
fn font_objects(codes: &Codes, ids: &mut Numbers, objects: &mut Vec<(Id, Obj)>) -> Id {
    let (type0, cid, desc, file, map, tounicode) = (ids.take(), ids.take(), ids.take(), ids.take(), ids.take(), ids.take());
    let program = glyphless::font_program();
    objects.push((
        file,
        Obj::Stream(
            Dict::new().with("Filter", Obj::name("FlateDecode")).with("Length1", Obj::Int(program.len() as i64)),
            deflate(&program),
        ),
    ));
    // Every code to glyph 1.
    let gids: Vec<u8> = std::iter::repeat_n([0u8, 1u8], 65536).flatten().collect();
    objects.push((map, Obj::Stream(Dict::new().with("Filter", Obj::name("FlateDecode")), deflate(&gids))));
    objects.push((tounicode, Obj::Stream(Dict::new().with("Filter", Obj::name("FlateDecode")), deflate(&codes.to_unicode()))));
    let (a, d) = (glyphless::ASCENT as f64, glyphless::DESCENT as f64);
    objects.push((
        desc,
        Obj::Dict(
            Dict::new()
                .with("Type", Obj::name("FontDescriptor"))
                .with("FontName", Obj::name(glyphless::NAME))
                .with("Flags", Obj::Int(4))
                .with("FontBBox", Obj::nums(&[0.0, d, glyphless::ADVANCE as f64, a]))
                .with("ItalicAngle", Obj::Int(0))
                .with("Ascent", Obj::num(a))
                .with("Descent", Obj::num(d))
                .with("CapHeight", Obj::num(a))
                .with("StemV", Obj::Int(80))
                .with("FontFile2", Obj::reference(file)),
        ),
    ));
    objects.push((
        cid,
        Obj::Dict(
            Dict::new()
                .with("Type", Obj::name("Font"))
                .with("Subtype", Obj::name("CIDFontType2"))
                .with("BaseFont", Obj::name(glyphless::NAME))
                .with(
                    "CIDSystemInfo",
                    Obj::Dict(
                        Dict::new()
                            .with("Registry", Obj::Str(b"Adobe".to_vec()))
                            .with("Ordering", Obj::Str(b"Identity".to_vec()))
                            .with("Supplement", Obj::Int(0)),
                    ),
                )
                .with("FontDescriptor", Obj::reference(desc))
                .with("DW", Obj::Int(glyphless::ADVANCE as i64))
                .with("CIDToGIDMap", Obj::reference(map)),
        ),
    ));
    objects.push((
        type0,
        Obj::Dict(
            Dict::new()
                .with("Type", Obj::name("Font"))
                .with("Subtype", Obj::name("Type0"))
                .with("BaseFont", Obj::name(glyphless::NAME))
                .with("Encoding", Obj::name("Identity-H"))
                .with("DescendantFonts", Obj::Array(vec![Obj::reference(cid)]))
                .with("ToUnicode", Obj::reference(tounicode)),
        ),
    ));
    type0
}

/// A copy of the page's resources whose `/Font` has `font` under a free
/// name (ours again if the page had a layer); and that name.
fn resources_with_font(page: &Page<'_>, font: Option<Id>, had_layer: bool) -> (Dict, String) {
    let res = resources(page);
    let mut dict = res.as_ref().map(|r| from_dict(r, 0)).unwrap_or_default();
    let mut fonts = res.as_ref().and_then(|r| r.get::<HDict<'_>>(b"Font")).map(|f| from_dict(&f, 0)).unwrap_or_default();
    let mut name = FONT_KEY.to_string();
    if !had_layer {
        let mut i = 1;
        while fonts.get(&name).is_some() {
            name = format!("{FONT_KEY}{i}");
            i += 1;
        }
    }
    match font {
        Some(f) => fonts.set(&name, Obj::reference(f)),
        None => {
            fonts.remove(&name);
        }
    }
    dict.set("Font", Obj::Dict(fonts));
    (dict, name)
}

/// The incremental update (bytes to append to the file) that writes the
/// text layers of `pages` into `doc`, and what it did. Empty when no page
/// gets a layer. Encrypted documents are refused.
pub fn text_layer_update(doc: &Document, pages: &[OcrPage], opts: &LayerOptions) -> Result<(Vec<u8>, LayerReport)> {
    let pdf = doc.pdf();
    let data = pdf.data().as_ref();
    let mut report = LayerReport::default();
    let all = pdf.pages();
    let mut todo: Vec<(&OcrPage, bool)> = Vec::new();
    for p in pages {
        if p.page >= all.len() {
            return Err(pdf_err(format!("page {} is out of range", p.page + 1)));
        }
        if p.word_count() == 0 {
            report.skipped_empty.push(p.page);
            continue;
        }
        let had = has_text_layer(doc, p.page);
        if !had && !opts.force {
            let text = doc.page_text(p.page).map_err(|e| OcrError::Page { page: p.page, reason: e.to_string() })?;
            if text.chars().iter().filter(|c| !c.is_whitespace()).count() > opts.heuristic.max_text_chars {
                report.skipped_text.push(p.page);
                continue;
            }
        }
        todo.push((p, had));
    }
    if todo.is_empty() {
        return Ok((Vec::new(), report));
    }
    let trailer = incr::read_trailer(data).map_err(|e| pdf_err(format!("the text layer cannot be added: {e}")))?;
    if trailer.encrypted || pdf.xref().is_encrypted() {
        return Err(pdf_err("the text layer cannot be added to an encrypted document"));
    }
    let mut ids = Numbers::new(pdf, &trailer);
    let chars: BTreeSet<char> = todo
        .iter()
        .flat_map(|(p, _)| p.lines.iter().flat_map(|l| l.words.iter().flat_map(|w| w.text.chars())))
        .filter(|&c| is_text_char(c))
        .chain([' '])
        .collect();
    let codes = Codes::new(&chars);
    let mut objects: Vec<(Id, Obj)> = Vec::new();
    let font = font_objects(&codes, &mut ids, &mut objects);
    let mut seen = BTreeSet::new();
    for (p, had) in todo {
        if !seen.insert(p.page) {
            continue;
        }
        let page = &all[p.page];
        let id = page.raw().obj_id().map(|o| (o.obj_number, o.gen_number)).ok_or_else(|| {
            pdf_err(format!("page {} is not an indirect object; its text layer cannot be added", p.page + 1))
        })?;
        let mut dict = page_dict(page);
        let original: Vec<Obj> = contents(&dict, pdf).into_iter().filter(|o| !is_layer_stream(o, pdf)).collect();
        let (res, font_name) = resources_with_font(page, Some(font), had);
        let open = ids.take();
        let layer = ids.take();
        objects.push((open, Obj::Stream(Dict::new().with(LAYER_MARKER, Obj::name("Begin")), b"q\n".to_vec())));
        let mut body = b"Q\n".to_vec();
        body.extend_from_slice(&layer_content(p, to_user(page), &font_name, &codes));
        objects.push((
            layer,
            Obj::Stream(Dict::new().with("Filter", Obj::name("FlateDecode")).with(LAYER_MARKER, Obj::name("Layer")), deflate(&body)),
        ));
        let mut list = vec![Obj::reference(open)];
        list.extend(original);
        list.push(Obj::reference(layer));
        dict.set("Contents", Obj::Array(list));
        dict.set("Resources", Obj::Dict(res));
        objects.push((id, Obj::Dict(dict)));
        if had {
            report.replaced.push(p.page);
        } else {
            report.written.push(p.page);
        }
    }
    let refs: Vec<(Id, &Obj)> = objects.iter().map(|(id, o)| (*id, o)).collect();
    Ok((incr::build_update(data, &trailer, &refs, ids.0), report))
}

/// The whole file with the text layers of `pages` (the original bytes and
/// [`text_layer_update`]'s update).
pub fn searchable_pdf(doc: &Document, pages: &[OcrPage], opts: &LayerOptions) -> Result<(Vec<u8>, LayerReport)> {
    let (update, report) = text_layer_update(doc, pages, opts)?;
    let mut out = doc.pdf().data().as_ref().to_vec();
    out.extend_from_slice(&update);
    Ok((out, report))
}

/// The update that removes every text layer of ours from `doc` (the
/// original contents and resources come back; the font name is dropped),
/// with the pages it changes; `None` when there is none.
pub fn remove_text_layers(doc: &Document) -> Result<Option<(Vec<u8>, Vec<usize>)>> {
    let pdf = doc.pdf();
    let all = pdf.pages();
    let with: Vec<usize> = (0..all.len()).filter(|&i| has_text_layer(doc, i)).collect();
    if with.is_empty() {
        return Ok(None);
    }
    let data = pdf.data().as_ref();
    let trailer = incr::read_trailer(data).map_err(|e| pdf_err(format!("the text layer cannot be removed: {e}")))?;
    if trailer.encrypted || pdf.xref().is_encrypted() {
        return Err(pdf_err("the text layer cannot be removed from an encrypted document"));
    }
    let ids = Numbers::new(pdf, &trailer);
    let mut objects = Vec::new();
    for &i in &with {
        let page = &all[i];
        let Some(o) = page.raw().obj_id() else { continue };
        let mut dict = page_dict(page);
        let original: Vec<Obj> = contents(&dict, pdf).into_iter().filter(|o| !is_layer_stream(o, pdf)).collect();
        let (res, _) = resources_with_font(page, None, true);
        dict.set("Contents", Obj::Array(original));
        dict.set("Resources", Obj::Dict(res));
        objects.push(((o.obj_number, o.gen_number), Obj::Dict(dict)));
    }
    let refs: Vec<(Id, &Obj)> = objects.iter().map(|(id, o)| (*id, o)).collect();
    Ok(Some((incr::build_update(data, &trailer, &refs, ids.0), with)))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::geom::{Line, Word};
    use crate::image::GrayImage;
    use crate::testdoc;

    fn ocr(page: usize, size: [f32; 2], words: &[(&str, [f32; 4])]) -> OcrPage {
        OcrPage {
            page,
            size,
            dpi: 300.0,
            language: "hr-HR".into(),
            text_angle: None,
            lines: vec![Line::new(words.iter().map(|(t, b)| Word::new(*t, *b)).collect())],
        }
    }

    fn reopen(bytes: Vec<u8>) -> Arc<Document> {
        Document::from_bytes(Arc::new(bytes)).expect("the updated file opens")
    }

    fn scan(w: f64, h: f64) -> Option<(GrayImage, [f64; 4])> {
        Some((GrayImage::new(8, 8, 128), [0.0, 0.0, w, h]))
    }

    #[test]
    fn numbers_and_codes() {
        assert_eq!(num(1.0), "1");
        assert_eq!(num(-0.00001), "0");
        assert_eq!(num(2.50004), "2.5");
        assert_eq!(num(f64::NAN), "0");
        let chars: BTreeSet<char> = ['a', 'č', '\u{1F600}', '\u{E000}'].into_iter().collect();
        let codes = Codes::new(&chars);
        assert_eq!(codes.hex("ač"), "<0061010D>");
        // The emoji gets the first private-use code the text does not use.
        assert_eq!(codes.map[&'\u{1F600}'], 0xE001);
        let cmap = String::from_utf8(codes.to_unicode()).unwrap();
        assert!(cmap.contains("<010D> <010D>"));
        assert!(cmap.contains("<E001> <D83DDE00>"), "{cmap}");
        assert!(cmap.contains("4 beginbfchar"));
    }

    #[test]
    fn word_matrices() {
        // A 50 x 10.2 box: size 10, baseline 2.2 above the bottom, 5 glyphs
        // of 0.5 stretched to 50 (x scale 20).
        let q = crate::geom::rect_quad([10.0, 100.0, 60.0, 110.2]);
        let m = word_matrix(&q, 2.5).unwrap().as_coeffs();
        let want = [20.0, 0.0, 0.0, -10.0, 10.0, 108.0];
        for (a, b) in m.iter().zip(want) {
            assert!((a - b).abs() < 1e-4, "{m:?}");
        }
        assert!(word_matrix(&crate::geom::rect_quad([0.0, 0.0, 0.0, 5.0]), 1.0).is_none());
    }

    /// The layer reads back through pdfrust-scene's text extraction: the
    /// words (diacritics included), in their boxes, with the spaces.
    fn check_round_trip(page: testdoc::Page<'_>, size: [f32; 2]) {
        let doc = testdoc::document(&[page]);
        assert_eq!(pdfrust_core_size(&doc), size);
        let words = [("Čađa", [72.0, 100.0, 150.0, 120.0]), ("žeđ", [160.0, 100.0, 200.0, 120.0]), ("ŠUMA", [72.0, 150.0, 180.0, 175.0])];
        let mut p = ocr(0, size, &words[..2]);
        p.lines.push(Line::new(vec![Word::new(words[2].0, words[2].1)]));
        let (bytes, report) = searchable_pdf(&doc, &[p.clone()], &LayerOptions::default()).unwrap();
        assert_eq!(report.written, vec![0]);
        let out = reopen(bytes);
        assert!(has_text_layer(&out, 0));
        let text = out.page_text(0).unwrap();
        let s = text.text();
        assert!(s.contains("Čađa žeđ"), "{s:?}");
        assert!(s.contains("ŠUMA"), "{s:?}");
        for (word, b) in words {
            let m = text.search_str(word, Default::default()).unwrap();
            assert_eq!(m.len(), 1, "{word} in {s:?}");
            let r = m[0].rects[0];
            let tol = 1.5;
            assert!(
                (r.x0 - b[0] as f64).abs() < tol && (r.x1 - b[2] as f64).abs() < tol && (r.y0 - b[1] as f64).abs() < tol && (r.y1 - b[3] as f64).abs() < tol,
                "{word}: {r:?} vs {b:?}"
            );
        }
        // The page still has its scan (the original content is kept).
        let a = crate::page::analyze_page(&out, 0, &Heuristic::default()).unwrap();
        assert!(a.has_ocr_layer && !a.needs_ocr(&Heuristic::default()), "{a:?}");
        // (The 8 x 8 test scan is below the scan resolution: count any image.)
        assert!(crate::page::image_coverage(&out, 0, 0.0).unwrap() > 0.9);

        // Once more: the layer is replaced, not added twice.
        let p2 = ocr(0, size, &[("novo", [72.0, 100.0, 150.0, 120.0])]);
        let (bytes, report) = searchable_pdf(&out, &[p2], &LayerOptions::default()).unwrap();
        assert_eq!(report.replaced, vec![0]);
        let again = reopen(bytes);
        let s = again.page_text(0).unwrap().text();
        assert!(s.contains("novo") && !s.contains("ŠUMA"), "{s:?}");

        // And removed.
        let (update, changed) = remove_text_layers(&again).unwrap().expect("a layer to remove");
        assert_eq!(changed, vec![0]);
        let mut bytes = again.pdf().data().as_ref().to_vec();
        bytes.extend_from_slice(&update);
        let removed = reopen(bytes);
        assert!(!has_text_layer(&removed, 0));
        assert!(removed.page_text(0).unwrap().text().trim().is_empty());
        assert!(remove_text_layers(&removed).unwrap().is_none());
    }

    fn pdfrust_core_size(doc: &Document) -> [f32; 2] {
        let pages = doc.pdf().pages();
        let p = &pages[0];
        let (w, h) = p.render_dimensions();
        let uu = p.user_unit();
        [w * uu, h * uu]
    }

    #[test]
    fn layer_round_trip_plain() {
        check_round_trip(testdoc::Page { width: 400.0, height: 300.0, image: scan(400.0, 300.0), ..Default::default() }, [400.0, 300.0]);
    }

    #[test]
    fn layer_round_trip_rotated() {
        // Shown as 300 x 400 after /Rotate 90.
        check_round_trip(
            testdoc::Page { width: 400.0, height: 300.0, rotate: 90, image: scan(400.0, 300.0), ..Default::default() },
            [300.0, 400.0],
        );
        check_round_trip(
            testdoc::Page { width: 300.0, height: 400.0, rotate: 270, image: scan(300.0, 400.0), ..Default::default() },
            [400.0, 300.0],
        );
    }

    #[test]
    fn layer_round_trip_user_unit_and_inherited_resources() {
        check_round_trip(
            testdoc::Page { width: 200.0, height: 150.0, user_unit: 2.0, image: scan(200.0, 150.0), ..Default::default() },
            [400.0, 300.0],
        );
        // Resources only on the page tree node (and a text page beside it).
        let doc = testdoc::document(&[
            testdoc::Page { width: 400.0, height: 300.0, content: Some("0.5 g 0 0 400 300 re f\n".into()), inherit_resources: true, ..Default::default() },
            testdoc::Page { width: 400.0, height: 300.0, text: Some("Some text of its own on this page here, more than a stamp."), ..Default::default() },
        ]);
        let p = ocr(0, [400.0, 300.0], &[("Đurđevac", [72.0, 100.0, 180.0, 120.0])]);
        let q = ocr(1, [400.0, 300.0], &[("ignored", [72.0, 100.0, 180.0, 120.0])]);
        let (bytes, report) = searchable_pdf(&doc, &[p, q.clone()], &LayerOptions::default()).unwrap();
        assert_eq!(report.written, vec![0]);
        assert_eq!(report.skipped_text, vec![1]);
        let out = reopen(bytes);
        assert!(out.page_text(0).unwrap().text().contains("Đurđevac"));
        assert!(!out.page_text(1).unwrap().text().contains("ignored"));
        // Forced: the text page gets a layer as well; its own text stays.
        let (bytes, report) = searchable_pdf(&out, &[q], &LayerOptions { force: true, ..Default::default() }).unwrap();
        assert_eq!(report.written, vec![1]);
        let s = reopen(bytes).page_text(1).unwrap().text();
        assert!(s.contains("ignored") && s.contains("Some text"), "{s:?}");
    }

    #[test]
    fn nothing_to_write() {
        let doc = testdoc::document(&[testdoc::Page { width: 100.0, height: 100.0, image: scan(100.0, 100.0), ..Default::default() }]);
        let empty = OcrPage { lines: Vec::new(), ..ocr(0, [100.0, 100.0], &[]) };
        let (update, report) = text_layer_update(&doc, &[empty], &LayerOptions::default()).unwrap();
        assert!(update.is_empty());
        assert_eq!(report.skipped_empty, vec![0]);
        assert!(text_layer_update(&doc, &[ocr(5, [1.0, 1.0], &[("x", [0.0, 0.0, 1.0, 1.0])])], &LayerOptions::default()).is_err());
        assert!(remove_text_layers(&doc).unwrap().is_none());
    }

    #[test]
    fn layer_content_is_marked_and_invisible() {
        let codes = Codes::new(&['a', 'b', ' '].into_iter().collect());
        let p = ocr(0, [100.0, 100.0], &[("ab", [10.0, 10.0, 30.0, 20.0]), ("b", [35.0, 10.0, 40.0, 20.0])]);
        let s = String::from_utf8(layer_content(&p, Affine::IDENTITY, "F9", &codes)).unwrap();
        assert!(s.starts_with("/PdfrustOCR BMC\nq\nBT\n3 Tr\n/F9 1 Tf\n"), "{s}");
        assert!(s.ends_with("ET\nQ\nEMC\n"));
        assert_eq!(s.matches(" Tj").count(), 3, "{s}");
        assert!(s.contains("<00610062> Tj") && s.contains("<0020> Tj"));
    }
}
