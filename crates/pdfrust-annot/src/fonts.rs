//! Text fonts for content streams written by other tools (stamps,
//! watermarks, headers and footers, visible signatures): the font choice
//! the form field appearances use, as a small stable API.
//!
//! [`TextFont::for_texts`] picks one font for all the given texts:
//!
//! * a standard font (Helvetica, Times, Courier in the asked style, not
//!   embedded, AFM widths, `WinAnsiEncoding`) when WinAnsi has every
//!   character: the fast path, no font program is read;
//! * else a TrueType font of the system (Arial, Times New Roman, Segoe UI,
//!   a CJK font, ...) in a similar style, subset and embedded as a
//!   `Type0` / `CIDFontType2` font with `Identity-H`, `/W` and
//!   `/ToUnicode`: any script shows, is searchable and copies right;
//! * else (no system font has the characters) the standard font with the
//!   extra Latin glyphs it has (č ć đ ł ...) through `/Differences` and a
//!   `/ToUnicode`; other characters are shown as `?`
//!   ([`TextFont::can_show`]).
//!
//! Text is NFC-normalized. Use: make the font from every text it will
//! show (glyphs of other text can be added with [`TextFont::add_text`]),
//! encode strings with [`TextFont::encode`] (string operand bytes:
//! [`Shown::bytes`], written with [`Shown::hex`]), and write the font
//! dictionary [`TextFont::font_object`] gives, after the last text was
//! added (an embedded subset holds the glyphs added so far).

use crate::font::{Encoder, Family, StdFont};
use crate::obj::{Id, Obj};

pub use crate::font::{nfc, visual_order, win_ansi, Shown};

/// A font family of the standard fonts (and the style of system font
/// looked for: sans serif, serif, monospaced).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FontFamily {
    #[default]
    Helvetica,
    Times,
    Courier,
}

/// What a text should look like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FontStyle {
    pub family: FontFamily,
    pub bold: bool,
    pub italic: bool,
}

impl FontStyle {
    fn std(self) -> StdFont {
        let family = match self.family {
            FontFamily::Helvetica => Family::Helvetica,
            FontFamily::Times => Family::Times,
            FontFamily::Courier => Family::Courier,
        };
        StdFont { family, bold: self.bold, italic: self.italic }
    }

    /// The standard font's name (`Helvetica-Bold`, `Times-Italic`, ...).
    pub fn base_font(self) -> &'static str {
        self.std().base_font()
    }
}

/// The kind of font chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontKind {
    /// A standard font, not embedded (one byte per character).
    Standard,
    /// A system TrueType font, subset and embedded (two bytes per glyph,
    /// `Identity-H`).
    Embedded,
}

impl Shown {
    /// The string operand as a hex string, `<...>`.
    pub fn hex(&self) -> String {
        let mut s = String::with_capacity(self.bytes.len() * 2 + 2);
        s.push('<');
        for b in &self.bytes {
            s.push_str(&format!("{b:02X}"));
        }
        s.push('>');
        s
    }
}

/// One font for a set of texts (see the module documentation).
#[derive(Debug, Clone)]
pub struct TextFont {
    enc: Encoder,
}

impl TextFont {
    /// The font for showing `texts` in `style`, their glyphs noted.
    pub fn for_texts(texts: &[&str], style: FontStyle) -> Self {
        let mut enc = Encoder::for_texts(texts, style.std(), None);
        for t in texts {
            enc.encode(t);
        }
        Self { enc }
    }

    /// The standard font of `style` (WinAnsi; other characters as `?`).
    pub fn standard(style: FontStyle) -> Self {
        Self { enc: Encoder::standard(style.std()) }
    }

    pub fn kind(&self) -> FontKind {
        match self.enc.kind() {
            "embedded" => FontKind::Embedded,
            _ => FontKind::Standard,
        }
    }

    /// Bytes per character code in the encoded strings (1 or 2).
    pub fn code_bytes(&self) -> usize {
        match self.kind() {
            FontKind::Embedded => 2,
            FontKind::Standard => 1,
        }
    }

    /// Note the glyphs of `s` too (text not given to
    /// [`TextFont::for_texts`]); its characters are not looked for in
    /// another font.
    pub fn add_text(&mut self, s: &str) {
        self.enc.encode(s);
    }

    /// Whether `c` has a glyph (else it is shown as `?`).
    pub fn can_show(&self, c: char) -> bool {
        nfc(&c.to_string()).chars().all(|c| self.enc.can_show(c))
    }

    /// Whether every character of `s` has a glyph.
    pub fn shows_all(&self, s: &str) -> bool {
        nfc(s).chars().all(|c| self.enc.can_show(c))
    }

    /// `s` encoded for a string operand (`Tj`), with its advance width in
    /// 1/1000 em. Its glyphs must have been noted ([`TextFont::for_texts`],
    /// [`TextFont::add_text`]).
    pub fn encode(&self, s: &str) -> Shown {
        self.enc.encode_noted(s)
    }

    /// Advance width of `s`, 1/1000 em.
    pub fn measure(&self, s: &str) -> f64 {
        self.enc.measure(s)
    }

    /// Ascent and descent (both positive), 1/1000 em.
    pub fn metrics(&self) -> (f64, f64) {
        self.enc.metrics()
    }

    /// The font dictionary for a `/Font` resource (a direct dictionary:
    /// write it as an object of its own or inline); `add` writes each
    /// indirect object it needs (font program, descriptor, CID font,
    /// `/ToUnicode`; streams already compressed where that helps, with
    /// their `/Filter`) and returns its identifier.
    pub fn font_object(&self, add: &mut dyn FnMut(Obj) -> Id) -> Obj {
        self.enc.resource(add)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn objects(f: &TextFont) -> (Obj, Vec<Obj>) {
        let mut added = Vec::new();
        let d = f.font_object(&mut |o| {
            added.push(o);
            (1000 + added.len() as u32, 0)
        });
        (d, added)
    }

    #[test]
    fn win_ansi_text_takes_the_standard_font() {
        let f = TextFont::for_texts(&["Šibenik Žuta €5"], FontStyle { family: FontFamily::Times, bold: true, italic: false });
        assert_eq!(f.kind(), FontKind::Standard);
        assert_eq!(f.code_bytes(), 1);
        assert_eq!(f.encode("Šž").bytes, vec![0x8a, 0x9e]);
        assert_eq!(f.encode("Ab").hex(), "<4162>");
        let (d, added) = objects(&f);
        assert!(added.is_empty());
        assert_eq!(d.as_dict().unwrap().get("BaseFont"), Some(&Obj::name("Times-Bold")));
        assert!(f.shows_all("Šibenik"));
    }

    #[test]
    fn other_scripts_embed_a_system_font_when_there_is_one() {
        let text = "Čakovec Đurđevac ćevapi Москва";
        let f = TextFont::for_texts(&[text], FontStyle::default());
        if f.kind() == FontKind::Standard {
            // No system font with Cyrillic: the Latin letters still show.
            assert!(f.can_show('Č') && f.can_show('đ') && !f.can_show('М'));
            return;
        }
        assert_eq!(f.code_bytes(), 2);
        assert!(f.shows_all(text));
        let s = f.encode("ČМ");
        assert_eq!(s.bytes.len(), 4);
        assert!(s.width > 0.0);
        let (d, added) = objects(&f);
        let d = d.as_dict().unwrap();
        assert_eq!(d.get("Subtype"), Some(&Obj::name("Type0")));
        assert_eq!(d.get("Encoding"), Some(&Obj::name("Identity-H")));
        assert_eq!(added.len(), 4, "font file, descriptor, CID font, ToUnicode");
    }

    #[test]
    fn standard_only_font_shows_question_marks() {
        let f = TextFont::standard(FontStyle::default());
        assert!(!f.can_show('Ж'));
        assert_eq!(f.encode("Ж").bytes, b"?");
        assert!(f.can_show('é'));
    }
}
