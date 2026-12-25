use std::sync::Arc;

use vello::kurbo::{Affine, Rect, Size};
use vello::Scene;

/// Error produced while loading a document or a page.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid or unsupported document: {0}")]
    Invalid(String),
    #[error("page {0} is out of range")]
    PageOutOfRange(usize),
    #[error("failed to interpret page {page}: {reason}")]
    Page { page: usize, reason: String },
    /// The document is encrypted and opens only with a password: none was
    /// given, or the one given is wrong.
    #[error("the document is protected by a password")]
    PasswordRequired,
}

/// A document the render engine can display.
///
/// Implemented by `pdfrust_scene::Document` for real PDFs and by synthetic
/// sources used for tests and stress benchmarks.
pub trait PageSource: Send + Sync + 'static {
    /// Unique id of this opened document (used in cache keys). Two different
    /// `PageSource` instances must never return the same id.
    fn id(&self) -> u64;

    fn page_count(&self) -> usize;

    /// Size of the visible page box in points, after rotation. Must be cheap
    /// (geometry is resolved when the document is opened).
    fn page_size(&self, index: usize) -> Size;

    /// Interpret a page into a reusable, immutable display list.
    ///
    /// This is expensive (parsing, font loading, image decoding) and is only
    /// ever called on worker threads, never on the UI thread. The engine
    /// caches the result, so implementations do not need their own page cache.
    fn load_page(&self, index: usize) -> Result<Arc<dyn PageContent>, SourceError>;
}

/// Result of [`PageContent::cost_grid`]: estimated path segments per cell,
/// row by row (`segments[row * cols + col]`).
#[derive(Debug, Clone, PartialEq)]
pub struct CostGrid {
    pub cols: u32,
    pub rows: u32,
    pub segments: Vec<f32>,
}

/// Result of [`PageContent::preflight`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preflight {
    /// The region can be rasterized by Vello in one render call.
    pub fits: bool,
    /// Estimated path segments (`vello::Encoding::n_path_segments`) the
    /// region would encode to; `None` if unknown.
    pub segments: Option<u64>,
    /// Whether a quarter of Vello's fixed buffers is enough for the region
    /// (`vello::Renderer::set_small_buffers`); `false` if unknown.
    pub small: bool,
}

/// The interpreted content of one page: a display list that can be encoded
/// into a [`vello::Scene`] for any region and scale.
pub trait PageContent: Send + Sync + 'static {
    /// Append everything that intersects `region` to `scene`.
    ///
    /// * `region` is in page space (points, y down). Content entirely outside
    ///   it must be culled; content partially inside may be emitted whole.
    /// * `transform` maps page space to target pixels. Its scale tells the
    ///   implementation which image resolution is needed.
    ///
    /// The page background (white paper) is *not* drawn here; the caller
    /// provides it. Called on worker threads, possibly concurrently for
    /// different regions of the same page.
    fn encode_region(&self, scene: &mut Scene, region: Rect, transform: Affine);

    /// Whether `region` under `transform` can be rasterized by Vello in one
    /// render call.
    ///
    /// Vello 0.12 works with fixed-size GPU buffers (lines, tiles, bin data):
    /// a scene that overflows them renders **blank, without any error**. The
    /// engine must call this before rasterizing a region (tile or preview)
    /// and, when it returns false, split the region into smaller rectangles
    /// that are rendered separately into the same texture. Must be cheap
    /// relative to `encode_region` (an estimate over the culled display list).
    fn fits_single_render(&self, region: Rect, transform: Affine) -> bool {
        let _ = (region, transform);
        true
    }

    /// Cheap look ahead for `encode_region(region, transform)`: whether it
    /// fits one Vello render (see [`PageContent::fits_single_render`]) and
    /// roughly how many path segments it would emit, when the implementation
    /// can tell without encoding. The engine uses the estimate to split a
    /// dense region *before* encoding it, instead of encoding, finding the
    /// scene too heavy and encoding its halves again.
    fn preflight(&self, region: Rect, transform: Affine) -> Preflight {
        Preflight { fits: self.fits_single_render(region, transform), segments: None, small: false }
    }

    /// Estimated path segments of `encode_region(region, transform)`, laid
    /// out on a grid, so a caller can plan how to cut a dense region into
    /// pieces with one walk of the content instead of one [`preflight`]
    /// per candidate piece.
    ///
    /// The grid covers the device-space bounding box of `region` under
    /// `transform`, split evenly into `cols x rows` cells. An item's
    /// segments are spread evenly over the cells its bounding box touches,
    /// so the sum over a block of cells estimates the segments of the
    /// content inside it (items much larger than a cell are under-counted
    /// for a block that holds only part of them: a piece always encodes an
    /// item whole). `None` if the implementation cannot estimate.
    ///
    /// [`preflight`]: PageContent::preflight
    fn cost_grid(&self, region: Rect, transform: Affine, cols: u32, rows: u32) -> Option<CostGrid> {
        let _ = (region, transform, cols, rows);
        None
    }

    /// The part of [`PageContent::byte_size`] that is not on the heap but in
    /// file-backed memory the operating system can drop and read back (see
    /// `pdfrust_scene`'s mapped image levels). Caches budget it separately
    /// from RAM.
    fn mapped_bytes(&self) -> usize {
        0
    }

    /// Whether this content is a quick *draft* of the page: everything that
    /// is cheap to produce (text, vectors, small images) is there, expensive
    /// parts (large images that take seconds to decode) are replaced by
    /// placeholders. A draft is fully usable with `encode_region`; the engine
    /// shows it right away and calls [`PageContent::refine`] in the background.
    fn is_draft(&self) -> bool {
        false
    }

    /// Produce the next, more complete content of a draft page.
    ///
    /// Expensive (seconds for pages with huge images) and blocking: only ever
    /// called on a worker thread, at most once per draft. It may use the
    /// current rayon pool for internal parallelism. Returns `None` when this
    /// is not a draft or the page could not be completed; the draft then
    /// stays as the final content.
    ///
    /// The result may be a draft again (an intermediate stage, such as the
    /// page with low-resolution stand-ins for its large images): the engine
    /// shows it and refines it in turn. Such a chain must be short and end in
    /// content that is not a draft.
    fn refine(&self) -> Option<Arc<dyn PageContent>> {
        None
    }

    /// Approximate heap memory held by this display list, for cache budgets.
    fn byte_size(&self) -> usize;

    /// Number of display items, as a rough complexity measure for scheduling.
    fn item_count(&self) -> usize;
}
