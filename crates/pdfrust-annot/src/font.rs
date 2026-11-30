//! Fonts for the appearances of filled-in form fields.
//!
//! One font is chosen per appearance, for all the text it shows
//! ([`Encoder::for_texts`]):
//!
//! 1. the field's own font (from the form's `/DR`), embedded or not, when
//!    its encoding is understood and it has every character;
//! 2. else a standard font (Helvetica, Times, Courier in the field's style,
//!    with their real metrics) when WinAnsi has every character;
//! 3. else a TrueType font of the system (Arial, Times New Roman, Segoe UI,
//!    a CJK font, ...), subset and embedded as a `Type0`/`CIDFontType2`
//!    font with `Identity-H`, `/W` and `/ToUnicode`: the appearance shows
//!    and copies right in every reader;
//! 4. else (no usable system font) the standard font with the extra Latin
//!    glyphs it has (č ć đ ł ő ...) through `/Differences` and a
//!    `/ToUnicode`; anything else becomes `?`.
//!
//! Text is NFC-normalized first (a decomposed "c + combining caron" is the
//! single letter č).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;

use crate::afm::{STANDARD_EXTRA, WIN_ANSI_NAMES, WIN_ANSI_WIDTHS};
use crate::obj::{Dict, Id, Obj};
use crate::ttf::{self, TtfFont};

/// `s` in Unicode normalization form C.
pub fn nfc(s: &str) -> String {
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc().normalize(s).into_owned()
}

/// WinAnsi code of `c`, if it has one.
pub fn win_ansi(c: char) -> Option<u8> {
    let u = c as u32;
    match u {
        0x20..=0x7e | 0xa0..=0xff => Some(u as u8),
        _ => Some(match c {
            '€' => 0x80,
            '‚' => 0x82,
            'ƒ' => 0x83,
            '„' => 0x84,
            '…' => 0x85,
            '†' => 0x86,
            '‡' => 0x87,
            'ˆ' => 0x88,
            '‰' => 0x89,
            'Š' => 0x8a,
            '‹' => 0x8b,
            'Œ' => 0x8c,
            'Ž' => 0x8e,
            '‘' => 0x91,
            '’' => 0x92,
            '“' => 0x93,
            '”' => 0x94,
            '•' => 0x95,
            '–' => 0x96,
            '—' => 0x97,
            '˜' => 0x98,
            '™' => 0x99,
            'š' => 0x9a,
            '›' => 0x9b,
            'œ' => 0x9c,
            'ž' => 0x9e,
            'Ÿ' => 0x9f,
            _ => return None,
        }),
    }
}

/// The character of a WinAnsi code.
fn win_ansi_char(code: u8) -> Option<char> {
    const HIGH: [char; 32] = [
        '€', '\0', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\0', 'Ž', '\0', //
        '\0', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\0', 'ž', 'Ÿ',
    ];
    match code {
        0x20..=0x7e | 0xa0..=0xff => Some(code as char),
        0x80..=0x9f => Some(HIGH[(code - 0x80) as usize]).filter(|&c| c != '\0'),
        _ => None,
    }
}

/// The character a glyph name stands for (WinAnsi names, the extra names
/// of the standard fonts, `uniXXXX`).
pub fn glyph_char(name: &str) -> Option<char> {
    if let Some(i) = WIN_ANSI_NAMES.iter().position(|&n| n == name) {
        return win_ansi_char(i as u8 + 32);
    }
    if let Some(e) = STANDARD_EXTRA.iter().find(|e| e.1 == name) {
        return Some(e.0);
    }
    match name {
        "nbspace" | "nonbreakingspace" => return Some('\u{a0}'),
        "sfthyphen" => return Some('\u{ad}'),
        "Euro" => return Some('€'),
        _ => {}
    }
    let hex = name.strip_prefix("uni").or_else(|| name.strip_prefix('u'))?;
    if (4..=6).contains(&hex.len()) {
        return u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Helvetica,
    Courier,
    Times,
}

/// One of the twelve standard text fonts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StdFont {
    pub family: Family,
    pub bold: bool,
    pub italic: bool,
}

impl Default for StdFont {
    fn default() -> Self {
        StdFont { family: Family::Helvetica, bold: false, italic: false }
    }
}

impl StdFont {
    pub fn base_font(self) -> &'static str {
        match (self.family, self.bold, self.italic) {
            (Family::Helvetica, false, false) => "Helvetica",
            (Family::Helvetica, true, false) => "Helvetica-Bold",
            (Family::Helvetica, false, true) => "Helvetica-Oblique",
            (Family::Helvetica, true, true) => "Helvetica-BoldOblique",
            (Family::Times, false, false) => "Times-Roman",
            (Family::Times, true, false) => "Times-Bold",
            (Family::Times, false, true) => "Times-Italic",
            (Family::Times, true, true) => "Times-BoldItalic",
            (Family::Courier, false, false) => "Courier",
            (Family::Courier, true, false) => "Courier-Bold",
            (Family::Courier, false, true) => "Courier-Oblique",
            (Family::Courier, true, true) => "Courier-BoldOblique",
        }
    }

    /// The standard font a font name stands for: the standard names, common
    /// substitutes (Arial, Times New Roman, Courier New, Liberation, ...)
    /// and Acrobat's form resource names (`Helv`, `HeBo`, `TiRo`, ...).
    pub fn of(base_font: &str) -> Option<StdFont> {
        let short = |family, bold, italic| Some(StdFont { family, bold, italic });
        match base_font {
            "Helv" => return short(Family::Helvetica, false, false),
            "HeBo" => return short(Family::Helvetica, true, false),
            "HeOb" => return short(Family::Helvetica, false, true),
            "HeBO" => return short(Family::Helvetica, true, true),
            "TiRo" => return short(Family::Times, false, false),
            "TiBo" => return short(Family::Times, true, false),
            "TiIt" => return short(Family::Times, false, true),
            "TiBI" => return short(Family::Times, true, true),
            "Cour" => return short(Family::Courier, false, false),
            "CoBo" => return short(Family::Courier, true, false),
            "CoOb" => return short(Family::Courier, false, true),
            "CoBO" => return short(Family::Courier, true, true),
            _ => {}
        }
        let b = base_font.rsplit('+').next().unwrap_or(base_font).to_ascii_lowercase();
        let b: String = b.chars().filter(|c| c.is_ascii_alphanumeric() || *c == ',' || *c == '-').collect();
        let family = if ["helv", "arial", "liberationsans", "nimbussans", "freesans"].iter().any(|p| b.starts_with(p)) {
            Family::Helvetica
        } else if ["cour", "liberationmono", "nimbusmono", "freemono"].iter().any(|p| b.starts_with(p)) {
            Family::Courier
        } else if ["times", "tiro", "liberationserif", "nimbusroman", "freeserif"].iter().any(|p| b.starts_with(p)) {
            Family::Times
        } else {
            return None;
        };
        let bold = ["bold", "black", "heavy"].iter().any(|w| b.contains(w));
        let italic = b.contains("italic") || b.contains("oblique");
        Some(StdFont { family, bold, italic })
    }

    fn table(self) -> Option<usize> {
        match (self.family, self.bold, self.italic) {
            (Family::Courier, ..) => None,
            (Family::Helvetica, false, _) => Some(0),
            (Family::Helvetica, true, _) => Some(1),
            (Family::Times, false, false) => Some(2),
            (Family::Times, true, false) => Some(3),
            (Family::Times, false, true) => Some(4),
            (Family::Times, true, true) => Some(5),
        }
    }

    /// Advance width of a WinAnsi code, 1/1000 em.
    pub fn code_width(self, code: u8) -> f64 {
        let Some(t) = self.table() else { return 600.0 };
        match code {
            32..=255 => match WIN_ANSI_WIDTHS[t][(code - 32) as usize] {
                0 => 0.0,
                w => w as f64,
            },
            _ => 0.0,
        }
    }

    /// Advance width of one of the extra glyphs.
    fn extra_width(self, c: char) -> Option<f64> {
        let e = STANDARD_EXTRA.iter().find(|e| e.0 == c)?;
        Some(match self.table() {
            None => 600.0,
            Some(t) => e.2[t] as f64,
        })
    }

    /// Ascent and descent (positive), 1/1000 em.
    pub fn metrics(self) -> (f64, f64) {
        match self.family {
            Family::Helvetica => (718.0, 207.0),
            Family::Times => (683.0, 217.0),
            Family::Courier => (629.0, 157.0),
        }
    }
}

/// A simple font of the document (from the form's `/DR`) that can be used
/// as it is: its object, its widths and what its codes are.
#[derive(Debug, Clone)]
pub struct ExistingFont {
    /// What the appearance's resources refer to (a reference, usually).
    pub obj: Obj,
    pub first_char: u32,
    pub widths: Vec<f64>,
    /// Character -> code.
    pub codes: BTreeMap<char, u8>,
    pub ascent: f64,
    pub descent: f64,
}

impl ExistingFont {
    fn code(&self, c: char) -> Option<u8> {
        let code = *self.codes.get(&c)?;
        let w = self.width(code)?;
        (w > 0.0 || c == ' ').then_some(code)
    }

    fn width(&self, code: u8) -> Option<f64> {
        let i = (code as u32).checked_sub(self.first_char)? as usize;
        self.widths.get(i).copied()
    }
}

/// What an appearance's text is shown with.
#[derive(Debug, Clone)]
enum Face {
    /// A standard font; `extra` are the codes given to glyphs outside
    /// WinAnsi (through `/Differences`), with `ToUnicode` written then.
    Std { font: StdFont, extra: BTreeMap<char, (u8, &'static str)> },
    Existing(ExistingFont),
    /// A system font, embedded; `used` are the glyphs shown, with their
    /// text (for `/ToUnicode`).
    Embedded { font: Arc<TtfFont>, used: BTreeMap<u16, char> },
}

/// A string encoded for the chosen font.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Shown {
    /// The bytes of the string operand.
    pub bytes: Vec<u8>,
    /// Advance width, 1/1000 em.
    pub width: f64,
}

/// Encoder shared by all strings of one appearance (so they share one font).
#[derive(Debug, Clone)]
pub struct Encoder {
    face: Face,
}

/// Codes WinAnsi leaves unused (where extra glyphs go first).
const FREE_CODES: [u8; 6] = [0x7f, 0x81, 0x8d, 0x8f, 0x90, 0x9d];

impl Encoder {
    /// The font for an appearance showing `texts`, in the style of `std`
    /// (the field's font, or what it looks like), using `existing` (the
    /// field's own font) when it can.
    pub fn for_texts(texts: &[&str], std: StdFont, existing: Option<ExistingFont>) -> Encoder {
        Self::choose(texts, std, existing, &mut |serif, mono, bold, italic, chars| ttf::system_font(serif, mono, bold, italic, chars))
    }

    /// [`Encoder::for_texts`] with the system font lookup given.
    pub(crate) fn choose(
        texts: &[&str],
        std: StdFont,
        existing: Option<ExistingFont>,
        system: &mut dyn FnMut(bool, bool, bool, bool, &[char]) -> Option<Arc<TtfFont>>,
    ) -> Encoder {
        let chars: BTreeSet<char> = texts.iter().flat_map(|t| nfc(t).chars().collect::<Vec<_>>()).filter(|c| !c.is_control()).collect();
        if let Some(e) = existing {
            if chars.iter().all(|&c| e.code(c).is_some()) {
                return Encoder { face: Face::Existing(e) };
            }
        }
        if chars.iter().all(|&c| win_ansi(c).is_some()) {
            return Encoder { face: Face::Std { font: std, extra: BTreeMap::new() } };
        }
        let list: Vec<char> = chars.iter().copied().collect();
        if let Some(font) = system(std.family == Family::Times, std.family == Family::Courier, std.bold, std.italic, &list) {
            return Encoder { face: Face::Embedded { font, used: BTreeMap::new() } };
        }
        log::info!("form field text: no system font found; characters outside WinAnsi use the standard font's extra glyphs");
        // The extra glyphs on codes this appearance does not use otherwise.
        let used: BTreeSet<u8> = chars.iter().filter_map(|&c| win_ansi(c)).collect();
        let mut free = FREE_CODES.iter().copied().chain((0x80..=0xffu8).rev()).filter(|c| !used.contains(c));
        let mut extra = BTreeMap::new();
        for &c in &chars {
            if win_ansi(c).is_some() {
                continue;
            }
            if let Some(e) = STANDARD_EXTRA.iter().find(|e| e.0 == c) {
                let Some(code) = free.next() else { break };
                extra.insert(c, (code, e.1));
            }
        }
        Encoder { face: Face::Std { font: std, extra } }
    }

    /// A standard font encoder (WinAnsi only), for tests and measuring.
    #[allow(dead_code)]
    pub fn standard(std: StdFont) -> Encoder {
        Encoder { face: Face::Std { font: std, extra: BTreeMap::new() } }
    }

    /// Whether `c` is shown with its own glyph (not as `?`).
    pub fn can_show(&self, c: char) -> bool {
        if c.is_control() {
            return true;
        }
        match &self.face {
            Face::Std { extra, .. } => win_ansi(c).is_some() || extra.contains_key(&c),
            Face::Existing(e) => e.code(c).is_some(),
            Face::Embedded { font, .. } => font.gid(c).is_some(),
        }
    }

    /// [`Encoder::encode`] without noting the glyphs (for text whose
    /// glyphs were noted before).
    pub fn encode_noted(&self, s: &str) -> Shown {
        let mut out = Shown::default();
        for c in nfc(s).chars().filter(|c| !c.is_control()) {
            let (bytes, w) = self.lookup(c);
            out.bytes.extend_from_slice(&bytes);
            out.width += w;
        }
        out
    }

    /// Which kind of font this is (for logs and tests): `standard`,
    /// `existing` or `embedded`.
    #[allow(dead_code)]
    pub fn kind(&self) -> &'static str {
        match self.face {
            Face::Std { .. } => "standard",
            Face::Existing(_) => "existing",
            Face::Embedded { .. } => "embedded",
        }
    }

    #[allow(dead_code)]
    pub fn embedded_font(&self) -> Option<&Arc<TtfFont>> {
        match &self.face {
            Face::Embedded { font, .. } => Some(font),
            _ => None,
        }
    }

    /// Ascent and descent (positive), 1/1000 em.
    pub fn metrics(&self) -> (f64, f64) {
        match &self.face {
            Face::Std { font, .. } => font.metrics(),
            Face::Existing(e) => (e.ascent, e.descent),
            Face::Embedded { font, .. } => (font.scale1000(font.ascent).max(1.0), font.scale1000(font.descent).abs()),
        }
    }

    /// The code (one or two bytes) and width of `c`, without recording it.
    fn lookup(&self, c: char) -> (Vec<u8>, f64) {
        match &self.face {
            Face::Std { font, extra } => {
                if let Some(code) = win_ansi(c) {
                    return (vec![code], font.code_width(code));
                }
                if let Some(&(code, _)) = extra.get(&c) {
                    return (vec![code], font.extra_width(c).unwrap_or(500.0));
                }
                (vec![b'?'], font.code_width(b'?'))
            }
            Face::Existing(e) => match e.code(c).or_else(|| e.code('?')) {
                Some(code) => (vec![code], e.width(code).unwrap_or(0.0)),
                None => (Vec::new(), 0.0),
            },
            Face::Embedded { font, .. } => {
                let g = font.gid(c).or_else(|| font.gid('?')).unwrap_or(0);
                (g.to_be_bytes().to_vec(), font.width1000(g))
            }
        }
    }

    /// Width of `s` in 1/1000 em.
    pub fn measure(&self, s: &str) -> f64 {
        nfc(s).chars().filter(|c| !c.is_control()).map(|c| self.lookup(c).1).sum()
    }

    /// `s` encoded (and its glyphs noted for the font).
    pub fn encode(&mut self, s: &str) -> Shown {
        let mut out = Shown::default();
        for c in nfc(s).chars().filter(|c| !c.is_control()) {
            let (bytes, w) = self.lookup(c);
            if let Face::Embedded { used, .. } = &mut self.face {
                let g = u16::from_be_bytes([bytes[0], bytes[1]]);
                used.entry(g).or_insert(c);
            }
            out.bytes.extend_from_slice(&bytes);
            out.width += w;
        }
        out
    }

    /// Append `string Tj` for `s` (font and position already set).
    pub fn show(&self, out: &mut String, s: &Shown) {
        let mut v = Vec::new();
        crate::obj::write_string(&mut v, &s.bytes);
        out.push_str(&String::from_utf8_lossy(&v));
        out.push_str(" Tj\n");
    }

    /// The font for the appearance's resources (a direct dictionary or a
    /// reference); `add` makes indirect objects (streams must be).
    pub fn resource(&self, add: &mut dyn FnMut(Obj) -> Id) -> Obj {
        match &self.face {
            Face::Existing(e) => e.obj.clone(),
            Face::Std { font, extra } => {
                let mut d = Dict::new()
                    .with("Type", Obj::name("Font"))
                    .with("Subtype", Obj::name("Type1"))
                    .with("BaseFont", Obj::name(font.base_font()));
                if extra.is_empty() {
                    d.set("Encoding", Obj::name("WinAnsiEncoding"));
                } else {
                    let mut diffs: Vec<(u8, &str)> = extra.values().copied().collect();
                    diffs.sort();
                    let mut arr = Vec::new();
                    let mut next: Option<u8> = None;
                    for (code, name) in diffs {
                        if next != Some(code) {
                            arr.push(Obj::Int(code as i64));
                        }
                        arr.push(Obj::name(name));
                        next = code.checked_add(1);
                    }
                    d.set(
                        "Encoding",
                        Obj::Dict(
                            Dict::new()
                                .with("Type", Obj::name("Encoding"))
                                .with("BaseEncoding", Obj::name("WinAnsiEncoding"))
                                .with("Differences", Obj::Array(arr)),
                        ),
                    );
                    // Codes that do not mean their WinAnsi character any
                    // more: tell text extraction what they are.
                    let mut map: Vec<(u32, String)> = (32u8..=255)
                        .filter_map(|code| Some((code as u32, win_ansi_char(code)?.to_string())))
                        .filter(|(code, _)| !extra.values().any(|e| e.0 as u32 == *code))
                        .collect();
                    map.extend(extra.iter().map(|(c, (code, _))| (*code as u32, c.to_string())));
                    map.sort();
                    d.set("ToUnicode", Obj::reference(add(to_unicode(&map, 1))));
                    let (first, last) = (32u8, 255u8);
                    let widths: Vec<f64> = (first..=last)
                        .map(|code| match extra.iter().find(|(_, e)| e.0 == code) {
                            Some((c, _)) => font.extra_width(*c).unwrap_or(0.0),
                            None => font.code_width(code),
                        })
                        .collect();
                    // Widths make a reader use these advances, whatever
                    // substitute it draws the standard font with.
                    d.set("FirstChar", Obj::Int(first as i64));
                    d.set("LastChar", Obj::Int(last as i64));
                    d.set("Widths", Obj::nums(&widths));
                }
                Obj::Dict(d)
            }
            Face::Embedded { font, used } => embedded_font(font, used, add),
        }
    }
}

/// A `/ToUnicode` CMap stream: `map` is (code, text), codes of `bytes`
/// bytes.
fn to_unicode(map: &[(u32, String)], bytes: usize) -> Obj {
    let mut s = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n1 begincodespacerange\n",
    );
    let hex = |v: u32| if bytes == 1 { format!("<{v:02X}>") } else { format!("<{v:04X}>") };
    let _ = writeln!(s, "{}{}\nendcodespacerange", hex(0), hex(if bytes == 1 { 0xff } else { 0xffff }));
    for chunk in map.chunks(100) {
        let _ = writeln!(s, "{} beginbfchar", chunk.len());
        for (code, text) in chunk {
            let utf16: String = text.encode_utf16().map(|u| format!("{u:04X}")).collect();
            let _ = writeln!(s, "{} <{utf16}>", hex(*code));
        }
        s.push_str("endbfchar\n");
    }
    s.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    Obj::Stream(Dict::new(), s.into_bytes())
}

/// Deflate `data` into a stream with `/Filter /FlateDecode`.
pub(crate) fn flate_stream(mut dict: Dict, data: &[u8]) -> Obj {
    use std::io::Write as _;
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    if z.write_all(data).is_err() {
        return Obj::Stream(dict, data.to_vec());
    }
    match z.finish() {
        Ok(packed) => {
            dict.set("Filter", Obj::name("FlateDecode"));
            Obj::Stream(dict, packed)
        }
        Err(_) => Obj::Stream(dict, data.to_vec()),
    }
}

/// A six-letter subset tag from the glyphs (the same subset, the same tag).
fn subset_tag(font: &TtfFont, used: &BTreeMap<u16, char>) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in font.ps_name.bytes().chain(used.keys().flat_map(|g| g.to_be_bytes())) {
        h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
    }
    (0..6).map(|i| (b'A' + ((h >> (i * 5)) % 26) as u8) as char).collect()
}

fn embedded_font(font: &TtfFont, used: &BTreeMap<u16, char>, add: &mut dyn FnMut(Obj) -> Id) -> Obj {
    let glyphs: BTreeSet<u16> = used.keys().copied().collect();
    let name = format!("{}+{}", subset_tag(font, used), font.ps_name);
    let program = font.subset(&glyphs).unwrap_or_default();
    let file = add(flate_stream(Dict::new().with("Length1", Obj::Int(program.len() as i64)), &program));
    let mut flags = 4; // symbolic: glyphs outside the standard Latin set
    if font.fixed_pitch {
        flags |= 1;
    }
    if font.italic || font.italic_angle != 0.0 {
        flags |= 64;
    }
    let s = |v: i16| font.scale1000(v).round();
    let descriptor = add(Obj::Dict(
        Dict::new()
            .with("Type", Obj::name("FontDescriptor"))
            .with("FontName", Obj::Name(name.as_bytes().to_vec()))
            .with("Flags", Obj::Int(flags))
            .with("FontBBox", Obj::nums(&[s(font.bbox[0]), s(font.bbox[1]), s(font.bbox[2]), s(font.bbox[3])]))
            .with("ItalicAngle", Obj::num(font.italic_angle))
            .with("Ascent", Obj::num(s(font.ascent)))
            .with("Descent", Obj::num(s(font.descent)))
            .with("CapHeight", Obj::num(s(font.cap_height)))
            .with("StemV", Obj::Int(if font.bold { 120 } else { 80 }))
            .with("FontFile2", Obj::reference(file)),
    ));
    // /W: runs of consecutive glyph ids.
    let mut w = Vec::new();
    let mut run: Vec<Obj> = Vec::new();
    let mut run_start: Option<u16> = None;
    let mut prev: Option<u16> = None;
    for &g in &glyphs {
        if prev.is_none_or(|p| p + 1 != g) {
            if let Some(s0) = run_start {
                w.push(Obj::Int(s0 as i64));
                w.push(Obj::Array(std::mem::take(&mut run)));
            }
            run_start = Some(g);
        }
        run.push(Obj::num((font.width1000(g) * 10.0).round() / 10.0));
        prev = Some(g);
    }
    if let Some(s0) = run_start {
        w.push(Obj::Int(s0 as i64));
        w.push(Obj::Array(run));
    }
    let cid = add(Obj::Dict(
        Dict::new()
            .with("Type", Obj::name("Font"))
            .with("Subtype", Obj::name("CIDFontType2"))
            .with("BaseFont", Obj::Name(name.as_bytes().to_vec()))
            .with(
                "CIDSystemInfo",
                Obj::Dict(
                    Dict::new()
                        .with("Registry", Obj::Str(b"Adobe".to_vec()))
                        .with("Ordering", Obj::Str(b"Identity".to_vec()))
                        .with("Supplement", Obj::Int(0)),
                ),
            )
            .with("FontDescriptor", Obj::reference(descriptor))
            .with("DW", Obj::Int(1000))
            .with("W", Obj::Array(w))
            .with("CIDToGIDMap", Obj::name("Identity")),
    ));
    let map: Vec<(u32, String)> = used.iter().filter(|(g, _)| **g != 0).map(|(g, c)| (*g as u32, c.to_string())).collect();
    let tu = add(to_unicode(&map, 2));
    Obj::Dict(
        Dict::new()
            .with("Type", Obj::name("Font"))
            .with("Subtype", Obj::name("Type0"))
            .with("BaseFont", Obj::Name(name.into_bytes()))
            .with("Encoding", Obj::name("Identity-H"))
            .with("DescendantFonts", Obj::Array(vec![Obj::reference(cid)]))
            .with("ToUnicode", Obj::reference(tu)),
    )
}

/// Whether `c` is written right to left.
fn is_rtl(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08ff | 0xfb1d..=0xfdff | 0xfe70..=0xfeff | 0x10800..=0x10fff | 0x1e800..=0x1efff)
}

fn is_ltr_strong(c: char) -> bool {
    c.is_alphanumeric() && !is_rtl(c)
}

/// A line in the order its glyphs are drawn: a line with right-to-left
/// letters is reversed, except runs of left-to-right letters and digits in
/// it (a simple form of the bidirectional algorithm; Arabic letters are
/// not joined).
pub fn visual_order(line: &str) -> String {
    if !line.chars().any(is_rtl) {
        return line.to_owned();
    }
    // Runs: left-to-right words (letters, digits and what joins them) stay
    // as they are; everything else is reversed.
    let chars: Vec<char> = line.chars().collect();
    let mut runs: Vec<(bool, Vec<char>)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let ltr = is_ltr_strong(chars[i]);
        let mut j = i + 1;
        if ltr {
            // Spaces, '.', ',' and '-' between left-to-right letters stay in the run.
            while j < chars.len() {
                if is_ltr_strong(chars[j]) {
                    j += 1;
                } else if matches!(chars[j], ' ' | '.' | ',' | '-' | ':' | '/') && chars.get(j + 1).is_some_and(|&n| is_ltr_strong(n)) {
                    j += 1;
                } else {
                    break;
                }
            }
        } else {
            while j < chars.len() && !is_ltr_strong(chars[j]) {
                j += 1;
            }
        }
        runs.push((ltr, chars[i..j].to_vec()));
        i = j;
    }
    let mut out = String::new();
    for (ltr, run) in runs.into_iter().rev() {
        if ltr {
            out.extend(run);
        } else {
            out.extend(run.into_iter().rev().map(mirror));
        }
    }
    out
}

fn mirror(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        c => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn no_system(_: bool, _: bool, _: bool, _: bool, _: &[char]) -> Option<Arc<TtfFont>> {
        None
    }

    #[test]
    fn standard_fonts_have_their_own_metrics() {
        let helv = StdFont::default();
        let times = StdFont { family: Family::Times, bold: false, italic: false };
        let times_bi = StdFont { family: Family::Times, bold: true, italic: true };
        let helv_b = StdFont { family: Family::Helvetica, bold: true, italic: false };
        // From the AFM files: A, a, m.
        assert_eq!(helv.code_width(b'A'), 667.0);
        assert_eq!(times.code_width(b'A'), 722.0);
        assert_eq!(times.code_width(b'a'), 444.0);
        assert_eq!(times_bi.code_width(b'a'), 500.0);
        assert_eq!(helv_b.code_width(b'm'), 889.0);
        assert_eq!(helv.code_width(0x8a), 667.0, "Scaron");
        let e = Encoder::standard(times);
        assert_eq!(e.measure("Aa"), 722.0 + 444.0, "Times is not measured with Helvetica's widths");
        assert_eq!(Encoder::standard(StdFont { family: Family::Courier, bold: true, italic: false }).measure("Aa"), 1200.0);
    }

    #[test]
    fn styles_are_kept() {
        let s = |n| StdFont::of(n).map(|f| f.base_font());
        assert_eq!(s("Helvetica-Bold"), Some("Helvetica-Bold"));
        assert_eq!(s("ABCDEF+Arial,BoldItalic"), Some("Helvetica-BoldOblique"));
        assert_eq!(s("Arial-ItalicMT"), Some("Helvetica-Oblique"));
        assert_eq!(s("TimesNewRomanPS-BoldMT"), Some("Times-Bold"));
        assert_eq!(s("Times-Italic"), Some("Times-Italic"));
        assert_eq!(s("TiBI"), Some("Times-BoldItalic"));
        assert_eq!(s("HeBo"), Some("Helvetica-Bold"));
        assert_eq!(s("CourierNewPS-BoldMT"), Some("Courier-Bold"));
        assert_eq!(s("Wingdings"), None);
    }

    #[test]
    fn win_ansi_text_uses_the_standard_font() {
        let mut e = Encoder::choose(&["Šibenik Žuta €5"], StdFont::default(), None, &mut no_system);
        assert_eq!(e.kind(), "standard");
        let s = e.encode("Šž€");
        assert_eq!(s.bytes, vec![0x8a, 0x9e, 0x80]);
        let Obj::Dict(d) = e.resource(&mut |_| panic!("no objects for plain WinAnsi")) else { panic!() };
        assert_eq!(d.get("Encoding"), Some(&Obj::name("WinAnsiEncoding")));
    }

    #[test]
    fn without_a_system_font_extra_glyphs_have_real_names_and_to_unicode() {
        let mut e = Encoder::choose(&["Čakovec đak Đuro ł", "Ж"], StdFont::default(), None, &mut no_system);
        assert_eq!(e.kind(), "standard");
        let s = e.encode("Čđ");
        assert_eq!(s.bytes.len(), 2, "one code per letter: no overstruck accents");
        assert!(s.bytes.iter().all(|&b| b >= 0x7f), "no control codes: {:?}", s.bytes);
        assert_eq!(e.encode("Ж").bytes, b"?", "Cyrillic has no glyph in the standard font");
        let mut added = Vec::new();
        let Obj::Dict(d) = e.resource(&mut |o| {
            added.push(o);
            (900 + added.len() as u32, 0)
        }) else {
            panic!()
        };
        let Some(Obj::Dict(enc)) = d.get("Encoding") else { panic!() };
        let Some(Obj::Array(diffs)) = enc.get("Differences") else { panic!() };
        let names: Vec<&Obj> = diffs.iter().filter(|o| matches!(o, Obj::Name(_))).collect();
        for n in ["Ccaron", "dcroat", "Dcroat", "lslash"] {
            assert!(names.contains(&&Obj::name(n)), "{n} in {diffs:?}");
        }
        assert!(!names.contains(&&Obj::name("Eth")), "Đ is not Icelandic Eth");
        assert!(d.get("ToUnicode").is_some() && d.get("Widths").is_some());
        let Obj::Stream(_, cmap) = &added[0] else { panic!() };
        let cmap = String::from_utf8_lossy(cmap);
        assert!(cmap.contains("<010C>") && cmap.contains("<0111>"), "{cmap}");
    }

    #[test]
    fn decomposed_text_is_composed() {
        let mut e = Encoder::choose(&["e\u{301}"], StdFont::default(), None, &mut no_system);
        assert_eq!(e.encode("e\u{301}").bytes, vec![0xe9], "e + combining acute is é");
        assert_eq!(nfc("c\u{30c}"), "č");
    }

    #[test]
    fn other_scripts_embed_a_system_font() {
        let font = Arc::new(TtfFont::parse(crate::ttf::tests::tiny_font(), PathBuf::from("tiny.ttf")).unwrap());
        let mut asked = Vec::new();
        let mut e = Encoder::choose(&["ABČ"], StdFont::default(), None, &mut |serif, _, bold, _, chars| {
            asked.push((serif, bold, chars.to_vec()));
            Some(font.clone())
        });
        assert_eq!(asked, vec![(false, false, vec!['A', 'B', 'Č'])]);
        assert_eq!(e.kind(), "embedded");
        let s = e.encode("AČ");
        assert_eq!(s.bytes, vec![0, 1, 0, 2], "two-byte glyph ids (Identity-H)");
        assert_eq!(s.width, 600.0 + 650.0);
        let mut added = Vec::new();
        let Obj::Dict(d) = e.resource(&mut |o| {
            added.push(o);
            (900 + added.len() as u32, 0)
        }) else {
            panic!()
        };
        assert_eq!(d.get("Subtype"), Some(&Obj::name("Type0")));
        assert_eq!(d.get("Encoding"), Some(&Obj::name("Identity-H")));
        // FontFile2, FontDescriptor, CIDFont, ToUnicode.
        assert_eq!(added.len(), 4);
        let Obj::Dict(cid) = &added[2] else { panic!() };
        assert_eq!(cid.get("Subtype"), Some(&Obj::name("CIDFontType2")));
        assert_eq!(cid.get("W"), Some(&Obj::Array(vec![Obj::Int(1), Obj::Array(vec![Obj::Int(600), Obj::Int(650)])])));
        let Obj::Stream(_, tu) = &added[3] else { panic!() };
        let tu = String::from_utf8_lossy(tu);
        assert!(tu.contains("<0001> <0041>") && tu.contains("<0002> <010C>"), "copying gives the text back: {tu}");
        let Obj::Stream(fd, _) = &added[0] else { panic!() };
        assert_eq!(fd.get("Filter"), Some(&Obj::name("FlateDecode")));
    }

    #[test]
    fn right_to_left_lines_are_reversed() {
        assert_eq!(visual_order("abc"), "abc");
        assert_eq!(visual_order("שלום"), "םולש");
        assert_eq!(visual_order("שלום PDF 2"), "PDF 2 םולש");
    }

    #[test]
    fn glyph_names() {
        assert_eq!(glyph_char("Ccaron"), Some('Č'));
        assert_eq!(glyph_char("dcroat"), Some('đ'));
        assert_eq!(glyph_char("Scaron"), Some('Š'));
        assert_eq!(glyph_char("quotedblbase"), Some('„'));
        assert_eq!(glyph_char("uni0416"), Some('Ж'));
        assert_eq!(glyph_char("A"), Some('A'));
    }
}
