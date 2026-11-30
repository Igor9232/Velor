/// Tunables of the render engine. `Default` is tuned for a desktop discrete GPU.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Edge length of a tile texture in physical pixels.
    pub tile_size: u32,
    /// VRAM budget for cached tile and preview textures, in bytes.
    pub vram_budget: u64,
    /// RAM budget for cached page display lists, in bytes.
    pub page_cache_budget: u64,
    /// Budget in bytes for the part of cached pages that lives in
    /// file-backed memory (`PageContent::mapped_bytes`): disk space in the
    /// temporary directory rather than RAM.
    pub mapped_cache_budget: u64,
    /// How far beyond the viewport tiles are prefetched, in viewport heights.
    pub prefetch_screens: f32,
    /// Longer edge of the low-resolution whole-page preview, in pixels.
    pub preview_size: u32,
    /// Number of pages before/after the visible range that keep a preview.
    pub preview_pages: usize,
    /// Worker threads for page interpretation and tile encoding (0 = auto).
    pub worker_threads: usize,
    /// Viewport background colour (sRGB, straight alpha).
    pub background: [f32; 4],
    /// After this long without any change of the view or of what it needs,
    /// the engine gives back what the current view does not use: cached
    /// tiles of other scales and of pages away from the view, recycled
    /// textures, the raster thread's renderer and scratch targets (see
    /// `Engine::trim`, `Engine::idle_deadline`). `None`: never by itself.
    pub idle_trim: Option<std::time::Duration>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            tile_size: 1024,
            vram_budget: 1536 * 1024 * 1024,
            page_cache_budget: 768 * 1024 * 1024,
            mapped_cache_budget: 8 * 1024 * 1024 * 1024,
            prefetch_screens: 1.0,
            preview_size: 512,
            preview_pages: 24,
            worker_threads: 0,
            background: [0.16, 0.16, 0.17, 1.0],
            idle_trim: None,
        }
    }
}
