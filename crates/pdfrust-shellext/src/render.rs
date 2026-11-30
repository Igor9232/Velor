//! Rendering one page on the CPU (hayro) for the shell extension, with the
//! bounds a handler inside somebody else's process needs.
//!
//! * The file is at most [`MAX_FILE_BYTES`]; a rendered page at most
//!   [`MAX_SIDE`] pixels on a side and [`MAX_PIXELS`] in all.
//! * Before a page is rendered, everything it draws is looked at
//!   ([`Budget`]): its content streams, forms, tiling patterns, Type 3
//!   glyphs, soft-mask groups and annotation appearances. A page whose
//!   content would decode to more than [`MAX_CONTENT_BYTES`], or that draws
//!   an image of more than [`MAX_IMAGE_PIXELS`] (or images of more than
//!   [`MAX_PAGE_IMAGE_PIXELS`] together), is not rendered
//!   ([`Error::PageTooComplex`]): hayro decodes images at their full size.
//! * Every render (and the scan) runs on one worker thread of a rayon pool
//!   made for that call and joined before it returns ([`isolated`]):
//!   hayro's parallel image passes run there instead of in rayon's global
//!   pool (whose threads would live on in the host process and run code of
//!   this DLL after it is unloaded), at most one core is used, and a panic
//!   of the renderer is caught and becomes [`Error::RenderFailed`].
//!
//! Not bounded: the time a pathological (but small) page takes to
//! interpret. hayro has no way to stop an interpretation; Windows runs
//! both handlers out of Explorer's process (the isolated thumbnail host,
//! `prevhost.exe`), which the shell abandons when they hang.

use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::object::{Array, Dict, Name, ObjectIdentifier, Stream};
use hayro::hayro_syntax::page::{Page, Resources};
use hayro::hayro_syntax::{DecryptionError, Filter, LoadPdfError, Pdf};
use hayro::kurbo::Affine;

/// Largest file read (bytes).
pub const MAX_FILE_BYTES: usize = 256 << 20;
/// Longest side of a rendered page (pixels).
pub const MAX_SIDE: u32 = 4096;
/// Most pixels of a rendered page.
pub const MAX_PIXELS: u64 = 16 << 20;
/// Largest image a rendered page may draw (pixels).
pub const MAX_IMAGE_PIXELS: u64 = 64 << 20;
/// Most image pixels (all images of the page together).
pub const MAX_PAGE_IMAGE_PIXELS: u64 = 192 << 20;
/// Most decoded content-stream bytes of one page (its forms, patterns,
/// glyph procedures and appearances included).
pub const MAX_CONTENT_BYTES: u64 = 64 << 20;
/// Most objects the scan of one page looks at.
const MAX_SCAN_OBJECTS: usize = 20_000;
/// Deepest nesting of resources the scan follows.
const MAX_SCAN_DEPTH: usize = 24;
/// Stack of the render thread (reserved address space; nested forms
/// recurse in the interpreter).
const RENDER_STACK: usize = 16 << 20;

/// Why a file or page could not be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The file is larger than [`MAX_FILE_BYTES`].
    FileTooLarge,
    /// The file needs a password.
    Password,
    /// The file is encrypted in a way hayro cannot read.
    Encrypted,
    /// Not a PDF (or damaged beyond repair).
    Invalid,
    /// The document has no pages (or not the one asked for).
    NoPage,
    /// The page exceeds a bound (see the module documentation).
    PageTooComplex,
    /// The renderer failed (or panicked) on this page.
    RenderFailed,
}

/// A rendered page: premultiplied BGRA8, top-down rows of `width * 4`
/// bytes, opaque (drawn on white).
#[derive(Debug, Clone)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// An opened document.
pub struct Document {
    pdf: Pdf,
}

impl Document {
    /// Open a PDF from its bytes (empty password only).
    pub fn open(data: Vec<u8>) -> Result<Self, Error> {
        if data.len() > MAX_FILE_BYTES {
            return Err(Error::FileTooLarge);
        }
        let pdf = catch_unwind(AssertUnwindSafe(|| Pdf::new(data))).map_err(|_| Error::Invalid)?;
        let pdf = pdf.map_err(|e| match e {
            LoadPdfError::Decryption(DecryptionError::PasswordProtected) => Error::Password,
            LoadPdfError::Decryption(_) => Error::Encrypted,
            LoadPdfError::Invalid => Error::Invalid,
        })?;
        if pdf.pages().is_empty() {
            return Err(Error::NoPage);
        }
        Ok(Self { pdf })
    }

    pub fn page_count(&self) -> usize {
        self.pdf.pages().len()
    }

    /// Size of page `index` as shown (crop box, turned by `/Rotate`), in
    /// points of 1/72 inch times `/UserUnit`, so pages of one document
    /// keep their relative sizes. `None` for a page that does not exist.
    pub fn page_size(&self, index: usize) -> Option<(f64, f64)> {
        let page = self.pdf.pages().get(index)?;
        let (w, h) = page_dimensions(page)?;
        let unit = page.user_unit() as f64;
        let unit = if unit.is_finite() && unit > 0.0 { unit.min(75_000.0) } else { 1.0 };
        Some((w * unit, h * unit))
    }

    /// Render page `index` fitted into `max_w` x `max_h` pixels (aspect
    /// kept, the longer side touching the box; further limited to
    /// [`MAX_SIDE`] and [`MAX_PIXELS`]).
    pub fn render(&self, index: usize, max_w: u32, max_h: u32) -> Result<Bitmap, Error> {
        let page = self.pdf.pages().get(index).ok_or(Error::NoPage)?;
        let (rw, rh) = page_dimensions(page).ok_or(Error::Invalid)?;
        let (w, h) = fit(rw, rh, max_w.min(MAX_SIDE), max_h.min(MAX_SIDE));
        let (w, h) = limit_pixels(w, h, MAX_PIXELS);
        isolated(|| {
            Budget::default().page(page)?;
            render_page(page, rw, rh, w, h)
        })
        .unwrap_or(Err(Error::RenderFailed))
    }
}

/// Width and height of `page` as hayro renders it at scale 1 (crop box
/// intersected with the media box, turned by `/Rotate`; no `/UserUnit`).
fn page_dimensions(page: &Page<'_>) -> Option<(f64, f64)> {
    let (w, h) = page.render_dimensions();
    let (w, h) = (w as f64, h as f64);
    (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some((w, h))
}

/// The largest size of aspect `w : h` that fits into `box_w` x `box_h`
/// (at least 1 x 1).
pub fn fit(w: f64, h: f64, box_w: u32, box_h: u32) -> (u32, u32) {
    let (bw, bh) = (box_w.max(1), box_h.max(1));
    if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
        return (bw, bh);
    }
    let scale = (bw as f64 / w).min(bh as f64 / h);
    let fw = ((w * scale).round() as u32).clamp(1, bw);
    let fh = ((h * scale).round() as u32).clamp(1, bh);
    (fw, fh)
}

/// `w` x `h` scaled down (aspect kept) to at most `max` pixels.
pub fn limit_pixels(w: u32, h: u32, max: u64) -> (u32, u32) {
    let px = w as u64 * h as u64;
    if px <= max {
        return (w, h);
    }
    let s = (max as f64 / px as f64).sqrt();
    (((w as f64 * s).floor() as u32).max(1), ((h as f64 * s).floor() as u32).max(1))
}

/// Run `f` on a fresh one-thread rayon pool that is joined before this
/// returns; `None` if `f` panicked or no thread could be started.
pub fn isolated<R: Send>(f: impl FnOnce() -> R + Send) -> Option<R> {
    let built = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .stack_size(RENDER_STACK)
        .thread_name(|_| "pdfrust-shell-render".into())
        // A panic of a job spawned without a waiter would abort the host.
        .panic_handler(|_| {})
        .build_scoped(|thread| thread.run(), |pool| pool.install(|| catch_unwind(AssertUnwindSafe(f)).ok()));
    built.ok().flatten()
}

/// The page into a `w` x `h` premultiplied BGRA8 bitmap on white.
fn render_page(page: &Page<'_>, rw: f64, rh: f64, w: u32, h: u32) -> Result<Bitmap, Error> {
    use hayro::hayro_interpret::util::TransformExt as _;
    use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, RenderSettings, Resources, TargetInit};

    let (w16, h16) = (u16::try_from(w).map_err(|_| Error::PageTooComplex)?, u16::try_from(h).map_err(|_| Error::PageTooComplex)?);
    // Single-threaded, whatever features vello_cpu was built with.
    let settings = RenderSettings { num_threads: 0, ..RenderSettings::default() };
    let mut ctx = RenderContext::new_with(w16, h16, settings);
    let transform = Affine::scale_non_uniform(w as f64 / rw, h as f64 / rh) * page.initial_transform(true).to_kurbo();
    let cache = hayro::RenderCache::new();
    hayro::render_into(page, &cache, &InterpreterSettings::default(), &hayro::RenderSettings::default(), &mut ctx, transform);
    ctx.flush();
    let mut pixmap = Pixmap::new(w16, h16);
    ctx.render_with(
        &mut pixmap,
        &mut Resources::default(),
        RasterizerSettings { target_init: TargetInit::Clear(hayro::vello_cpu::color::palette::css::WHITE), ..Default::default() },
    );
    let rgba = pixmap.data_as_u8_slice();
    if rgba.len() != w as usize * h as usize * 4 {
        return Err(Error::RenderFailed);
    }
    let mut bgra = rgba.to_vec();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Ok(Bitmap { width: w, height: h, bgra })
}

/// What one page would decode, counted against the bounds.
#[derive(Default)]
struct Budget {
    content: u64,
    images: u64,
    seen: HashSet<ObjectIdentifier>,
    objects: usize,
}

impl Budget {
    fn page(&mut self, page: &Page<'_>) -> Result<(), Error> {
        let raw = page.raw();
        if let Some(s) = raw.get::<Stream<'_>>(b"Contents") {
            self.content_stream(&s)?;
        } else if let Some(a) = raw.get::<Array<'_>>(b"Contents") {
            for s in a.iter::<Stream<'_>>() {
                self.content_stream(&s)?;
            }
        }
        self.resources(page.resources(), 0)?;
        if let Some(annots) = raw.get::<Array<'_>>(b"Annots") {
            for annot in annots.iter::<Dict<'_>>() {
                self.count()?;
                let Some(ap) = annot.get::<Dict<'_>>(b"AP") else { continue };
                if let Some(n) = ap.get::<Stream<'_>>(b"N") {
                    self.form(&n, 1)?;
                } else if let Some(states) = ap.get::<Dict<'_>>(b"N") {
                    for key in states.keys() {
                        if let Some(s) = states.get::<Stream<'_>>(&*key) {
                            self.form(&s, 1)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn count(&mut self) -> Result<(), Error> {
        self.objects += 1;
        if self.objects > MAX_SCAN_OBJECTS { Err(Error::PageTooComplex) } else { Ok(()) }
    }

    /// Whether `s` is looked at for the first time (direct streams always are).
    fn first_visit(&mut self, s: &Stream<'_>) -> Result<bool, Error> {
        self.count()?;
        match s.dict().obj_id() {
            Some(id) => Ok(self.seen.insert(id)),
            None => Ok(true),
        }
    }

    fn resources(&mut self, res: &Resources<'_>, depth: usize) -> Result<(), Error> {
        if depth > MAX_SCAN_DEPTH {
            return Ok(());
        }
        for key in res.x_objects.keys() {
            if let Some(s) = res.x_objects.get::<Stream<'_>>(&*key) {
                if is_name(s.dict(), b"Subtype", b"Image") {
                    self.image(&s)?;
                } else {
                    self.form(&s, depth + 1)?;
                }
            }
        }
        for key in res.patterns.keys() {
            // Tiling patterns are streams with resources; shading patterns
            // are dictionaries and draw no content.
            if let Some(s) = res.patterns.get::<Stream<'_>>(&*key) {
                self.form(&s, depth + 1)?;
            }
        }
        for key in res.fonts.keys() {
            let Some(font) = res.fonts.get::<Dict<'_>>(&*key) else { continue };
            self.count()?;
            if !is_name(&font, b"Subtype", b"Type3") {
                continue;
            }
            if let Some(procs) = font.get::<Dict<'_>>(b"CharProcs") {
                for glyph in procs.keys() {
                    if let Some(s) = procs.get::<Stream<'_>>(&*glyph) {
                        if self.first_visit(&s)? {
                            self.content_stream(&s)?;
                        }
                    }
                }
            }
            if let Some(r) = font.get::<Dict<'_>>(b"Resources") {
                self.resources(&Resources::new(r), depth + 1)?;
            }
        }
        for key in res.ext_g_states.keys() {
            let Some(gs) = res.ext_g_states.get::<Dict<'_>>(&*key) else { continue };
            self.count()?;
            if let Some(group) = gs.get::<Dict<'_>>(b"SMask").and_then(|m| m.get::<Stream<'_>>(b"G")) {
                self.form(&group, depth + 1)?;
            }
        }
        Ok(())
    }

    /// A form (or tiling pattern, or appearance stream): its content and
    /// its resources.
    fn form(&mut self, s: &Stream<'_>, depth: usize) -> Result<(), Error> {
        if depth > MAX_SCAN_DEPTH || !self.first_visit(s)? {
            return Ok(());
        }
        self.content_stream(s)?;
        if let Some(r) = s.dict().get::<Dict<'_>>(b"Resources") {
            self.resources(&Resources::new(r), depth)?;
        }
        Ok(())
    }

    fn image(&mut self, s: &Stream<'_>) -> Result<(), Error> {
        if !self.first_visit(s)? {
            return Ok(());
        }
        self.image_pixels(s.dict())?;
        for mask in [b"SMask".as_slice(), b"Mask".as_slice()] {
            if let Some(m) = s.dict().get::<Stream<'_>>(mask) {
                if self.first_visit(&m)? {
                    self.image_pixels(m.dict())?;
                }
            }
        }
        Ok(())
    }

    fn image_pixels(&mut self, dict: &Dict<'_>) -> Result<(), Error> {
        let w = dict.get::<u32>(b"Width").or_else(|| dict.get::<u32>(b"W")).unwrap_or(0) as u64;
        let h = dict.get::<u32>(b"Height").or_else(|| dict.get::<u32>(b"H")).unwrap_or(0) as u64;
        let px = w * h;
        self.images += px;
        if px > MAX_IMAGE_PIXELS || self.images > MAX_PAGE_IMAGE_PIXELS { Err(Error::PageTooComplex) } else { Ok(()) }
    }

    /// Count what a content stream decodes to. Flate streams (nearly all)
    /// are inflated piecewise and counted exactly, stopping at the budget;
    /// other filter chains are counted at the most they could expand to.
    fn content_stream(&mut self, s: &Stream<'_>) -> Result<(), Error> {
        let room = MAX_CONTENT_BYTES.saturating_sub(self.content);
        let filters = s.filters();
        let flate_only = filters.iter().filter(|f| **f != Filter::Crypt).count() == 1 && filters.contains(&Filter::FlateDecode);
        let mut used = 0u64;
        let mut over = false;
        let counted = flate_only
            && s.decode_flate_chunks(|chunk| {
                used += chunk.len() as u64;
                over = used > room;
                !over
            })
            .is_some();
        if !counted {
            // Not inflated piecewise (other filters, a predictor, damaged
            // data): the most it can expand to.
            let raw = s.raw_data().len() as u64;
            used = filters.iter().fold(raw, |n, f| n.saturating_mul(expansion(*f)));
            over = used > room;
        }
        self.content += used;
        if over { Err(Error::PageTooComplex) } else { Ok(()) }
    }
}

/// The most one input byte of filter `f` can decode to.
fn expansion(f: Filter) -> u64 {
    match f {
        Filter::FlateDecode => 1032,
        // A 12-bit code can stand for a 4096-byte string.
        Filter::LzwDecode => 2731,
        Filter::RunLengthDecode => 64,
        Filter::Ascii85Decode => 4,
        // Image filters in a content stream: hayro fails on them anyway.
        _ => 1,
    }
}

fn is_name(dict: &Dict<'_>, key: &[u8], value: &[u8]) -> bool {
    dict.get::<Name<'_>>(key).is_some_and(|n| n.as_ref() == value)
}

#[cfg(test)]
pub(crate) mod testpdf {
    //! Small PDFs written by hand for the tests (correct cross-reference
    //! tables, so hayro reads them without repairing).

    /// A PDF whose objects are `objects` (object `i + 1` is `objects[i]`,
    /// without `obj`/`endobj`), object 1 the catalog; `trailer_extra` is
    /// added to the trailer dictionary.
    pub fn build(objects: &[Vec<u8>], trailer_extra: &str) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(o);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R {trailer_extra} >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes(),
        );
        out
    }

    pub fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
        let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        v.extend_from_slice(data);
        v.extend_from_slice(b"\nendstream");
        v
    }

    /// One page per entry of `pages` (page dictionary entries besides
    /// `/Type /Parent /Contents`), each drawing `content`.
    pub fn pages(pages: &[&str], content: &[u8]) -> Vec<u8> {
        let n = pages.len();
        let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 3 + i)).collect();
        let mut objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")).into_bytes(),
        ];
        let content_obj = 3 + n;
        for p in pages {
            objects.push(format!("<< /Type /Page /Parent 2 0 R /Contents {content_obj} 0 R {p} >>").into_bytes());
        }
        objects.push(stream("", content));
        build(&objects, "")
    }

    /// A black rectangle over the left half of a 200 x 100 media box.
    pub const LEFT_HALF: &[u8] = b"0 0 0 rg 0 0 100 100 re f";

    /// An encrypted file (standard security handler, revision 2) whose user
    /// password is not empty.
    pub fn encrypted() -> Vec<u8> {
        let o = "<".to_string() + &"4F".repeat(32) + ">";
        let u = "<".to_string() + &"A5".repeat(32) + ">";
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>".to_vec(),
            format!("<< /Filter /Standard /V 1 /R 2 /O {o} /U {u} /P -4 >>").into_bytes(),
        ];
        let id = "<".to_string() + &"01".repeat(16) + ">";
        build(&objects, &format!("/Encrypt 4 0 R /ID [{id} {id}]"))
    }
}

#[cfg(test)]
mod tests {
    use super::testpdf::*;
    use super::*;

    fn px(b: &Bitmap, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * b.width + x) * 4) as usize;
        b.bgra[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn fit_keeps_the_aspect() {
        assert_eq!(fit(200.0, 100.0, 256, 256), (256, 128));
        assert_eq!(fit(100.0, 200.0, 256, 256), (128, 256));
        assert_eq!(fit(612.0, 792.0, 96, 96).1, 96);
        assert_eq!(fit(1.0, 100_000.0, 256, 256), (1, 256));
        assert_eq!(fit(f64::NAN, 1.0, 10, 20), (10, 20));
        assert_eq!(limit_pixels(4096, 4096, 16 << 20), (4096, 4096));
        let (w, h) = limit_pixels(8000, 4000, 1 << 20);
        assert!(w as u64 * h as u64 <= 1 << 20 && (w as f64 / h as f64 - 2.0).abs() < 0.01);
    }

    #[test]
    fn renders_a_page_fitted_and_opaque() {
        let doc = Document::open(pages(&["/MediaBox [0 0 200 100]"], LEFT_HALF)).unwrap();
        assert_eq!(doc.page_count(), 1);
        assert_eq!(doc.page_size(0), Some((200.0, 100.0)));
        let b = doc.render(0, 256, 256).unwrap();
        assert_eq!((b.width, b.height), (256, 128));
        assert_eq!(b.bgra.len(), 256 * 128 * 4);
        assert_eq!(px(&b, 10, 64), [0, 0, 0, 255], "left half black");
        assert_eq!(px(&b, 250, 64), [255, 255, 255, 255], "right half white");
        assert!(b.bgra.chunks_exact(4).all(|p| p[3] == 255));
    }

    #[test]
    fn colours_come_out_as_bgra() {
        let doc = Document::open(pages(&["/MediaBox [0 0 10 10]"], b"1 0 0 rg 0 0 10 10 re f")).unwrap();
        let b = doc.render(0, 16, 16).unwrap();
        assert_eq!(px(&b, 8, 8), [0, 0, 255, 255]);
    }

    #[test]
    fn rotate_crop_box_and_user_unit() {
        let doc = Document::open(pages(
            &[
                "/MediaBox [0 0 200 100] /Rotate 90",
                "/MediaBox [0 0 200 100] /CropBox [0 0 100 100]",
                "/MediaBox [0 0 200 100] /UserUnit 2",
            ],
            LEFT_HALF,
        ))
        .unwrap();
        // Turned a quarter clockwise: the left half of the page is on top.
        assert_eq!(doc.page_size(0), Some((100.0, 200.0)));
        let b = doc.render(0, 256, 256).unwrap();
        assert_eq!((b.width, b.height), (128, 256));
        assert_eq!(px(&b, 64, 10), [0, 0, 0, 255]);
        assert_eq!(px(&b, 64, 250), [255, 255, 255, 255]);
        // The crop box shows the black half only.
        assert_eq!(doc.page_size(1), Some((100.0, 100.0)));
        let b = doc.render(1, 64, 64).unwrap();
        assert_eq!((b.width, b.height), (64, 64));
        assert!(b.bgra.chunks_exact(4).all(|p| p == [0, 0, 0, 255]));
        // UserUnit makes the page larger, not differently shaped.
        assert_eq!(doc.page_size(2), Some((400.0, 200.0)));
        assert_eq!(doc.render(2, 256, 256).unwrap().width, 256);
    }

    #[test]
    fn password_and_broken_files_are_errors() {
        assert_eq!(Document::open(encrypted()).err(), Some(Error::Password));
        assert_eq!(Document::open(b"not a pdf at all".to_vec()).err(), Some(Error::Invalid));
        assert_eq!(Document::open(Vec::new()).err(), Some(Error::Invalid));
        let doc = Document::open(pages(&["/MediaBox [0 0 10 10]"], b"")).unwrap();
        assert_eq!(doc.render(5, 10, 10).err(), Some(Error::NoPage));
        assert!(doc.page_size(5).is_none());
    }

    #[test]
    fn huge_images_and_content_bombs_are_refused() {
        // An image claiming 100 000 x 100 000 pixels (10 bytes of data).
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] /Contents 4 0 R /Resources << /XObject << /Im 5 0 R >> >> >>"
                .to_vec(),
            stream("", b"q 10 0 0 10 0 0 cm /Im Do Q"),
            stream("/Type /XObject /Subtype /Image /Width 100000 /Height 100000 /ColorSpace /DeviceGray /BitsPerComponent 8", b"0123456789"),
        ];
        let doc = Document::open(build(&objects, "")).unwrap();
        assert_eq!(doc.render(0, 64, 64).err(), Some(Error::PageTooComplex));

        // The same image inside a form inside a form.
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] /Contents 4 0 R /Resources << /XObject << /F 6 0 R >> >> >>"
                .to_vec(),
            stream("", b"/F Do"),
            stream("/Type /XObject /Subtype /Image /Width 9000 /Height 9000 /ColorSpace /DeviceGray /BitsPerComponent 8", b"0"),
            stream("/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /XObject << /G 7 0 R >> >>", b"/G Do"),
            stream("/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /XObject << /Im 5 0 R >> >>", b"/Im Do"),
        ];
        let doc = Document::open(build(&objects, "")).unwrap();
        assert_eq!(doc.render(0, 64, 64).err(), Some(Error::PageTooComplex));

        // A run-length content stream that could expand beyond the budget
        // (2 MB of input, up to 64x).
        let rle = vec![0x81u8; 2 << 20];
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] /Contents 4 0 R >>".to_vec(),
            stream("/Filter /RunLengthDecode", &rle),
        ];
        let doc = Document::open(build(&objects, "")).unwrap();
        assert_eq!(doc.render(0, 64, 64).err(), Some(Error::PageTooComplex));
    }

    #[test]
    fn files_over_the_cap_are_refused() {
        assert_eq!(Document::open(vec![b' '; MAX_FILE_BYTES + 1]).err(), Some(Error::FileTooLarge));
    }

    #[test]
    fn isolated_catches_panics_and_joins() {
        assert_eq!(isolated(|| 7), Some(7));
        let none: Option<()> = isolated(|| panic!("hostile page"));
        assert!(none.is_none());
        // rayon work inside stays on the pool's single thread.
        let main = std::thread::current().id();
        let ids = isolated(|| {
            let (a, b) = rayon::join(|| std::thread::current().id(), || std::thread::current().id());
            (a, b, rayon::current_num_threads())
        })
        .unwrap();
        assert_eq!(ids.0, ids.1);
        assert_ne!(ids.0, main);
        assert_eq!(ids.2, 1);
    }
}
