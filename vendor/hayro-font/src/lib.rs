/*!
Parsing the fonts of PDF files.

This crate turns PDF font dictionaries, together with their embedded font programs,
into fonts that can map character codes to glyphs and draw the outlines of those glyphs.

## Safety
This crate forbids unsafe code via a crate-level attribute.

## Cargo features
- `embed-fonts`: Embed a light-weight set of fonts (around 240KB) that can be used as a
  substitute for the 14 PDF standard fonts.
*/

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use crate::cid::Type0Font;
use crate::generated::{
    glyph_names, mac_expert, mac_os_roman, mac_roman, standard, tex_glyph_names, win_ansi,
    zapf_dings,
};
use crate::true_type::TrueTypeFont;
use crate::type1::Type1Font;
use crate::util::{CacheKey, hash128};
use bitflags::bitflags;
use hayro_cmap::{BfString, CMap, CMapName, CharacterCollection};
use hayro_syntax::object::Name;
use hayro_syntax::object::dict::keys::SUBTYPE;
use hayro_syntax::object::dict::keys::*;
use hayro_syntax::object::{Dict, Stream};
use kurbo::{BezPath, Vec2};
use outline::OutlineFont;
use program::FontProgram;
use rustc_hash::FxHashMap;
use skrifa::ScalerFont;
use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt::Debug;
use std::ops::Deref;
use std::rc::Rc;
use std::sync::Arc;

mod cid;
mod fallback;
mod generated;
mod system;

use fallback::{GlyphFallback, UnicodeFont};
mod outline;
mod program;
mod standard_font;
mod true_type;
mod type1;
mod type3;
mod util;

pub use hayro_cmap;
pub use hayro_syntax;
pub use kurbo;
pub use outline::OutlineFontData;
pub use standard_font::StandardFont;
pub use type3::{Type3Font, Type3Glyph};

/// A callback function for resolving font queries.
///
/// The first argument is the raw data, the second argument is the index in case the font
/// is a TTC, otherwise it should be 0.
pub type FontResolverFn = Arc<dyn Fn(&FontQuery) -> Option<(FontData, u32)> + Send + Sync>;
/// A callback function for resolving cmap names to their files.
pub type CMapResolverFn = Arc<dyn Fn(CMapName<'_>) -> Option<&'static [u8]> + Send + Sync>;

/// A container for the bytes of a font file.
pub type FontData = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// The units per em that all outlines and metrics are scaled to.
pub const UNITS_PER_EM: f32 = 1000.0;

/// The ID of a glyph in a font.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GlyphId(u32);

impl GlyphId {
    /// The ID of the `.notdef` glyph.
    pub const NOTDEF: Self = Self(0);

    /// Create a new glyph ID.
    pub const fn new(id: u32) -> Self {
        Self(id)
    }

    /// Return the ID as a number.
    pub const fn to_u32(self) -> u32 {
        self.0
    }

    pub(crate) fn to_skrifa(self) -> skrifa::GlyphId {
        skrifa::GlyphId::new(self.0)
    }

    pub(crate) fn from_skrifa(glyph: skrifa::GlyphId) -> Self {
        Self(glyph.to_u32())
    }
}

/// A PDF font.
///
/// pdfrust: the second field is the per-glyph fallback of an unembedded
/// font (`None` for embedded fonts), see `fallback.rs`.
#[derive(Clone, Debug)]
pub struct Font<'a>(FontType<'a>, Option<Rc<GlyphFallback>>);

impl<'a> Font<'a> {
    /// Map a character code to a glyph.
    ///
    /// pdfrust: for an unembedded font, a glyph its font lacks comes from a
    /// fallback font (the glyph ID then refers to that font; [`Self::glyph`]
    /// returns the matching outline).
    pub fn map_code(&self, code: u32) -> GlyphId {
        let Some(fallback) = &self.1 else {
            return self.map_code_own(code);
        };
        match fallback.decided(code) {
            Some(Some((_, glyph))) => glyph,
            Some(None) => self.map_code_own(code),
            None => {
                let own = self.map_code_own(code);
                let wants = own == GlyphId::NOTDEF
                    || matches!(&self.0, FontType::Type0(t) if t.lacks_unicode_glyph(code));
                let c = wants
                    .then(|| match self.char_code_to_unicode(code) {
                        Some(BfString::Char(c)) => Some(c),
                        _ => None,
                    })
                    .flatten();
                match fallback.decide(code, c) {
                    Some((_, glyph)) => glyph,
                    None => own,
                }
            }
        }
    }

    fn char_code_to_unicode(&self, code: u32) -> Option<BfString> {
        match &self.0 {
            FontType::Type1(t) => t.char_code_to_unicode(code),
            FontType::TrueType(t) => t.char_code_to_unicode(code),
            FontType::Type0(t) => t.char_code_to_unicode(code),
            FontType::Type3(_) => None,
            FontType::Unicode(_) => char::from_u32(code).map(BfString::Char),
        }
    }

    /// pdfrust: whether this font is drawn with a per-glyph fallback (it is
    /// not embedded, or it is the font of a synthesized appearance).
    pub fn has_glyph_fallback(&self) -> bool {
        self.1.is_some()
    }

    /// pdfrust: the outline of the glyph `map_code` gives for `code`, and
    /// whether it comes from a fallback font. For tests and diagnostics.
    pub fn glyph_source(&self, code: u32) -> Option<(BezPath, bool)> {
        let glyph = self.map_code(code);
        match self.glyph(glyph, code) {
            FontGlyph::Outline(o) => {
                let fallback = self.1.as_ref().is_some_and(|f| f.hit(code).is_some());
                Some((o.outline(), fallback))
            }
            FontGlyph::Type3(_) => None,
        }
    }

    fn map_code_own(&self, code: u32) -> GlyphId {
        match &self.0 {
            FontType::Unicode(u) => u.map_code(code),
            FontType::Type1(f) => {
                debug_assert!(code <= u8::MAX as u32);

                f.map_code(code as u8)
            }
            FontType::TrueType(t) => {
                debug_assert!(code <= u8::MAX as u32);

                t.map_code(code as u8)
            }
            FontType::Type0(t) => t.map_code(code),
            FontType::Type3(t) => {
                debug_assert!(code <= u8::MAX as u32);

                t.map_code(code as u8)
            }
        }
    }

    /// Return the glyph that a glyph ID refers to.
    pub fn glyph(&self, glyph: GlyphId, char_code: u32) -> FontGlyph<'a> {
        let font = match &self.0 {
            FontType::Type1(t) => OutlineFont::Type1(t.clone()),
            FontType::TrueType(t) => OutlineFont::TrueType(t.clone()),
            FontType::Type0(t) => OutlineFont::Type0(t.clone()),
            FontType::Unicode(t) => OutlineFont::Unicode(t.clone()),
            FontType::Type3(t) => {
                return FontGlyph::Type3(Type3Glyph::new(t.clone(), glyph, char_code));
            }
        };

        // pdfrust: a glyph of a fallback font.
        if let Some(fallback) = &self.1
            && let Some((index, id)) = fallback.hit(char_code)
            && id == glyph
        {
            return FontGlyph::Outline(OutlineGlyph::with_program(
                font,
                fallback.program(index),
                glyph,
                char_code,
            ));
        }

        FontGlyph::Outline(OutlineGlyph::new(font, glyph, char_code))
    }

    /// Return the horizontal scale factor that stretches a glyph to the width the PDF
    /// font expects for it.
    pub fn glyph_stretch(&self, glyph: GlyphId, code: u32) -> f64 {
        // pdfrust: fallback glyphs are not stretched (the PDF widths still
        // position them).
        if let Some(fallback) = &self.1
            && fallback.hit(code).is_some_and(|(_, id)| id == glyph)
        {
            return 1.0;
        }
        match &self.0 {
            FontType::Type1(t) => t.glyph_stretch(glyph, code as u8),
            FontType::TrueType(t) => t.glyph_stretch(glyph, code as u8),
            FontType::Type0(t) => t.glyph_stretch(glyph, code),
            FontType::Type3(_) | FontType::Unicode(_) => 1.0,
        }
    }

    /// Return the advance of a character code.
    pub fn code_advance(&self, code: u32) -> Vec2 {
        match &self.0 {
            FontType::Unicode(u) => {
                // pdfrust: the advance of the glyph actually drawn.
                let glyph = self.map_code(code);
                let w = match self.1.as_ref().and_then(|f| f.hit(code)) {
                    Some((index, id)) => self
                        .1
                        .as_ref()
                        .and_then(|f| f.program(index).advance_width(id))
                        .unwrap_or(500.0),
                    None => u.advance(glyph, code),
                };
                Vec2::new(w as f64, 0.0)
            }
            FontType::Type1(t) => {
                debug_assert!(code <= u8::MAX as u32);

                Vec2::new(t.glyph_width(code as u8).unwrap_or(0.0) as f64, 0.0)
            }
            FontType::TrueType(t) => {
                debug_assert!(code <= u8::MAX as u32);

                Vec2::new(t.glyph_width(code as u8) as f64, 0.0)
            }
            FontType::Type0(t) => t.code_advance(code),
            FontType::Type3(t) => {
                debug_assert!(code <= u8::MAX as u32);

                Vec2::new(t.glyph_width(code) as f64, 0.0)
            }
        }
    }

    /// Return the displacement of the glyph origin of a character code.
    pub fn origin_displacement(&self, code: u32) -> Vec2 {
        match &self.0 {
            FontType::Type1(_) => Vec2::default(),
            FontType::TrueType(_) => Vec2::default(),
            FontType::Type0(t) => t.origin_displacement(code),
            FontType::Type3(_) | FontType::Unicode(_) => Vec2::default(),
        }
    }

    /// Read the next character code from a string, returning the code and its length.
    pub fn read_code(&self, bytes: &[u8], offset: usize) -> (u32, usize) {
        match &self.0 {
            FontType::Type1(_) => (bytes[offset] as u32, 1),
            FontType::TrueType(_) => (bytes[offset] as u32, 1),
            FontType::Type0(t) => t.read_code(bytes, offset),
            FontType::Type3(_) => (bytes[offset] as u32, 1),
            FontType::Unicode(_) => UnicodeFont::read_code(bytes, offset),
        }
    }

    /// Whether the font is written horizontally.
    pub fn is_horizontal(&self) -> bool {
        match &self.0 {
            FontType::Type1(_) => true,
            FontType::TrueType(_) => true,
            FontType::Type0(t) => t.is_horizontal(),
            FontType::Type3(_) | FontType::Unicode(_) => true,
        }
    }

    fn new(dict: &Dict<'a>, loader: &FontLoader<'_>) -> Option<Self> {
        let f_type = match dict.get::<Name<'_>>(SUBTYPE)?.deref() {
            TYPE1 | MM_TYPE1 => FontType::Type1(Rc::new(Type1Font::new(dict, loader)?)),
            // PDFBOX-5463: PDF viewers seem to accept OpenType as well.
            TRUE_TYPE | OPEN_TYPE => FontType::TrueType(Rc::new(TrueTypeFont::new(dict, loader)?)),
            TYPE0 => FontType::Type0(Rc::new(Type0Font::new(dict, loader)?)),
            TYPE3 => FontType::Type3(Rc::new(Type3Font::new(dict, loader.cmap_resolver)?)),
            _ => return None,
        };

        // pdfrust: the per-glyph fallback, for fonts drawn with a font the
        // document does not embed.
        let unembedded = match &f_type {
            FontType::Type1(t) => t.is_standard(),
            FontType::TrueType(t) => t.is_standard(),
            FontType::Type0(t) => t.is_fallback(),
            _ => false,
        };
        let fallback = unembedded.then(|| {
            let mut style = FallbackFontQuery::new(dict);
            if let FontType::Type0(t) = &f_type {
                style.character_collection = t.character_collection();
            }
            Rc::new(GlyphFallback::new(&loader.programs, &style))
        });

        Some(Self(f_type, fallback))
    }

    fn new_standard(standard_font: StandardFont, loader: &ProgramLoader<'_>) -> Option<Self> {
        let font = Type1Font::new_standard(standard_font, loader)?;
        let style = standard_style(standard_font);

        Some(Self(
            FontType::Type1(Rc::new(font)),
            Some(Rc::new(GlyphFallback::new(loader, &style))),
        ))
    }
}

/// pdfrust: the style of a standard font, as a fallback query.
fn standard_style(font: StandardFont) -> FallbackFontQuery {
    FallbackFontQuery {
        post_script_name: Some(font.postscript_name().to_string()),
        is_bold: font.is_bold(),
        font_weight: if font.is_bold() { 700 } else { 400 },
        is_italic: font.is_italic(),
        is_serif: font.is_serif(),
        is_fixed_pitch: font.is_monospace(),
        ..FallbackFontQuery::default()
    }
}

/// A cache for the fonts of a document and the font programs they use, so that each of
/// them is only loaded once.
#[derive(Clone, Default)]
pub struct FontCache<'a>(Rc<FontCacheInner<'a>>);

/// pdfrust: parsed font programs (embedded font files, decoded and parsed,
/// and the programs the font resolver returned), shared by any number of
/// [`FontCache`]s on any thread. A program is immutable once parsed, so a
/// document can keep one of these for all its pages; it saves decoding,
/// hashing and parsing the font files again for every page.
///
/// Keys: an embedded program by the object number of its font file stream, a
/// resolved one by the [`FontQuery`]. Both are only unique within one
/// document and for one font resolver, so never share one of these between
/// documents or between interpreters with different font resolvers.
#[derive(Clone, Default)]
pub struct FontPrograms(Arc<std::sync::Mutex<FxHashMap<u128, Option<FontProgram>>>>);

impl FontPrograms {
    /// Create a new, empty program cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// The number of cached programs (including fonts that failed to load).
    pub fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    /// Whether nothing is cached yet.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Drop every cached program (programs already handed out stay valid).
    pub fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
}

impl<'a> FontCache<'a> {
    /// Create a new, empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// pdfrust: create a new cache that takes font programs from `programs`
    /// and adds the ones it loads to it.
    pub fn with_programs(programs: &FontPrograms) -> Self {
        Self(Rc::new(FontCacheInner {
            fonts: RefCell::default(),
            programs: RefCell::default(),
            shared_programs: Some(programs.clone()),
        }))
    }

    /// Return the font described by a font dictionary.
    pub fn font(
        &self,
        dict: &Dict<'a>,
        font_resolver: &FontResolverFn,
        cmap_resolver: &CMapResolverFn,
    ) -> Option<Font<'a>> {
        let key = dict.cache_key();

        if let Some(font) = self.0.fonts.borrow().get(&key) {
            return font.clone();
        }

        let loader = FontLoader {
            programs: self.program_loader(font_resolver),
            cmap_resolver,
        };
        let font = Font::new(dict, &loader);
        self.0.fonts.borrow_mut().insert(key, font.clone());

        font
    }

    /// Return one of the 14 standard fonts.
    pub fn standard_font(
        &self,
        font: StandardFont,
        font_resolver: &FontResolverFn,
    ) -> Option<Font<'a>> {
        Font::new_standard(font, &self.program_loader(font_resolver))
    }

    /// pdfrust: a font for text the caller lays out itself, whose character
    /// codes are Unicode scalar values written as 4 bytes big-endian each
    /// (`<0000010D>` is `č`). Its glyphs come from what the resolver returns
    /// for `query` (for a [`FontQuery::Fallback`] that gets nothing, from
    /// the standard font its style picks) and, where that font has none,
    /// from the per-glyph fallback. Used for synthesized annotation
    /// appearances.
    pub fn unicode_font(&self, query: &FontQuery, font_resolver: &FontResolverFn) -> Option<Font<'a>> {
        let loader = self.program_loader(font_resolver);
        let (standard, style) = match query {
            FontQuery::Standard(s) => (Some(*s), standard_style(*s)),
            FontQuery::Fallback(f) => (None, f.clone()),
        };
        let (program, standard) = match loader.resolve(query) {
            Some(p) => (p, standard),
            None => {
                let FontQuery::Fallback(f) = query else {
                    return None;
                };
                let s = f.pick_standard_font();
                (loader.resolve(&FontQuery::Standard(s))?, Some(s))
            }
        };
        Some(Font(
            FontType::Unicode(Rc::new(UnicodeFont::new(program, standard))),
            Some(Rc::new(GlyphFallback::new(&loader, &style))),
        ))
    }

    fn program_loader<'l>(&'l self, font_resolver: &'l FontResolverFn) -> ProgramLoader<'l> {
        ProgramLoader {
            font_resolver,
            cache: &self.0.programs,
            shared: self.0.shared_programs.as_ref(),
        }
    }
}

/// A cache for hinting font programs.
#[derive(Clone, Default)]
pub struct HintingCache(Rc<RefCell<HintedScalers>>);

impl HintingCache {
    /// Create a new, empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn get_or_insert_with(
        &self,
        program: u128,
        ppem: f32,
        f: impl FnOnce() -> Option<ScalerFont>,
    ) -> Option<Rc<ScalerFont>> {
        let key = (program, ppem.to_bits());

        if let Some(scaler) = self.0.borrow().get(&key) {
            return scaler.clone();
        }

        let scaler = f().map(Rc::new);
        self.0.borrow_mut().insert(key, scaler.clone());

        scaler
    }
}

/// A glyph of a [`Font`].
#[derive(Clone, Debug)]
pub enum FontGlyph<'a> {
    /// A glyph defined by an outline.
    Outline(OutlineGlyph),
    /// A glyph of a Type 3 font, defined by a content stream of the font.
    Type3(Type3Glyph<'a>),
}

/// A glyph defined by an outline.
#[derive(Clone, Debug)]
pub struct OutlineGlyph {
    id: GlyphId,
    program: FontProgram,
    hidden: bool,
    font: OutlineFont,
    char_code: u32,
}

impl OutlineGlyph {
    /// Return the outline of the glyph, assuming an upem value of 1000.
    pub fn outline(&self) -> BezPath {
        if self.hidden {
            BezPath::new()
        } else {
            self.program.outline(self.id)
        }
    }

    /// Return the outline of the glyph hinted at `ppem`, or `None` if its font can't be hinted.
    pub fn hinted_outline(&self, ppem: f32, cache: &HintingCache) -> Option<BezPath> {
        if self.hidden {
            return Some(BezPath::new());
        }

        self.program.hinted_outline(self.id, ppem, cache)
    }

    /// Return the identifier of the glyph. You can use this to calculate the cache key
    /// for the outline of the glyph.
    pub fn identifier(&self) -> GlyphIdentifier {
        GlyphIdentifier {
            program: self.program.clone(),
            glyph: (!self.hidden).then_some(self.id),
        }
    }

    /// Returns the Unicode code point for this glyph, if available.
    pub fn as_unicode(&self) -> Option<BfString> {
        self.font.char_code_to_unicode(self.char_code)
    }

    /// Get raw font bytes and metadata for downstream use.
    ///
    /// Returns `None` for Type1 fonts.
    pub fn font_data(&self) -> Option<OutlineFontData> {
        self.font.font_data()
    }

    /// Get the glyph ID within the font.
    pub fn glyph_id(&self) -> GlyphId {
        self.id
    }

    /// Get the original character code that selected this glyph.
    pub fn char_code(&self) -> u32 {
        self.char_code
    }

    /// Get the advance width for this glyph.
    ///
    /// The advance width is how far to move horizontally after drawing
    /// this glyph before drawing the next one.
    pub fn advance_width(&self) -> Option<f32> {
        self.font.glyph_advance_width(self.char_code)
    }

    fn new(font: OutlineFont, id: GlyphId, char_code: u32) -> Self {
        Self {
            id,
            program: font.program(),
            hidden: id == GlyphId::NOTDEF && font.hides_notdef(),
            font,
            char_code,
        }
    }

    /// pdfrust: a glyph of `program` (a fallback font) standing for
    /// `char_code` of `font`.
    fn with_program(font: OutlineFont, program: FontProgram, id: GlyphId, char_code: u32) -> Self {
        Self {
            id,
            program,
            hidden: false,
            font,
            char_code,
        }
    }
}

/// An identifier that uniquely identifies the outline of a glyph, for caching purposes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GlyphIdentifier {
    program: FontProgram,
    glyph: Option<GlyphId>,
}

impl GlyphIdentifier {
    /// Return the cache key of the glyph.
    pub fn cache_key(&self) -> u128 {
        hash128(self)
    }
}

/// A query for a font.
#[derive(Hash)]
pub enum FontQuery {
    /// A query for one of the 14 PDF standard fonts.
    Standard(StandardFont),
    /// A query for a font that is not embedded in the PDF file.
    ///
    /// Note that this type of query is currently not supported,
    /// but will be implemented in the future.
    Fallback(FallbackFontQuery),
}

/// A query for a font with specific properties.
///
/// pdfrust: three kinds of query use this type (see the README):
/// * an unembedded CID font (as upstream): `simple == false`,
///   `fallback_script == None`;
/// * an unembedded simple font (`Type1`, `TrueType`, `MMType1` whose name is
///   not one of the 14 standard fonts): `simple == true`. Its glyphs are
///   looked up by glyph name and Unicode, its `/Widths` position them (the
///   glyphs are not stretched). Returning `None` gives the standard-font
///   substitute upstream used (stretched to `/Widths`);
/// * a per-glyph fallback: `fallback_script == Some(..)`, for characters the
///   chosen font of an unembedded font (or of a synthesized annotation
///   appearance) has no glyph for. Only the style fields are set (no names).
#[derive(Debug, Clone)]
pub struct FallbackFontQuery {
    /// The postscript name of the font.
    pub post_script_name: Option<String>,
    /// The name of the font.
    pub font_name: Option<String>,
    /// The family of the font.
    pub font_family: Option<String>,
    /// The stretch of the font.
    pub font_stretch: FontStretch,
    /// The weight of the font.
    pub font_weight: u32,
    /// Whether the font is monospaced.
    pub is_fixed_pitch: bool,
    /// Whether the font is serif.
    pub is_serif: bool,
    /// Whether the font is italic.
    pub is_italic: bool,
    /// Whether the font is bold.
    pub is_bold: bool,
    /// Whether the font is small cap.
    pub is_small_cap: bool,
    /// The character collection (registry/ordering) if this is a CID font.
    pub character_collection: Option<CharacterCollection>,
    /// pdfrust: `/Flags` Symbolic (bit 3) set and Nonsymbolic (bit 6) not:
    /// the font uses its own character set (e.g. Wingdings).
    pub is_symbolic: bool,
    /// pdfrust: `/Flags` Script (bit 4): a cursive / handwriting face.
    pub is_script: bool,
    /// pdfrust: `/ItalicAngle` of the font descriptor (0 if absent).
    pub italic_angle: f32,
    /// pdfrust: the query is for an unembedded simple font (see the type's
    /// documentation).
    pub simple: bool,
    /// pdfrust: for `simple` queries, the characters the font's encoding
    /// (base encoding and `/Differences`) can show, sorted and without
    /// duplicates, so a resolver can prefer a font covering them (empty for
    /// a symbolic font without a known encoding).
    pub needed_chars: Vec<char>,
    /// pdfrust: a per-glyph fallback query: a font covering this script is
    /// wanted (see the type's documentation).
    pub fallback_script: Option<FallbackScript>,
}

// pdfrust: by hand because of the `f32` (hashed by its bits). The hash is
// the key of resolved programs in `FontPrograms`.
impl std::hash::Hash for FallbackFontQuery {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.post_script_name.hash(state);
        self.font_name.hash(state);
        self.font_family.hash(state);
        self.font_stretch.hash(state);
        self.font_weight.hash(state);
        self.is_fixed_pitch.hash(state);
        self.is_serif.hash(state);
        self.is_italic.hash(state);
        self.is_bold.hash(state);
        self.is_small_cap.hash(state);
        self.character_collection.hash(state);
        self.is_symbolic.hash(state);
        self.is_script.hash(state);
        self.italic_angle.to_bits().hash(state);
        self.simple.hash(state);
        self.needed_chars.hash(state);
        self.fallback_script.hash(state);
    }
}

/// pdfrust: the script of a character a font has no glyph for, for the
/// per-glyph fallback ([`FallbackFontQuery::fallback_script`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FallbackScript {
    /// Latin letters, digits and punctuation (also Latin Extended, IPA,
    /// combining marks, general punctuation, currency).
    Latin,
    /// Greek and Coptic.
    Greek,
    /// Cyrillic.
    Cyrillic,
    /// Armenian.
    Armenian,
    /// Hebrew.
    Hebrew,
    /// Arabic (and its supplements and presentation forms).
    Arabic,
    /// Devanagari and the other Indic scripts (Bengali ... Malayalam).
    Indic,
    /// Thai and Lao.
    Thai,
    /// Han ideographs (CJK unified ideographs, CJK symbols, full-width forms).
    Han,
    /// Japanese kana.
    Kana,
    /// Korean Hangul.
    Hangul,
    /// Emoji (pictographs, emoticons, transport, flags).
    Emoji,
    /// Other symbols (arrows, mathematical operators, box drawing, shapes,
    /// dingbats, technical symbols).
    Symbols,
    /// Anything else: a font with wide coverage.
    Other,
}

impl FallbackScript {
    /// The script of `c`.
    pub fn of(c: char) -> Self {
        match c as u32 {
            0x0000..=0x036F | 0x1D00..=0x1EFF | 0x2000..=0x20CF | 0x2C60..=0x2C7F
            | 0xA720..=0xA7FF | 0xFB00..=0xFB06 => Self::Latin,
            0x0370..=0x03FF | 0x1F00..=0x1FFF => Self::Greek,
            0x0400..=0x052F | 0x1C80..=0x1C8F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F => {
                Self::Cyrillic
            }
            0x0530..=0x058F | 0xFB13..=0xFB17 => Self::Armenian,
            0x0590..=0x05FF | 0xFB1D..=0xFB4F => Self::Hebrew,
            0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF
            | 0xFE70..=0xFEFF => Self::Arabic,
            0x0900..=0x0DFF | 0xA8E0..=0xA8FF => Self::Indic,
            0x0E00..=0x0EFF => Self::Thai,
            0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF65..=0xFF9F => Self::Kana,
            0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7FF => {
                Self::Hangul
            }
            0x2E80..=0x303F | 0x3190..=0x31EF | 0x3200..=0x9FFF | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F | 0xFF00..=0xFF64 | 0xFFA0..=0xFFEF | 0x20000..=0x3FFFF => {
                Self::Han
            }
            0x1F000..=0x1FAFF | 0x2600..=0x26FF | 0xFE0F => Self::Emoji,
            0x20D0..=0x25FF | 0x2700..=0x2BFF | 0x2E00..=0x2E7F | 0x1D400..=0x1D7FF => {
                Self::Symbols
            }
            _ => Self::Other,
        }
    }

    /// The scripts tried for a character of this script, in order.
    pub(crate) fn chain(self) -> &'static [Self] {
        match self {
            Self::Emoji => &[Self::Emoji, Self::Symbols, Self::Other],
            Self::Symbols => &[Self::Symbols, Self::Emoji, Self::Other],
            Self::Other => &[Self::Other],
            Self::Latin => &[Self::Latin, Self::Other],
            Self::Greek => &[Self::Greek, Self::Other],
            Self::Cyrillic => &[Self::Cyrillic, Self::Other],
            Self::Armenian => &[Self::Armenian, Self::Other],
            Self::Hebrew => &[Self::Hebrew, Self::Other],
            Self::Arabic => &[Self::Arabic, Self::Other],
            Self::Indic => &[Self::Indic, Self::Other],
            Self::Thai => &[Self::Thai, Self::Other],
            Self::Han => &[Self::Han, Self::Other],
            Self::Kana => &[Self::Kana, Self::Han, Self::Other],
            Self::Hangul => &[Self::Hangul, Self::Other],
        }
    }
}

impl FallbackFontQuery {
    /// pdfrust: the query upstream builds for a font dictionary (names from
    /// `/BaseFont` and the descriptor, style from the descriptor), for
    /// callers that pick a font by a dictionary they do not draw with (e.g.
    /// a form's `/DR` font for a synthesized appearance).
    pub fn from_font_dict(dict: &Dict<'_>) -> Self {
        Self::new(dict)
    }

    pub(crate) fn new(dict: &Dict<'_>) -> Self {
        let post_script_name = dict
            .get::<Name<'_>>(BASE_FONT)
            .map(|n| strip_subset_prefix(n.as_str()).to_string());

        let mut data = Self {
            post_script_name,
            ..Default::default()
        };

        if let Some(descriptor) = dict.get::<Dict<'_>>(FONT_DESC) {
            // pdfrust: `/FontName` is a key of the descriptor (upstream read
            // it from the font dictionary, so it was always `None`).
            data.font_name = descriptor
                .get::<Name<'_>>(FONT_NAME)
                .map(|n| strip_subset_prefix(n.as_str()).to_string());
            data.font_family = descriptor
                .get::<hayro_syntax::object::String<'_>>(FONT_FAMILY)
                .map(|s| String::from_utf8_lossy(s.as_ref()).into_owned())
                .or_else(|| {
                    descriptor
                        .get::<Name<'_>>(FONT_FAMILY)
                        .map(|n| n.as_str().to_string())
                });
            data.font_stretch = descriptor
                .get::<Name<'_>>(FONT_STRETCH)
                .map(|n| FontStretch::from_string(n.as_str()))
                .unwrap_or(FontStretch::Normal);
            data.font_weight = descriptor.get::<u32>(FONT_WEIGHT).unwrap_or(400);
            data.italic_angle = descriptor
                .get::<f32>(ITALIC_ANGLE)
                .filter(|a| a.is_finite())
                .unwrap_or(0.0);

            if let Some(flags) = descriptor
                .get::<u32>(FLAGS)
                .map(FontFlags::from_bits_truncate)
            {
                data.is_serif = flags.contains(FontFlags::SERIF);
                data.is_italic = flags.contains(FontFlags::ITALIC);
                data.is_small_cap = flags.contains(FontFlags::SMALL_CAP);
                // pdfrust: the other flags (upstream never set these).
                data.is_fixed_pitch = flags.contains(FontFlags::FIXED_PITCH);
                data.is_script = flags.contains(FontFlags::SCRIPT);
                data.is_symbolic = flags.contains(FontFlags::SYMBOLIC)
                    && !flags.contains(FontFlags::NON_SYMBOLIC);
                data.is_bold |= flags.contains(FontFlags::FORCE_BOLD);
            }
            data.is_bold |= data.font_weight >= 600;
            data.is_italic |= data.italic_angle != 0.0;
        }

        data.is_italic |= data
            .post_script_name
            .as_ref()
            .is_some_and(|s| s.contains("Italic"));

        data.is_bold |= data
            .post_script_name
            .as_ref()
            .is_some_and(|s| s.contains("Bold"));

        data
    }

    /// Do a best-effort fallback to the 14 standard fonts based on the query.
    pub fn pick_standard_font(&self) -> StandardFont {
        if self.is_fixed_pitch {
            match (self.is_bold, self.is_italic) {
                (true, true) => StandardFont::CourierBoldOblique,
                (true, false) => StandardFont::CourierBold,
                (false, true) => StandardFont::CourierOblique,
                (false, false) => StandardFont::Courier,
            }
        } else if !self.is_serif {
            match (self.is_bold, self.is_italic) {
                (true, true) => StandardFont::HelveticaBoldOblique,
                (true, false) => StandardFont::HelveticaBold,
                (false, true) => StandardFont::HelveticaOblique,
                (false, false) => StandardFont::Helvetica,
            }
        } else {
            match (self.is_bold, self.is_italic) {
                (true, true) => StandardFont::TimesBoldItalic,
                (true, false) => StandardFont::TimesBold,
                (false, true) => StandardFont::TimesItalic,
                (false, false) => StandardFont::TimesRoman,
            }
        }
    }
}

impl Default for FallbackFontQuery {
    fn default() -> Self {
        Self {
            post_script_name: None,
            font_name: None,
            font_family: None,
            font_stretch: FontStretch::Normal,
            font_weight: 400,
            is_fixed_pitch: false,
            is_serif: false,
            is_italic: false,
            is_bold: false,
            is_small_cap: false,
            character_collection: None,
            is_symbolic: false,
            is_script: false,
            italic_angle: 0.0,
            simple: false,
            needed_chars: Vec::new(),
            fallback_script: None,
        }
    }
}

/// The font stretch.
#[derive(Debug, Copy, Clone, Hash, PartialEq, Eq)]
pub enum FontStretch {
    /// Normal.
    Normal,
    /// Ultra condensed.
    UltraCondensed,
    /// Extra condensed.
    ExtraCondensed,
    /// Condensed.
    Condensed,
    /// Semi condensed.
    SemiCondensed,
    /// Semi expanded.
    SemiExpanded,
    /// Expanded.
    Expanded,
    /// Extra expanded.
    ExtraExpanded,
    /// Ultra expanded.
    UltraExpanded,
}

impl FontStretch {
    fn from_string(s: &str) -> Self {
        match s {
            "UltraCondensed" => Self::UltraCondensed,
            "ExtraCondensed" => Self::ExtraCondensed,
            "Condensed" => Self::Condensed,
            "SemiCondensed" => Self::SemiCondensed,
            "SemiExpanded" => Self::SemiExpanded,
            "Expanded" => Self::Expanded,
            "ExtraExpanded" => Self::ExtraExpanded,
            "UltraExpanded" => Self::UltraExpanded,
            _ => Self::Normal,
        }
    }
}

#[derive(Default)]
struct FontCacheInner<'a> {
    fonts: RefCell<FxHashMap<u128, Option<Font<'a>>>>,
    programs: ProgramMap,
    /// pdfrust: the second level behind `programs`, if any.
    shared_programs: Option<FontPrograms>,
}

type ProgramMap = RefCell<FxHashMap<u128, Option<FontProgram>>>;
type HintedScalers = FxHashMap<(u128, u32), Option<Rc<ScalerFont>>>;

pub(crate) struct FontLoader<'l> {
    pub(crate) programs: ProgramLoader<'l>,
    pub(crate) cmap_resolver: &'l CMapResolverFn,
}

pub(crate) struct ProgramLoader<'l> {
    font_resolver: &'l FontResolverFn,
    cache: &'l ProgramMap,
    shared: Option<&'l FontPrograms>,
}

impl ProgramLoader<'_> {
    pub(crate) fn load(&self, stream: &Stream<'_>) -> Option<FontProgram> {
        let key = hash128(&("font program", stream.cache_key()));

        self.get_or_insert_with(key, || {
            FontProgram::new(Arc::new(stream.decoded_data().ok()?.into_owned()), 0)
        })
    }

    pub(crate) fn resolve(&self, query: &FontQuery) -> Option<FontProgram> {
        let key = hash128(&("resolved font program", query));

        self.get_or_insert_with(key, || {
            let (data, index) = (self.font_resolver)(query)?;
            FontProgram::new(data, index)
        })
    }

    fn get_or_insert_with(
        &self,
        key: u128,
        f: impl FnOnce() -> Option<FontProgram>,
    ) -> Option<FontProgram> {
        if let Some(program) = self.cache.borrow().get(&key) {
            return program.clone();
        }

        // pdfrust: then the shared cache. Its lock is not held while a
        // program is loaded, so two threads may load the same program at the
        // same time; both get equal programs and one of them is kept.
        if let Some(shared) = self.shared
            && let Some(program) = shared.0.lock().unwrap().get(&key)
        {
            let program = program.clone();
            self.cache.borrow_mut().insert(key, program.clone());
            return program;
        }

        let program = f();
        self.cache.borrow_mut().insert(key, program.clone());
        if let Some(shared) = self.shared {
            shared.0.lock().unwrap().entry(key).or_insert_with(|| program.clone());
        }

        program
    }
}

#[derive(Clone, Debug)]
enum FontType<'a> {
    Type1(Rc<Type1Font>),
    TrueType(Rc<TrueTypeFont>),
    Type0(Rc<Type0Font>),
    Type3(Rc<Type3Font<'a>>),
    /// pdfrust: see [`FontCache::unicode_font`].
    Unicode(Rc<UnicodeFont>),
}

#[derive(Debug)]
enum Encoding {
    Standard,
    MacRoman,
    WinAnsi,
    MacExpert,
    BuiltIn,
}

impl Encoding {
    fn map_code(&self, code: u8) -> Option<&'static str> {
        if code == 0 {
            return Some(".notdef");
        }
        match self {
            Self::Standard => standard::get(code),
            Self::MacRoman => mac_roman::get(code).or_else(|| mac_os_roman::get(code)),
            Self::WinAnsi => win_ansi::get(code),
            Self::MacExpert => mac_expert::get(code),
            Self::BuiltIn => None,
        }
    }
}

bitflags! {
    /// Bitflags describing various characteristics of fonts.
    #[derive(Debug)]
    pub(crate) struct FontFlags: u32 {
        const FIXED_PITCH = 1 << 0;
        const SERIF = 1 << 1;
        const SYMBOLIC = 1 << 2;
        const SCRIPT = 1 << 3;
        const NON_SYMBOLIC = 1 << 5;
        const ITALIC = 1 << 6;
        const ALL_CAP = 1 << 16;
        const SMALL_CAP = 1 << 17;
        const FORCE_BOLD = 1 << 18;
    }
}

pub(crate) fn stretch_factor(expected_width: f32, actual_width: f32) -> f64 {
    if actual_width != 0.0 && actual_width != expected_width {
        f64::from(expected_width / actual_width)
    } else {
        1.0
    }
}

/// Strip the 6-character subset prefix from a PostScript font name.
///
/// PDF subset fonts use names like "ABCDEF+TimesNewRoman". This function
/// returns `TimesNewRoman` from such a name, or the original name if no
/// valid prefix is found.
pub(crate) fn strip_subset_prefix(name: &str) -> &str {
    match name.split_once('+') {
        Some((prefix, rest)) if prefix.len() == 6 => rest,
        _ => name,
    }
}

/// Convert a glyph name to its Unicode value, if possible, as described in the Adobe Glyph List
/// Specification (<https://github.com/adobe-type-tools/agl-specification>), with the AGL
/// extended by glyph names used in the Computer Modern and AMS fonts.
pub(crate) fn glyph_name_to_unicode(name: &str, is_zapf_dingbats: bool) -> Option<BfString> {
    let base = name.split('.').next().unwrap_or_default();
    let mut out = String::new();

    for component in base.split('_') {
        if let Some(c) = is_zapf_dingbats
            .then(|| zapf_dings::glyph_name_to_unicode(component))
            .flatten()
        {
            out.push(c);
        } else if let Some(unicode_str) =
            glyph_names::get(component).or_else(|| tex_glyph_names::get(component))
        {
            out.push_str(unicode_str);
        } else if let Some(unicode_str) = uni_component(component) {
            out.push_str(&unicode_str);
        } else if let Some(c) = u_component(component) {
            out.push(c);
        }
    }

    bf_string_from_str(&out)
}

fn uni_component(component: &str) -> Option<String> {
    let digits = component.strip_prefix("uni")?.as_bytes();

    if digits.is_empty() || digits.len() % 4 != 0 {
        return None;
    }

    digits
        .as_chunks::<4>()
        .0
        .iter()
        .map(|group| char::from_u32(parse_uppercase_hex(group)?))
        .collect()
}

fn u_component(component: &str) -> Option<char> {
    let digits = component.strip_prefix('u')?.as_bytes();

    if !(4..=6).contains(&digits.len()) {
        return None;
    }

    char::from_u32(parse_uppercase_hex(digits)?)
}

fn parse_uppercase_hex(digits: &[u8]) -> Option<u32> {
    digits.iter().try_fold(0_u32, |value, digit| {
        let digit = match digit {
            b'0'..=b'9' => digit - b'0',
            b'A'..=b'F' => digit - b'A' + 10,
            _ => return None,
        };

        Some(value * 16 + u32::from(digit))
    })
}

fn bf_string_from_str(s: &str) -> Option<BfString> {
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Some(BfString::Char(c)),
        (Some(_), Some(_)) => Some(BfString::String(s.to_string())),
        (None, _) => None,
    }
}

pub(crate) fn unicode_from_name(name: &str) -> Option<char> {
    let convert = |input: &str| u32::from_str_radix(input, 16).ok().and_then(char::from_u32);

    name.starts_with("uni")
        .then(|| name.get(3..).and_then(convert))
        .or_else(|| {
            name.starts_with("u")
                .then(|| name.get(1..).and_then(convert))
        })
        .flatten()
}

pub(crate) fn read_to_unicode(dict: &Dict<'_>, cmap_resolver: &CMapResolverFn) -> Option<CMap> {
    dict.get::<Stream<'_>>(TO_UNICODE)
        .and_then(|s| s.decoded_data().ok())
        // See PDFJS-11915, where `Identity-H` is used for `ToUnicode`. I don't
        // believe it's valid, but at least mupdf seems to be able to deal with it.
        .or_else(|| {
            dict.get::<Name<'_>>(TO_UNICODE)
                .and_then(|name| (cmap_resolver)(CMapName::from_bytes(name.as_ref())))
                .map(|d| Cow::Owned(d.to_vec()))
        })
        .and_then(|data| {
            let cmap_resolver = cmap_resolver.clone();
            CMap::parse(&data, move |name| (cmap_resolver)(name))
        })
}

// When mapping to glyphs, some fonts might only have a glyph for the "normalized"
// name.
pub(crate) fn normalized_glyph_name(mut name: &str) -> &str {
    if name == "nbspace" {
        name = "space";
    }

    if name == "sfthyphen" {
        name = "hyphen";
    }

    name
}

#[cfg(test)]
mod tests {
    use super::glyph_name_to_unicode;
    use hayro_cmap::BfString;

    fn map(name: &str) -> Option<String> {
        glyph_name_to_unicode(name, false).map(|unicode| match unicode {
            BfString::Char(c) => c.to_string(),
            BfString::String(s) => s,
        })
    }

    #[test]
    fn agl_specification_examples() {
        assert_eq!(map("Lcommaaccent").as_deref(), Some("\u{013B}"));
        assert_eq!(map("uni20AC0308").as_deref(), Some("\u{20AC}\u{0308}"));
        assert_eq!(map("u1040C").as_deref(), Some("\u{1040C}"));
        assert_eq!(map("uniD801DC0C"), None);
        assert_eq!(map("uni20ac"), None);
        assert_eq!(
            map("Lcommaaccent_uni20AC0308_u1040C.alternate").as_deref(),
            Some("\u{013B}\u{20AC}\u{0308}\u{1040C}")
        );
        assert_eq!(map("foo"), None);
        assert_eq!(map(".notdef"), None);
    }

    #[test]
    fn components() {
        assert_eq!(map("dalethatafpatah").as_deref(), Some("\u{05D3}\u{05B2}"));
        assert_eq!(map("hyphen.case").as_deref(), Some("-"));
        assert_eq!(map("f_f_l").as_deref(), Some("ffl"));
        assert_eq!(map("f_g102").as_deref(), Some("f"));
        assert_eq!(map("uni000A0020").as_deref(), Some("\n "));
        assert_eq!(map("u41"), None);
        assert_eq!(map("u110000"), None);
    }
}
