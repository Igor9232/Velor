//! PDF side of pdfrust: opens documents with hayro and turns pages into
//! culled display lists that encode into `vello::Scene`.
//!
//! Public contract (do not break; additions are fine):
//! * [`Document::open`] â€“ memory-map and open a PDF, resolve page geometry.
//! * `impl PageSource for Document` â€“ see `pdfrust_core::PageSource`.
//!
//! Overview:
//! * [`Document`] owns the memory-mapped bytes and the parsed `hayro_syntax::Pdf`.
//!   Page sizes are resolved once at open time.
//! * `load_page` runs the hayro interpreter into a recording [`hayro_interpret::Device`]
//!   (`record.rs`) that produces an owned, immutable display list (`list.rs`).
//! * `PageContent::encode_region` walks that list, skipping whole subtrees whose
//!   bounding box misses the region, and encodes the rest into a `vello::Scene`
//!   (`encode.rs`). Large images are cropped and resampled per region (`image.rs`);
//!   shadings Vello cannot express are sampled on the CPU per region.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::{Context, InterpreterCache, InterpreterSettings, SharedObjectCache, TransformExt, interpret_page};
use pdfrust_core::kurbo::{Rect, Size};
use pdfrust_core::{PageContent, PageSource, SourceError};

mod attachments;
/// Comparing two documents (text, pages, pixels, document lists).
pub mod compare;
mod cost;
mod cpu;
mod encode;
mod fonts;
mod image;
mod index;
mod labels;
mod layers;
mod list;
mod lod;
mod metadata;
mod nav;
mod path;
mod pixels;
pub mod prepress;
#[cfg(test)]
mod prof;
mod record;
mod registry;
mod structure;
mod text;
#[doc(hidden)]
pub mod testpdf;
// Pages as SVG (vector export).
pub mod svg_export;
pub use svg_export::{SvgImage, SvgOptions, SvgStats};
pub mod vector_walk;
mod viewprefs;
mod xml;

pub use cost::RegionCost;
pub use encode::{EncodeOptions, ImageRecolor, Recolor, RecolorMode};
pub use layers::{Layer, LayerId, LayerNode, LayerUsage, Layers};
pub use record::{AnnotationFilter, PrintOptions};
pub use nav::{Dest, Link, OutlineItem, Target};
pub use nav::{
    Action, AnnotationRef, DestView, EmbeddedTarget, LinkInfo, MAX_SCRIPT_CHARS, NamedDest, OutlineNode, RemoteDest, Trigger,
    TriggeredAction, ViewFit, WinLaunch,
};
pub use attachments::{
    AfRelationship, Attachment, AttachmentError, AttachmentId, AttachmentSource, EInvoice, FileSpec, InvoiceSyntax, InvoiceXml,
    detect_invoice_xml, sanitize_file_name,
};
pub use labels::{LabelRange, LabelStyle, PageLabels};
pub use metadata::{
    DocumentInfo, EncryptionInfo, FontEntry, FontList, InfoEntry, InfoValue, PdfDate, Permissions, XmpInvoice, XmpMetadata, parse_xmp,
};
pub use structure::{MarkedText, StructAttributes, StructElement, StructKid, StructTree};
pub use viewprefs::{Duplex, OpenSettings, PageLayout, PageMode, PrintScaling, ViewerPreferences};
pub use list::{EncodeStats, PageList, PageStats};
pub use text::{Needle, Normalization, PageText, Query, QueryError, SearchOptions, Snippet, TextMatch};

use list::{DisplayList, Refiner};
use rayon::prelude::*;
use record::{DecodeDevice, DecodedImage, Deferred, DeferredSlot, INLINE_IMAGE_BUDGET, ImageMap, Recorder, Shared};

/// Transient heap memory of one image decode through `with_rgba` (the
/// fallback path), per pixel: hayro holds the source components (4 bytes
/// for CMYK), the converted RGB (3) and the soft mask (1) at the same time
/// (measured on a real print file: about 9 bytes per pixel).
const DECODE_BYTES_PER_PIXEL: u64 = 8;
/// The same for the fused decode (`decode_fused`) of a JPEG: the output
/// goes to a mapped file, the heap holds the soft mask (1 byte per pixel)
/// and its filter output while it is decoded (measured on a print file, two 240 Mpx
/// CMYK JPEGs with soft masks decoded at once: 1.6 GB peak private bytes,
/// about 3 bytes per pixel).
const FUSED_JPEG_BYTES_PER_PIXEL: u64 = 3;
/// Any other fused decode: the decoded samples (up to 4 bytes) and the
/// soft mask (1), plus the filter output of the mask while it is decoded.
const FUSED_BYTES_PER_PIXEL: u64 = 6;
/// Free physical memory left alone when sizing parallel decodes.
const DECODE_MEMORY_RESERVE: u64 = 1 << 30;
/// Bounds of [`parallel_decode_bytes`].
const MIN_PARALLEL_DECODE_BYTES: u64 = 512 << 20;
const MAX_PARALLEL_DECODE_BYTES: u64 = 16 << 30;

/// Upper bound on the transient decode memory of the images decoded at the
/// same time when a page's deferred images are decoded in parallel: what
/// fits in the physical memory that is free right now, less a reserve. On a
/// machine with little free memory the images of a page are decoded one
/// after the other (slower, but without pushing the system into its page
/// file); an image larger than the bound is still decoded, alone.
fn parallel_decode_bytes() -> u64 {
    let available = available_memory().unwrap_or(8 << 30).saturating_sub(DECODE_MEMORY_RESERVE);
    available.clamp(MIN_PARALLEL_DECODE_BYTES, MAX_PARALLEL_DECODE_BYTES)
}

/// Estimated transient heap bytes of decoding `r` (see the constants).
fn decode_bytes(r: &hayro_interpret::RasterImage<'_>) -> u64 {
    use hayro_interpret::hayro_syntax::Filter;
    // Saturating: a hostile `/Width 4294967295 /Height 2147483648` is
    // above u64 range once multiplied by the bytes per pixel.
    let px = (r.width() as u64).saturating_mul(r.height() as u64);
    let per_pixel = if record::fused_disabled() {
        DECODE_BYTES_PER_PIXEL
    } else if r.stream().filters().iter().all(|f| matches!(f, Filter::DctDecode | Filter::Crypt)) {
        FUSED_JPEG_BYTES_PER_PIXEL
    } else {
        FUSED_BYTES_PER_PIXEL
    };
    px.saturating_mul(per_pixel)
}

/// Split `items` (weight, value) into at most `max_groups` groups whose
/// weights add up to at most `budget` each where possible (an item heavier
/// than the budget gets a group of its own): largest first, each into the
/// lightest group.
fn decode_groups<T>(mut items: Vec<(u64, T)>, budget: u64, max_groups: usize) -> Vec<Vec<T>> {
    if items.is_empty() {
        return Vec::new();
    }
    let largest = items.iter().map(|d| d.0).max().unwrap_or(1).max(1);
    let groups = ((budget / largest).max(1) as usize).min(max_groups.max(1)).min(items.len());
    items.sort_by(|a, b| b.0.cmp(&a.0));
    let mut buckets: Vec<(u64, Vec<T>)> = (0..groups).map(|_| (0, Vec::new())).collect();
    for (w, v) in items {
        let b = buckets.iter_mut().min_by_key(|b| b.0).unwrap();
        b.0 = b.0.saturating_add(w);
        b.1.push(v);
    }
    buckets.into_iter().map(|b| b.1).collect()
}

/// Physical memory currently available to applications, in bytes.
#[cfg(windows)]
pub(crate) fn available_memory() -> Option<u64> {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }
    extern "system" {
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    }
    let mut status = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };
    // SAFETY: `status` is a properly sized and initialised MEMORYSTATUSEX.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) } != 0;
    ok.then_some(status.avail_phys)
}

#[cfg(not(windows))]
pub(crate) fn available_memory() -> Option<u64> {
    None
}

/// When the page view simulates overprint (`/OP`, `/op`, `/OPM`): inks set
/// to overprint mix with what is under them instead of knocking it out, as
/// on press. Like Acrobat's "Use Overprint Preview", whose default is PDF/X
/// files only.
///
/// The simulation is in the display list (`record.rs`): an overprinting
/// paint is drawn with the Multiply blend mode, which is what inks on
/// different plates do (a white object set to overprint disappears, cyan
/// over yellow is green, a spot colour darkens the picture under it). It is
/// an approximation where the same ink is on both: there the top value
/// replaces the one below on press, and Multiply darkens. The exact picture,
/// plate by plate, is the Output preview (`prepress::sep`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OverprintPreview {
    Never,
    /// Documents with a `GTS_PDFX` output intent.
    #[default]
    PdfX,
    Always,
}

impl OverprintPreview {
    /// The name in settings files.
    pub fn code(self) -> &'static str {
        match self {
            OverprintPreview::Never => "never",
            OverprintPreview::PdfX => "pdfx",
            OverprintPreview::Always => "always",
        }
    }

    pub fn from_code(s: &str) -> Option<Self> {
        match s {
            "never" | "off" | "no" => Some(OverprintPreview::Never),
            "pdfx" | "pdf/x" | "auto" => Some(OverprintPreview::PdfX),
            "always" | "on" | "yes" => Some(OverprintPreview::Always),
            _ => None,
        }
    }
}

static OVERPRINT_PREVIEW: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);

/// Set when documents opened from now on simulate overprint (process-wide;
/// a document keeps what it was opened with: open it again to change it).
pub fn set_overprint_preview(mode: OverprintPreview) {
    let v = match mode {
        OverprintPreview::Never => 0,
        OverprintPreview::PdfX => 1,
        OverprintPreview::Always => 2,
    };
    OVERPRINT_PREVIEW.store(v, Ordering::Relaxed);
}

/// See [`set_overprint_preview`]. Default: PDF/X files.
pub fn overprint_preview() -> OverprintPreview {
    match OVERPRINT_PREVIEW.load(Ordering::Relaxed) {
        0 => OverprintPreview::Never,
        2 => OverprintPreview::Always,
        _ => OverprintPreview::PdfX,
    }
}

/// Whether the pages of `pdf` simulate overprint under `mode`.
fn simulates_overprint(pdf: &Pdf, mode: OverprintPreview) -> bool {
    match mode {
        OverprintPreview::Never => false,
        OverprintPreview::Always => true,
        OverprintPreview::PdfX => catch_unwind(AssertUnwindSafe(|| has_pdfx_intent(pdf))).unwrap_or(false),
    }
}

/// The catalog has a `GTS_PDFX` output intent (with or without a profile).
fn has_pdfx_intent(pdf: &Pdf) -> bool {
    use hayro_interpret::hayro_syntax::object::{Array, Dict, Name};
    let xref = pdf.xref();
    let Some(catalog) = xref.get::<Dict<'_>>(xref.root_id()) else { return false };
    let Some(intents) = catalog.get::<Array<'_>>(b"OutputIntents") else { return false };
    intents.iter::<Dict<'_>>().take(16).any(|i| i.get::<Name<'_>>(b"S").is_some_and(|n| n.as_str() == "GTS_PDFX"))
}

/// The interpreter settings of every document: installed fonts for the
/// fonts a PDF does not embed (`fonts.rs`), warnings to the log.
/// DeviceCMYK goes through the document's output intent profile, if it
/// has one (see [`output_intent_cmyk`]).
fn interpreter_settings(pdf: &Pdf) -> InterpreterSettings {
    InterpreterSettings {
        font_resolver: fonts::resolver(),
        warning_sink: warning_sink(),
        cmyk_profile: catch_unwind(AssertUnwindSafe(|| output_intent_cmyk(pdf))).ok().flatten(),
        ..InterpreterSettings::default()
    }
}

/// DeviceCMYK as the document's output intent says it is to be printed:
/// a `GTS_PDFX` `/OutputIntents` entry of the catalog with a usable CMYK
/// `/DestOutputProfile` first, then any other CMYK output intent.
fn output_intent_cmyk(pdf: &Pdf) -> Option<hayro_interpret::color::ColorSpace> {
    use hayro_interpret::hayro_syntax::object::{Array, Dict, Name, Stream};
    let xref = pdf.xref();
    let catalog = xref.get::<Dict<'_>>(xref.root_id())?;
    let intents = catalog.get::<Array<'_>>(b"OutputIntents")?;
    let mut fallback: Option<(hayro_interpret::color::ColorSpace, usize)> = None;
    for intent in intents.iter::<Dict<'_>>().take(16) {
        let Some(profile) = intent.get::<Stream<'_>>(b"DestOutputProfile") else { continue };
        if profile.dict().get::<i64>(b"N").is_some_and(|n| n != 4) {
            continue;
        }
        let Ok(data) = profile.decoded() else { continue };
        let Some(cs) = hayro_interpret::color::ColorSpace::device_cmyk_with_profile(&data) else { continue };
        if intent.get::<Name<'_>>(b"S").is_some_and(|n| n.as_str() == "GTS_PDFX") {
            log::debug!("DeviceCMYK through the PDF/X output intent profile ({} bytes)", data.len());
            return Some(cs);
        }
        if fallback.is_none() {
            fallback = Some((cs, data.len()));
        }
    }
    if let Some((cs, len)) = fallback {
        log::debug!("DeviceCMYK through the output intent profile ({len} bytes)");
        return Some(cs);
    }
    None
}

/// The transform from a page's default user space to its own space as
/// shown, in points: hayro-syntax's, scaled by the page's `/UserUnit`.
pub(crate) fn page_transform(page: &Page<'_>) -> pdfrust_core::kurbo::Affine {
    let uu = user_unit(page);
    pdfrust_core::kurbo::Affine::scale(uu) * page.initial_transform(true).to_kurbo()
}

/// `/UserUnit` of `page` (1 unless it is a sensible positive number).
pub(crate) fn user_unit(page: &Page<'_>) -> f64 {
    let uu = page.user_unit() as f64;
    if uu.is_finite() && uu > 0.0 { uu } else { 1.0 }
}

/// Interpreter warnings of one document go to the log: the first few as
/// warnings, the rest (a damaged file can produce one per image or glyph)
/// at debug level.
fn warning_sink() -> hayro_interpret::WarningSinkFn {
    const LOGGED: u32 = 16;
    let count = Arc::new(std::sync::atomic::AtomicU32::new(0));
    Arc::new(move |w| {
        let n = count.fetch_add(1, Ordering::Relaxed);
        if n < LOGGED {
            log::warn!("PDF interpreter: {w:?}");
        } else {
            if n == LOGGED {
                log::warn!("PDF interpreter: further warnings of this document are logged at debug level");
            }
            log::debug!("PDF interpreter: {w:?}");
        }
    })
}

/// The size of every page of `pdf` as shown (after `/Rotate`), in points
/// (scaled by its `/UserUnit`).
fn page_sizes(pdf: &Pdf) -> Vec<Size> {
    pdf.pages()
        .iter()
        .map(|p| {
            let (w, h) = p.render_dimensions();
            let uu = user_unit(p);
            Size::new(w as f64 * uu, h as f64 * uu)
        })
        .collect()
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Limits of the document-wide object cache (see
/// [`Document::bound_object_cache`]). A page rarely uses more than a few
/// dozen fonts and colour spaces, so these hold the working set of many
/// pages; a font program is typically 10-100 KB of decoded font data.
const MAX_CACHED_OBJECTS: usize = 4096;
const MAX_CACHED_FONT_PROGRAMS: usize = 512;

/// Complete decodes of a preview page's images, started together with the
/// previews (see `Document::refine`); holds the images until the preview
/// page is dropped, so the complete page finds them in the image registry.
///
/// The decodes run in the background with only weak handles to the
/// document and to this: once neither a page holds the prefetch nor the
/// document is open any more, the images not started yet are skipped (an
/// image being decoded is finished; the document is held only meanwhile).
#[derive(Default)]
pub(crate) struct Prefetch {
    images: std::sync::Mutex<Vec<Option<DecodedImage>>>,
}

/// `PDFRUST_NO_DC_DRAFT=1`: no low-resolution preview stage between a
/// draft and its complete page.
fn dc_draft_disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("PDFRUST_NO_DC_DRAFT").is_some())
}

/// `PDFRUST_DC_SEQUENTIAL=1`: the complete decodes start only when the
/// preview is refined, not together with the previews (to compare).
fn dc_sequential() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PDFRUST_DC_SEQUENTIAL").is_some())
}

/// `PDFRUST_NO_SHARED_CACHE=1` gives every page interpretation a fresh
/// hayro cache, as before the document-wide one (to compare).
fn shared_cache_disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("PDFRUST_NO_SHARED_CACHE").is_some())
}

/// Make room in `recorder` for the display list of a page whose content
/// stream has `len` bytes (only for large streams). Growing the arrays by
/// doubling copies everything recorded so far each time, into freshly
/// allocated memory that the system has to supply page by page: about half
/// of the page faults of loading a dense page (testdata/poster.pdf: 45 000).
/// The estimates are generous (dense pages take about 120 stream bytes per
/// entry, pages that clip every item 55, and about 30 per path point); the
/// memory that is not used is committed but never touched, and given back
/// when the list is finished (`Recorder::finish_parts` shrinks the arrays).
fn reserve_for(recorder: &mut Recorder<'_>, len: usize) {
    if len < 1 << 20 {
        return;
    }
    recorder.reserve((len / 48).min(1 << 20), (len / 32).min(8 << 20), (len / 24).min(8 << 20));
}

/// An opened PDF document.
pub struct Document {
    /// Handle to itself, for drafts that are completed later.
    weak: Weak<Document>,
    id: u64,
    pdf: Pdf,
    sizes: Vec<Size>,
    /// (Shared with the edited versions of this document, see
    /// [`Document::with_overlay`].)
    shared: Arc<Shared>,
    /// hayro's thread-safe caches (colour spaces, ICC profiles, parsed font
    /// programs), shared by every page and thread of this document.
    objects: SharedObjectCache,
    settings: InterpreterSettings,
    /// Page interpretations run so far (for tests and measurements).
    interpretations: AtomicU64,
    /// Outline and links (`nav.rs`), built on first use.
    nav: nav::NavCache,
    /// Optional content, recording and encoding options of this view of
    /// the document, and its loaded pages (`layers.rs`).
    view: layers::View,
}

/// Whether every `Item::Deferred` entry of `list` has the bounding box its
/// image gets in a recording without deferral (`Recorder::image_leaf`).
fn same_boxes(list: &DisplayList, slots: &[Option<DecodedImage>]) -> bool {
    list.entries.iter().all(|e| match &e.item {
        list::Item::Deferred { slot, transform, .. } => match slots.get(*slot as usize) {
            Some(Some((image, (sx, sy)))) => {
                list::image_bbox(image, &list::image_transform(*transform, *sx, *sy)) == e.bbox
            }
            _ => false,
        },
        _ => true,
    })
}

impl Document {
    /// Open a PDF file. The file is memory-mapped, never read fully into RAM.
    pub fn open(path: impl AsRef<Path>) -> Result<Arc<Self>, SourceError> {
        let file = std::fs::File::open(path.as_ref())?;
        // SAFETY: the mapping is read-only. As with every memory-mapped reader, the
        // file must not be truncated by another process while it is open.
        let map = unsafe { memmap2::Mmap::map(&file)? };
        Self::from_bytes(Arc::new(map))
    }

    /// Open a PDF from bytes already in memory (tests, generated documents).
    pub fn from_bytes(data: Arc<dyn AsRef<[u8]> + Send + Sync>) -> Result<Arc<Self>, SourceError> {
        Self::from_bytes_with_password(data, "")
    }

    /// Open an encrypted PDF file with its (user or owner) password.
    /// `SourceError::PasswordRequired` if the password is wrong; documents
    /// that are not encrypted, or only restricted (no open password), open
    /// with any password.
    pub fn open_with_password(path: impl AsRef<Path>, password: &str) -> Result<Arc<Self>, SourceError> {
        let file = std::fs::File::open(path.as_ref())?;
        // SAFETY: as in `open`.
        let map = unsafe { memmap2::Mmap::map(&file)? };
        Self::from_bytes_with_password(Arc::new(map), password)
    }

    /// [`Document::from_bytes`] with a password (see `open_with_password`).
    pub fn from_bytes_with_password(data: Arc<dyn AsRef<[u8]> + Send + Sync>, password: &str) -> Result<Arc<Self>, SourceError> {
        // `PdfData` wants a sized `Arc<T>`; wrap the trait object once (no copy).
        struct Bytes(Arc<dyn AsRef<[u8]> + Send + Sync>);
        impl AsRef<[u8]> for Bytes {
            fn as_ref(&self) -> &[u8] {
                (*self.0).as_ref()
            }
        }
        let pdf = catch_unwind(AssertUnwindSafe(|| Pdf::new_with_password(Arc::new(Bytes(data)), password)))
            .map_err(|_| SourceError::Invalid("parser panicked".into()))?
            .map_err(|e| match e {
                hayro_interpret::hayro_syntax::LoadPdfError::Decryption(
                    hayro_interpret::hayro_syntax::DecryptionError::PasswordProtected,
                ) => SourceError::PasswordRequired,
                e => SourceError::Invalid(format!("{e:?}")),
            })?;
        let sizes = page_sizes(&pdf);
        let mut settings = interpreter_settings(&pdf);
        let view = layers::View::open(&pdf, &mut settings);
        let overprint = simulates_overprint(&pdf, overprint_preview());
        Ok(Arc::new_cyclic(|weak| Self {
            weak: weak.clone(),
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            pdf,
            sizes,
            shared: Arc::new(Shared::new(overprint)),
            objects: SharedObjectCache::new(),
            settings,
            interpretations: AtomicU64::new(0),
            nav: nav::NavCache::default(),
            view,
        }))
    }

    /// The document outline (bookmarks), empty if it has none. Reads the
    /// outline's objects (no page is interpreted); for a background thread.
    pub fn outline(&self) -> Vec<OutlineItem> {
        catch_unwind(AssertUnwindSafe(|| nav::Nav::new(&self.pdf, &self.nav).outline())).unwrap_or_default()
    }

    /// The link annotations of page `index` (page space, see `nav.rs`).
    /// Reads the page's annotation objects only; for a background thread.
    pub fn page_links(&self, index: usize) -> Vec<Link> {
        catch_unwind(AssertUnwindSafe(|| nav::Nav::new(&self.pdf, &self.nav).page_links(index))).unwrap_or_default()
    }

    /// The parsed PDF, for document-level structures (signatures).
    pub fn raw_pdf(&self) -> &Pdf {
        &self.pdf
    }

    /// The parsed file (for reading its objects, e.g. to edit them).
    pub fn pdf(&self) -> &Pdf {
        &self.pdf
    }

    /// This document as an incremental update holding the objects in
    /// `data` would make it (see `hayro_syntax::Pdf::with_overlay`): a new
    /// document (with its own id) over the same file data. It shares this
    /// one's glyph outlines (keyed by font content) and decoded images,
    /// except images that refer to an object of the update (image keys are
    /// object numbers, which the update may give new content; see
    /// `record::Shared::overlay`), so its pages interpret without decoding
    /// the unchanged images again. hayro's object cache (colour spaces, ICC
    /// profiles, font programs, also keyed by object numbers) is its own.
    /// The page count must not change; the page sizes are read again.
    pub fn with_overlay(
        &self,
        data: Vec<u8>,
        objects: impl IntoIterator<Item = (hayro_interpret::hayro_syntax::object::ObjectIdentifier, usize)>,
    ) -> Result<Arc<Self>, SourceError> {
        let objects: Vec<_> = objects.into_iter().collect();
        let changed: Vec<_> = objects.iter().map(|(id, _)| *id).collect();
        let pdf = catch_unwind(AssertUnwindSafe(|| self.pdf.with_overlay(data, objects)))
            .map_err(|_| SourceError::Invalid("parser panicked".into()))?
            .map_err(|e| SourceError::Invalid(format!("{e:?}")))?;
        if pdf.pages().len() != self.sizes.len() {
            return Err(SourceError::Invalid("the edited page tree has a different page count".into()));
        }
        let sizes = catch_unwind(AssertUnwindSafe(|| page_sizes(&pdf)))
            .map_err(|_| SourceError::Invalid("parser panicked".into()))?;
        let mut settings = self.settings.clone();
        let view = self.view.overlay(&pdf, &mut settings);
        Ok(Arc::new_cyclic(|weak| Self {
            weak: weak.clone(),
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            pdf,
            sizes,
            shared: Arc::new(Shared::overlay(&self.shared, changed)),
            objects: SharedObjectCache::new(),
            settings,
            interpretations: AtomicU64::new(0),
            nav: nav::NavCache::default(),
            view,
        }))
    }

    /// This document as printed: annotations are drawn as the `Print` and
    /// `Hidden` flags say instead of `NoView` and `Hidden` (hayro's
    /// `RenderTarget::Print`), layers as their print state says (see
    /// `layers.rs`). A new document (its own id) over the same file and
    /// parsed cross-reference table, sharing this one's caches. Pages are
    /// encoded as on screen; see [`Document::for_print_with`] for the
    /// print options.
    pub fn for_print(&self) -> Result<Arc<Self>, SourceError> {
        self.for_print_with(&PrintOptions { annotations: AnnotationFilter::All, simplify: true })
    }

    /// [`Document::for_print`] with `options`: which annotations are
    /// printed, and whether pages are encoded with the screen's level of
    /// detail (`simplify`) or exactly. `NoZoom` annotations print at their
    /// nominal size.
    pub fn for_print_with(&self, options: &PrintOptions) -> Result<Arc<Self>, SourceError> {
        let mut settings = self.settings.clone();
        settings.render_target = hayro_interpret::RenderTarget::Print;
        settings.render_content = match options.annotations {
            AnnotationFilter::All | AnnotationFilter::DocumentAndForms => hayro_interpret::RenderContent::all(),
            AnnotationFilter::NoAnnotations => hayro_interpret::RenderContent::PAGE,
            AnnotationFilter::FormFieldsOnly => hayro_interpret::RenderContent::ANNOTATIONS,
        };
        let record = layers::RecordOptions {
            widgets_only: matches!(options.annotations, AnnotationFilter::DocumentAndForms | AnnotationFilter::FormFieldsOnly),
        };
        let encode = EncodeOptions { lod: options.simplify, nozoom_scale: None, ..self.view.encode };
        let view = self.view.printed(record, encode, &mut settings);
        self.derived(settings, view)
    }

    /// A view of this document over the same file and objects (nothing is
    /// edited) with other `settings` and `view` (see `for_print_with` and
    /// `layers.rs`): its own id, sharing this one's caches.
    fn derived(&self, settings: InterpreterSettings, view: layers::View) -> Result<Arc<Self>, SourceError> {
        let pdf = catch_unwind(AssertUnwindSafe(|| {
            self.pdf.with_overlay(Vec::new(), std::iter::empty()).or_else(|_| Pdf::new(self.pdf.data().clone()))
        }))
        .map_err(|_| SourceError::Invalid("parser panicked".into()))?
        .map_err(|e| SourceError::Invalid(format!("{e:?}")))?;
        if pdf.pages().len() != self.sizes.len() {
            return Err(SourceError::Invalid("the page tree reads differently".into()));
        }
        Ok(Arc::new_cyclic(|weak| Self {
            weak: weak.clone(),
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            pdf,
            sizes: self.sizes.clone(),
            // Same objects: everything is shared (nothing is edited).
            shared: Arc::new(Shared::overlay(&self.shared, std::iter::empty())),
            objects: self.objects.clone(),
            settings,
            interpretations: AtomicU64::new(0),
            nav: nav::NavCache::default(),
            view,
        }))
    }

    /// Images decoded through the document-wide image registry so far (each
    /// one at most once while a loaded page holds it).
    pub fn image_decodes(&self) -> u64 {
        self.shared.decodes()
    }

    /// Entries of the document-wide object cache: (colour spaces and ICC
    /// profiles, font programs), including failed lookups.
    pub fn object_cache_entries(&self) -> (usize, usize) {
        (self.objects.object_count(), self.objects.font_program_count())
    }

    /// Keep the document-wide object cache bounded: a document with very many
    /// distinct fonts or colour spaces would otherwise keep every parsed font
    /// program (with its decoded font file) for as long as it is open. Past
    /// the limits the cache is emptied; pages that are being interpreted keep
    /// what they already took from it, later pages fill it again.
    fn bound_object_cache(&self) {
        let (objects, programs) = self.object_cache_entries();
        if objects > MAX_CACHED_OBJECTS || programs > MAX_CACHED_FONT_PROGRAMS {
            self.objects.clear();
        }
    }

    /// Page interpretations run so far on this document (drafts, complete
    /// recordings and decode passes).
    pub fn interpretations(&self) -> u64 {
        self.interpretations.load(Ordering::Relaxed)
    }

    fn page_rect(&self, index: usize) -> Rect {
        let size = self.sizes[index];
        Rect::new(0.0, 0.0, size.width, size.height)
    }

    /// Set up the hayro interpreter for page `index` and run `f` with it.
    fn with_page<T>(
        &self,
        index: usize,
        f: impl for<'a> FnOnce(&Page<'a>, &mut Context<'a>) -> T,
    ) -> Result<T, SourceError> {
        let pages = self.pdf.pages();
        let page = pages.get(index).ok_or(SourceError::PageOutOfRange(index))?;
        let page_rect = self.page_rect(index);
        catch_unwind(AssertUnwindSafe(|| {
            // hayro's interpreter cache is `!Send` (its fonts are), so it is
            // created per call, but its colour spaces, ICC profiles and parsed
            // font programs come from the document-wide `objects`. Glyph
            // outlines are cached document-wide in `shared`.
            let cache = if shared_cache_disabled() {
                InterpreterCache::new()
            } else {
                self.bound_object_cache();
                InterpreterCache::with_shared_objects(&self.objects)
            };
            let mut ctx = Context::new(
                page_transform(page),
                page_rect,
                &cache,
                page.xref(),
                self.settings.clone(),
            );
            f(page, &mut ctx)
        }))
        .map_err(|_| SourceError::Page { page: index, reason: "interpreter panicked".into() })
    }

    /// The text of page `index` with the place of every character (see
    /// `text.rs`). Interprets the page (without decoding any image), so it
    /// belongs on a background thread; nothing is cached.
    pub fn page_text(&self, index: usize) -> Result<PageText, SourceError> {
        self.with_page(index, |page, ctx| {
            let mut device = text::TextDevice::with_page_box(self.page_rect(index));
            interpret_page(page, ctx, &mut device);
            device.finish()
        })
    }

    /// Record page `index` into a display list, starting from the already
    /// decoded `images`. With `inline_budget`, images beyond that many pixels
    /// are left out (a draft) and returned as (cache key, pixels).
    fn record(
        &self,
        index: usize,
        images: ImageMap,
        inline_budget: Option<u64>,
    ) -> Result<(DisplayList, ImageMap, Deferred), SourceError> {
        self.interpretations.fetch_add(1, Ordering::Relaxed);
        self.with_page(index, |page, ctx| {
            let mut recorder = Recorder::new(&self.shared, false)
                .with_images(images)
                .with_page(page_transform(page), self.view.record);
            if let Some(budget) = inline_budget {
                recorder = recorder.deferring(budget);
            }
            reserve_for(&mut recorder, page.page_stream().map_or(0, |s| s.len()));
            // The optional content groups the page asks about (`layers.rs`).
            let ((mut list, images, deferred), asked) = layers::collect(|| {
                interpret_page(page, ctx, &mut recorder);
                recorder.finish_parts()
            });
            list.set_oc_deps(asked);
            (list, images, deferred)
        })
    }

    /// Decode the images a draft left out through their handles, several
    /// at a time (bounded by [`parallel_decode_bytes`]), without
    /// interpreting the page. `None` for a slot without a handle or that
    /// failed to decode.
    fn decode_slots(&self, slots: &[DeferredSlot]) -> Vec<Option<DecodedImage>> {
        let groups = self.slot_groups(slots);
        let decoded: Vec<(usize, Option<DecodedImage>)> = groups
            .par_iter()
            .flat_map_iter(|group| group.iter().map(|&i| (i, self.decode_slot(&slots[i]))))
            .collect();
        let mut out = vec![None; slots.len()];
        for (i, image) in decoded {
            out[i] = image;
        }
        out
    }

    /// The groups (of indices into `slots`) [`Document::decode_slots`]
    /// decodes at the same time.
    fn slot_groups(&self, slots: &[DeferredSlot]) -> Vec<Vec<usize>> {
        let xref = self.pdf.xref();
        let weighted: Vec<(u64, usize)> = slots
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let w = s.handle.as_ref().and_then(|h| h.resolve(xref)).map_or(0, |r| decode_bytes(&r));
                (w, i)
            })
            .collect();
        decode_groups(weighted, parallel_decode_bytes(), rayon::current_num_threads())
    }

    /// Decode one deferred image through its handle (`None` without one or
    /// if it fails to decode).
    fn decode_slot(&self, slot: &DeferredSlot) -> Option<DecodedImage> {
        let r = slot.handle.as_ref()?.resolve(self.pdf.xref())?;
        catch_unwind(AssertUnwindSafe(|| record::decode_shared(&self.shared, &r))).ok().flatten()
    }

    /// Low-resolution previews of the images a draft left out (see
    /// `record::decode_preview`), all at once; `None` for the ones that
    /// have none.
    fn decode_previews(&self, slots: &[DeferredSlot]) -> Vec<Option<DecodedImage>> {
        let xref = self.pdf.xref();
        // On the preview pool (normal priority, the complete decodes that
        // run at the same time are below normal): ahead of those.
        registry::preview_pool().install(|| {
            slots
                .par_iter()
                .map(|s| {
                    let h = s.handle.as_ref()?;
                    let r = h.resolve(xref)?;
                    catch_unwind(AssertUnwindSafe(|| record::decode_preview(&r, h.width(), h.height()))).ok().flatten()
                })
                .collect()
        })
    }

    /// Whether any of `slots` is a JPEG (`DCTDecode` only), i.e. may get a
    /// preview; a cheap check before any preview work is started.
    fn has_jpeg(&self, slots: &[DeferredSlot]) -> bool {
        use hayro_interpret::hayro_syntax::Filter;
        let xref = self.pdf.xref();
        slots.iter().any(|s| {
            s.handle.as_ref().and_then(|h| h.resolve(xref)).is_some_and(|r| {
                let f = r.stream().filters();
                !f.is_empty() && f.iter().all(|f| matches!(f, Filter::DctDecode | Filter::Crypt))
            })
        })
    }

    /// Start decoding `slots` completely in the background (through the
    /// image registry, so a later [`Document::decode_slots`] of the same
    /// images waits for these decodes instead of repeating them); the
    /// returned handle keeps the decoded images alive until it is dropped.
    fn start_prefetch(&self, slots: &[DeferredSlot]) -> Arc<Prefetch> {
        let prefetch = Arc::new(Prefetch::default());
        let (doc, slots, p) = (self.weak.clone(), slots.to_vec(), Arc::downgrade(&prefetch));
        rayon::spawn(move || prefetch_decodes(doc, slots, p));
        prefetch
    }

    /// Decode the given images (by cache key) of page `index`, several at a
    /// time: the page is interpreted once per group of images on its own
    /// thread, with a device that only decodes that group's images. For
    /// drafts whose deferred images cannot all be decoded through a handle.
    fn decode_by_interpreting(&self, index: usize, wanted: &[&DeferredSlot]) -> Vec<(u128, Option<DecodedImage>)> {
        let weighted: Vec<(u64, u128)> = wanted.iter().map(|s| (s.pixels * DECODE_BYTES_PER_PIXEL, s.key)).collect();
        let groups = decode_groups(weighted, parallel_decode_bytes(), rayon::current_num_threads());
        groups
            .par_iter()
            .flat_map_iter(|keys| {
                let wanted: rustc_hash::FxHashSet<u128> = keys.iter().copied().collect();
                self.interpretations.fetch_add(1, Ordering::Relaxed);
                self.with_page(index, |page, ctx| {
                    let mut device = DecodeDevice::new(&self.shared, &wanted);
                    interpret_page(page, ctx, &mut device);
                    device.decoded
                })
                .unwrap_or_default()
            })
            .collect()
    }

    /// Complete a draft (see [`PageList::refined`]).
    ///
    /// The deferred images are decoded through their handles, in parallel,
    /// and the complete page draws the draft's own display list (shared, not
    /// copied) with its slots filled. That is exactly the page a recording
    /// without deferral gives, provided every image decoded and every image
    /// has the bounding box its placeholder had; otherwise (and for drafts
    /// with an image without a handle) the page is recorded again with the
    /// images decoded so far, as before.
    ///
    /// With `allow_preview`, a draft (not yet a preview) whose deferred
    /// images include baseline JPEGs first becomes a preview: the same list,
    /// its slots filled with 1/8-resolution images made from the JPEGs' DC
    /// coefficients (see [`RasterImage::decode_rgba8_preview`]), still a
    /// draft; the complete decodes are started at the same time (unless
    /// `PDFRUST_DC_SEQUENTIAL=1`), and the preview's refine gives the
    /// complete page. Without a qualifying image this is skipped.
    ///
    /// [`RasterImage::decode_rgba8_preview`]: hayro_interpret::RasterImage::decode_rgba8_preview
    pub(crate) fn refine(&self, draft: &PageList, r: &Refiner, allow_preview: bool) -> Option<Arc<PageList>> {
        let page_rect = self.page_rect(r.index);
        let mut prefetch = r.prefetch.clone();
        if allow_preview && !r.preview && !r.rerecord && !dc_draft_disabled() && self.has_jpeg(&r.deferred) {
            // Until the preview page is returned (see `PriorityBoost`).
            let _boost = registry::PriorityBoost::new();
            if !dc_sequential() {
                prefetch = Some(self.start_prefetch(&r.deferred));
            }
            let previews = self.decode_previews(&r.deferred);
            if previews.iter().any(Option::is_some) {
                let refiner = Refiner {
                    doc: r.doc.clone(),
                    index: r.index,
                    images: r.images.clone(),
                    deferred: r.deferred.clone(),
                    rerecord: false,
                    preview: true,
                    prefetch,
                };
                let page = PageList::with_slots(draft.display_list().clone(), previews, page_rect).with_refiner(refiner);
                return Some(Arc::new(page));
            }
        }
        // The complete images (the ones a prefetch decoded or is decoding
        // come from the image registry).
        let mut slots = self.decode_slots(&r.deferred);
        drop(prefetch);
        let complete = !r.rerecord && slots.iter().all(Option::is_some) && same_boxes(draft.display_list(), &slots);
        if complete {
            return Some(Arc::new(PageList::with_slots(draft.display_list().clone(), slots, page_rect)));
        }
        // Record again, with what was decoded.
        let mut images = r.images.clone();
        let missing: Vec<&DeferredSlot> = r
            .deferred
            .iter()
            .zip(&mut slots)
            .filter_map(|(s, d)| match d.take() {
                Some(image) => {
                    images.insert((s.key, [0; 4]), Some(image));
                    None
                }
                // An image that failed to decode through its handle fails
                // the same way while interpreting; one without a handle
                // (inline image) is decoded by interpreting the page.
                None if s.handle.is_some() => {
                    images.insert((s.key, [0; 4]), None);
                    None
                }
                None => Some(s),
            })
            .collect();
        for (key, image) in self.decode_by_interpreting(r.index, &missing) {
            images.insert((key, [0; 4]), image);
        }
        let (list, _, _) = self.record(r.index, images, None).ok()?;
        Some(Arc::new(PageList::new(list, page_rect)))
    }

    /// Interpret a page quickly: text, vectors and small images are complete,
    /// large images (more than a few megapixels per page in total) are grey
    /// placeholders. The result [`PageList::is_draft`] if anything was left
    /// out; [`PageList::refined`] then produces the complete page.
    pub fn load_page_draft(&self, index: usize) -> Result<Arc<PageList>, SourceError> {
        // A page the view this one was made from had loaded, unchanged here
        // (see `Document::with_layers`).
        if let Some(seed) = self.view.memo.take_seed(index) {
            let page = Arc::new(seed.for_view(self.weak.clone(), self.view.encode));
            self.view.memo.note(index, &page);
            return Ok(page);
        }
        let (list, images, deferred) = self.record(index, ImageMap::default(), Some(INLINE_IMAGE_BUDGET))?;
        let mut page = PageList::new(list, self.page_rect(index));
        if !deferred.images.is_empty() {
            let rerecord = deferred.dropped > 0 || deferred.images.iter().any(|s| s.handle.is_none());
            page = page.with_refiner(Refiner {
                doc: self.weak.clone(),
                index,
                images,
                deferred: deferred.images,
                rerecord,
                preview: false,
                prefetch: None,
            });
        }
        let page = Arc::new(page.with_encode_options(self.view.encode));
        self.view.memo.note(index, &page);
        Ok(page)
    }

    /// Interpret a page completely (all images decoded) and return the
    /// concrete display list (with statistics).
    pub fn load_page_list(&self, index: usize) -> Result<Arc<PageList>, SourceError> {
        let draft = self.load_page_draft(index)?;
        if !draft.is_draft() {
            return Ok(draft);
        }
        if let Some(full) = draft.refined_complete() {
            return Ok(full);
        }
        // Completing the draft failed: record everything in one pass.
        let (list, _, _) = self.record(index, ImageMap::default(), None)?;
        let page = Arc::new(PageList::new(list, self.page_rect(index)).with_encode_options(self.view.encode));
        self.view.memo.note(index, &page);
        Ok(page)
    }
}

/// The decodes of a prefetch (see [`Prefetch`]): like
/// [`Document::decode_slots`], with the document upgraded per image and
/// nothing more started once the prefetch or the document is gone.
fn prefetch_decodes(doc: Weak<Document>, slots: Vec<DeferredSlot>, prefetch: Weak<Prefetch>) {
    let Some(groups) = doc.upgrade().map(|d| d.slot_groups(&slots)) else { return };
    let decoded: Vec<(usize, Option<DecodedImage>)> = groups
        .par_iter()
        .flat_map_iter(|group| {
            group.iter().map(|&i| {
                if prefetch.strong_count() == 0 {
                    return (i, None);
                }
                let image = doc.upgrade().and_then(|d| d.decode_slot(&slots[i]));
                (i, image)
            })
        })
        .collect();
    let Some(p) = prefetch.upgrade() else { return };
    let mut out = vec![None; slots.len()];
    for (i, image) in decoded {
        out[i] = image;
    }
    *p.images.lock().unwrap_or_else(|e| e.into_inner()) = out;
}

impl PageSource for Document {
    fn id(&self) -> u64 {
        self.id
    }

    fn page_count(&self) -> usize {
        self.sizes.len()
    }

    fn page_size(&self, index: usize) -> Size {
        self.sizes.get(index).copied().unwrap_or(Size::ZERO)
    }

    /// Returns a draft when the page has large images; the engine completes
    /// it in the background through `PageContent::refine`.
    fn load_page(&self, index: usize) -> Result<Arc<dyn PageContent>, SourceError> {
        Ok(self.load_page_draft(index)? as Arc<dyn PageContent>)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_core::kurbo::Affine;
    use pdfrust_core::vello::Scene;

    fn assert_send_sync<T: Send + Sync + 'static>() {}

    /// Build a minimal one-page PDF (uncompressed) with the given content.
    fn pdf(content: &str, w: u32, h: u32, extra_page: &str) -> Vec<u8> {
        pdf_objs(content, w, h, extra_page, &[])
    }

    /// Like [`pdf`], with more objects numbered from 5 on.
    fn pdf_objs(content: &str, w: u32, h: u32, extra_page: &str, extra: &[String]) -> Vec<u8> {
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] {extra_page} /Contents 4 0 R >>"),
            format!("<< /Length {} >>
stream
{content}
endstream", content.len()),
        ];
        objs.extend(extra.iter().cloned());
        let mut out = b"%PDF-1.7
".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj
{o}
endobj
", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref
0 {}
0000000000 65535 f 
", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n 
").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer
<< /Size {} /Root 1 0 R >>
startxref
{xref}
%%EOF
", objs.len() + 1).as_bytes(),
        );
        out
    }

    #[test]
    fn parallel_decode_budget_is_sane() {
        let bytes = parallel_decode_bytes();
        assert!((MIN_PARALLEL_DECODE_BYTES..=MAX_PARALLEL_DECODE_BYTES).contains(&bytes));
        // Groups: as many as the budget allows for the largest item (one
        // after the other when it does not fit twice), balanced, largest first.
        let items = || vec![(10, 'a'), (3, 'b'), (4, 'c'), (6, 'd')];
        assert_eq!(decode_groups(items(), 12, 8), vec![vec!['a', 'd', 'c', 'b']]);
        assert_eq!(decode_groups(items(), 100, 2), vec![vec!['a', 'b'], vec!['d', 'c']]);
        assert!(decode_groups(Vec::<(u64, char)>::new(), 100, 2).is_empty());
        #[cfg(windows)]
        {
            let avail = available_memory().expect("GlobalMemoryStatusEx");
            // Between 64 MB and 16 TB: the structure was read correctly.
            assert!(avail > 64 << 20 && avail < 16 << 40, "{avail}");
        }
    }

    #[test]
    fn types_are_thread_safe() {
        assert_send_sync::<Document>();
        assert_send_sync::<PageList>();
    }

    #[test]
    fn open_sizes_and_ids() {
        let a = Document::from_bytes(Arc::new(pdf("", 200, 100, ""))).unwrap();
        let b = Document::from_bytes(Arc::new(pdf("", 200, 100, "/Rotate 90"))).unwrap();
        assert_ne!(a.id(), b.id());
        assert_eq!(a.page_count(), 1);
        assert_eq!(a.page_size(0), Size::new(200.0, 100.0));
        assert_eq!(b.page_size(0), Size::new(100.0, 200.0));
        assert!(matches!(a.load_page(1), Err(SourceError::PageOutOfRange(1))));
        assert!(Document::from_bytes(Arc::new(b"not a pdf".to_vec())).is_err());
    }

    #[test]
    fn culling_and_bboxes() {
        // Two rects: one top-left, one bottom-right (PDF y up), one clipped group.
        let content = "1 0 0 rg 10 80 10 10 re f 0 0 1 rg 180 10 10 10 re f                        q 0 0 50 50 re W n 0 1 0 rg 20 20 10 10 re f Q";
        let doc = Document::from_bytes(Arc::new(pdf(content, 200, 100, ""))).unwrap();
        let page = doc.load_page_list(0).unwrap();
        let b = page.content_bounds();
        assert!(b.x0 <= 10.0 && b.x1 >= 190.0, "{b:?}");
        // Top-left region (page space is y down): only the red rect.
        let mut scene = Scene::new();
        let st = page.encode_region_stats(&mut scene, Rect::new(0.0, 0.0, 40.0, 40.0), Affine::IDENTITY);
        assert_eq!(st.items, 1);
        // Bottom-right: only the blue rect; the clip subtree is skipped as a whole.
        let st = page.encode_region_stats(&mut scene, Rect::new(150.0, 60.0, 200.0, 100.0), Affine::IDENTITY);
        assert_eq!(st.items, 1);
        // Bottom-left: the green rect inside the clip.
        let st = page.encode_region_stats(&mut scene, Rect::new(0.0, 60.0, 60.0, 100.0), Affine::IDENTITY);
        assert_eq!(st.items, 1);
        // Everything.
        let st = page.encode_region_stats(&mut scene, Rect::new(0.0, 0.0, 200.0, 100.0), Affine::IDENTITY);
        assert_eq!(st.items, 3);
        assert!(page.region_cost(Rect::new(0.0, 0.0, 200.0, 100.0), Affine::IDENTITY).fits_vello());
    }

    fn testdata(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
    }

    /// A page with a large image comes back as a draft (placeholder instead
    /// of the image) and is completed by `refine`.
    #[test]
    fn large_images_are_deferred_then_refined() {
        let path = testdata("images.pdf");
        if !path.exists() {
            eprintln!("skipped: {} missing (run `pdfrust-cli gen-testdata`)", path.display());
            return;
        }
        let doc = Document::open(&path).unwrap();
        // Page 2 is a single 6000x4000 image.
        let draft = doc.load_page_draft(1).unwrap();
        assert!(draft.is_draft());
        let ds = draft.stats();
        assert_eq!(ds.deferred_images, 1);
        assert_eq!(ds.deferred_pixels, 24_000_000);
        assert!(ds.image_pixels <= INLINE_IMAGE_BUDGET, "{}", ds.image_pixels);
        // The draft is usable as it is: it encodes a placeholder, no image.
        let whole = Rect::new(0.0, 0.0, 1500.0, 1000.0);
        let mut scene = Scene::new();
        let st = draft.encode_region_stats(&mut scene, whole, Affine::scale(0.25));
        assert!(st.items >= 1);
        assert_eq!(st.image_pixels, 0);

        let n = doc.interpretations();
        let full = draft.refined().expect("refine");
        assert_eq!(doc.interpretations(), n, "refine interpreted the page");
        assert!(!full.is_draft());
        assert!(full.refined().is_none());
        assert_eq!(full.stats().image_pixels, 24_000_000);
        assert_eq!(full.stats().deferred_images, 0);
        // The placeholder and the image occupy the same slot of the list.
        assert_eq!(full.item_count(), draft.item_count());
        let mut scene = Scene::new();
        let st = full.encode_region_stats(&mut scene, whole, Affine::scale(0.25));
        assert!(st.image_pixels > 0);

        // While a page holds the image, another load of the page uses it
        // (no draft); once none does, the page is a draft again.
        assert!(!doc.load_page_draft(1).unwrap().is_draft());
        drop(full);
        drop(draft);

        // Through the engine-facing traits.
        let content = doc.load_page(1).unwrap();
        assert!(content.is_draft());
        let refined = content.refine().expect("refine");
        assert!(!refined.is_draft());
        assert!(refined.refine().is_none());
        assert!(refined.byte_size() > content.byte_size() + 90_000_000);

        // The complete loader never returns a draft.
        assert!(!doc.load_page_list(1).unwrap().is_draft());
    }

    /// Small images are decoded with the page; such pages are never drafts.
    #[test]
    fn pages_without_large_images_are_complete() {
        for name in ["text.pdf", "vectors.pdf", "transparency.pdf"] {
            let path = testdata(name);
            if !path.exists() {
                eprintln!("skipped: {} missing", path.display());
                continue;
            }
            let doc = Document::open(&path).unwrap();
            let page = doc.load_page(0).unwrap();
            assert!(!page.is_draft(), "{name}");
            assert!(page.refine().is_none(), "{name}");
        }
    }

    /// The cost grid adds up to the whole-region estimate and puts the
    /// segments where the content is.
    #[test]
    fn cost_grid_matches_preflight() {
        // 400 small squares in the left half of a 200 x 100 page.
        let mut content = String::new();
        for i in 0..400 {
            content.push_str(&format!("0 0 0 rg {} {} 2 2 re f ", (i % 20) * 5, (i / 20) * 5));
        }
        let doc = Document::from_bytes(Arc::new(pdf(&content, 200, 100, ""))).unwrap();
        let page = doc.load_page(0).unwrap();
        let region = Rect::new(0.0, 0.0, 200.0, 100.0);
        let t = Affine::scale(4.0);
        let total = page.preflight(region, t).segments.unwrap() as f32;
        let grid = page.cost_grid(region, t, 8, 4).unwrap();
        assert_eq!((grid.cols, grid.rows, grid.segments.len()), (8, 4, 32));
        let sum: f32 = grid.segments.iter().sum();
        assert!((sum - total).abs() <= total * 0.01, "grid {sum} vs preflight {total}");
        let left: f32 = (0..4).flat_map(|r| (0..4).map(move |c| r * 8 + c)).map(|i| grid.segments[i]).sum();
        assert!(left > sum * 0.95, "left half holds {left} of {sum}");
        // A region outside the page: an empty grid of the requested shape.
        let off = page.cost_grid(Rect::new(500.0, 500.0, 600.0, 600.0), t, 4, 4).unwrap();
        assert!(off.segments.iter().all(|&s| s == 0.0) && off.segments.len() == 16);
    }

    /// The parts of a scene encoding that determine what is drawn.
    pub(crate) fn fingerprint(scene: &Scene) -> (Vec<u32>, Vec<u32>, Vec<u32>, usize, u32, u32) {
        let e = scene.encoding();
        (
            e.path_tags.iter().map(|t| t.0 as u32).collect(),
            e.path_data.clone(),
            e.draw_tags.iter().map(|t| t.0).chain(e.draw_data.iter().copied()).collect(),
            e.transforms.len(),
            e.n_paths,
            e.n_path_segments,
        )
    }

    /// A page in the style of Illustrator / Skia / Chrome output: every item
    /// wrapped in its own `q <rect> W n ... Q`, in groups that are clipped
    /// again, all inside one page clip. No two leaves are consecutive.
    fn clipped_page() -> Vec<u8> {
        let mut s = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 11) as f64 / (1u64 << 53) as f64
        };
        let mut content = String::from("q 0 0 600 600 re W n ");
        for _ in 0..1500 {
            let (gx, gy) = (next() * 570.0, next() * 570.0);
            content.push_str(&format!("q {gx:.2} {gy:.2} 30 30 re W n "));
            for _ in 0..4 {
                let (x, y) = (gx + next() * 24.0, gy + next() * 24.0);
                let (r, g) = (next(), next());
                content.push_str(&format!(
                    "q {x:.2} {y:.2} 6 6 re W n {r:.2} {g:.2} 0.5 rg {:.2} {:.2} 4 4 re f Q ",
                    x + 1.0,
                    y + 1.0
                ));
            }
            content.push_str("Q ");
        }
        content.push_str("Q");
        pdf(&content, 600, 600, "")
    }

    /// Wrapping every item in a clip no longer disables the spatial index,
    /// and the indexed walks produce exactly what linear walks produce.
    #[test]
    fn clipped_items_are_indexed() {
        let doc = Document::from_bytes(Arc::new(clipped_page())).unwrap();
        let page = doc.load_page_list(0).unwrap();
        let mut linear = doc.load_page_list(0).unwrap();
        doc.view.memo.forget();
        Arc::get_mut(&mut linear).expect("unshared").drop_index();
        let n = page.item_count() as u64;
        assert!(n > 20_000, "{n}");

        // A small region looks at a few hundred entries, not all of them.
        let small = Rect::new(100.0, 100.0, 110.0, 110.0);
        let (enc, cost, runs) = page.walk_counts(small, Affine::IDENTITY);
        assert!(runs >= 1);
        assert!(enc < 400 && cost < 400, "visited {enc} / {cost} of {n} entries");
        let (enc_lin, cost_lin, runs_lin) = linear.walk_counts(small, Affine::IDENTITY);
        assert_eq!(runs_lin, 0);
        assert!(enc_lin > 1000 && cost_lin > 1000, "{enc_lin} / {cost_lin}");

        let regions = [
            small,
            Rect::new(0.0, 0.0, 600.0, 600.0),
            Rect::new(250.0, 40.0, 400.0, 90.0),
            Rect::new(590.0, 590.0, 700.0, 700.0),
            Rect::new(-10.0, 300.0, 5.0, 305.0),
        ];
        for region in regions {
            for t in [Affine::IDENTITY, Affine::scale(0.2), Affine::scale(3.0)] {
                let (mut a, mut b) = (Scene::new(), Scene::new());
                let sa = page.encode_region_stats(&mut a, region, t);
                let sb = linear.encode_region_stats(&mut b, region, t);
                assert_eq!(sa.items, sb.items, "{region:?}");
                assert!(fingerprint(&a) == fingerprint(&b), "encodings differ for {region:?} {t:?}");
                assert_eq!(page.region_cost(region, t), linear.region_cost(region, t), "{region:?}");
                let ga = page.cost_grid(region, t, 7, 5).unwrap();
                let gb = linear.cost_grid(region, t, 7, 5).unwrap();
                for (x, y) in ga.segments.iter().zip(&gb.segments) {
                    assert!((x - y).abs() <= 1e-3 * y.abs().max(1.0), "grid {x} vs {y}");
                }
            }
        }
    }

    /// The page clip of a list that leaves the page is left out when the
    /// target lies inside the page (it cannot clip anything there); clips of
    /// the content are kept even when they enclose the target (see the
    /// comment in `Encoder::encode_range`).
    #[test]
    fn root_clip_is_left_out_inside_the_page() {
        // hayro drops the first clip (it encloses the page); the blue square
        // reaches past the page edge, so the list leaves the page.
        let content = "q 0 0 200 100 re W n 1 0 0 rg 10 10 50 50 re f 0 0 1 rg 150 50 80 80 re f Q \
                       q 100 0 50 100 re W n 0 1 0 rg 0 0 200 100 re f Q \
                       q 5 5 190 90 re W n 0 0 0 rg 30 30 5 5 re f Q";
        let doc = Document::from_bytes(Arc::new(pdf(content, 200, 100, ""))).unwrap();
        let page = doc.load_page_list(0).unwrap();
        assert!(page.content_bounds().x1 > 200.0, "{:?}", page.content_bounds());
        let clips = |region: Rect| {
            let mut scene = Scene::new();
            let st = page.encode_region_stats(&mut scene, region, Affine::translate((-region.x0, -region.y0)));
            // Vello counts the begin and the end of a layer.
            (scene.encoding().n_clips / 2, st.items)
        };
        // Inside the page: the two content clips, no root clip.
        let (n, items) = clips(Rect::new(20.0, 20.0, 120.0, 80.0));
        assert_eq!((n, items), (2, 3));
        let (n, _) = clips(Rect::new(110.0, 20.0, 140.0, 80.0));
        assert_eq!(n, 1);
        // A target that extends past the page edge keeps the root clip.
        let (n, _) = clips(Rect::new(110.0, 20.0, 260.0, 80.0));
        assert_eq!(n, 2);
        // So does the whole page when the list leaves it ...
        let (n, _) = clips(Rect::new(-10.0, -10.0, 210.0, 110.0));
        assert_eq!(n, 3);
        // ... but not a list that stays inside the page.
        let inside = Document::from_bytes(Arc::new(pdf("q 100 0 50 100 re W n 0 1 0 rg 0 0 200 100 re f Q", 200, 100, "")))
            .unwrap()
            .load_page_list(0)
            .unwrap();
        let mut scene = Scene::new();
        inside.encode_region_stats(&mut scene, Rect::new(-10.0, -10.0, 210.0, 110.0), Affine::IDENTITY);
        assert_eq!(scene.encoding().n_clips / 2, 1);
    }

    /// `B` (fill and stroke) stores its path once for both items.
    #[test]
    fn fill_and_stroke_share_their_path() {
        let path = "10 10 m 50 10 l 60 30 l 40 45 l 20 40 l 12 25 l h";
        let bytes = |op: &str| {
            let doc = Document::from_bytes(Arc::new(pdf(&format!("0 0 1 rg 1 0 0 RG {path} {op}"), 200, 100, ""))).unwrap();
            let page = doc.load_page_list(0).unwrap();
            (page.item_count(), page.stats().list_bytes)
        };
        let (n_fill, fill) = bytes("f");
        let (n_both, both) = bytes("B");
        assert_eq!((n_fill, n_both), (1, 2));
        // One more entry and its stroke style, no more path bytes.
        assert_eq!(both, fill + std::mem::size_of::<list::Entry>() + std::mem::size_of::<pdfrust_core::kurbo::Stroke>());
    }

    /// Consecutive tiny fills of one colour become one draw object; a lone
    /// one is drawn as before.
    #[test]
    fn tiny_fills_are_batched() {
        let page = |colors: &[&str]| {
            let mut content = String::new();
            for i in 0..600 {
                let (x, y) = ((i % 30) as f64 * 6.0 + 1.0, (i / 30) as f64 * 4.0 + 1.0);
                content.push_str(&format!(
                    "{} rg {x} {y} m {} {y} l {} {} l {x} {} l {x} {} l h f ",
                    colors[i % colors.len()],
                    x + 2.0,
                    x + 2.0,
                    y + 2.0,
                    y + 2.0,
                    y + 1.0
                ));
            }
            let doc = Document::from_bytes(Arc::new(pdf(&content, 200, 100, ""))).unwrap();
            let page = doc.load_page_list(0).unwrap();
            let mut scene = Scene::new();
            // 2 pt boxes at 0.2: under a pixel each.
            let st = page.encode_region_stats(&mut scene, Rect::new(0.0, 0.0, 200.0, 100.0), Affine::scale(0.2));
            assert_eq!(st.items, 600);
            scene.encoding().n_paths
        };
        let one = page(&["1 0 0"]);
        let two = page(&["1 0 0", "0 0 1"]);
        assert!(one <= 3, "{one} draw objects for 600 tiny fills of one colour");
        assert!(two >= 600, "{two}: different colours must not be merged");
    }

    /// A tiling pattern with too many copies per tile is rasterized once per
    /// pixel size and reused by later tiles, with the same result.
    #[test]
    fn tiling_rasters_are_reused() {
        let cell = "1 0 0 rg 0 0 1 1 re f";
        let pattern = format!(
            "<< /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 2 2] /XStep 2 /YStep 2 /Resources << >> /Length {} >>\nstream\n{cell}\nendstream",
            cell.len()
        );
        let bytes = pdf_objs(
            "/Pattern cs /P1 scn 0 0 600 600 re f",
            600,
            600,
            "/Resources << /Pattern << /P1 5 0 R >> >>",
            &[pattern],
        );
        let doc = Document::from_bytes(Arc::new(bytes)).unwrap();
        let page = doc.load_page_list(0).unwrap();
        let a = Rect::new(0.0, 0.0, 300.0, 300.0);
        let b = Rect::new(300.0, 300.0, 600.0, 600.0);
        let t = |r: Rect| Affine::translate((-r.x0, -r.y0));
        let mut first = Scene::new();
        let sa = page.encode_region_stats(&mut first, a, t(a));
        assert!(sa.cpu_shading_pixels > 0, "the pattern was not rasterized");
        let mut other = Scene::new();
        let sb = page.encode_region_stats(&mut other, b, t(b));
        assert_eq!(sb.cpu_shading_pixels, 0, "rasterized again");
        let mut again = Scene::new();
        page.encode_region_stats(&mut again, a, t(a));
        assert!(fingerprint(&first) == fingerprint(&again));
        let img = |s: &Scene| -> Vec<u8> {
            s.encoding()
                .resources
                .patches
                .iter()
                .filter_map(|p| match p {
                    pdfrust_core::vello::low_level::vello_encoding::Patch::Image { image, .. } => {
                        Some(image.data.data().to_vec())
                    }
                    _ => None,
                })
                .flatten()
                .collect()
        };
        assert_eq!(img(&first), img(&again));
        assert!(!img(&first).is_empty());
    }

    /// Decodes every raster image it is given through the fused path and
    /// through `with_rgba` + `compose_rgba`, and compares the results.
    struct CompareDecodes {
        compared: usize,
        fused: usize,
        mismatches: Vec<String>,
    }

    impl<'a> hayro_interpret::Device<'a> for CompareDecodes {
        fn draw_path(&mut self, _: &pdfrust_core::kurbo::BezPath, _: hayro_interpret::DrawProps<'a>, _: &hayro_interpret::DrawMode) {}
        fn push_clip_path(&mut self, _: &hayro_interpret::ClipPath) {}
        fn push_transparency_group(&mut self, _: f32, _: Option<hayro_interpret::SoftMask<'a>>, _: hayro_interpret::BlendMode) {}
        fn draw_glyph_run(&mut self, _: &hayro_interpret::font::GlyphRun<'_, 'a>, _: hayro_interpret::DrawProps<'a>, _: &hayro_interpret::DrawMode) {}
        fn pop_clip(&mut self) {}
        fn pop_transparency_group(&mut self) {}
        fn draw_image(&mut self, image: hayro_interpret::Image<'a, '_>, _: hayro_interpret::ImageDrawProps<'a>) {
            let hayro_interpret::Image::Raster(r) = image else { return };
            let old = record::decode_raster_composed(&r);
            let new = record::decode_fused(&r);
            self.compared += 1;
            let what = format!("{}x{} image", r.width(), r.height());
            match (&old, &new) {
                (Some((a, sa)), Some((b, sb))) => {
                    self.fused += 1;
                    if (a.width, a.height, a.quality) != (b.width, b.height, b.quality) || sa != sb {
                        self.mismatches.push(format!("{what}: size, quality or scale differ"));
                    } else if a.base_pixels() != b.base_pixels() {
                        self.mismatches.push(format!("{what}: pixels differ"));
                    }
                }
                // The fused path may decline; the result is then the old one.
                (_, None) => {}
                (None, Some(_)) => self.mismatches.push(format!("{what}: only the fused path decodes it")),
            }
        }
    }

    fn compare_decodes(doc: &Document) -> CompareDecodes {
        let mut dev = CompareDecodes { compared: 0, fused: 0, mismatches: Vec::new() };
        for i in 0..doc.page_count() {
            doc.with_page(i, |page, ctx| interpret_page(page, ctx, &mut dev)).unwrap();
        }
        dev
    }

    /// The fused decode gives the same pixels, size, scale and quality as
    /// the `with_rgba` path, for the images of the test documents and for
    /// generated ones (soft mask smaller and larger than the image, inline
    /// image, gray, 1-bit with /Decode).
    #[test]
    fn fused_decode_equals_composed_decode() {
        // Hex-encoded, so the samples cover the whole byte range in a text PDF.
        let image = |dict: &str, data: &[u8]| {
            let hex: String = data.iter().map(|b| format!("{b:02x}")).collect::<String>() + ">";
            format!(
                "<< /Type /XObject /Subtype /Image {dict} /Filter /ASCIIHexDecode /Length {} >>\nstream\n{hex}\nendstream",
                hex.len()
            )
        };
        let rgb: Vec<u8> = (0..4 * 3 * 3).map(|i| (i * 37 % 256) as u8).collect();
        let alpha_small: Vec<u8> = vec![0, 128, 255, 64];
        let alpha_big: Vec<u8> = (0..8 * 6).map(|i| (i * 11 % 256) as u8).collect();
        let gray: Vec<u8> = (0..5 * 5).map(|i| (i * 9) as u8).collect();
        let bits: Vec<u8> = vec![0b1010_0000, 0b0101_0000, 0b1111_0000];
        let extra = vec![
            image("/Width 4 /Height 3 /ColorSpace /DeviceRGB /BitsPerComponent 8 /SMask 6 0 R", &rgb),
            image("/Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8", &alpha_small),
            image("/Width 4 /Height 3 /ColorSpace /DeviceRGB /BitsPerComponent 8 /SMask 8 0 R", &rgb),
            image("/Width 8 /Height 6 /ColorSpace /DeviceGray /BitsPerComponent 8", &alpha_big),
            image("/Width 5 /Height 5 /ColorSpace /DeviceGray /BitsPerComponent 8 /Interpolate true", &gray),
            image("/Width 4 /Height 3 /ColorSpace /DeviceGray /BitsPerComponent 1 /Decode [1 0]", &bits),
        ];
        let content = "q 40 0 0 30 0 0 cm /A Do Q q 40 0 0 30 50 0 cm /B Do Q q 50 0 0 50 100 0 cm /C Do Q \
                       q 40 0 0 30 0 50 cm /D Do Q \
                       q 20 0 0 20 60 60 cm BI /W 2 /H 2 /CS /RGB /BPC 8 /F /AHx ID 0a141e28323c46505a646e78> EI Q";
        let bytes = pdf_objs(
            content,
            200,
            100,
            "/Resources << /XObject << /A 5 0 R /B 7 0 R /C 9 0 R /D 10 0 R >> >>",
            &extra,
        );
        let doc = Document::from_bytes(Arc::new(bytes)).unwrap();
        let r = compare_decodes(&doc);
        assert!(r.mismatches.is_empty(), "{:?}", r.mismatches);
        assert_eq!((r.compared, r.fused), (5, 5), "images seen / decoded by the fused path");

        for name in ["images.pdf", "transparency.pdf", "poster.pdf", "clipped.pdf", "rotated.pdf"] {
            let path = testdata(name);
            if !path.exists() {
                eprintln!("skipped: {} missing", path.display());
                continue;
            }
            let r = compare_decodes(&Document::open(&path).unwrap());
            assert!(r.mismatches.is_empty(), "{name}: {:?}", r.mismatches);
            eprintln!("{name}: {} images compared, {} through the fused path", r.compared, r.fused);
        }
    }

    /// The same comparison on a real print file (two 240 Mpx CMYK JPEGs
    /// with soft masks):
    /// `PDFRUST_COMPARE_PDF=<pdf> cargo test --release -p pdfrust-scene fused_decode_real_file -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn fused_decode_real_file() {
        let Some(path) = std::env::var("PDFRUST_COMPARE_PDF").ok().filter(|p| Path::new(p).exists()) else {
            eprintln!("skipped: set PDFRUST_COMPARE_PDF to an existing print file");
            return;
        };
        let r = compare_decodes(&Document::open(&path).unwrap());
        assert!(r.mismatches.is_empty(), "{:?}", r.mismatches);
        assert!(r.compared > 0);
        println!("{path}: {} images compared, {} through the fused path", r.compared, r.fused);
    }

    /// `data` run-length encoded (`/RunLengthDecode`), then hex-encoded.
    fn rle_hex(data: &[u8]) -> String {
        let mut out = Vec::new();
        let mut i = 0;
        while i < data.len() {
            let mut run = 1;
            while i + run < data.len() && run < 128 && data[i + run] == data[i] {
                run += 1;
            }
            if run >= 2 {
                out.extend_from_slice(&[(257 - run) as u8, data[i]]);
                i += run;
            } else {
                let start = i;
                while i < data.len() && i - start < 128 && (i + 1 >= data.len() || data[i + 1] != data[i]) {
                    i += 1;
                }
                if i == start {
                    i += 1;
                }
                out.push((i - start - 1) as u8);
                out.extend_from_slice(&data[start..i]);
            }
        }
        out.push(128);
        out.iter().map(|b| format!("{b:02x}")).collect::<String>() + ">"
    }

    /// A `w x h` image of `n` components: blocks of 64 px in a pattern.
    fn blocks(w: usize, h: usize, n: usize, seed: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(w * h * n);
        for y in 0..h {
            for x in 0..w {
                for c in 0..n {
                    v.push(((x / 64 * 37 + y / 64 * 91 + c * 50 + seed * 13) % 256) as u8);
                }
            }
        }
        v
    }

    fn image_obj(dict: &str, data: &[u8]) -> String {
        let hex = rle_hex(data);
        format!(
            "<< /Type /XObject /Subtype /Image {dict} /Filter [/ASCIIHexDecode /RunLengthDecode] /Length {} >>\nstream\n{hex}\nendstream",
            hex.len()
        )
    }

    /// Everything in a scene encoding that determines what is drawn,
    /// including image pixels (cf. `scene_hash` in pdfrust-cli).
    fn digest(scene: &Scene) -> u64 {
        use pdfrust_core::vello::low_level::vello_encoding::Patch;
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        fingerprint(scene).hash(&mut h);
        let e = scene.encoding();
        for t in &e.transforms {
            for v in t.matrix.iter().chain(&t.translation) {
                v.to_bits().hash(&mut h);
            }
        }
        for p in &e.resources.patches {
            if let Patch::Image { draw_data_offset, image } = p {
                (draw_data_offset, image.width, image.height).hash(&mut h);
                image.data.data().hash(&mut h);
            }
        }
        e.n_clips.hash(&mut h);
        h.finish()
    }

    /// Digests of the whole page and of a few regions at a few scales, and
    /// the cost estimates, of `page`.
    fn page_digest(page: &PageList, size: Size) -> Vec<(u64, u64, RegionCost)> {
        let mut out = Vec::new();
        let (w, h) = (size.width, size.height);
        let regions = [
            Rect::new(0.0, 0.0, w, h),
            Rect::new(0.0, 0.0, w / 2.0, h / 3.0),
            Rect::new(w / 3.0, h / 4.0, w * 0.9, h * 0.6),
            Rect::new(w * 0.7, h * 0.7, w * 1.1, h * 1.1),
        ];
        for region in regions {
            for s in [0.05, 0.3, 1.0] {
                let t = Affine::scale(s) * Affine::translate((-region.x0, -region.y0));
                let mut scene = Scene::new();
                let st = page.encode_region_stats(&mut scene, region, t);
                out.push((digest(&scene), st.items as u64 * 1_000_003 + st.image_pixels, page.region_cost(region, t)));
            }
        }
        out
    }

    /// A page with two large raster images (one drawn twice, one with a soft
    /// mask), a small one, vector content and text-like fills around them.
    fn deferred_page(inline_large: bool) -> Vec<u8> {
        let (w1, h1) = (3000, 2200);
        let (w2, h2) = (2600, 2400);
        let a = blocks(w1, h1, 3, 1);
        let b = blocks(w2, h2, 1, 2);
        let mask = blocks(w2 / 2, h2 / 2, 1, 3);
        let small = blocks(300, 200, 3, 4);
        let extra = vec![
            image_obj(&format!("/Width {w1} /Height {h1} /ColorSpace /DeviceRGB /BitsPerComponent 8"), &a),
            image_obj(&format!("/Width {w2} /Height {h2} /ColorSpace /DeviceGray /BitsPerComponent 8 /SMask 7 0 R"), &b),
            image_obj(&format!("/Width {} /Height {} /ColorSpace /DeviceGray /BitsPerComponent 8", w2 / 2, h2 / 2), &mask),
            image_obj("/Width 300 /Height 200 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Interpolate true", &small),
        ];
        let mut content = String::from("0.2 0.4 0.8 rg 10 10 580 380 re f ");
        content.push_str("q 300 0 0 220 20 150 cm /A Do Q ");
        content.push_str("q 0 0 300 200 re W n q 200 0 0 180 250 30 cm /B Do Q Q ");
        content.push_str("q 0.5 1 -1 0.5 400 50 cm 100 0 0 80 0 0 cm /A Do Q ");
        content.push_str("q 60 0 0 40 500 300 cm /S Do Q ");
        if inline_large {
            let px = blocks(2600, 2400, 1, 5);
            content.push_str(&format!(
                "q 120 0 0 100 30 20 cm BI /W 2600 /H 2400 /CS /G /BPC 8 /F [/AHx /RL] ID {} EI Q ",
                rle_hex(&px)
            ));
        }
        for i in 0..300 {
            content.push_str(&format!("{} 0 0 rg {} {} 3 2 re f ", (i % 7) as f64 / 7.0, (i * 13) % 590, (i * 7) % 390));
        }
        pdf_objs(&content, 600, 400, "/Resources << /XObject << /A 5 0 R /B 6 0 R /S 8 0 R >> >>", &extra)
    }

    /// The page a draft completes to is the page a recording without
    /// deferral gives (encodings including image pixels, item counts, cost
    /// estimates), and it is produced without interpreting the page again.
    #[test]
    fn refined_draft_equals_single_pass() {
        for inline_large in [false, true] {
            let doc = Document::from_bytes(Arc::new(deferred_page(inline_large))).unwrap();
            let size = doc.page_size(0);
            let n0 = doc.interpretations();
            let draft = doc.load_page_draft(0).unwrap();
            assert_eq!(doc.interpretations() - n0, 1);
            assert!(draft.is_draft());
            assert_eq!(draft.stats().deferred_images, 2 + inline_large as usize);
            let draft_digest = page_digest(&draft, size);
            let n1 = doc.interpretations();
            let refined = draft.refined().expect("refine");
            let refine_interpretations = doc.interpretations() - n1;
            if inline_large {
                // An inline image has no handle: decoded by interpreting the
                // page once, and the page is recorded again (as before).
                assert_eq!(refine_interpretations, 2);
            } else {
                assert_eq!(refine_interpretations, 0, "refine interpreted the page");
                assert!(Arc::ptr_eq(refined.display_list(), draft.display_list()), "the list was not shared");
            }
            assert!(!refined.is_draft() && refined.refined().is_none());
            let (list, _, deferred) = doc.record(0, ImageMap::default(), None).unwrap();
            assert!(deferred.images.is_empty());
            let single = PageList::new(list, doc.page_rect(0));
            assert_eq!(refined.item_count(), single.item_count());
            assert_eq!(refined.stats().images, single.stats().images);
            assert_eq!(refined.stats().image_pixels, single.stats().image_pixels);
            assert_eq!(refined.stats().deferred_images, 0);
            assert_eq!(refined.content_bounds(), single.content_bounds());
            assert!(page_digest(&refined, size) == page_digest(&single, size), "inline_large {inline_large}");
            for (region, t) in [(Rect::new(0.0, 0.0, 600.0, 400.0), Affine::scale(0.5))] {
                assert_eq!(refined.cost_grid(region, t, 9, 7).unwrap().segments, single.cost_grid(region, t, 9, 7).unwrap().segments);
            }
            // The draft still draws its placeholders.
            assert!(page_digest(&draft, size) == draft_digest);
            let px = |p: &PageList| {
                let mut scene = Scene::new();
                p.encode_region_stats(&mut scene, Rect::new(0.0, 0.0, 600.0, 400.0), Affine::scale(2.0)).image_pixels
            };
            // Only the small image (at most its 300 x 200 pixels) is drawn.
            assert!(px(&draft) <= 60_000 && px(&refined) > px(&draft) + 200_000, "{} {}", px(&draft), px(&refined));
            // The complete loader agrees.
            assert!(page_digest(&doc.load_page_list(0).unwrap(), size) == page_digest(&single, size));
        }
    }

    /// Drafts and their completion from many threads at once (shared
    /// lists, parallel decodes inside parallel refines) give the same pages.
    #[test]
    fn concurrent_refine_and_load() {
        let doc = Document::from_bytes(Arc::new(deferred_page(false))).unwrap();
        let size = doc.page_size(0);
        let draft = doc.load_page_draft(0).unwrap();
        let expected = page_digest(&draft.refined().unwrap(), size);
        let draft_digest = page_digest(&draft, size);
        std::thread::scope(|s| {
            let hs: Vec<_> = (0..8)
                .map(|i| {
                    let (doc, draft) = (&doc, &draft);
                    s.spawn(move || {
                        let page = if i % 2 == 0 { draft.refined().unwrap() } else { doc.load_page_list(0).unwrap() };
                        (page_digest(&page, size), page_digest(draft, size))
                    })
                })
                .collect();
            for h in hs {
                let (refined, d) = h.join().unwrap();
                assert!(refined == expected);
                assert!(d == draft_digest);
            }
        });
    }

    /// A PDF of `pages` pages of `w x h` with the given contents, all with
    /// the resources `res`; `extra` objects are numbered from 3 on.
    fn pdf_pages(pages: &[String], w: u32, h: u32, res: &str, extra: &[String]) -> Vec<u8> {
        let first_page = 3 + extra.len();
        let kids: Vec<String> = (0..pages.len()).map(|i| format!("{} 0 R", first_page + 2 * i)).collect();
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len()),
        ];
        objs.extend(extra.iter().cloned());
        for (i, content) in pages.iter().enumerate() {
            objs.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources {res} /Contents {} 0 R >>",
                first_page + 2 * i + 1
            ));
            objs.push(format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()));
        }
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes(),
        );
        out
    }

    /// Six pages sharing a large background, a small logo and a stencil
    /// mask (in two colours), each with text-like fills of its own.
    fn shared_images_pdf() -> Vec<u8> {
        let bg = blocks(3000, 2200, 3, 1);
        let logo = blocks(300, 200, 3, 2);
        let stencil: Vec<u8> = (0..64 * 64 / 8).map(|i| (i * 37 % 256) as u8).collect();
        let extra = vec![
            image_obj("/Width 3000 /Height 2200 /ColorSpace /DeviceRGB /BitsPerComponent 8", &bg),
            image_obj("/Width 300 /Height 200 /ColorSpace /DeviceRGB /BitsPerComponent 8", &logo),
            image_obj("/Width 64 /Height 64 /ImageMask true /BitsPerComponent 1", &stencil),
        ];
        let pages: Vec<String> = (0..6)
            .map(|p| {
                let mut c = String::from("q 600 0 0 400 0 0 cm /Bg Do Q q 90 0 0 60 500 330 cm /Logo Do Q ");
                c.push_str("q 1 0 0 rg 40 0 0 40 20 20 cm /St Do Q q 0 0 1 rg 40 0 0 40 80 20 cm /St Do Q ");
                for i in 0..50 {
                    c.push_str(&format!("{} 0 0 rg {} {} 4 3 re f ", (p as f64) / 6.0, (i * 11 + p * 3) % 590, (i * 7) % 390));
                }
                c
            })
            .collect();
        pdf_pages(&pages, 600, 400, "<< /XObject << /Bg 3 0 R /Logo 4 0 R /St 5 0 R >> >>", &extra)
    }

    /// Images shared by several pages are decoded once while a loaded page
    /// holds them, also when the pages are loaded from 8 threads at once;
    /// the pages are those of documents that decode them per page; once no
    /// page holds an image any more it is freed (and decoded again when
    /// needed); a draft uses a shared image that is already decoded.
    #[test]
    fn shared_images_are_decoded_once() {
        let bytes = Arc::new(shared_images_pdf());
        let size = Size::new(600.0, 400.0);
        let fresh: Vec<_> = (0..6)
            .map(|i| {
                let doc = Document::from_bytes(bytes.clone()).unwrap();
                page_digest(&doc.load_page_list(i).unwrap(), size)
            })
            .collect();
        let doc = Document::from_bytes(bytes.clone()).unwrap();
        let pages: Vec<Arc<PageList>> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..8)
                .map(|t| {
                    let doc = &doc;
                    s.spawn(move || {
                        let i = t % 6;
                        let page = if t % 2 == 0 { doc.load_page_list(i).unwrap() } else { doc.load_page_draft(i).unwrap().refined().unwrap_or_else(|| doc.load_page_list(i).unwrap()) };
                        (i, page)
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect::<Vec<_>>().into_iter().map(|(_, p)| p).collect()
        });
        // Background, logo, stencil in red and in blue.
        assert_eq!(doc.image_decodes(), 4, "decodes while the pages are held");
        for (t, page) in pages.iter().enumerate() {
            assert!(page_digest(page, size) == fresh[t % 6], "page {}", t % 6);
        }
        // The other pages, loaded now: no decoding at all, and no draft.
        for i in 0..6 {
            let draft = doc.load_page_draft(i).unwrap();
            assert!(!draft.is_draft(), "page {i} deferred an image a loaded page holds");
            assert!(page_digest(&draft, size) == fresh[i]);
        }
        assert_eq!(doc.image_decodes(), 4);
        // Freed with the last page that used them.
        drop(pages);
        let page = doc.load_page_list(3).unwrap();
        assert_eq!(doc.image_decodes(), 8);
        assert!(page_digest(&page, size) == fresh[3]);
    }

    /// A small baseline JPEG encoder (tests only): no subsampling,
    /// quantization 1, smooth DC values plus a few AC coefficients per
    /// block, restart markers every `interval` MCUs, an Adobe marker with
    /// `transform` for 4 components.
    fn jpeg(w: usize, h: usize, comps: usize, interval: usize, transform: u8) -> Vec<u8> {
        let mut s = 0x9E37_79B9u64;
        let mut rnd = move |n: i32| -> i32 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s % (2 * n as u64 + 1)) as i32 - n
        };
        let mut out = vec![0xFF, 0xD8];
        let seg = |out: &mut Vec<u8>, marker: u8, body: &[u8]| {
            out.extend_from_slice(&[0xFF, marker]);
            out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
            out.extend_from_slice(body);
        };
        if comps == 4 {
            seg(&mut out, 0xEE, &[b'A', b'd', b'o', b'b', b'e', 0, 100, 0, 0, 0, 0, transform]);
        }
        let mut dqt = vec![0u8];
        dqt.extend_from_slice(&[1; 64]);
        seg(&mut out, 0xDB, &dqt);
        let mut sof = vec![8];
        sof.extend_from_slice(&(h as u16).to_be_bytes());
        sof.extend_from_slice(&(w as u16).to_be_bytes());
        sof.push(comps as u8);
        for c in 0..comps {
            sof.extend_from_slice(&[c as u8 + 1, 0x11, 0]);
        }
        seg(&mut out, 0xC0, &sof);
        let table = |class_id: u8, n: u8| {
            let mut t = vec![class_id];
            let mut counts = [0u8; 16];
            counts[3] = n;
            t.extend_from_slice(&counts);
            t.extend((0..n).collect::<Vec<u8>>());
            t
        };
        seg(&mut out, 0xC4, &table(0x00, 12));
        seg(&mut out, 0xC4, &table(0x10, 11));
        if interval > 0 {
            seg(&mut out, 0xDD, &(interval as u16).to_be_bytes());
        }
        let mut sos = vec![comps as u8];
        for c in 0..comps {
            sos.extend_from_slice(&[c as u8 + 1, 0x00]);
        }
        sos.extend_from_slice(&[0, 63, 0]);
        seg(&mut out, 0xDA, &sos);
        struct Bits {
            data: Vec<u8>,
            acc: u32,
            n: u32,
        }
        impl Bits {
            fn put(&mut self, v: u32, len: u32) {
                for i in (0..len).rev() {
                    self.acc = (self.acc << 1) | ((v >> i) & 1);
                    self.n += 1;
                    if self.n == 8 {
                        self.data.push(self.acc as u8);
                        if self.acc as u8 == 0xFF {
                            self.data.push(0);
                        }
                        self.acc = 0;
                        self.n = 0;
                    }
                }
            }
            fn flush(&mut self) {
                while self.n != 0 {
                    self.put(1, 1);
                }
            }
        }
        let mut bits = Bits { data: Vec::new(), acc: 0, n: 0 };
        let category = |v: i32| 32 - v.unsigned_abs().leading_zeros();
        let (mw, mh) = (w.div_ceil(8), h.div_ceil(8));
        let mut pred = vec![0i32; comps];
        for m in 0..mw * mh {
            if interval > 0 && m > 0 && m % interval == 0 {
                bits.flush();
                bits.data.extend_from_slice(&[0xFF, 0xD0 + ((m / interval - 1) % 8) as u8]);
                pred.iter_mut().for_each(|p| *p = 0);
            }
            let (bx, by) = ((m % mw) as i32, (m / mw) as i32);
            for (c, p) in pred.iter_mut().enumerate() {
                let dc = ((bx * 7 + by * 3 + c as i32 * 40) % 120 - 60) * 8 + rnd(40);
                let diff = dc - *p;
                *p = dc;
                let s = category(diff);
                bits.put(s, 4);
                let v = if diff < 0 { (diff - 1) as u32 } else { diff as u32 };
                bits.put(v & ((1 << s) - 1), s);
                for _ in 0..(rnd(1) + 1) {
                    let ac = rnd(40).max(1);
                    let s = category(ac);
                    bits.put(s, 4);
                    bits.put(ac as u32 & ((1 << s) - 1), s);
                }
                bits.put(0, 4);
            }
        }
        bits.flush();
        out.extend_from_slice(&bits.data);
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    /// `data` as a zlib stream of stored (uncompressed) deflate blocks.
    fn zlib_stored(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01];
        let mut chunks = data.chunks(65535).peekable();
        while let Some(c) = chunks.next() {
            out.push(chunks.peek().is_none() as u8);
            out.extend_from_slice(&(c.len() as u16).to_le_bytes());
            out.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
            out.extend_from_slice(c);
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &v in data {
            a = (a + v as u32) % 65521;
            b = (b + a) % 65521;
        }
        out.extend_from_slice(&((b << 16) | a).to_be_bytes());
        out
    }

    /// A one-page PDF with binary objects: 1 catalog, 2 pages, 3 page (with
    /// `res`), 4 content, then `extra` (dictionary, stream data) from 5 on.
    fn pdf_bin(content: &str, w: u32, h: u32, res: &str, extra: &[(String, Vec<u8>)]) -> Vec<u8> {
        let mut objs: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources {res} /Contents 4 0 R >>").into_bytes(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
        ];
        for (dict, data) in extra {
            let mut o = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
            o.extend_from_slice(data);
            o.extend_from_slice(b"\nendstream");
            objs.push(o);
        }
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(o);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes(),
        );
        out
    }

    /// A page with two large JPEGs (YCCK with a Flate soft mask, with
    /// restart markers; gray without) and a large Flate image, over vector
    /// content.
    fn jpeg_page() -> Vec<u8> {
        let (w, h) = (3000usize, 2200usize);
        let ycck = jpeg(w, h, 4, w.div_ceil(8), 2);
        let mask: Vec<u8> = (0..w * h).map(|i| (((i % w) / 13 + (i / w) / 7) * 9 % 256) as u8).collect();
        let gray = jpeg(2600, 2500, 1, 0, 0);
        let flate = blocks(2600, 2400, 1, 3);
        let extra = vec![
            (
                format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceCMYK /BitsPerComponent 8 /Filter /DCTDecode /SMask 6 0 R /Decode [1 0 1 0 1 0 1 0]"),
                ycck,
            ),
            (
                format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode"),
                zlib_stored(&mask),
            ),
            ("/Type /XObject /Subtype /Image /Width 2600 /Height 2500 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /DCTDecode".to_string(), gray),
            (
                "/Type /XObject /Subtype /Image /Width 2600 /Height 2400 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter [/ASCIIHexDecode /RunLengthDecode]".to_string(),
                rle_hex(&flate).into_bytes(),
            ),
        ];
        let mut content = String::from("0.9 0.8 0.2 rg 0 0 600 400 re f ");
        content.push_str("q 300 0 0 220 20 150 cm /A Do Q q 0.5 1 -1 0.5 400 50 cm 100 0 0 80 0 0 cm /G Do Q q 200 0 0 180 330 10 cm /F Do Q ");
        for i in 0..200 {
            content.push_str(&format!("{} 0 0 rg {} {} 3 2 re f ", (i % 5) as f64 / 5.0, (i * 13) % 590, (i * 7) % 390));
        }
        pdf_bin(&content, 600, 400, "<< /XObject << /A 5 0 R /G 7 0 R /F 8 0 R >> >>", &extra)
    }

    /// Draft -> preview (1/8-resolution JPEGs from their DC coefficients,
    /// still a draft, the other image still a placeholder, the same list)
    /// -> the complete page, identical to a recording without deferral; the
    /// preview images cover exactly the rectangles of the images.
    #[test]
    fn jpeg_drafts_get_a_preview_stage() {
        let doc = Document::from_bytes(Arc::new(jpeg_page())).unwrap();
        let size = doc.page_size(0);
        let draft = doc.load_page_draft(0).unwrap();
        assert_eq!(draft.stats().deferred_images, 3);
        let n = doc.interpretations();
        let preview = draft.refined().expect("preview");
        assert_eq!(doc.interpretations(), n, "the preview interpreted the page");
        if dc_draft_disabled() {
            assert!(!preview.is_draft());
            return;
        }
        assert!(preview.is_draft() && preview.is_preview() && !draft.is_preview());
        assert!(Arc::ptr_eq(preview.display_list(), draft.display_list()));
        assert_eq!(preview.stats().deferred_images, 3);
        // The two JPEGs have previews, the Flate image is a placeholder.
        let slots = preview.slots();
        let filled: Vec<bool> = slots.iter().map(Option::is_some).collect();
        assert_eq!(filled.iter().filter(|&&f| f).count(), 2, "{filled:?}");
        for (img, _) in slots.iter().flatten() {
            assert!([(375, 275), (325, 313)].contains(&(img.width, img.height)), "{}x{}", img.width, img.height);
        }
        // Each preview is drawn over the rectangle of its image.
        for e in &preview.display_list().entries {
            if let list::Item::Deferred { slot, transform, .. } = &e.item {
                if let Some(Some((img, (sx, sy)))) = slots.get(*slot as usize) {
                    let b = list::image_bbox(img, &list::image_transform(*transform, *sx, *sy));
                    for (a, c) in [(b.x0, e.bbox.x0), (b.y0, e.bbox.y0), (b.x1, e.bbox.x1), (b.y1, e.bbox.y1)] {
                        assert!((a - c).abs() < 1e-6, "{b:?} vs {:?}", e.bbox);
                    }
                }
            }
        }
        // It draws image pixels where the draft drew placeholders.
        let px = |p: &PageList| {
            let mut scene = Scene::new();
            p.encode_region_stats(&mut scene, Rect::new(0.0, 0.0, 600.0, 400.0), Affine::scale(1.0)).image_pixels
        };
        assert!(px(&preview) > px(&draft));
        assert!(page_digest(&draft, size) != page_digest(&preview, size));
        // The next stage is the complete page.
        let full = preview.refined().expect("complete page");
        assert!(!full.is_draft() && full.refined().is_none());
        let (list, _, _) = doc.record(0, ImageMap::default(), None).unwrap();
        let single = PageList::new(list, doc.page_rect(0));
        assert!(page_digest(&full, size) == page_digest(&single, size));
        assert!(page_digest(&doc.load_page_list(0).unwrap(), size) == page_digest(&single, size));
        // Without the preview stage: the same complete page.
        assert!(page_digest(&draft.refined_complete().unwrap(), size) == page_digest(&single, size));
        // Through the engine-facing trait: draft, draft (preview), complete.
        drop((full, single, preview));
        let content = doc.load_page(0).unwrap();
        let mid = content.refine().unwrap();
        assert!(mid.is_draft());
        let last = mid.refine().unwrap();
        assert!(!last.is_draft() && last.refine().is_none());
    }

    /// The preview of a JPEG (RGBA at 1/8, through the colour path, with the
    /// averaged soft mask) against the complete image averaged over 8x8
    /// blocks: (max, mean) difference per channel.
    fn preview_vs_full(r: &hayro_interpret::RasterImage<'_>) -> Option<(u32, f64, usize)> {
        let (prev, _) = record::decode_preview(r, r.width(), r.height())?;
        let (full, _) = record::decode_raster_composed(r)?;
        let (pw, ph) = (prev.width as usize, prev.height as usize);
        let (fw, fh) = (full.width as usize, full.height as usize);
        let (p, f) = (prev.base_pixels(), full.base_pixels());
        let (mut max, mut sum, mut n) = (0u32, 0f64, 0usize);
        for y in 0..ph {
            for x in 0..pw {
                for c in 0..4 {
                    let (mut s, mut k) = (0u32, 0u32);
                    for yy in y * 8..(y * 8 + 8).min(fh) {
                        for xx in x * 8..(x * 8 + 8).min(fw) {
                            s += f[(yy * fw + xx) * 4 + c] as u32;
                            k += 1;
                        }
                    }
                    let d = (p[(y * pw + x) * 4 + c] as f64 - s as f64 / k as f64).abs();
                    max = max.max(d.round() as u32);
                    sum += d;
                    n += 1;
                }
            }
        }
        Some((max, sum / n as f64, pw * ph))
    }

    /// The DC image of a JPEG (`Stream::decode_dct_dc_into`, raw samples,
    /// YCCK kept) against the 8x8 block means of the full decode
    /// (`decode_dct_into`): (max, mean) over blocks without a clamped
    /// (0 or 255) sample, (max, mean) over all blocks, and the share of
    /// blocks with clamped samples.
    fn dc_vs_full_samples(r: &hayro_interpret::RasterImage<'_>) -> Option<((u32, f64), (u32, f64), f64)> {
        use hayro_interpret::hayro_syntax::object::stream::ImageDecodeParams;
        let params = ImageDecodeParams {
            is_indexed: false,
            bpc: Some(8),
            num_components: None,
            target_dimension: None,
            width: r.width(),
            height: r.height(),
        };
        let mut full = Vec::new();
        let fh = r.stream().decode_dct_into(&params, true, |h| {
            full = vec![0; h.byte_len()];
            Some((&mut full[..], true))
        })?;
        let mut dc = Vec::new();
        let dh = r.stream().decode_dct_dc_into(&params, true, |h| {
            dc = vec![0; h.byte_len()];
            Some((&mut dc[..], true))
        })?;
        let (w, h, n) = (fh.width as usize, fh.height as usize, fh.components);
        assert_eq!((dh.width as usize, dh.height as usize, dh.components), (w.div_ceil(8), h.div_ceil(8), n));
        let mw = w.div_ceil(8);
        let (mut mi, mut si, mut ci, mut ma, mut sa, mut clamped) = (0u32, 0f64, 0usize, 0u32, 0f64, 0usize);
        let blocks = dc.len();
        for (i, &v) in dc.iter().enumerate() {
            let (b, c) = (i / n, i % n);
            let (bx, by) = (b % mw, b / mw);
            let (mut s, mut k, mut cl) = (0u32, 0u32, false);
            for y in by * 8..(by * 8 + 8).min(h) {
                for x in bx * 8..(bx * 8 + 8).min(w) {
                    let f = full[(y * w + x) * n + c];
                    cl |= f == 0 || f == 255;
                    s += f as u32;
                    k += 1;
                }
            }
            let d = (v as f64 - s as f64 / k as f64).abs();
            ma = ma.max(d.round() as u32);
            sa += d;
            if cl {
                clamped += 1;
            } else if k == 64 {
                mi = mi.max(d.round() as u32);
                si += d;
                ci += 1;
            }
        }
        Some(((mi, si / ci.max(1) as f64), (ma, sa / blocks as f64), clamped as f64 / blocks as f64))
    }

    struct PreviewStats(Vec<(u32, f64, usize)>);

    impl<'a> hayro_interpret::Device<'a> for PreviewStats {
        fn draw_path(&mut self, _: &pdfrust_core::kurbo::BezPath, _: hayro_interpret::DrawProps<'a>, _: &hayro_interpret::DrawMode) {}
        fn push_clip_path(&mut self, _: &hayro_interpret::ClipPath) {}
        fn push_transparency_group(&mut self, _: f32, _: Option<hayro_interpret::SoftMask<'a>>, _: hayro_interpret::BlendMode) {}
        fn draw_glyph_run(&mut self, _: &hayro_interpret::font::GlyphRun<'_, 'a>, _: hayro_interpret::DrawProps<'a>, _: &hayro_interpret::DrawMode) {}
        fn pop_clip(&mut self) {}
        fn pop_transparency_group(&mut self) {}
        fn draw_image(&mut self, image: hayro_interpret::Image<'a, '_>, _: hayro_interpret::ImageDrawProps<'a>) {
            if let hayro_interpret::Image::Raster(r) = image {
                if let Some(s) = preview_vs_full(&r) {
                    self.0.push(s);
                }
                if let Some((inner, all, clamped)) = dc_vs_full_samples(&r) {
                    eprintln!(
                        "DC samples of {}x{}: blocks without clamping max {} mean {:.3}; all blocks max {} mean {:.3}; {:.2} % of blocks have clamped samples",
                        r.width(),
                        r.height(),
                        inner.0,
                        inner.1,
                        all.0,
                        all.1,
                        clamped * 100.0
                    );
                    assert!(inner.0 <= 2, "{inner:?}");
                }
            }
        }
    }

    /// The previews are the complete images at 1/8, to within the
    /// difference between the block mean and the mean of the converted,
    /// clamped and premultiplied pixels.
    #[test]
    fn previews_match_block_means_of_the_complete_images() {
        let doc = Document::from_bytes(Arc::new(jpeg_page())).unwrap();
        let mut dev = PreviewStats(Vec::new());
        doc.with_page(0, |page, ctx| interpret_page(page, ctx, &mut dev)).unwrap();
        assert_eq!(dev.0.len(), 2);
        for (max, mean, px) in &dev.0 {
            eprintln!("preview of {px} px: max difference {max}, mean {mean:.3}");
            assert!(*mean < 3.0 && *max < 64, "{max} {mean}");
        }
    }

    /// The same on a real print file:
    /// `PDFRUST_COMPARE_PDF=<pdf> cargo test --release -p pdfrust-scene previews_of_a_real_file -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn previews_of_a_real_file() {
        let Some(path) = std::env::var("PDFRUST_COMPARE_PDF").ok().filter(|p| Path::new(p).exists()) else {
            eprintln!("skipped: set PDFRUST_COMPARE_PDF to an existing print file");
            return;
        };
        let doc = Document::open(&path).unwrap();
        let mut dev = PreviewStats(Vec::new());
        doc.with_page(0, |page, ctx| interpret_page(page, ctx, &mut dev)).unwrap();
        for (max, mean, px) in &dev.0 {
            println!("preview of {px} px: max difference {max}, mean {mean:.3} (RGBA, premultiplied)");
        }
        assert!(!dev.0.is_empty());
    }

    /// Pages interpreted from 8 threads at once, in different orders, with
    /// the document-wide object cache, are the pages a fresh document gives
    /// for each of them alone; and the cache is used (one font program for
    /// all pages of `long.pdf`).
    #[test]
    fn shared_object_cache_gives_identical_pages() {
        for (name, pages) in [("text.pdf", 4), ("long.pdf", 12), ("transparency.pdf", 1), ("images.pdf", 2), ("patterns.pdf", 1)] {
            let path = testdata(name);
            if !path.exists() {
                eprintln!("skipped: {} missing", path.display());
                continue;
            }
            let fresh: Vec<_> = (0..pages)
                .map(|i| {
                    let doc = Document::open(&path).unwrap();
                    let size = doc.page_size(i);
                    page_digest(&doc.load_page_list(i).unwrap(), size)
                })
                .collect();
            let doc = Document::open(&path).unwrap();
            std::thread::scope(|s| {
                let hs: Vec<_> = (0..8)
                    .map(|t| {
                        let (doc, fresh) = (&doc, &fresh);
                        s.spawn(move || {
                            for k in 0..pages {
                                let i = if t % 2 == 0 { k } else { pages - 1 - k };
                                let i = (i + t) % pages;
                                let page = doc.load_page_list(i).unwrap();
                                assert!(page_digest(&page, doc.page_size(i)) == fresh[i], "{name} page {i} thread {t}");
                            }
                        })
                    })
                    .collect();
                for h in hs {
                    h.join().unwrap();
                }
            });
            let (objects, programs) = doc.object_cache_entries();
            eprintln!("{name}: {objects} cached objects, {programs} font programs");
            if name == "long.pdf" || name == "text.pdf" {
                assert_eq!(programs, 1, "{name}");
            }
        }
    }

    /// Past its limits the object cache is emptied, and pages stay the same.
    #[test]
    fn object_cache_is_bounded() {
        let path = testdata("text.pdf");
        if !path.exists() {
            return;
        }
        let doc = Document::open(&path).unwrap();
        let before = page_digest(&doc.load_page_list(0).unwrap(), doc.page_size(0));
        assert!(doc.object_cache_entries().1 >= 1);
        doc.objects.clear();
        assert_eq!(doc.object_cache_entries(), (0, 0));
        assert!(page_digest(&doc.load_page_list(0).unwrap(), doc.page_size(0)) == before);
        assert!(doc.object_cache_entries().1 >= 1);
    }

    #[test]
    fn concurrent_load_and_encode() {
        let mut content = String::new();
        for i in 0..500 {
            content.push_str(&format!("{} {} {} rg {} {} 5 5 re f ", i % 2, (i / 2) % 2, 0.5, i % 40 * 5, i / 40 * 5));
        }
        let doc = Document::from_bytes(Arc::new(pdf(&content, 200, 100, ""))).unwrap();
        let counts: Vec<usize> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..8)
                .map(|_| {
                    let doc = &doc;
                    s.spawn(move || {
                        let page = doc.load_page(0).unwrap();
                        let mut scene = Scene::new();
                        page.encode_region(&mut scene, Rect::new(0.0, 0.0, 200.0, 100.0), Affine::scale(2.0));
                        page.item_count()
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert!(counts.iter().all(|&c| c == 500), "{counts:?}");
    }

    /// The colour of the first image of `page` (1 x 1 images).
    fn first_image_pixel(page: &PageList) -> Option<[u8; 4]> {
        page.display_list().entries.iter().find_map(|e| match &e.item {
            list::Item::Image { image, .. } => image.base_pixels().get(..4).map(|p| [p[0], p[1], p[2], p[3]]),
            _ => None,
        })
    }

    /// An edit that gives an existing image object new content, and the
    /// page a new size: the edited document draws the new image (not the
    /// one the original's caches hold) and has the new size; the original
    /// is unchanged, and an image the edit does not touch is shared.
    #[test]
    fn an_overlay_does_not_see_stale_objects() {
        let image = |hex: &str| {
            format!("<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode /Length {} >>\nstream\n{hex}>\nendstream", hex.len() + 1)
        };
        let extra = vec![image("FF0000"), image("0000FF")];
        let bytes = pdf_objs(
            "q 10 0 0 10 0 0 cm /Im0 Do Q q 10 0 0 10 20 0 cm /Im1 Do Q",
            100,
            50,
            "/Resources << /XObject << /Im0 5 0 R /Im1 6 0 R >> >>",
            &extra,
        );
        let doc = Document::from_bytes(Arc::new(bytes)).unwrap();
        let before = doc.load_page_list(0).unwrap();
        assert_eq!(first_image_pixel(&before), Some([255, 0, 0, 255]));
        let decodes = doc.image_decodes();
        assert_eq!(decodes, 2);
        let mut data = Vec::new();
        let mut index = Vec::new();
        let mut add = |n: u32, body: &str| {
            index.push((hayro_interpret::hayro_syntax::object::ObjectIdentifier::new(n, 0), data.len()));
            data.extend_from_slice(format!("{n} 0 obj\n{body}\nendobj\n").as_bytes());
        };
        add(5, &image("00FF00"));
        add(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 150] /Resources << /XObject << /Im0 5 0 R /Im1 6 0 R >> >> /Contents 4 0 R >>");
        let edited = doc.with_overlay(data, index).unwrap();
        assert_eq!(edited.page_size(0), Size::new(300.0, 150.0));
        assert_eq!(doc.page_size(0), Size::new(100.0, 50.0));
        let after = edited.load_page_list(0).unwrap();
        assert_eq!(first_image_pixel(&after), Some([0, 255, 0, 255]), "the edited image");
        // Only the edited image was decoded again; the other one is shared.
        assert_eq!(edited.image_decodes() - decodes, 1);
        // The original still draws its own image.
        drop(before);
        assert_eq!(first_image_pixel(&doc.load_page_list(0).unwrap()), Some([255, 0, 0, 255]));
    }

    /// A tiling pattern with a step far too small for its cell copies (an
    /// index range beyond i64) is drawn without overflowing, and the region
    /// cost stays finite.
    #[test]
    fn tiny_tiling_steps_do_not_overflow() {
        let extra = vec![
            "<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 1] /XStep 1e-30 /YStep 1e-30 /Resources << >> /Length 18 >>\nstream\n0 0 1 rg 0 0 1 1 re f\nendstream".to_string(),
        ];
        let bytes = pdf_objs("/Pattern cs /P0 scn 0 0 100 100 re f", 100, 100, "/Resources << /Pattern << /P0 5 0 R >> >>", &extra);
        let doc = Document::from_bytes(Arc::new(bytes)).unwrap();
        let page = doc.load_page_list(0).unwrap();
        let mut scene = Scene::new();
        page.encode_region(&mut scene, Rect::new(0.0, 0.0, 100.0, 100.0), Affine::scale(2.0));
        let _ = page.region_cost(Rect::new(0.0, 0.0, 100.0, 100.0), Affine::scale(2.0));
    }

    /// `/UserUnit` scales the page size and its content alike.
    #[test]
    fn user_unit_scales_pages() {
        let bytes = pdf("0 0 1 rg 0 0 10 10 re f", 100, 50, "/UserUnit 2");
        let doc = Document::from_bytes(Arc::new(bytes)).unwrap();
        assert_eq!(doc.page_size(0), Size::new(200.0, 100.0));
        let page = doc.load_page_list(0).unwrap();
        let b = page.content_bounds();
        assert!((b.width() - 20.0).abs() < 1e-6 && (b.y1 - 100.0).abs() < 1e-6, "{b:?}");
    }

    /// A non-isolated group at full opacity with the normal blend mode is
    /// drawn as its content (no layer); an isolated one keeps its layer.
    #[test]
    fn plain_non_isolated_groups_are_flattened() {
        let form = |group: &str| {
            format!("<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency {group} >> /Length 20 >>\nstream\n0 0 1 rg 0 0 9 9 re f\nendstream")
        };
        let groups = |g: &str| {
            let bytes = pdf_objs("/F0 Do", 100, 100, "/Resources << /XObject << /F0 5 0 R >> >>", &[form(g)]);
            let doc = Document::from_bytes(Arc::new(bytes)).unwrap();
            let page = doc.load_page_list(0).unwrap();
            page.display_list().entries.iter().filter(|e| matches!(e.item, list::Item::PushGroup { .. })).count()
        };
        assert_eq!(groups(""), 0);
        assert_eq!(groups("/I true"), 1);
    }

    /// Print mode: an annotation without the Print flag is left out, one
    /// with it drawn; on screen both are drawn.
    #[test]
    fn print_mode_follows_annotation_flags() {
        let ap = "<< /Type /XObject /Subtype /Form /BBox [0 0 10 10] /Length 20 >>\nstream\n1 0 0 rg 0 0 9 9 re f\nendstream".to_string();
        let annot = |f: u32| format!("<< /Type /Annot /Subtype /Square /Rect [0 0 10 10] /F {f} /AP << /N 5 0 R >> >>");
        let bytes = pdf_objs("", 100, 100, "/Annots [6 0 R 7 0 R]", &[ap, annot(0), annot(4)]);
        let doc = Document::from_bytes(Arc::new(bytes)).unwrap();
        let fills = |d: &Document| {
            let page = d.load_page_list(0).unwrap();
            page.display_list().entries.iter().filter(|e| matches!(e.item, list::Item::Fill { .. })).count()
        };
        assert_eq!(fills(&doc), 2);
        assert_eq!(fills(&doc.for_print().unwrap()), 1);
    }

    /// An unembedded CID font with Cyrillic text (Identity-H, ToUnicode)
    /// is drawn with the installed Arial: hayro's Foxit fonts have no
    /// Cyrillic glyphs.
    #[cfg(windows)]
    #[test]
    fn unembedded_cid_fonts_use_installed_fonts() {
        if !std::path::Path::new(r"C:\Windows\Fonts\arial.ttf").exists() {
            return;
        }
        let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /U def 1 begincodespacerange <0000> <FFFF> endcodespacerange 1 beginbfchar <0001> <0416> endbfchar endcmap CMapName currentdict /CMap defineresource pop end end";
        let extra = vec![
            "<< /Type /Font /Subtype /Type0 /BaseFont /Arial /Encoding /Identity-H /DescendantFonts [6 0 R] /ToUnicode 7 0 R >>".to_string(),
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Arial /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor << /Type /FontDescriptor /FontName /Arial /Flags 32 /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 /FontBBox [0 -200 1000 900] >> >>".to_string(),
            format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()),
        ];
        let bytes = pdf_objs("BT /F0 20 Tf 10 10 Td <0001> Tj ET", 100, 100, "/Resources << /Font << /F0 5 0 R >> >>", &extra);
        let doc = Document::from_bytes(Arc::new(bytes)).unwrap();
        let page = doc.load_page_list(0).unwrap();
        assert!(page.stats().glyphs >= 1, "{:?}", page.stats());
        assert_eq!(doc.page_text(0).unwrap().text().trim(), "\u{416}");
    }

    /// Turning the view (`pdfrust_core::RotatedSource`) of a page with a
    /// large image: the refined page is handed to the new orientation, so
    /// the turn interprets nothing and decodes nothing again.
    #[test]
    fn a_turn_reuses_the_refined_page() {
        use pdfrust_core::{RotatedSource, Rotation};
        let doc = Document::open(testdata("images.pdf")).unwrap();
        let src = RotatedSource::new(doc.clone(), Rotation::None);
        // Page 2 holds a 24 Mpx image: a draft first, as in the viewer.
        let draft = src.load_page(1).unwrap();
        assert!(draft.is_draft());
        let mut full = draft.refine().unwrap();
        while full.is_draft() {
            full = full.refine().unwrap();
        }
        drop(draft);
        let (interpretations, decodes) = (doc.interpretations(), doc.image_decodes());
        for rot in [Rotation::Cw90, Rotation::Cw180, Rotation::Cw270, Rotation::None] {
            let turned = src.turned(rot);
            let page = turned.load_page(1).unwrap();
            assert!(!page.is_draft(), "{rot:?}: the refined page was handed over");
            assert_eq!(turned.page_size(1), rot.size(doc.page_size(1)));
            // The engine of the previous orientation lets go of its page.
            full = page;
            turned.release_handover();
        }
        assert_eq!(doc.interpretations(), interpretations, "no page was interpreted again");
        assert_eq!(doc.image_decodes(), decodes, "no image was decoded again");
        drop(full);
    }
}
