//! Fonts for the fonts a PDF does not embed.
//!
//! hayro asks its font resolver for a font program when a font is not
//! embedded: a `FontQuery::Standard` for the 14 standard fonts (and for
//! unembedded simple fonts, which hayro maps to one of them), a
//! `FontQuery::Fallback` with the font's names, style and CID collection for
//! everything else (unembedded CID fonts: Japanese, Chinese and Korean text,
//! Identity-encoded fonts that rely on the system's Arial, ...).
//!
//! * Standard queries get the installed metric-compatible font when there
//!   is one in exactly the right style (Helvetica = Arial, Times = Times New
//!   Roman, Courier = Courier New, or Liberation / Arimo / Tinos / Cousine),
//!   else hayro's embedded Foxit font. Symbol and ZapfDingbats stay Foxit
//!   unless an installed font of that name has glyph names (the Windows
//!   symbol.ttf has none and a symbol `cmap`, so it is not used).
//! * Simple-font queries (`FallbackFontQuery::simple`: an unembedded Type 1
//!   or TrueType font that is not a standard 14 name, e.g. Calibri, Arial
//!   Narrow, Segoe UI, Verdana, Tahoma, Cambria) are looked up like fallback
//!   queries below; nothing found = `None` (hayro then uses the stretched
//!   standard substitute it always used).
//! * Per-glyph fallback queries (`FallbackFontQuery::fallback_script`) get a
//!   font for the script: CJK by collection / Kana / Hangul, Arabic, Hebrew,
//!   Thai (Leelawadee), Indic (Nirmala UI), emoji (Segoe UI Emoji, whose
//!   glyphs have monochrome outlines), symbols (Segoe UI Symbol), else a
//!   font with wide coverage; `None` when none is installed.
//! * Fallback queries are looked up among the fonts installed on the system
//!   (Windows: the system and per-user font folders; Linux and macOS: the
//!   usual font directories, best effort): by PostScript or full name, then
//!   by family with the closest weight and slope (with aliases such as
//!   Helvetica = Arial, Times = Times New Roman and the Adobe CJK names),
//!   then (simple fonts) by descriptor style: script (Segoe Script ...),
//!   narrow / condensed (Arial Narrow ...),
//!   then by CID collection (Adobe-Japan1: Yu Gothic / MS Gothic, Adobe-GB1:
//!   Microsoft YaHei / SimSun, Adobe-CNS1: Microsoft JhengHei / MingLiU,
//!   Adobe-Korea1: Malgun Gothic; serif fonts get the Mincho / Song / Ming /
//!   Batang faces), then a general font by style (Arial, Times New Roman,
//!   Courier New, Segoe UI: they cover Cyrillic, Greek, Arabic and Hebrew),
//!   and only then the Foxit font hayro would have used.
//!
//! The font folders are scanned once per process, on a background thread
//! started when the resolver is first made (a query waits for it; only the `name`, `OS/2`, `head` and `post` tables of each file are
//! read, through a temporary mapping); lookups are cached. Font files that
//! are used stay memory-mapped for the life of the process (the system keeps
//! in RAM only the glyph data that is read). `PDFRUST_NO_SYSTEM_FONTS=1`
//! turns the system lookup off (Foxit fonts only, as before).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use hayro_interpret::FontResolverFn;
use hayro_interpret::font::{FallbackFontQuery, FallbackScript, FontData, FontQuery, FontStretch, StandardFont};
use hayro_interpret::hayro_cmap::CidFamily;

/// Font files looked at, at most (a font folder with an absurd number of
/// files does not make the first lookup take forever).
const MAX_FONT_FILES: usize = 20_000;
/// Faces read from one collection file, at most.
const MAX_FACES_PER_FILE: u32 = 64;
/// Directory levels searched below each font folder (Linux font trees are
/// nested).
const MAX_DIR_DEPTH: usize = 6;

/// `PDFRUST_NO_SYSTEM_FONTS=1`: only hayro's embedded fonts.
fn system_fonts_disabled() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("PDFRUST_NO_SYSTEM_FONTS").is_some())
}

/// The font resolver every document uses (see the module comment).
pub(crate) fn resolver() -> FontResolverFn {
    static RESOLVER: OnceLock<FontResolverFn> = OnceLock::new();
    RESOLVER
        .get_or_init(|| {
            // The scan reads a few tables of every installed font; start it
            // now so that the first page with an unembedded font does not
            // wait for all of it.
            if !system_fonts_disabled() {
                let _ = std::thread::Builder::new().name("pdfrust-font-scan".into()).spawn(|| {
                    system_db();
                });
            }
            Arc::new(resolve_query)
        })
        .clone()
}

fn resolve_query(query: &FontQuery) -> Option<(FontData, u32)> {
    let system = !system_fonts_disabled();
    match query {
        FontQuery::Standard(s) => system.then(|| system_db().resolve_standard(*s)).flatten().or_else(|| Some(s.get_font_data())),
        FontQuery::Fallback(f) if f.fallback_script.is_some() => system.then(|| system_db().resolve_script(f)).flatten(),
        FontQuery::Fallback(f) if f.simple => system.then(|| system_db().resolve(f)).flatten(),
        FontQuery::Fallback(f) => system.then(|| system_db().resolve(f)).flatten().or_else(|| Some(f.pick_standard_font().get_font_data())),
    }
}

fn system_db() -> &'static FontDb {
    static DB: OnceLock<FontDb> = OnceLock::new();
    DB.get_or_init(|| {
        let t = std::time::Instant::now();
        let db = FontDb::scan(&font_dirs());
        log::debug!("system fonts: {} faces indexed in {:.0} ms", db.faces.len(), t.elapsed().as_secs_f64() * 1e3);
        db
    })
}

/// The folders installed fonts live in.
fn font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(windows)]
    {
        let windir = std::env::var_os("WINDIR").or_else(|| std::env::var_os("SystemRoot")).map(PathBuf::from);
        dirs.push(windir.unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join("Fonts"));
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join(r"Microsoft\Windows\Fonts"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from("/System/Library/Fonts"));
        dirs.push(PathBuf::from("/System/Library/Fonts/Supplemental"));
        dirs.push(PathBuf::from("/Library/Fonts"));
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push(PathBuf::from(home).join("Library/Fonts"));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
            dirs.push(PathBuf::from(data).join("fonts"));
        }
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            dirs.push(home.join(".local/share/fonts"));
            dirs.push(home.join(".fonts"));
        }
        dirs.push(PathBuf::from("/usr/local/share/fonts"));
        dirs.push(PathBuf::from("/usr/share/fonts"));
    }
    dirs
}

/// One face of an installed font file.
#[derive(Debug, Clone)]
struct Face {
    path: Arc<PathBuf>,
    index: u32,
    weight: u16,
    italic: bool,
    /// The `post` table has glyph names (version 2).
    post_names: bool,
}

#[derive(Default)]
struct FontDb {
    faces: Vec<Face>,
    /// Normalized PostScript / full / "family subfamily" name → face.
    by_name: HashMap<String, usize>,
    /// Normalized family name → faces.
    by_family: HashMap<String, Vec<usize>>,
    /// Font files mapped so far (shared by every face of a collection).
    files: Mutex<HashMap<Arc<PathBuf>, Arc<memmap2::Mmap>>>,
    /// Lookups so far, by the query's description.
    results: Mutex<HashMap<String, Option<(Arc<PathBuf>, u32)>>>,
}

impl FontDb {
    fn scan(dirs: &[PathBuf]) -> Self {
        let mut files = Vec::new();
        for d in dirs {
            collect_font_files(d, 0, &mut files);
        }
        let mut db = FontDb::default();
        for path in files {
            let Ok(file) = std::fs::File::open(&path) else { continue };
            // SAFETY: read-only and dropped before this function returns; a
            // font file being replaced meanwhile only gives garbage names.
            let Ok(map) = (unsafe { memmap2::Mmap::map(&file) }) else { continue };
            let path = Arc::new(path);
            for (index, info) in parse_faces(&map) {
                db.add(Face { path: path.clone(), index, weight: info.weight, italic: info.italic, post_names: info.post_names }, &info);
            }
        }
        db
    }

    fn add(&mut self, face: Face, info: &FaceInfo) {
        let i = self.faces.len();
        self.faces.push(face);
        for name in info.ps_names.iter().chain(&info.full_names) {
            self.by_name.entry(norm(name)).or_insert(i);
        }
        for fam in &info.families {
            let fam = norm(fam);
            if fam.is_empty() {
                continue;
            }
            for sub in &info.subfamilies {
                self.by_name.entry(format!("{fam}{}", norm(sub))).or_insert(i);
            }
            let list = self.by_family.entry(fam).or_default();
            if !list.contains(&i) {
                list.push(i);
            }
        }
    }

    /// Font data for `q`, or `None` when no installed font fits.
    fn resolve(&self, q: &FallbackFontQuery) -> Option<(FontData, u32)> {
        let key = format!(
            "{:?}|{:?}|{:?}|{}|{}|{}|{}|{}|{:?}|{:?}|{}|{}",
            q.post_script_name,
            q.font_name,
            q.font_family,
            q.font_weight,
            q.is_bold,
            q.is_italic,
            q.is_serif,
            q.is_fixed_pitch,
            q.character_collection.as_ref().map(|c| &c.family),
            q.font_stretch,
            q.is_script,
            q.simple,
        );
        self.cached(key, || describe(q), || self.lookup(q))
    }

    /// An installed font metric-compatible with a standard font, in exactly
    /// its style; `None`: use the Foxit font.
    fn resolve_standard(&self, s: StandardFont) -> Option<(FontData, u32)> {
        let key = format!("standard|{}", s.postscript_name());
        self.cached(key, || s.postscript_name().to_string(), || self.lookup_standard(s))
    }

    /// A font for the script of a per-glyph fallback query.
    fn resolve_script(&self, q: &FallbackFontQuery) -> Option<(FontData, u32)> {
        let script = q.fallback_script?;
        let key = format!(
            "script|{script:?}|{}|{}|{}|{}|{}|{:?}",
            q.font_weight,
            q.is_bold,
            q.is_italic,
            q.is_serif,
            q.is_fixed_pitch,
            q.character_collection.as_ref().map(|c| &c.family)
        );
        self.cached(key, || format!("fallback for {script:?}"), || self.lookup_script(q, script))
    }

    fn cached(&self, key: String, what: impl FnOnce() -> String, lookup: impl FnOnce() -> Option<usize>) -> Option<(FontData, u32)> {
        let cached = self.results.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned();
        let found = match cached {
            Some(found) => found,
            None => {
                let found = lookup().map(|i| (self.faces[i].path.clone(), self.faces[i].index));
                match &found {
                    Some((p, idx)) => log::debug!("font {}: using {} (face {idx})", what(), p.display()),
                    None => log::debug!("font {}: no installed font fits", what()),
                }
                self.results.lock().unwrap_or_else(|e| e.into_inner()).insert(key, found.clone());
                found
            }
        };
        let (path, index) = found?;
        let data: FontData = self.map(&path)?;
        Some((data, index))
    }

    fn lookup_standard(&self, s: StandardFont) -> Option<usize> {
        use StandardFont::*;
        let (fams, needs_names): (&[&str], bool) = match s {
            Helvetica | HelveticaBold | HelveticaOblique | HelveticaBoldOblique => (&["arial", "liberationsans", "arimo", "helvetica"], false),
            TimesRoman | TimesBold | TimesItalic | TimesBoldItalic => (&["timesnewroman", "liberationserif", "tinos", "times"], false),
            Courier | CourierBold | CourierOblique | CourierBoldOblique => (&["couriernew", "liberationmono", "cousine", "courier"], false),
            Symbol => (&["symbol", "standardsymbolsps", "standardsymbolsl"], true),
            ZapfDingBats => (&["zapfdingbats", "itczapfdingbats", "d050000l"], true),
        };
        let bold = matches!(s, HelveticaBold | HelveticaBoldOblique | TimesBold | TimesBoldItalic | CourierBold | CourierBoldOblique);
        let italic = matches!(s, HelveticaOblique | HelveticaBoldOblique | TimesItalic | TimesBoldItalic | CourierOblique | CourierBoldOblique);
        fams.iter().find_map(|fam| {
            let faces = self.by_family.get(*fam)?;
            faces.iter().copied().find(|&i| {
                let f = &self.faces[i];
                (f.weight >= 600) == bold && f.italic == italic && (!needs_names || f.post_names)
            })
        })
    }

    fn lookup_script(&self, q: &FallbackFontQuery, script: FallbackScript) -> Option<usize> {
        let serif = q.is_serif;
        let weight = if q.is_bold { q.font_weight.max(700) } else { q.font_weight.clamp(100, 900) };
        let by_style: &[&str] = if q.is_fixed_pitch {
            MONO
        } else if serif {
            SERIF
        } else {
            SANS
        };
        let cjk = |cc: Option<&CidFamily>| -> &'static [&'static str] {
            match (cc, serif) {
                (Some(CidFamily::AdobeJapan1), false) => JAPAN_SANS,
                (Some(CidFamily::AdobeJapan1), true) => JAPAN_SERIF,
                (Some(CidFamily::AdobeCNS1), false) => CNS_SANS,
                (Some(CidFamily::AdobeCNS1), true) => CNS_SERIF,
                (Some(CidFamily::AdobeKorea1), false) => KOREA_SANS,
                (Some(CidFamily::AdobeKorea1), true) => KOREA_SERIF,
                (_, false) => GB_SANS,
                (_, true) => GB_SERIF,
            }
        };
        let lists: Vec<&[&str]> = match script {
            FallbackScript::Latin | FallbackScript::Greek | FallbackScript::Cyrillic => vec![by_style, LAST_RESORT],
            FallbackScript::Armenian => vec![&["sylfaen", "segoeui", "notosansarmenian", "dejavusans"]],
            FallbackScript::Hebrew => vec![if serif { &["timesnewroman", "david", "notoserifhebrew"][..] } else { &["arial", "segoeui", "david", "notosanshebrew"][..] }, &["arial", "dejavusans"]],
            FallbackScript::Arabic => vec![if serif { &["timesnewroman", "traditionalarabic", "notonaskharabic"][..] } else { &["segoeui", "arial", "tahoma", "notosansarabic"][..] }, &["arial", "notonaskharabic", "dejavusans"]],
            FallbackScript::Indic => vec![&["nirmalaui", "mangal", "aparajita", "kokila", "notosansdevanagari", "lohitdevanagari", "notosans"]],
            FallbackScript::Thai => vec![&["leelawadeeui", "leelawadee", "tahoma", "notosansthai", "notoserifthai", "garuda", "loma"]],
            FallbackScript::Han => vec![cjk(q.character_collection.as_ref().map(|c| &c.family)), GB_SANS, JAPAN_SANS],
            FallbackScript::Kana => vec![if serif { JAPAN_SERIF } else { JAPAN_SANS }],
            FallbackScript::Hangul => vec![if serif { KOREA_SERIF } else { KOREA_SANS }],
            FallbackScript::Emoji => vec![&["segoeuiemoji", "notoemoji", "symbola", "segoeuisymbol"]],
            FallbackScript::Symbols => vec![&["segoeuisymbol", "cambriamath", "arialunicodems", "dejavusans", "notosanssymbols", "notosanssymbols2", "notosansmath", "symbola"]],
            _ => vec![&["arialunicodems", "segoeui", "segoeuisymbol", "dejavusans", "notosans", "unifont"]],
        };
        lists.into_iter().flatten().find_map(|fam| self.best_in_family(fam, weight, q.is_italic))
    }

    fn map(&self, path: &Arc<PathBuf>) -> Option<Arc<memmap2::Mmap>> {
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = files.get(path) {
            return Some(m.clone());
        }
        let file = std::fs::File::open(path.as_path()).ok()?;
        // SAFETY: read-only. Installed fonts are not rewritten while in use
        // (Windows refuses to delete or truncate a mapped file); as with any
        // memory-mapped reader a file truncated by another process could not
        // be read.
        let map = Arc::new(unsafe { memmap2::Mmap::map(&file) }.ok()?);
        files.insert(path.clone(), map.clone());
        Some(map)
    }

    /// The face that fits `q` best (see the module comment for the order).
    fn lookup(&self, q: &FallbackFontQuery) -> Option<usize> {
        let names: Vec<&str> =
            [&q.post_script_name, &q.font_name, &q.font_family].into_iter().flatten().map(String::as_str).collect();
        let (want_bold, want_italic) = wanted_style(q, &names);
        // 1. The exact PostScript or full name ("ArialMT", "Arial,Bold",
        //    "TimesNewRomanPS-BoldMT", "MS-Gothic"), if its style is not
        //    contradicted by the descriptor (`/BaseFont /Arial` with
        //    `/FontWeight 700` or ForceBold wants Arial Bold).
        let mut by_name = None;
        for n in &names {
            if let Some(&i) = self.by_name.get(&norm(n)) {
                let f = &self.faces[i];
                if (f.weight >= 600) == want_bold && f.italic == want_italic {
                    return Some(i);
                }
                by_name = by_name.or(Some(i));
            }
        }
        let weight = if want_bold { q.font_weight.max(700) } else { q.font_weight.clamp(100, 900) };
        // 2. The family (with aliases), closest weight and slope.
        for n in &names {
            for fam in family_candidates(n) {
                if let Some(i) = self.best_in_family(&fam, weight, want_italic) {
                    return Some(i);
                }
            }
        }
        if by_name.is_some() {
            return by_name;
        }
        // Simple fonts: a face of the same kind by descriptor style
        // (cursive, narrow).
        let condensed = matches!(
            q.font_stretch,
            FontStretch::UltraCondensed | FontStretch::ExtraCondensed | FontStretch::Condensed | FontStretch::SemiCondensed
        ) || names.iter().any(|n| {
            let n = norm(n);
            n.contains("narrow") || n.contains("condensed") || n.contains("cond")
        });
        if q.is_script {
            if let Some(i) = SCRIPT.iter().find_map(|fam| self.best_in_family(fam, weight, want_italic)) {
                return Some(i);
            }
        }
        if condensed && !q.is_fixed_pitch {
            if let Some(i) = NARROW.iter().find_map(|fam| self.best_in_family(fam, weight, want_italic)) {
                return Some(i);
            }
        }
        // 3. A font for the CID collection.
        let serif = q.is_serif || names.iter().any(|n| looks_serif(&norm(n)));
        if let Some(cc) = &q.character_collection {
            let fams: &[&str] = match (&cc.family, serif) {
                (CidFamily::AdobeJapan1, false) => JAPAN_SANS,
                (CidFamily::AdobeJapan1, true) => JAPAN_SERIF,
                (CidFamily::AdobeGB1, false) => GB_SANS,
                (CidFamily::AdobeGB1, true) => GB_SERIF,
                (CidFamily::AdobeCNS1, false) => CNS_SANS,
                (CidFamily::AdobeCNS1, true) => CNS_SERIF,
                (CidFamily::AdobeKorea1, false) => KOREA_SANS,
                (CidFamily::AdobeKorea1, true) => KOREA_SERIF,
                _ => &[],
            };
            for fam in fams {
                if let Some(i) = self.best_in_family(fam, weight, want_italic) {
                    return Some(i);
                }
            }
        }
        // 4. A general font of the same style, with wide script coverage.
        let generic: &[&str] = if q.is_fixed_pitch {
            MONO
        } else if serif {
            SERIF
        } else {
            SANS
        };
        generic.iter().chain(LAST_RESORT).find_map(|fam| self.best_in_family(fam, weight, want_italic))
    }

    fn best_in_family(&self, fam: &str, weight: u32, italic: bool) -> Option<usize> {
        let faces = self.by_family.get(fam)?;
        faces.iter().copied().min_by_key(|&i| {
            let f = &self.faces[i];
            let slope = if f.italic == italic { 0 } else { 1000 };
            slope + (f.weight as i64 - weight as i64).unsigned_abs() as u32
        })
    }
}

fn describe(q: &FallbackFontQuery) -> String {
    q.post_script_name.clone().or_else(|| q.font_name.clone()).or_else(|| q.font_family.clone()).unwrap_or_else(|| "(unnamed)".into())
}

const JAPAN_SANS: &[&str] = &["yugothic", "msgothic", "mspgothic", "meiryo", "notosanscjkjp", "notosansjp", "hiraginosans", "hiraginokakugothicpron", "sourcehansansjp", "takaogothic", "ipagothic", "ipaexgothic", "droidsansfallback"];
const JAPAN_SERIF: &[&str] = &["yumincho", "msmincho", "mspmincho", "notoserifcjkjp", "notoserifjp", "hiraginomincho", "hiraginominchopron", "sourcehanserifjp", "takaomincho", "ipamincho", "ipaexmincho", "yugothic", "msgothic"];
const GB_SANS: &[&str] = &["microsoftyahei", "simhei", "dengxian", "simsun", "notosanscjksc", "notosanssc", "pingfangsc", "heitisc", "sourcehansanssc", "wenquanyimicrohei", "wenquanyizenhei", "droidsansfallback"];
const GB_SERIF: &[&str] = &["simsun", "nsimsun", "fangsong", "kaiti", "notoserifcjksc", "notoserifsc", "songtisc", "stsong", "sourcehanserifsc", "arplumingcn", "microsoftyahei"];
const CNS_SANS: &[&str] = &["microsoftjhenghei", "pmingliu", "mingliu", "notosanscjktc", "notosanstc", "pingfangtc", "heititc", "sourcehansanstc", "wenquanyimicrohei", "droidsansfallback"];
const CNS_SERIF: &[&str] = &["pmingliu", "mingliu", "notoserifcjktc", "notoseriftc", "songtitc", "lisongpro", "sourcehanseriftc", "arplumingtw", "microsoftjhenghei"];
const KOREA_SANS: &[&str] = &["malgungothic", "gulim", "dotum", "notosanscjkkr", "notosanskr", "applesdgothicneo", "sourcehansanskr", "nanumgothic", "undotum", "batang"];
const KOREA_SERIF: &[&str] = &["batang", "gungsuh", "notoserifcjkkr", "notoserifkr", "applemyungjo", "sourcehanserifkr", "nanummyeongjo", "malgungothic"];
const SANS: &[&str] = &["arial", "liberationsans", "arimo", "helvetica", "helveticaneue", "dejavusans", "notosans"];
const SERIF: &[&str] = &["timesnewroman", "liberationserif", "tinos", "times", "dejavuserif", "notoserif"];
const MONO: &[&str] = &["couriernew", "liberationmono", "cousine", "courier", "consolas", "dejavusansmono", "menlo", "notosansmono"];
const SCRIPT: &[&str] = &["segoescript", "brushscriptmt", "segoeprint", "lucidahandwriting", "urwchanceryl", "zapfchancery"];
const NARROW: &[&str] = &["arialnarrow", "liberationsansnarrow", "robotocondensed", "dejavusanscondensed", "nimbussansnarrow"];
const LAST_RESORT: &[&str] = &["segoeui", "arial", "dejavusans", "notosans", "lucidagrande"];

/// Lower case, letters and digits only ("Times New Roman" = "TimesNewRoman").
fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn looks_serif(n: &str) -> bool {
    ["times", "roman", "serif", "mincho", "ming", "song", "batang", "myeongjo", "myungjo", "georgia", "garamond", "cambria", "bookman", "palatino", "century"]
        .iter()
        .any(|k| n.contains(k))
        && !n.contains("sans")
}

/// Bold / italic as the query and the style part of its names say.
fn wanted_style(q: &FallbackFontQuery, names: &[&str]) -> (bool, bool) {
    let mut bold = q.is_bold || q.font_weight >= 600;
    let mut italic = q.is_italic;
    for n in names {
        let s = style_part(n).map(norm).unwrap_or_default();
        bold |= ["bold", "black", "heavy", "semibold", "demi"].iter().any(|k| s.contains(k));
        italic |= s.contains("italic") || s.contains("oblique") || s == "it" || s.ends_with("it");
    }
    (bold, italic)
}

/// "Arial,BoldItalic" → "BoldItalic"; "Arial-BoldMT" → "BoldMT".
fn style_part(name: &str) -> Option<&str> {
    let i = name.find([',', '-'])?;
    Some(&name[i + 1..])
}

/// Family names to try for one name of a font, normalized: the name
/// without its style part and the usual suffixes, then its aliases.
fn family_candidates(name: &str) -> Vec<String> {
    let base = match name.find([',', '-']) {
        Some(i) => &name[..i],
        None => name,
    };
    let mut base = norm(base);
    // Style words written without a separator ("ArialBold", "TimesNewRomanPSMT").
    for suffix in ["psmt", "mt", "ps", "bolditalic", "boldoblique", "bold", "italic", "oblique", "regular"] {
        if base.len() > suffix.len() + 2 {
            if let Some(b) = base.strip_suffix(suffix) {
                base = b.to_string();
            }
        }
    }
    for suffix in ["psmt", "mt", "ps", "std", "pro", "pr6n", "pr6", "pro6n"] {
        if base.len() > suffix.len() + 2 {
            if let Some(b) = base.strip_suffix(suffix) {
                if !b.is_empty() {
                    base = b.to_string();
                }
            }
        }
    }
    let mut out = vec![base.clone()];
    let alias: &[&str] = match base.as_str() {
        "helvetica" | "arialmt" | "helveticaneue" => &["arial", "liberationsans", "arimo"],
        "times" | "timesroman" | "timesnewroman" | "tms" => &["timesnewroman", "liberationserif", "tinos"],
        "courier" | "couriernewps" => &["couriernew", "liberationmono", "cousine"],
        "arialunicode" | "arialunicodems" => &["arialunicodems", "arial", "segoeui"],
        "symbol" | "symbolmt" => &["symbol"],
        "zapfdingbats" | "dingbats" => &["wingdings"],
        "calibri" => &["calibri", "carlito"],
        "helveticanarrow" | "helveticacondensed" | "arialnarrow" => &["arialnarrow", "liberationsansnarrow"],
        "segoeuisemibold" | "segoeuisemilight" | "segoeuilight" | "segoeuiblack" => &["segoeui"],
        "verdana" => &["verdana", "dejavusans"],
        "tahoma" => &["tahoma", "dejavusans"],
        "georgia" => &["georgia", "gelasio"],
        "garamond" => &["garamond", "ebgaramond"],
        "bookantiqua" | "palatino" | "palatinolinotype" => &["palatinolinotype", "bookantiqua"],
        "comicsans" | "comicsansms" => &["comicsansms"],
        "cambria" => &["cambria", "caladea"],
        "segoe" => &["segoeui"],
        "msmincho" | "mspmincho" | "ryumin" | "ryuminlight" | "heiseimin" | "heiseiminw3" | "kozmin" | "kozminpro" | "kozminpr6n" => {
            &["yumincho", "msmincho", "mspmincho"]
        }
        "msgothic" | "mspgothic" | "msuigothic" | "gothicbbb" | "gothicmb101" | "heiseikakugo" | "heiseikakugow5" | "kozgo" | "kozgopro" | "kozgopr6n" => {
            &["yugothic", "msgothic", "mspgothic", "meiryo"]
        }
        "stsong" | "stsonglight" | "adobesong" | "songti" | "song" => &["simsun", "nsimsun"],
        "stheiti" | "adobeheiti" | "heiti" | "simhei" => &["simhei", "microsoftyahei"],
        "stkaiti" | "kaiti" => &["kaiti", "simkai", "simsun"],
        "stfangsong" | "fangsong" => &["fangsong", "simfang", "simsun"],
        "msung" | "msunglight" | "adobeming" | "mingliu" | "mingliuhkscs" => &["pmingliu", "mingliu"],
        "mhei" | "mheimedium" => &["microsoftjhenghei", "pmingliu"],
        "hysmyeongjo" | "hysmyeongjomedium" | "hymyeongjo" | "adobemyungjo" | "myungjo" => &["batang", "gungsuh"],
        "hygothic" | "hygothicmedium" | "adobegothic" => &["malgungothic", "gulim", "dotum"],
        _ => &[],
    };
    out.extend(alias.iter().map(|a| a.to_string()));
    out
}

fn collect_font_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_DIR_DEPTH || out.len() >= MAX_FONT_FILES {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut subdirs = Vec::new();
    for e in rd.flatten() {
        if out.len() >= MAX_FONT_FILES {
            return;
        }
        let path = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            subdirs.push(path);
        } else if path
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| matches!(x.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc"))
        {
            out.push(path);
        }
    }
    subdirs.sort();
    for d in subdirs {
        collect_font_files(&d, depth + 1, out);
    }
}

/// What the scan keeps of one face.
#[derive(Debug, Default)]
struct FaceInfo {
    ps_names: Vec<String>,
    full_names: Vec<String>,
    families: Vec<String>,
    subfamilies: Vec<String>,
    weight: u16,
    italic: bool,
    post_names: bool,
}

fn u16_at(d: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(o..o + 2)?.try_into().ok()?))
}

fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(o..o + 4)?.try_into().ok()?))
}

/// The faces of a font file (TrueType / OpenType, or a collection of them):
/// (face index, names and style).
fn parse_faces(d: &[u8]) -> Vec<(u32, FaceInfo)> {
    let mut out = Vec::new();
    if d.get(0..4) == Some(b"ttcf") {
        let n = u32_at(d, 8).unwrap_or(0).min(MAX_FACES_PER_FILE);
        for i in 0..n {
            if let Some(off) = u32_at(d, 12 + 4 * i as usize) {
                if let Some(info) = parse_face(d, off as usize) {
                    out.push((i, info));
                }
            }
        }
    } else if let Some(info) = parse_face(d, 0) {
        out.push((0, info));
    }
    out
}

fn parse_face(d: &[u8], off: usize) -> Option<FaceInfo> {
    let tag = u32_at(d, off)?;
    if !matches!(tag, 0x0001_0000 | 0x4F54_544F /* OTTO */ | 0x7472_7565 /* true */) {
        return None;
    }
    let n = u16_at(d, off + 4)? as usize;
    let table = |want: &[u8; 4]| -> Option<&[u8]> {
        (0..n.min(256)).find_map(|i| {
            let r = off + 12 + 16 * i;
            if d.get(r..r + 4)? != want {
                return None;
            }
            let (o, l) = (u32_at(d, r + 8)? as usize, u32_at(d, r + 12)? as usize);
            d.get(o..o.checked_add(l)?)
        })
    };
    let mut info = FaceInfo { weight: 400, ..Default::default() };
    if let Some(name) = table(b"name") {
        read_names(name, &mut info);
    }
    let mut style_known = false;
    if let Some(os2) = table(b"OS/2") {
        if let (Some(w), Some(sel)) = (u16_at(os2, 4), u16_at(os2, 62)) {
            info.weight = if (1..=1000).contains(&w) { w } else { 400 };
            info.italic = sel & 1 != 0 || sel & (1 << 9) != 0;
            style_known = true;
        }
    }
    info.post_names = table(b"post").and_then(|p| u32_at(p, 0)) == Some(0x0002_0000);
    if !style_known {
        if let Some(mac_style) = table(b"head").and_then(|h| u16_at(h, 44)) {
            info.weight = if mac_style & 1 != 0 { 700 } else { 400 };
            info.italic = mac_style & 2 != 0;
        }
    }
    (!info.families.is_empty() || !info.ps_names.is_empty()).then_some(info)
}

fn read_names(t: &[u8], info: &mut FaceInfo) {
    let (Some(count), Some(strings)) = (u16_at(t, 2), u16_at(t, 4)) else { return };
    for i in 0..count as usize {
        let r = 6 + 12 * i;
        let (Some(platform), Some(encoding), Some(id), Some(len), Some(off)) =
            (u16_at(t, r), u16_at(t, r + 2), u16_at(t, r + 6), u16_at(t, r + 8), u16_at(t, r + 10))
        else {
            return;
        };
        if !matches!(id, 1 | 2 | 4 | 6 | 16 | 17) {
            continue;
        }
        let start = strings as usize + off as usize;
        let Some(raw) = t.get(start..start + len as usize) else { continue };
        let s = match (platform, encoding) {
            (0, _) | (3, 0 | 1 | 10) => {
                let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                String::from_utf16_lossy(&units)
            }
            // Mac Roman: the ASCII part is all that matters for matching.
            (1, 0) => raw.iter().map(|&b| b as char).collect(),
            _ => continue,
        };
        let s = s.trim().to_string();
        if s.is_empty() {
            continue;
        }
        let list = match id {
            1 | 16 => &mut info.families,
            2 | 17 => &mut info.subfamilies,
            4 => &mut info.full_names,
            _ => &mut info.ps_names,
        };
        if !list.contains(&s) {
            list.push(s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal sfnt with a `name` table (UTF-16BE, platform 3) and `OS/2`.
    fn font(family: &str, sub: &str, ps: &str, weight: u16, italic: bool) -> Vec<u8> {
        let names = [(1u16, family), (2, sub), (4, &*format!("{family} {sub}")), (6, ps)];
        let mut strings = Vec::new();
        let mut recs = Vec::new();
        for (id, s) in names {
            let bytes: Vec<u8> = s.encode_utf16().flat_map(u16::to_be_bytes).collect();
            recs.push((id, strings.len() as u16, bytes.len() as u16));
            strings.extend(bytes);
        }
        let mut name = Vec::new();
        name.extend(0u16.to_be_bytes());
        name.extend((recs.len() as u16).to_be_bytes());
        name.extend((6 + 12 * recs.len() as u16).to_be_bytes());
        for (id, off, len) in recs {
            for v in [3u16, 1, 0x409, id, len, off] {
                name.extend(v.to_be_bytes());
            }
        }
        name.extend(strings);
        let mut os2 = vec![0u8; 78];
        os2[4..6].copy_from_slice(&weight.to_be_bytes());
        os2[62..64].copy_from_slice(&(italic as u16).to_be_bytes());
        let tables: [(&[u8; 4], &[u8]); 2] = [(b"OS/2", &os2), (b"name", &name)];
        let mut out = Vec::new();
        out.extend(0x0001_0000u32.to_be_bytes());
        out.extend((tables.len() as u16).to_be_bytes());
        out.extend([0u8; 6]);
        let mut off = 12 + 16 * tables.len();
        let mut body: Vec<u8> = Vec::new();
        for (tag, data) in tables {
            out.extend(*tag);
            out.extend(0u32.to_be_bytes());
            out.extend((off as u32).to_be_bytes());
            out.extend((data.len() as u32).to_be_bytes());
            body.extend(data);
            off += data.len();
        }
        out.extend(body);
        out
    }

    fn query(ps: &str) -> FallbackFontQuery {
        FallbackFontQuery { post_script_name: Some(ps.into()), ..Default::default() }
    }

    fn db(fonts: &[(&str, &str, &str, u16, bool)]) -> FontDb {
        let mut db = FontDb::default();
        for (k, (fam, sub, ps, w, it)) in fonts.iter().enumerate() {
            let data = font(fam, sub, ps, *w, *it);
            for (index, info) in parse_faces(&data) {
                let face = Face { path: Arc::new(PathBuf::from(format!("font{k}.ttf"))), index, weight: info.weight, italic: info.italic, post_names: info.post_names };
                db.add(face, &info);
            }
        }
        db
    }

    fn found(db: &FontDb, q: &FallbackFontQuery) -> Option<String> {
        db.lookup(q).map(|i| db.faces[i].path.display().to_string())
    }

    #[test]
    fn parses_names_and_style() {
        let data = font("Arial", "Bold Italic", "Arial-BoldItalicMT", 700, true);
        let faces = parse_faces(&data);
        assert_eq!(faces.len(), 1);
        let info = &faces[0].1;
        assert_eq!(info.families, ["Arial"]);
        assert_eq!(info.ps_names, ["Arial-BoldItalicMT"]);
        assert_eq!((info.weight, info.italic), (700, true));
        assert!(parse_faces(b"not a font").is_empty());
        assert!(parse_faces(&data[..20]).is_empty());
    }

    #[test]
    fn matches_by_name_family_style_and_collection() {
        let db = db(&[
            ("Arial", "Regular", "ArialMT", 400, false),
            ("Arial", "Bold", "Arial-BoldMT", 700, false),
            ("Arial", "Italic", "Arial-ItalicMT", 400, true),
            ("Times New Roman", "Regular", "TimesNewRomanPSMT", 400, false),
            ("Courier New", "Regular", "CourierNewPSMT", 400, false),
            ("Yu Gothic", "Regular", "YuGothic-Regular", 400, false),
            ("MS Mincho", "Regular", "MS-Mincho", 400, false),
        ]);
        // Exact names.
        assert_eq!(found(&db, &query("ArialMT")).as_deref(), Some("font0.ttf"));
        assert_eq!(found(&db, &query("Arial,Bold")).as_deref(), Some("font1.ttf"));
        assert_eq!(found(&db, &query("Arial-ItalicMT")).as_deref(), Some("font2.ttf"));
        // Family plus style, aliases.
        assert_eq!(found(&db, &query("Helvetica-Bold")).as_deref(), Some("font1.ttf"));
        assert_eq!(found(&db, &query("Arial,BoldItalic")).as_deref(), Some("font2.ttf").or(Some("font1.ttf")));
        assert_eq!(found(&db, &query("TimesNewRomanPS-BoldMT")).as_deref(), Some("font3.ttf"));
        assert_eq!(found(&db, &query("Times-Roman")).as_deref(), Some("font3.ttf"));
        assert_eq!(found(&db, &query("Courier")).as_deref(), Some("font4.ttf"));
        assert_eq!(found(&db, &query("HeiseiKakuGo-W5")).as_deref(), Some("font5.ttf"));
        assert_eq!(found(&db, &query("KozMinPr6N-Regular")).as_deref(), Some("font6.ttf"));
        // Unknown names: by CID collection, then by style.
        let cc = |family| Some(hayro_interpret::hayro_cmap::CharacterCollection { family, supplement: 0 });
        let mut q = query("SomeJapaneseFont");
        q.character_collection = cc(CidFamily::AdobeJapan1);
        assert_eq!(found(&db, &q).as_deref(), Some("font5.ttf"));
        q.is_serif = true;
        assert_eq!(found(&db, &q).as_deref(), Some("font6.ttf"));
        let mut q = query("Unknown");
        assert_eq!(found(&db, &q).as_deref(), Some("font0.ttf"));
        q.is_serif = true;
        assert_eq!(found(&db, &q).as_deref(), Some("font3.ttf"));
        q.is_fixed_pitch = true;
        assert_eq!(found(&db, &q).as_deref(), Some("font4.ttf"));
        q.is_fixed_pitch = false;
        q.is_serif = false;
        q.is_bold = true;
        assert_eq!(found(&db, &q).as_deref(), Some("font1.ttf"));
        assert!(FontDb::default().lookup(&query("ArialMT")).is_none());
    }

    /// On Windows, the installed Arial and a Japanese font are found and
    /// load as font programs.
    #[cfg(windows)]
    #[test]
    fn finds_installed_windows_fonts() {
        let arial = font_dirs()[0].join("arial.ttf");
        if !arial.exists() {
            return;
        }
        let db = system_db();
        let (data, index) = db.resolve(&query("Arial,Bold")).expect("Arial Bold");
        assert!((*data).as_ref().len() > 10_000);
        assert_eq!(index, 0);
        let i = db.lookup(&query("Arial,Bold")).unwrap();
        assert!(db.faces[i].weight >= 700, "{:?}", db.faces[i]);
        let mut q = query("Ryumin-Light");
        q.character_collection =
            Some(hayro_interpret::hayro_cmap::CharacterCollection { family: CidFamily::AdobeJapan1, supplement: 2 });
        if let Some(i) = db.lookup(&q) {
            let p = db.faces[i].path.display().to_string().to_lowercase();
            assert!(p.contains("yu") || p.contains("ms") || p.contains("meiryo"), "{p}");
        }
        // The cache answers again with the same file.
        let again = db.resolve(&query("Arial,Bold")).unwrap();
        assert_eq!((*data).as_ref().len(), (*again.0).as_ref().len());
    }

    /// The length of an installed font file, if present.
    #[cfg(windows)]
    fn installed(name: &str) -> Option<usize> {
        std::fs::metadata(font_dirs()[0].join(name)).ok().map(|m| m.len() as usize)
    }

    #[cfg(windows)]
    fn len_of(found: Option<(FontData, u32)>) -> Option<usize> {
        found.map(|(d, _)| (*d).as_ref().len())
    }

    /// Simple-font, standard and per-glyph fallback queries get the
    /// installed fonts they should (skipped where the fonts are missing).
    #[cfg(windows)]
    #[test]
    fn resolves_simple_standard_and_script_queries_to_installed_fonts() {
        if installed("arial.ttf").is_none() || system_fonts_disabled() {
            return;
        }
        let simple = |ps: &str| FallbackFontQuery { post_script_name: Some(ps.into()), simple: true, ..Default::default() };
        for (ps, file) in [("Calibri", "calibri.ttf"), ("Calibri,Bold", "calibrib.ttf"), ("ArialNarrow", "ARIALN.TTF"), ("Verdana", "verdana.ttf"), ("Tahoma", "tahoma.ttf"), ("SegoeUI", "segoeui.ttf")] {
            if let Some(len) = installed(file) {
                assert_eq!(len_of(resolve_query(&FontQuery::Fallback(simple(ps)))), Some(len), "{ps}");
            }
        }
        // Style from the descriptor: weight 700 on a plain name.
        if let Some(len) = installed("arialbd.ttf") {
            let q = FallbackFontQuery { font_weight: 700, is_bold: true, ..simple("Arial") };
            assert_eq!(len_of(resolve_query(&FontQuery::Fallback(q))), Some(len));
        }
        // Condensed by descriptor, unknown name: Arial Narrow.
        if let Some(len) = installed("ARIALN.TTF") {
            let q = FallbackFontQuery { font_stretch: FontStretch::Condensed, ..simple("SomeCondensedFace") };
            assert_eq!(len_of(resolve_query(&FontQuery::Fallback(q))), Some(len));
        }
        // Standard fonts: the metric-compatible installed ones; Symbol and
        // ZapfDingbats stay Foxit.
        for (s, file) in [(StandardFont::Helvetica, "arial.ttf"), (StandardFont::HelveticaBoldOblique, "arialbi.ttf"), (StandardFont::TimesRoman, "times.ttf"), (StandardFont::Courier, "cour.ttf")] {
            if let Some(len) = installed(file) {
                assert_eq!(len_of(resolve_query(&FontQuery::Standard(s))), Some(len), "{s:?}");
            }
        }
        for s in [StandardFont::Symbol, StandardFont::ZapfDingBats] {
            assert_eq!(len_of(resolve_query(&FontQuery::Standard(s))), Some((*s.get_font_data().0).as_ref().len()));
        }
        // Per-glyph fallback by script.
        let script = |s| FontQuery::Fallback(FallbackFontQuery { fallback_script: Some(s), ..Default::default() });
        for (s, file) in [(FallbackScript::Emoji, "seguiemj.ttf"), (FallbackScript::Symbols, "seguisym.ttf"), (FallbackScript::Thai, "LeelawUI.ttf"), (FallbackScript::Cyrillic, "arial.ttf")] {
            if let Some(len) = installed(file) {
                assert_eq!(len_of(resolve_query(&script(s))), Some(len), "{s:?}");
            }
        }
        if let Some(len) = installed("msyh.ttc") {
            assert_eq!(len_of(resolve_query(&script(FallbackScript::Han))), Some(len));
        }
    }

    /// End to end: a page with an unembedded Calibri is drawn with the
    /// installed Calibri (its glyph outline differs from the substitute
    /// hayro used before and equals Calibri's own outline).
    #[cfg(windows)]
    #[test]
    fn unembedded_calibri_is_drawn_with_the_installed_font() {
        use hayro_interpret::font::{Glyph, GlyphRun};
        use hayro_interpret::hayro_syntax::Pdf;
        use hayro_interpret::kurbo::{Affine, BezPath, Rect};
        use hayro_interpret::*;
        if installed("calibri.ttf").is_none() || system_fonts_disabled() {
            return;
        }
        struct Outlines(Vec<BezPath>);
        impl<'a> Device<'a> for Outlines {
            fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
            fn push_clip_path(&mut self, _: &ClipPath) {}
            fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
            fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {
                for g in run.glyphs() {
                    if let Glyph::Outline(o) = &**g {
                        self.0.push(o.outline());
                    }
                }
            }
            fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
            fn pop_clip(&mut self) {}
            fn pop_transparency_group(&mut self) {}
        }
        let draw = |base_font: &str, resolver: FontResolverFn| {
            let objects = [
                "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
                format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 << /Type /Font /Subtype /TrueType /BaseFont /{base_font} /FirstChar 97 /LastChar 97 /Widths [479] /Encoding /WinAnsiEncoding /FontDescriptor << /Type /FontDescriptor /FontName /{base_font} /Flags 32 >> >> >> >> /Contents 4 0 R >>"),
                "<< /Length 22 >>\nstream\nBT /F1 10 Tf (a) Tj ET\nendstream".to_string(),
            ];
            let mut out = b"%PDF-1.7\n".to_vec();
            let mut offsets = Vec::new();
            for (i, o) in objects.iter().enumerate() {
                offsets.push(out.len());
                out.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).bytes());
            }
            let xref = out.len();
            out.extend("xref\n0 5\n0000000000 65535 f \n".bytes());
            for o in offsets {
                out.extend(format!("{o:010} 00000 n \n").bytes());
            }
            out.extend(format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").bytes());
            let pdf = Pdf::new(Arc::new(out)).unwrap();
            let page = &pdf.pages()[0];
            let cache = InterpreterCache::new();
            let settings = InterpreterSettings { font_resolver: resolver, ..Default::default() };
            let mut ctx = Context::new(Affine::IDENTITY, Rect::new(0.0, 0.0, 200.0, 200.0), &cache, page.xref(), settings);
            let mut dev = Outlines(Vec::new());
            interpret_page(page, &mut ctx, &mut dev);
            dev.0
        };
        let with_system = draw("Calibri", resolver());
        let before = draw("Calibri", InterpreterSettings::default().font_resolver);
        assert_eq!(with_system.len(), 1);
        assert_ne!(with_system[0], before[0], "not the standard substitute");
        // Calibri handed out for any simple query draws the same outline.
        let calibri = std::fs::read(font_dirs()[0].join("calibri.ttf")).unwrap();
        let calibri: FontData = Arc::new(calibri);
        let only_calibri: FontResolverFn = Arc::new(move |q: &FontQuery| match q {
            FontQuery::Fallback(f) if f.simple => Some((calibri.clone(), 0)),
            FontQuery::Standard(s) => Some(s.get_font_data()),
            FontQuery::Fallback(_) => None,
        });
        assert_eq!(draw("SomethingElse", only_calibri)[0], with_system[0]);
    }
}
