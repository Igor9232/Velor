//! pdfrust: the per-glyph fallback of unembedded fonts and the Unicode font
//! of synthesized annotation appearances.
//!
//! An unembedded font is drawn with whatever the font resolver supplied
//! (an installed font or a standard-font substitute). Where that font has no
//! glyph for a character whose Unicode value is known, [`GlyphFallback`]
//! asks the resolver for a font covering the character's script
//! ([`FallbackScript`], [`FallbackFontQuery::fallback_script`]) and takes the
//! glyph from there. Embedded fonts never get one, so their rendering is
//! unchanged.

use crate::generated::glyph_names;
use crate::program::{FontProgram, ProgramKind};
use crate::standard_font::StandardFont;
use crate::util::hash128;
use crate::{
    FallbackFontQuery, FallbackScript, FontPrograms, FontQuery, FontResolverFn, GlyphId,
    ProgramLoader,
};
use rustc_hash::FxHashMap;
use std::cell::RefCell;

/// A glyph taken from a fallback font: the index of the program in
/// [`GlyphFallback::programs`] and the glyph in it.
pub(crate) type FallbackHit = (u16, GlyphId);

/// The per-glyph fallback of one font.
pub(crate) struct GlyphFallback {
    resolver: FontResolverFn,
    shared: Option<FontPrograms>,
    /// The style of the font (weight, slope, serif, fixed pitch, CID
    /// collection); no names.
    style: FallbackFontQuery,
    /// Fallback programs by script (`None`: the resolver has none).
    by_script: RefCell<FxHashMap<FallbackScript, Option<u16>>>,
    programs: RefCell<Vec<FontProgram>>,
    /// Decided character codes: `Some` = drawn from a fallback font,
    /// `None` = drawn with the font's own glyph.
    decided: RefCell<FxHashMap<u32, Option<FallbackHit>>>,
    /// Whether any code is drawn from a fallback font (so that `glyph` and
    /// `glyph_stretch` can skip the lookup for fonts that need none).
    any_hit: std::cell::Cell<bool>,
}

impl std::fmt::Debug for GlyphFallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlyphFallback")
            .field("programs", &self.programs.borrow().len())
            .field("decided", &self.decided.borrow().len())
            .finish()
    }
}

impl GlyphFallback {
    pub(crate) fn new(loader: &ProgramLoader<'_>, from: &FallbackFontQuery) -> Self {
        let style = FallbackFontQuery {
            font_stretch: from.font_stretch,
            font_weight: from.font_weight,
            is_fixed_pitch: from.is_fixed_pitch,
            is_serif: from.is_serif,
            is_italic: from.is_italic,
            is_bold: from.is_bold,
            is_script: from.is_script,
            character_collection: from.character_collection.clone(),
            ..FallbackFontQuery::default()
        };
        Self {
            resolver: loader.font_resolver.clone(),
            shared: loader.shared.cloned(),
            style,
            by_script: RefCell::default(),
            programs: RefCell::default(),
            decided: RefCell::default(),
            any_hit: std::cell::Cell::new(false),
        }
    }

    /// The decision made for `code` so far: `None` if undecided.
    #[inline]
    pub(crate) fn decided(&self, code: u32) -> Option<Option<FallbackHit>> {
        self.decided.borrow().get(&code).copied()
    }

    /// The fallback glyph for `code`, if `code` was decided to use one.
    #[inline]
    pub(crate) fn hit(&self, code: u32) -> Option<FallbackHit> {
        if !self.any_hit.get() {
            return None;
        }
        self.decided(code).flatten()
    }

    /// Record the decision for `code`; for a code that wants a fallback,
    /// `c` is its character.
    pub(crate) fn decide(&self, code: u32, c: Option<char>) -> Option<FallbackHit> {
        let hit = c.and_then(|c| self.find(c));
        if hit.is_some() {
            self.any_hit.set(true);
        }
        self.decided.borrow_mut().insert(code, hit);
        hit
    }

    pub(crate) fn program(&self, index: u16) -> FontProgram {
        self.programs.borrow()[index as usize].clone()
    }

    /// A glyph for `c` in the fallback fonts of its script chain.
    fn find(&self, c: char) -> Option<FallbackHit> {
        if c.is_control() {
            return None;
        }
        for &script in FallbackScript::of(c).chain() {
            let Some(index) = self.script_program(script) else {
                continue;
            };
            let program = self.program(index);
            if let Some(glyph) = glyph_for_char(&program, c)
                // A colour-bitmap-only font (no outlines) is no use.
                && (c.is_whitespace() || program.outline(glyph).segments().next().is_some())
            {
                return Some((index, glyph));
            }
        }
        None
    }

    fn script_program(&self, script: FallbackScript) -> Option<u16> {
        if let Some(found) = self.by_script.borrow().get(&script) {
            return *found;
        }
        let query = FontQuery::Fallback(FallbackFontQuery {
            fallback_script: Some(script),
            ..self.style.clone()
        });
        let program = resolve_shared(&self.resolver, self.shared.as_ref(), &query);
        let index = program.map(|p| {
            let mut programs = self.programs.borrow_mut();
            // The same font for several scripts (e.g. Arial): one entry.
            if let Some(i) = programs.iter().position(|q| *q == p) {
                i as u16
            } else {
                programs.push(p);
                (programs.len() - 1) as u16
            }
        });
        self.by_script.borrow_mut().insert(script, index);
        index
    }
}

/// Resolve `query` through the shared program cache (the same key as
/// [`ProgramLoader::resolve`]).
pub(crate) fn resolve_shared(
    resolver: &FontResolverFn,
    shared: Option<&FontPrograms>,
    query: &FontQuery,
) -> Option<FontProgram> {
    let key = hash128(&("resolved font program", query));
    if let Some(shared) = shared
        && let Some(program) = shared.0.lock().unwrap().get(&key)
    {
        return program.clone();
    }
    let program = (resolver)(query).and_then(|(data, index)| FontProgram::new(data, index));
    if let Some(shared) = shared {
        shared
            .0
            .lock()
            .unwrap()
            .entry(key)
            .or_insert_with(|| program.clone());
    }
    program
}

/// The glyph of `c` in `program`: through its `cmap`, else (Type 1 / CFF
/// programs) through the glyph name the Adobe Glyph List gives `c`.
pub(crate) fn glyph_for_char(program: &FontProgram, c: char) -> Option<GlyphId> {
    let by_cmap = || program.cmap_glyph(c).filter(|g| *g != GlyphId::NOTDEF);
    let by_name = || {
        glyph_names::get_reverse(c)
            .and_then(|name| program.glyph_by_name(name))
            .or_else(|| program.glyph_by_name(&format!("uni{:04X}", c as u32)))
            .filter(|g| *g != GlyphId::NOTDEF)
    };
    match program.kind() {
        ProgramKind::Sfnt => by_cmap().or_else(by_name),
        ProgramKind::Cff | ProgramKind::Type1 => by_name().or_else(by_cmap),
    }
}

/// pdfrust: a font whose character codes are Unicode scalar values (4 bytes
/// big-endian per character in a string), for text that the interpreter
/// lays out itself (synthesized annotation appearances). Glyphs come from the
/// resolved program and, where it has none, from the per-glyph fallback;
/// advances are the program's own (the standard font metrics for a Type 1
/// substitute).
#[derive(Debug)]
pub(crate) struct UnicodeFont {
    pub(crate) program: FontProgram,
    /// The standard font the program stands for, for its advances when the
    /// program has no metrics of its own (Type 1 substitutes).
    standard: Option<StandardFont>,
}

impl UnicodeFont {
    pub(crate) fn new(program: FontProgram, standard: Option<StandardFont>) -> Self {
        Self { program, standard }
    }

    pub(crate) fn map_code(&self, code: u32) -> GlyphId {
        char::from_u32(code)
            .and_then(|c| glyph_for_char(&self.program, c))
            .unwrap_or(GlyphId::NOTDEF)
    }

    /// The advance of `glyph` (of the primary program) for `code`.
    pub(crate) fn advance(&self, glyph: GlyphId, code: u32) -> f32 {
        if let Some(w) = self.program.advance_width(glyph) {
            return w;
        }
        let name = char::from_u32(code).and_then(glyph_names::get_reverse);
        self.standard
            .and_then(|s| s.get_width(name.unwrap_or(".notdef")))
            .unwrap_or(500.0)
    }

    pub(crate) fn read_code(bytes: &[u8], offset: usize) -> (u32, usize) {
        match bytes.get(offset..offset + 4) {
            Some(b) => (u32::from_be_bytes([b[0], b[1], b[2], b[3]]), 4),
            None => (0, bytes.len() - offset),
        }
    }
}
