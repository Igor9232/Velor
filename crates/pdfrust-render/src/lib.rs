//! GPU side of pdfrust: device setup, tile cache, scheduler, raster thread
//! and compositor. Knows nothing about PDF; it displays any
//! `pdfrust_core::PageSource`.
//!
//! Public contract used by `pdfrust-app` (do not break; additions are fine):
//! [`Gpu`], [`Engine`], [`FrameStats`].
//!
//! GPU loss (Windows TDR, driver reset, sleep and resume): [`Gpu`] installs
//! a device-lost callback and an uncaptured-error handler (errors are
//! logged, never a panic). [`Engine::device_lost`] reports the loss (the
//! `wake` callback fires); recover with [`Gpu::recreate`] and
//! [`Engine::rebuild`].
//!
//! Threads: the UI thread only calls [`Engine::prepare`] / [`Engine::render`]
//! (compositing cached textures); a rayon worker pool loads pages and encodes
//! tile scenes; one raster thread owns the `vello::Renderer` and keeps at most
//! one GPU job in flight.

mod compositor;
mod diag;
mod engine;
mod gpu;
pub mod memlog;
pub mod offscreen;
mod pipeline_cache;
mod plan;
pub mod readback;
pub mod synthetic;
mod worker;

pub use engine::{exact_scale, Engine, FrameStats, PrepareProfile};
pub use gpu::{memory_hints, set_shader_cache_dir, EarlyGpu, Gpu, GpuError};
pub use worker::{PreviewPixels, RasterStats};
