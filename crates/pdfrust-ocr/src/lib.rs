//! OCR for scanned PDFs, with the recognizer built into Windows 10/11
//! (`Windows.Media.Ocr.OcrEngine`): no model downloads, it reads the
//! languages whose OCR packs are installed (Settings > Time & language >
//! Language). On other platforms [`Engine::new`] fails with
//! [`OcrError::Unsupported`]; everything else (layout, text layer, output,
//! PDF writing) is platform independent.
//!
//! * [`Engine`]: the recognizer on a thread of its own (WinRT in a
//!   multithreaded apartment); languages, a bitmap in, lines of words with
//!   boxes out. Bitmaps larger than the engine accepts are cut into
//!   overlapping tiles whose results are merged.
//! * [`analyze_page`] / [`PageAnalysis::needs_ocr`]: whether a page is a scan
//!   (little extractable text, much of it covered by images).
//! * [`ocr_page`] / [`ocr_document`]: render a page on the CPU, prepare the
//!   bitmap (grey, contrast, deskew), recognize, and map the words to page
//!   space (points, y down, `/UserUnit` applied, as `pdfrust_scene` has it).
//! * [`OcrPage`]: the recognized text of one page, as characters with boxes
//!   for search, selection and copy; [`OcrCache`] keeps pages for the session
//!   and serializes them.
//! * [`to_text`], [`to_hocr`]: plain text and hOCR.
//! * [`searchable_pdf`]: an invisible text layer (render mode 3) written
//!   into the PDF as an incremental update.

mod engine;
mod error;
mod geom;
mod glyphless;
mod image;
mod layer;
mod layout;
mod output;
mod page;
mod pdf;
#[doc(hidden)]
pub mod testdoc;
mod unsupported;
#[cfg(windows)]
mod win;

pub use engine::{score_text, CancelToken, Engine, LanguageChoice, LanguageInfo, Recognition};
pub use error::{OcrError, Result};
pub use geom::{quad_bbox, rect_quad, Line, Quad, Word};
pub use image::GrayImage;
pub use layer::{char_quads, DocKey, OcrCache, OcrPage};
pub use layout::{assemble_lines, merge_tiles, plan_tiles, unify_line_heights, Tile};
pub use output::{to_hocr, to_text};
pub use page::{
    analyze_page, effective_dpi, image_coverage, ocr_document, ocr_page, pixel_to_page, render_page, Heuristic,
    OcrPolicy, PageAnalysis, PageOptions, PageOutcome, Preprocess, Progress, Rendered,
};
pub use pdf::{has_text_layer, remove_text_layers, searchable_pdf, text_layer_update, LayerOptions, LayerReport, LAYER_MARKER};
