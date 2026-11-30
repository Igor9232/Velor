//! Driving an [`Engine`] against an offscreen texture (tests, benchmarks,
//! screenshot mode).

use std::time::{Duration, Instant};

use pdfrust_core::{wgpu, ViewState};

use crate::readback::{read_texture_rgba, ReadbackError};
use crate::{Engine, FrameStats, Gpu};

/// Outcome and UI-thread CPU timings of one [`OffscreenTarget::frame`].
pub struct FrameResult {
    pub stats: FrameStats,
    pub prepare: Duration,
    /// Recording `Engine::render` into the pass.
    pub render: Duration,
    /// `encoder.finish()` excluded; `Queue::submit` of the frame.
    pub submit: Duration,
    pub index: wgpu::SubmissionIndex,
}

/// A render target texture usable with [`Engine::render`] and readback.
pub struct OffscreenTarget {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub width: u32,
    pub height: u32,
}

impl OffscreenTarget {
    /// The target format the engine must be created with is `format`
    /// (`Rgba8Unorm` or `Bgra8Unorm`, like a surface). The size is clamped
    /// to 1 ..= the device's `max_texture_dimension_2d` (see `width` /
    /// `height` for the size actually used).
    pub fn new(gpu: &Gpu, width: u32, height: u32, format: wgpu::TextureFormat) -> Self {
        let (w, h) = crate::worker::clamp_dims(width, height, gpu.device.limits().max_texture_dimension_2d);
        if (w, h) != (width, height) {
            log::warn!("offscreen target {width}x{height} clamped to {w}x{h}");
        }
        let (width, height) = (w, h);
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pdfrust offscreen"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self { texture, view, width, height }
    }

    /// One frame: `prepare`, clear to `background`, `render`, submit.
    pub fn frame(&self, gpu: &Gpu, engine: &mut Engine, view: &ViewState, background: [f32; 4]) -> FrameResult {
        let t0 = Instant::now();
        let stats = engine.prepare(view);
        let t_prepare = t0.elapsed();
        crate::diag::set(crate::diag::St::UiRecord);
        let mut encoder =
            gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pdfrust frame") });
        let t_render;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pdfrust frame"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: background[0] as f64,
                            g: background[1] as f64,
                            b: background[2] as f64,
                            a: background[3] as f64,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let t1 = Instant::now();
            engine.render(&mut pass);
            t_render = t1.elapsed();
        }
        let t2 = Instant::now();
        crate::diag::set(crate::diag::St::UiSubmit);
        let index = gpu.queue.submit([encoder.finish()]);
        crate::diag::set(crate::diag::St::UiIdle);
        FrameResult { stats, prepare: t_prepare, render: t_render, submit: t2.elapsed(), index }
    }

    /// Render frames until nothing is missing, pending, a draft or stale
    /// (or `timeout`). Returns the last stats and whether it completed.
    pub fn render_until_complete(
        &self,
        gpu: &Gpu,
        engine: &mut Engine,
        view: &ViewState,
        timeout: Duration,
    ) -> (FrameStats, bool) {
        let bg = engine.config().background;
        let start = Instant::now();
        loop {
            let FrameResult { stats, index, .. } = self.frame(gpu, engine, view, bg);
            crate::diag::set(crate::diag::St::UiPollWait);
            let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
            crate::diag::set(crate::diag::St::UiIdle);
            if stats.missing_tiles == 0
                && stats.pending_jobs == 0
                && stats.missing_previews == 0
                && stats.draft_pages == 0
                && stats.stale_tiles == 0
            {
                return (stats, true);
            }
            if start.elapsed() > timeout {
                return (stats, false);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    pub fn read_rgba(&self, gpu: &Gpu) -> Result<Vec<u8>, ReadbackError> {
        read_texture_rgba(gpu, &self.texture)
    }
}

/// A view of the whole target with `scroll` / `zoom`, at rest.
pub fn view_at(target: &OffscreenTarget, scroll: (f64, f64), zoom: f64) -> ViewState {
    ViewState {
        scroll: pdfrust_core::kurbo::Point::new(scroll.0, scroll.1),
        zoom,
        viewport_px: (target.width, target.height),
        viewport_origin_px: (0, 0),
        zooming: false,
        zoom_target: zoom,
        scroll_target: pdfrust_core::kurbo::Point::new(scroll.0, scroll.1),
        velocity: pdfrust_core::kurbo::Vec2::ZERO,
    }
}
