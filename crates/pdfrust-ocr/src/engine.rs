//! The recognizer: languages, a bitmap in, lines of words out.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::error::{OcrError, Result};
use hayro_interpret::kurbo::Affine;

use crate::geom::{map_quad, rect_quad, Line, Word};
use crate::image::GrayImage;
use crate::layout::{merge_tiles, plan_tiles};

#[cfg(not(windows))]
use crate::unsupported::Worker;
#[cfg(windows)]
use crate::win::Worker;

/// An installed recognizer language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageInfo {
    /// BCP-47 tag, e.g. `hr-HR`, `en-US`.
    pub tag: String,
    /// Display name in the user's language, e.g. "Croatian (Croatia)".
    pub name: String,
}

/// Which language to recognize.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LanguageChoice {
    /// A BCP-47 tag (`hr`, `hr-HR`, `en-US`); a tag without region matches
    /// an installed language of that region-less primary language.
    Tag(String),
    /// The first of the user's Windows display languages that has an OCR
    /// pack (the first installed language if none has).
    #[default]
    UserProfile,
    /// Recognize with each candidate (the user's languages first, at most
    /// four) and keep the result with the best [`score_text`].
    Auto,
}

impl LanguageChoice {
    /// `auto`, `profile` / `user`, or a tag.
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Self::Auto,
            "" | "profile" | "user" => Self::UserProfile,
            _ => Self::Tag(s.trim().to_string()),
        }
    }
}

/// Stops a recognition (or a whole document) from another thread; a
/// running engine call is cancelled through `IAsyncInfo::Cancel`.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub(crate) fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(OcrError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// What the engine read in a bitmap (pixel coordinates, y down).
#[derive(Debug, Clone, PartialEq)]
pub struct Recognition {
    pub width: u32,
    pub height: u32,
    pub lines: Vec<Line>,
    /// The engine's estimate of the text's rotation, degrees clockwise
    /// (`OcrResult.TextAngle`); `None` without text.
    pub text_angle: Option<f64>,
    /// The tag of the language recognized with.
    pub language: String,
}

impl Recognition {
    pub fn word_count(&self) -> usize {
        self.lines.iter().map(|l| l.words.len()).sum()
    }
}

/// Largest tile side used even when the engine takes more: on very wide
/// bitmaps (8000+ pixels) the Windows engine was seen to drop whole words
/// of a sparse line that it reads in a 6000-pixel piece; an A4 page at
/// 300 dpi (2480 x 3508) is still one tile.
pub const TILE_MAX: u32 = 4096;

/// One engine call's result: lines of (text, [x0, y0, x1, y1]).
pub(crate) struct RawResult {
    pub lines: Vec<Vec<(String, [f32; 4])>>,
    pub angle: Option<f64>,
}

/// The OCR engine. Every WinRT call runs on a thread of the engine's own
/// (multithreaded apartment); calls from several threads are served one
/// after the other. Cheap to share (`Send + Sync`); the thread ends when the
/// engine is dropped.
pub struct Engine {
    worker: Worker,
}

impl Engine {
    /// Start the engine. [`OcrError::Unsupported`] off Windows or where
    /// `Windows.Media.Ocr` cannot be activated.
    pub fn new() -> Result<Self> {
        Ok(Self { worker: Worker::start()? })
    }

    /// The installed recognizer languages (`OcrEngine.AvailableRecognizerLanguages`).
    pub fn languages(&self) -> Result<Vec<LanguageInfo>> {
        self.worker.languages()
    }

    /// The user's Windows display languages, most preferred first.
    pub fn profile_languages(&self) -> Result<Vec<String>> {
        self.worker.profile_languages()
    }

    /// The largest width or height the engine takes in one piece
    /// (`OcrEngine.MaxImageDimension`); larger bitmaps are tiled.
    pub fn max_image_dimension(&self) -> u32 {
        self.worker.max_dim()
    }

    /// The installed language tags `choice` stands for: one, or the
    /// candidates of [`LanguageChoice::Auto`].
    pub fn resolve(&self, choice: &LanguageChoice) -> Result<Vec<String>> {
        let available = self.languages()?;
        let profile = match choice {
            LanguageChoice::Tag(_) => Vec::new(),
            _ => self.profile_languages().unwrap_or_default(),
        };
        candidates(choice, &available, &profile)
    }

    /// Recognize `image` in `language`; `progress` gets 0..1.
    pub fn recognize(
        &self,
        image: &GrayImage,
        language: &LanguageChoice,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(f32),
    ) -> Result<Recognition> {
        let tags = self.resolve(language)?;
        if let [tag] = tags.as_slice() {
            return self.recognize_with(image, tag, cancel, progress);
        }
        let n = tags.len() as f32;
        let mut best: Option<(f64, Recognition)> = None;
        for (i, tag) in tags.iter().enumerate() {
            let r = self.recognize_with(image, tag, cancel, &mut |f| progress((i as f32 + f) / n))?;
            let score = score_text(&r.lines, tag);
            log::debug!("OCR auto language: {tag} scores {score:.1} ({} words)", r.word_count());
            if best.as_ref().is_none_or(|(b, _)| score > *b) {
                best = Some((score, r));
            }
        }
        best.map(|(_, r)| r).ok_or(OcrError::NoLanguage)
    }

    /// Recognize `image` with the installed language `tag` (as
    /// [`Engine::resolve`] gives it), in tiles if it is larger than
    /// [`Engine::max_image_dimension`].
    pub fn recognize_with(
        &self,
        image: &GrayImage,
        tag: &str,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(f32),
    ) -> Result<Recognition> {
        cancel.check()?;
        let (w, h) = (image.width, image.height);
        let mut out = Recognition { width: w, height: h, lines: Vec::new(), text_angle: None, language: tag.to_string() };
        if w == 0 || h == 0 {
            return Ok(out);
        }
        let max = self.max_image_dimension().clamp(64, TILE_MAX);
        let tiles = plan_tiles(w, h, max, (max / 8).clamp(64, 1024));
        let n = tiles.len();
        let mut results = Vec::with_capacity(n);
        let (mut angle_sum, mut angle_weight) = (0.0f64, 0.0f64);
        for (i, t) in tiles.iter().enumerate() {
            cancel.check()?;
            let piece = if n == 1 { image.clone() } else { image.crop(t.x, t.y, t.width, t.height) };
            let raw = self.worker.recognize(tag, piece, cancel)?;
            let to_bitmap = engine_frame(raw.angle, t.width, t.height, t.x, t.y);
            let lines: Vec<Line> = raw
                .lines
                .into_iter()
                .map(|l| {
                    Line::new(
                        l.into_iter()
                            .filter(|(text, _)| !text.trim().is_empty())
                            .map(|(text, r)| Word { text, quad: map_quad(&rect_quad(r), to_bitmap) })
                            .collect(),
                    )
                })
                .filter(|l| !l.words.is_empty())
                .collect();
            if let Some(a) = raw.angle {
                let words = lines.iter().map(|l| l.words.len()).sum::<usize>() as f64;
                angle_sum += a * words.max(1e-3);
                angle_weight += words.max(1e-3);
            }
            results.push((*t, lines));
            progress((i + 1) as f32 / n as f32);
        }
        out.lines = merge_tiles(results);
        out.text_angle = (angle_weight > 0.0).then(|| angle_sum / angle_weight);
        Ok(out)
    }
}

/// The map from the engine's word rectangles to the bitmap's pixels. When
/// the engine finds the text turned (`TextAngle` not 0) it reads it
/// deskewed and reports the rectangles in that deskewed frame: the bitmap
/// turned counterclockwise by the angle about its centre (measured: a
/// 4164 x 416 strip read at 2.5° has its words 60 px off vertically
/// otherwise). Turning them back clockwise about the centre gives their
/// place in the bitmap, as quads; then the tile's offset.
pub(crate) fn engine_frame(angle: Option<f64>, width: u32, height: u32, dx: u32, dy: u32) -> Affine {
    let shift = Affine::translate((dx as f64, dy as f64));
    match angle.filter(|a| a.is_finite() && a.abs() > 1e-6) {
        None => shift,
        Some(a) => {
            let c = (width as f64 / 2.0, height as f64 / 2.0);
            shift * Affine::translate(c) * Affine::rotate(a.to_radians()) * Affine::translate((-c.0, -c.1))
        }
    }
}

/// The primary language subtag, lower case (`hr` of `hr-HR`).
fn primary(tag: &str) -> String {
    tag.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase()
}

/// The installed tag `wanted` stands for: the same tag (any case), else
/// one with the same primary language.
pub(crate) fn match_tag(wanted: &str, available: &[LanguageInfo]) -> Option<String> {
    let w = wanted.trim();
    if let Some(l) = available.iter().find(|l| l.tag.eq_ignore_ascii_case(w)) {
        return Some(l.tag.clone());
    }
    let p = primary(w);
    available.iter().find(|l| !p.is_empty() && primary(&l.tag) == p).map(|l| l.tag.clone())
}

/// The tags to recognize with for `choice` (see [`LanguageChoice`]).
pub(crate) fn candidates(choice: &LanguageChoice, available: &[LanguageInfo], profile: &[String]) -> Result<Vec<String>> {
    if available.is_empty() {
        return Err(OcrError::NoLanguage);
    }
    let in_profile = || {
        let mut v: Vec<String> = Vec::new();
        for p in profile {
            if let Some(t) = match_tag(p, available) {
                if !v.contains(&t) {
                    v.push(t);
                }
            }
        }
        v
    };
    match choice {
        LanguageChoice::Tag(t) => match_tag(t, available).map(|t| vec![t]).ok_or_else(|| OcrError::LanguageNotInstalled {
            tag: t.clone(),
            available: available.iter().map(|l| l.tag.as_str()).collect::<Vec<_>>().join(", "),
        }),
        LanguageChoice::UserProfile => {
            Ok(vec![in_profile().into_iter().next().unwrap_or_else(|| available[0].tag.clone())])
        }
        LanguageChoice::Auto => {
            let mut v = in_profile();
            for l in available {
                if !v.contains(&l.tag) {
                    v.push(l.tag.clone());
                }
            }
            v.truncate(4);
            Ok(v)
        }
    }
}

/// Letters that only some languages use, by primary subtag.
fn special_letters(primary: &str) -> &'static str {
    match primary {
        "hr" | "bs" | "sr" => "čćđšž",
        "sl" => "čšž",
        "cs" => "áčďéěíňóřšťúůýž",
        "sk" => "áäčďéíĺľňóôŕšťúýž",
        "pl" => "ąćęłńóśźż",
        "de" => "äöüß",
        "hu" => "áéíóöőúüű",
        "fr" => "àâæçéèêëîïôœùûüÿ",
        "es" => "áéíñóúü",
        "pt" => "ãõâêôáéíóúàç",
        "it" => "àèéìòù",
        "ro" => "ăâîșțşţ",
        "tr" => "çğıöşü",
        "da" | "nb" | "nn" | "no" => "æøå",
        "sv" => "åäö",
        "fi" => "äö",
        _ => "",
    }
}

/// A confidence proxy for a recognition in language `tag` (the engine
/// reports no confidence): characters of clean words (letters only, digits
/// only, with inner hyphens or apostrophes) count fully, mixed words half,
/// odd symbols cost two each, and letters typical of the language add half
/// a point each (Croatian text read as English loses its č, ć, đ, š, ž).
pub fn score_text(lines: &[Line], tag: &str) -> f64 {
    let special = special_letters(&primary(tag));
    let outer = |c: char| c.is_ascii_punctuation() || "„“”‘’«»…–—".contains(c);
    let mut score = 0.0;
    for w in lines.iter().flat_map(|l| &l.words) {
        let t = w.text.trim_matches(outer);
        if t.is_empty() {
            continue;
        }
        let letters = t.chars().filter(|c| c.is_alphabetic()).count();
        let digits = t.chars().filter(|c| c.is_numeric()).count();
        let inner = t.chars().filter(|c| "-'’.,/:".contains(*c)).count();
        let odd = t.chars().count() - letters - digits - inner;
        let clean = odd == 0 && (letters == 0 || digits == 0);
        score += if clean { (letters + digits) as f64 } else { (letters + digits) as f64 * 0.5 };
        score -= 2.0 * odd as f64;
        score += 0.5 * t.chars().flat_map(char::to_lowercase).filter(|c| special.contains(*c)).count() as f64;
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;

    fn langs(tags: &[&str]) -> Vec<LanguageInfo> {
        tags.iter().map(|t| LanguageInfo { tag: t.to_string(), name: t.to_string() }).collect()
    }

    #[test]
    fn choice_parsing() {
        assert_eq!(LanguageChoice::parse("auto"), LanguageChoice::Auto);
        assert_eq!(LanguageChoice::parse(" Profile "), LanguageChoice::UserProfile);
        assert_eq!(LanguageChoice::parse("hr"), LanguageChoice::Tag("hr".into()));
    }

    #[test]
    fn tags_match_by_primary_language() {
        let a = langs(&["en-US", "hr-HR"]);
        assert_eq!(match_tag("hr", &a).as_deref(), Some("hr-HR"));
        assert_eq!(match_tag("HR-hr", &a).as_deref(), Some("hr-HR"));
        assert_eq!(match_tag("en-GB", &a).as_deref(), Some("en-US"));
        assert_eq!(match_tag("de", &a), None);
        assert_eq!(match_tag("", &a), None);
    }

    #[test]
    fn candidate_lists() {
        let a = langs(&["en-US", "hr-HR", "de-DE"]);
        let profile = vec!["hr".to_string(), "en-GB".to_string()];
        assert_eq!(candidates(&LanguageChoice::Tag("hr".into()), &a, &[]).unwrap(), vec!["hr-HR"]);
        assert!(matches!(
            candidates(&LanguageChoice::Tag("fr".into()), &a, &[]),
            Err(OcrError::LanguageNotInstalled { ref available, .. }) if available == "en-US, hr-HR, de-DE"
        ));
        assert_eq!(candidates(&LanguageChoice::UserProfile, &a, &profile).unwrap(), vec!["hr-HR"]);
        assert_eq!(candidates(&LanguageChoice::UserProfile, &a, &["ja".into()]).unwrap(), vec!["en-US"]);
        assert_eq!(candidates(&LanguageChoice::Auto, &a, &profile).unwrap(), vec!["hr-HR", "en-US", "de-DE"]);
        assert!(matches!(candidates(&LanguageChoice::Auto, &[], &profile), Err(OcrError::NoLanguage)));
    }

    #[test]
    fn score_prefers_clean_text_and_the_languages_letters() {
        let line = |t: &str| Line::new(t.split(' ').map(|w| Word::new(w, [0.0, 0.0, 1.0, 1.0])).collect());
        let hr = [line("Čađa i žeđ, šuma.")];
        let as_en = [line("Caa i ze, suma.")];
        assert!(score_text(&hr, "hr-HR") > score_text(&as_en, "en-US"));
        let garbage = [line("H#l|o w@r^d")];
        let clean = [line("Hello world")];
        assert!(score_text(&clean, "en-US") > score_text(&garbage, "en-US"));
        assert_eq!(score_text(&[line("2026")], "en"), 4.0);
        assert_eq!(score_text(&[], "en"), 0.0);
    }

    #[test]
    fn engine_frame_turns_back_about_the_centre() {
        use hayro_interpret::kurbo::Point;
        // Without an angle: the tile offset only.
        let p = engine_frame(None, 100, 50, 10, 20) * Point::new(1.0, 2.0);
        assert_eq!((p.x, p.y), (11.0, 22.0));
        // The measured case: a word reported at (160, 223.5) of a 4164 x 416
        // strip read at 2.5° lies at about (162, 144) in the bitmap.
        let p = engine_frame(Some(2.5), 4164, 416, 0, 0) * Point::new(160.0, 223.5);
        assert!((p.x - 162.0).abs() < 3.0 && (p.y - 144.5).abs() < 6.0, "{p:?}");
        // The centre stays.
        let c = engine_frame(Some(7.0), 200, 100, 0, 0) * Point::new(100.0, 50.0);
        assert!((c.x - 100.0).abs() < 1e-9 && (c.y - 50.0).abs() < 1e-9);
    }

    #[test]
    fn cancel_token() {
        let c = CancelToken::new();
        let d = c.clone();
        assert!(c.check().is_ok());
        d.cancel();
        assert!(c.is_cancelled());
        assert!(matches!(c.check(), Err(OcrError::Cancelled)));
    }
}
