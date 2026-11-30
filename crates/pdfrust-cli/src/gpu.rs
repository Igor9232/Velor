//! Headless wgpu + Vello setup and texture readback.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use pdfrust_core::peniko::Color;
use pdfrust_core::vello::{AaConfig, AaSupport, RenderParams, Renderer, RendererOptions, Scene};
use pdfrust_core::wgpu;

pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Renderer,
    pub max_dim: u32,
    target: Option<(u32, u32, wgpu::Texture, wgpu::TextureView)>,
    pub adapter_name: String,
}

impl Gpu {
    pub fn new() -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            display: None,
            backends: wgpu::Backends::from_env().unwrap_or_default(),
            flags: wgpu::InstanceFlags::from_build_config().with_env(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            backend_options: wgpu::BackendOptions::from_env_or_default(),
        });
        let adapter = pollster::block_on(wgpu::util::initialize_adapter_from_env_or_default(&instance, None))
            .map_err(|e| anyhow!("no GPU adapter: {e}"))?;
        let adapter_name = format!("{} ({:?})", adapter.get_info().name, adapter.get_info().backend);
        let alimits = adapter.limits();
        // Big whole-page renders need large textures and readback buffers.
        let limits = wgpu::Limits {
            max_texture_dimension_2d: alimits.max_texture_dimension_2d,
            max_buffer_size: alimits.max_buffer_size,
            max_storage_buffer_binding_size: alimits.max_storage_buffer_binding_size,
            ..wgpu::Limits::default()
        };
        let features = adapter.features() & (wgpu::Features::CLEAR_TEXTURE | wgpu::Features::PIPELINE_CACHE);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("pdfrust-cli"),
            required_features: features,
            required_limits: limits.clone(),
            ..Default::default()
        }))
        .context("request_device")?;
        let renderer = Renderer::new(
            &device,
            RendererOptions {
                use_cpu: false,
                antialiasing_support: AaSupport::area_only(),
                num_init_threads: None,
                pipeline_cache: None,
            },
        )
        .map_err(|e| anyhow!("vello renderer: {e:?}"))?;
        Ok(Self {
            device,
            queue,
            renderer,
            max_dim: limits.max_texture_dimension_2d,
            target: None,
            adapter_name,
        })
    }

    fn target(&mut self, w: u32, h: u32) -> &wgpu::TextureView {
        let ok = matches!(&self.target, Some((tw, th, _, _)) if *tw == w && *th == h);
        if !ok {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("target"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            self.target = Some((w, h, texture, view));
        }
        &self.target.as_ref().unwrap().3
    }

    /// Render `scene` on white into a `w x h` RGBA8 buffer. Returns the pixels
    /// and the GPU time (submission to completion, excluding readback).
    pub fn render(&mut self, scene: &Scene, w: u32, h: u32) -> Result<(Vec<u8>, Duration)> {
        self.render_on(scene, w, h, Color::WHITE)
    }

    /// [`Gpu::render`] on `base` (e.g. transparent, for the icon).
    pub fn render_on(&mut self, scene: &Scene, w: u32, h: u32, base: Color) -> Result<(Vec<u8>, Duration)> {
        if w == 0 || h == 0 {
            return Ok((Vec::new(), Duration::ZERO));
        }
        if w > self.max_dim || h > self.max_dim {
            return Err(anyhow!("{w}x{h} exceeds the GPU texture limit {}", self.max_dim));
        }
        let view = self.target(w, h).clone();
        let t0 = Instant::now();
        self.renderer
            .render_to_texture(
                &self.device,
                &self.queue,
                scene,
                &view,
                &RenderParams {
                    base_color: base,
                    width: w,
                    height: h,
                    antialiasing_method: AaConfig::Area,
                },
            )
            .map_err(|e| anyhow!("vello render: {e:?}"))?;
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| anyhow!("poll: {e:?}"))?;
        let gpu_time = t0.elapsed();
        let pixels = self.readback(w, h)?;
        Ok((pixels, gpu_time))
    }

    fn readback(&mut self, w: u32, h: u32) -> Result<Vec<u8>> {
        let texture = &self.target.as_ref().unwrap().2;
        let padded = (w * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: padded as u64 * h as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: None },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([encoder.finish()]);
        let slice = buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |r| {
            if let Err(e) = r {
                log::error!("map failed: {e:?}");
            }
        });
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| anyhow!("poll: {e:?}"))?;
        let data = slice.get_mapped_range().map_err(|e| anyhow!("map: {e:?}"))?;
        let mut out = vec![0u8; (w * h * 4) as usize];
        for y in 0..h as usize {
            let src = &data[y * padded as usize..y * padded as usize + w as usize * 4];
            out[y * w as usize * 4..(y + 1) * w as usize * 4].copy_from_slice(src);
        }
        drop(data);
        buffer.unmap();
        Ok(out)
    }
}

