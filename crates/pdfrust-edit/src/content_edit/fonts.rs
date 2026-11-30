//! The fonts of edited text: reading a page's fonts (hayro-font, as
//! redaction does), showing new text in the same font when it has every
//! glyph, and choosing a substitute (`pdfrust_annot::fonts::TextFont`) in
//! the closest style when it does not.

use std::rc::Rc;
use std::sync::Arc;

use hayro_font::hayro_cmap::BfString;
use hayro_font::{CMapResolverFn, Font, FontCache, FontGlyph, FontQuery, FontResolverFn, GlyphId, StandardFont};
use hayro_syntax::object::Dict as HDict;
use rustc_hash::FxHashMap;

use super::{FontFamily, FontStyle};
use crate::redact::model::{Dict, Model, Obj};
use crate::redact::{matrix_of, rect_of};
use crate::source::Doc;

/// What is known of a font (without the font itself).
#[derive(Debug, Clone)]
pub(crate) struct FontData {
    /// hayro-font could read it.
    pub readable: bool,
    pub subtype: Vec<u8>,
    /// `/BaseFont` without a subset prefix.
    pub base: String,
    pub embedded: bool,
    pub flags: u32,
    pub weight: f64,
    pub italic_angle: f64,
    /// Thousandths of an em.
    pub asc: f64,
    pub desc: f64,
    pub horizontal: bool,
    /// A Type 0 font with the Identity-H or Identity-V encoding (two-byte
    /// codes that are CIDs).
    pub identity: bool,
}

/// A font of the content and what is known of it.
type Loaded<'a> = (Option<Font<'a>>, Rc<FontData>);

pub(crate) struct Fonts<'a> {
    cache: FontCache<'a>,
    font_resolver: FontResolverFn,
    cmap_resolver: CMapResolverFn,
    loaded: FxHashMap<u32, Loaded<'a>>,
    encoders: FxHashMap<u32, Option<Rc<Encoder>>>,
}

fn standard(base: &str) -> Option<StandardFont> {
    Some(match base {
        "Helvetica" | "Arial" | "ArialMT" => StandardFont::Helvetica,
        "Helvetica-Bold" | "Arial-BoldMT" | "Arial,Bold" => StandardFont::HelveticaBold,
        "Helvetica-Oblique" => StandardFont::HelveticaOblique,
        "Helvetica-BoldOblique" => StandardFont::HelveticaBoldOblique,
        "Courier" => StandardFont::Courier,
        "Courier-Bold" => StandardFont::CourierBold,
        "Courier-Oblique" => StandardFont::CourierOblique,
        "Courier-BoldOblique" => StandardFont::CourierBoldOblique,
        "Times-Roman" => StandardFont::TimesRoman,
        "Times-Bold" => StandardFont::TimesBold,
        "Times-Italic" => StandardFont::TimesItalic,
        "Times-BoldItalic" => StandardFont::TimesBoldItalic,
        "Symbol" => StandardFont::Symbol,
        "ZapfDingbats" => StandardFont::ZapfDingBats,
        _ => return None,
    })
}

impl<'a> Fonts<'a> {
    pub fn new() -> Self {
        let font_resolver: FontResolverFn = Arc::new(|q: &FontQuery| match q {
            FontQuery::Standard(s) => Some(s.get_font_data()),
            FontQuery::Fallback(f) => Some(f.pick_standard_font().get_font_data()),
        });
        let cmap_resolver: CMapResolverFn = Arc::new(hayro_font::hayro_cmap::load_embedded);
        Fonts { cache: FontCache::new(), font_resolver, cmap_resolver, loaded: FxHashMap::default(), encoders: FxHashMap::default() }
    }

    /// Font object `id` of the model.
    pub fn get(&mut self, m: &Model<'a>, id: u32) -> Option<Loaded<'a>> {
        if let Some(v) = self.loaded.get(&id) {
            return Some(v.clone());
        }
        let d = m.dict(id)?.clone();
        let base_raw = d.name(b"BaseFont").map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_default();
        let base = match base_raw.split_once('+') {
            Some((p, rest)) if p.len() == 6 && p.bytes().all(|c| c.is_ascii_uppercase()) => rest.to_owned(),
            _ => base_raw.clone(),
        };
        let doc: &'a Doc = m.doc;
        let font = match m.src.get(&id) {
            Some(src) => doc.pdf().xref().get::<HDict<'a>>(*src).and_then(|hd| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.cache.font(&hd, &self.font_resolver, &self.cmap_resolver))).ok().flatten()
            }),
            None => standard(&base).and_then(|s| self.cache.standard_font(s, &self.font_resolver)),
        };
        let subtype = d.name(b"Subtype").unwrap_or_default().to_vec();
        let fd = d
            .get(b"FontDescriptor")
            .and_then(|o| m.resolve_dict(o))
            .or_else(|| {
                let df = m.resolve_arr(d.get(b"DescendantFonts")?)?.first()?;
                m.resolve_dict(m.resolve_dict(df)?.get(b"FontDescriptor")?)
            })
            .cloned()
            .unwrap_or_default();
        let f = |k: &[u8]| fd.get(k).map(|o| m.resolve(o)).and_then(Obj::as_f64);
        let mut asc = f(b"Ascent").filter(|v| *v > 0.0).unwrap_or(750.0);
        let mut desc = f(b"Descent").filter(|v| *v < 0.0).unwrap_or(-250.0);
        let embedded = subtype == b"Type3" || [&b"FontFile"[..], b"FontFile2", b"FontFile3"].iter().any(|k| fd.contains(k));
        if subtype == b"Type3" {
            let fm = matrix_of(m, d.get(b"FontMatrix"));
            if let Some(bb) = rect_of(m, d.get(b"FontBBox")) {
                let b = bb.map(&fm);
                if !b.is_empty() && b.y1 > b.y0 {
                    desc = b.y0 * 1000.0;
                    asc = b.y1 * 1000.0;
                }
            }
        }
        let identity = subtype == b"Type0" && matches!(d.name(b"Encoding"), Some(b"Identity-H" | b"Identity-V"));
        let data = Rc::new(FontData {
            readable: font.is_some(),
            horizontal: font.as_ref().is_none_or(|f| f.is_horizontal()),
            subtype,
            base,
            embedded,
            flags: f(b"Flags").unwrap_or(0.0) as u32,
            weight: f(b"FontWeight").unwrap_or(0.0),
            italic_angle: f(b"ItalicAngle").unwrap_or(0.0),
            asc,
            desc,
            identity,
        });
        let v = (font, data);
        self.loaded.insert(id, v.clone());
        Some(v)
    }

    /// The same-font encoder of font `id` (loaded with [`Self::get`]).
    pub fn encoder(&mut self, id: u32) -> Option<Rc<Encoder>> {
        if let Some(e) = self.encoders.get(&id) {
            return e.clone();
        }
        let e = self.loaded.get(&id).and_then(|(f, d)| f.as_ref().and_then(|f| encoder(f, d))).map(Rc::new);
        self.encoders.insert(id, e.clone());
        e
    }
}

/// The Unicode text of character code `code`.
pub(crate) fn unicode(font: &Font<'_>, code: u32) -> String {
    let gid = font.map_code(code);
    let u = match font.glyph(gid, code) {
        FontGlyph::Outline(o) => o.as_unicode(),
        FontGlyph::Type3(t) => t.as_unicode(),
    };
    match u {
        Some(BfString::Char(c)) if c != '\0' => c.to_string(),
        Some(BfString::String(s)) if !s.is_empty() => s,
        _ => "\u{fffd}".into(),
    }
}

/// A piece of encoded text.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Piece {
    /// A character code's bytes and its advance (thousandths of an em).
    Code(Vec<u8>, f64),
    /// A word space the font has no glyph for: a gap of `TJ` adjustment.
    Gap,
}

/// Characters a font shows, with their codes and advances.
#[derive(Debug, Clone)]
pub(crate) struct Encoder {
    pub map: FxHashMap<char, (Vec<u8>, f64)>,
}

impl Encoder {
    pub fn covers(&self, text: &str) -> bool {
        pdfrust_annot::fonts::nfc(text).chars().all(|c| c == ' ' || self.map.contains_key(&c))
    }

    /// `text` in this font (`None`: some character has no glyph).
    pub fn encode(&self, text: &str) -> Option<Vec<Piece>> {
        let mut out = Vec::new();
        for c in pdfrust_annot::fonts::nfc(text).chars() {
            match self.map.get(&c) {
                Some((b, w)) => out.push(Piece::Code(b.clone(), *w)),
                None if c == ' ' => out.push(Piece::Gap),
                None => return None,
            }
        }
        Some(out)
    }
}

/// The characters `font` has glyphs for (simple fonts: every code; Type 0
/// fonts with an Identity encoding: every CID), by their Unicode. Glyphs
/// without an outline count only for white space (a subset may keep empty
/// glyphs for those it dropped).
pub(crate) fn encoder(font: &Font<'_>, d: &FontData) -> Option<Encoder> {
    let simple = matches!(d.subtype.as_slice(), b"Type1" | b"MMType1" | b"TrueType" | b"OpenType");
    if !(simple || d.subtype == b"Type0" && d.identity) {
        return None;
    }
    let top: u32 = if simple { 0xFF } else { 0xFFFF };
    let mut map: FxHashMap<char, (Vec<u8>, f64)> = FxHashMap::default();
    for code in 0..=top {
        let gid = font.map_code(code);
        if gid == GlyphId::NOTDEF {
            continue;
        }
        let FontGlyph::Outline(o) = font.glyph(gid, code) else { continue };
        let c = match o.as_unicode() {
            Some(BfString::Char(c)) if c != '\0' => c,
            Some(BfString::String(s)) if s.chars().count() == 1 => s.chars().next().unwrap_or('\0'),
            _ => continue,
        };
        if map.contains_key(&c) {
            continue;
        }
        if !c.is_whitespace() && o.outline().elements().is_empty() {
            continue;
        }
        let adv = font.code_advance(code);
        let w = if d.horizontal { adv.x } else { adv.y };
        let bytes = if simple { vec![code as u8] } else { vec![(code >> 8) as u8, code as u8] };
        map.insert(c, (bytes, w));
    }
    (!map.is_empty()).then_some(Encoder { map })
}

/// The standard style closest to a font: monospaced, serif or sans serif
/// from its descriptor's flags and name, bold and italic from its flags,
/// weight, angle and name.
pub(crate) fn substitute_style(d: &FontData) -> FontStyle {
    let n = d.base.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    let fixed = d.flags & 1 != 0 || has(&["courier", "mono", "consol", "typewriter"]);
    let serif = !fixed && (d.flags & 2 != 0 || has(&["times", "serif", "georgia", "garamond", "roman", "cambria", "book", "minion"])) && !has(&["sans", "arial", "helvetica", "verdana", "calibri", "segoe"]);
    let bold = d.flags & (1 << 18) != 0 || d.weight >= 600.0 || has(&["bold", "black", "heavy", "semibold", "demi"]);
    let italic = d.flags & (1 << 6) != 0 || d.italic_angle.abs() > 0.5 || has(&["italic", "oblique"]);
    let family = if fixed {
        FontFamily::Courier
    } else if serif {
        FontFamily::Times
    } else {
        FontFamily::Helvetica
    };
    FontStyle { family, bold, italic }
}

/// The name of a substitute font for reports.
pub(crate) fn style_name(s: FontStyle, embedded: bool) -> String {
    if embedded {
        let family = match s.family {
            FontFamily::Helvetica => "sans serif",
            FontFamily::Times => "serif",
            FontFamily::Courier => "monospaced",
        };
        format!("a system {family} font{}{}", if s.bold { ", bold" } else { "" }, if s.italic { ", italic" } else { "" })
    } else {
        s.base_font().to_owned()
    }
}

/// A substitute font's dictionary as objects of the model (its program,
/// descriptor, CID font and /ToUnicode as new objects).
pub(crate) fn font_object(m: &mut Model<'_>, f: &pdfrust_annot::fonts::TextFont) -> u32 {
    use pdfrust_annot::obj::Obj as AObj;
    fn conv(o: &AObj) -> Obj {
        match o {
            AObj::Null | AObj::Stream(..) => Obj::Null,
            AObj::Bool(b) => Obj::Bool(*b),
            AObj::Int(i) => Obj::Int(*i),
            AObj::Real(r) => Obj::Real(*r),
            AObj::Str(s) => Obj::Str(s.clone()),
            AObj::Name(n) => Obj::Name(n.clone()),
            AObj::Array(a) => Obj::Arr(a.iter().map(conv).collect()),
            AObj::Dict(d) => Obj::Dict(Dict(d.0.iter().map(|(k, v)| (k.clone(), conv(v))).collect())),
            AObj::Ref(n, _) => Obj::Ref(*n),
        }
    }
    let dict = f.font_object(&mut |o| {
        let id = match &o {
            AObj::Stream(d, data) => {
                let dict = Dict(d.0.iter().map(|(k, v)| (k.clone(), conv(v))).collect());
                if d.get("Filter").is_some() {
                    m.add_stream(dict, data.clone())
                } else {
                    m.add_flate_stream(dict, data)
                }
            }
            o => m.add(conv(o)),
        };
        (id, 0)
    });
    m.add(conv(&dict))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(base: &str, flags: u32) -> FontData {
        FontData {
            readable: true,
            subtype: b"TrueType".to_vec(),
            base: base.into(),
            embedded: true,
            flags,
            weight: 0.0,
            italic_angle: 0.0,
            asc: 750.0,
            desc: -250.0,
            horizontal: true,
            identity: false,
        }
    }

    #[test]
    fn substitutes_keep_the_family_and_weight() {
        let s = substitute_style(&data("TimesNewRomanPS-BoldMT", 0));
        assert_eq!(s, FontStyle { family: FontFamily::Times, bold: true, italic: false });
        let s = substitute_style(&data("Calibri-Italic", 32));
        assert_eq!(s, FontStyle { family: FontFamily::Helvetica, bold: false, italic: true });
        let s = substitute_style(&data("SomeFont", 1));
        assert_eq!(s.family, FontFamily::Courier);
        let s = substitute_style(&data("Unknown", 2));
        assert_eq!(s.family, FontFamily::Times, "the serif flag");
        assert!(substitute_style(&data("X", 1 << 18)).bold);
    }
}
