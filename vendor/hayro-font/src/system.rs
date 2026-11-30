//! pdfrust: unembedded simple fonts (`Type1`, `TrueType`) drawn with the
//! font the resolver supplies for their real name and style (an installed
//! font), instead of always one of the 14 standard substitutes.
//!
//! Glyphs are selected through the encoding: character code -> glyph name
//! (`/Differences`, else the base encoding: WinAnsi, MacRoman, MacExpert,
//! Standard; StandardEncoding for a nonsymbolic font without one) -> Unicode
//! (Adobe Glyph List, `uniXXXX`) -> the font's `cmap`; then the glyph name in
//! the font's own `post` / CFF names; for symbolic fonts the code itself in
//! a (3,0) symbol or (1,0) Macintosh subtable (as for embedded symbolic
//! TrueType fonts), then as a Latin-1 character. Advances are the PDF's
//! `/Widths` (else `/MissingWidth`; without a `/Widths` array the standard
//! font metrics when the name looks like one, else the font's own advance);
//! glyphs are not stretched to them.

use crate::generated::{mac_os_roman, mac_roman, standard};
use crate::program::{CmapPlatform, FontProgram};
use crate::standard_font::{StandardFont, select_standard_font};
use crate::true_type::{Width, read_encoding, read_widths};
use crate::{
    Encoding, FallbackFontQuery, FontQuery, GlyphId, ProgramLoader, glyph_name_to_unicode,
    normalized_glyph_name,
};
use hayro_cmap::BfString;
use hayro_syntax::object::Dict;
use hayro_syntax::object::dict::keys::FONT_DESC;
use rustc_hash::FxHashMap;

/// The encoding part of an unembedded simple font.
#[derive(Debug)]
struct Names {
    encoding: Encoding,
    differences: FxHashMap<u8, String>,
    symbolic: bool,
    is_zapf_dingbats: bool,
}

impl Names {
    fn code_to_name(&self, code: u8) -> Option<&str> {
        if let Some(name) = self.differences.get(&code) {
            return Some(name);
        }
        match self.encoding {
            Encoding::BuiltIn if self.symbolic => None,
            // No (known) base encoding: StandardEncoding (9.6.5).
            Encoding::BuiltIn => standard::get(code),
            _ => self.encoding.map_code(code),
        }
    }

    fn unicode(&self, code: u8) -> Option<BfString> {
        self.code_to_name(code)
            .and_then(|name| glyph_name_to_unicode(name, self.is_zapf_dingbats))
    }
}

#[derive(Debug)]
pub(crate) struct SystemKind {
    pub(crate) program: FontProgram,
    names: Names,
    widths: Vec<Width>,
    missing_width: f32,
    standard_font: Option<StandardFont>,
    code_to_glyph: Box<[GlyphId; 256]>,
}

impl SystemKind {
    /// `None` if the resolver has no font for this one (the caller then
    /// uses the standard-font substitute).
    pub(crate) fn new(dict: &Dict<'_>, loader: &ProgramLoader<'_>) -> Option<Self> {
        let descriptor = dict.get::<Dict<'_>>(FONT_DESC).unwrap_or_default();
        let (widths, missing_width) = read_widths(dict, &descriptor)?;
        let (encoding, differences) = read_encoding(dict);
        let mut query = FallbackFontQuery::new(dict);
        query.simple = true;
        let standard_font = select_standard_font(dict, &descriptor).map(|(f, _)| f);
        let names = Names {
            encoding,
            differences,
            symbolic: query.is_symbolic,
            is_zapf_dingbats: matches!(standard_font, Some(StandardFont::ZapfDingBats)),
        };

        let mut chars: Vec<char> = (0..=255u8)
            .filter_map(|code| match names.unicode(code) {
                Some(BfString::Char(c)) if !c.is_control() => Some(c),
                _ => None,
            })
            .collect();
        chars.sort_unstable();
        chars.dedup();
        query.needed_chars = chars;

        let program = loader.resolve(&FontQuery::Fallback(query))?;
        let mut kind = Self {
            program,
            names,
            widths,
            missing_width,
            standard_font,
            code_to_glyph: Box::new([GlyphId::NOTDEF; 256]),
        };
        let program = kind.program.clone();
        let subtables = program.cmap_subtables();
        kind.code_to_glyph = Box::new(std::array::from_fn(|code| {
            kind.lookup_glyph(code as u8, &subtables)
        }));

        Some(kind)
    }

    fn code_to_name(&self, code: u8) -> Option<&str> {
        self.names.code_to_name(code)
    }

    fn lookup_glyph(&self, code: u8, subtables: &[crate::program::CmapSubtable<'_>]) -> GlyphId {
        let found = |g: Option<GlyphId>| g.filter(|g| *g != GlyphId::NOTDEF);
        if let Some(name) = self.code_to_name(code) {
            if name == ".notdef" {
                return GlyphId::NOTDEF;
            }
            if let Some(BfString::Char(c)) = glyph_name_to_unicode(name, self.names.is_zapf_dingbats)
                && let Some(g) = found(self.program.cmap_glyph(c))
            {
                return g;
            }
            if let Some(g) = found(self.program.glyph_by_name(name))
                .or_else(|| found(self.program.glyph_by_name(normalized_glyph_name(name))))
            {
                return g;
            }
            // A Macintosh-only font (no Unicode subtable).
            for subtable in subtables {
                if subtable.platform() == CmapPlatform::Macintosh
                    && subtable.encoding_id() == 0
                    && let Some(g) = found(
                        mac_os_roman::get_inverse(name)
                            .or_else(|| mac_roman::get_inverse(name))
                            .and_then(|c| subtable.map(u32::from(c))),
                    )
                {
                    return g;
                }
            }
        }
        // The code itself, as for embedded symbolic TrueType fonts.
        for subtable in subtables {
            let g = match (subtable.platform(), subtable.encoding_id()) {
                (CmapPlatform::Windows, 0) => [0x0000_u32, 0xF000, 0xF100, 0xF200]
                    .into_iter()
                    .find_map(|offset| found(subtable.map(u32::from(code) + offset))),
                (CmapPlatform::Macintosh, 0) if self.names.symbolic => {
                    found(subtable.map(u32::from(code)))
                }
                _ => None,
            };
            if g.is_some() {
                return g.unwrap();
            }
        }
        // A symbolic font without names: the code as a Latin-1 character.
        if self.names.symbolic
            && code >= 0x20
            && let Some(g) = crate::fallback::glyph_for_char(&self.program, char::from(code))
        {
            return g;
        }
        GlyphId::NOTDEF
    }

    pub(crate) fn map_code(&self, code: u8) -> GlyphId {
        self.code_to_glyph[code as usize]
    }

    pub(crate) fn glyph_width(&self, code: u8) -> Option<f32> {
        match self.widths.get(code as usize).copied() {
            Some(Width::Value(w)) => Some(w),
            Some(Width::Missing) => Some(self.missing_width),
            None => self
                .standard_font
                .and_then(|sf| self.code_to_name(code).and_then(|n| sf.get_width(n)))
                .or_else(|| self.program.advance_width(self.map_code(code))),
        }
    }

    pub(crate) fn char_code_to_unicode(&self, code: u8) -> Option<BfString> {
        self.names.unicode(code).or_else(|| {
            let glyph = self.map_code(code);
            (glyph != GlyphId::NOTDEF)
                .then(|| self.program.glyph_unicode(glyph))
                .flatten()
                .map(BfString::Char)
        })
    }

    pub(crate) fn weight(&self) -> Option<u32> {
        self.program.weight()
    }

    pub(crate) fn is_italic(&self) -> bool {
        self.program.is_italic()
    }

    pub(crate) fn is_monospace(&self) -> bool {
        self.program.is_monospace()
    }
}
