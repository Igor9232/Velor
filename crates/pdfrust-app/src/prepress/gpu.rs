//! Drawing for the print-production tools inside the main render pass,
//! without egui and without buffer writes in the frame (per-draw data goes
//! through immediates, like `overlay.rs`): anti-aliased line segments (the
//! measuring line) and the output preview image of a page. Created the
//! first time a tool needs them.

use pdfrust_core::wgpu;

const LINE_SHADER: &str = r#"
struct Imm { seg: vec4<f32>, color: vec4<f32>, params: vec4<f32> };
var<immediate> imm: Imm;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let c = vec2<f32>(f32(vi & 1u), f32(vi >> 1u));
    let r = imm.params.z + 1.5;
    let lo = min(imm.seg.xy, imm.seg.zw) - vec2<f32>(r);
    let hi = max(imm.seg.xy, imm.seg.zw) + vec2<f32>(r);
    let p = mix(lo, hi, c);
    return vec4<f32>(p.x / imm.params.x * 2.0 - 1.0, 1.0 - p.y / imm.params.y * 2.0, 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let a = imm.seg.xy;
    let b = imm.seg.zw;
    let ab = b - a;
    let l = max(dot(ab, ab), 1e-6);
    let t = clamp(dot(pos.xy - a, ab) / l, 0.0, 1.0);
    let d = length(pos.xy - (a + ab * t)) - imm.params.z;
    let cov = clamp(0.5 - d, 0.0, 1.0);
    return imm.color * cov;
}
"#;

const IMAGE_SHADER: &str = r#"
struct Imm { bounds: vec4<f32>, mx: vec4<f32>, my: vec4<f32>, params: vec4<f32> };
var<immediate> imm: Imm;
@group(0) @binding(0) var samp: sampler;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(1) @binding(0) var lut_tex: texture_3d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let c = vec2<f32>(f32(vi & 1u), f32(vi >> 1u));
    let p = mix(imm.bounds.xy, imm.bounds.zw, c);
    return vec4<f32>(p.x / imm.params.x * 2.0 - 1.0, 1.0 - p.y / imm.params.y * 2.0, 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = vec2<f32>(dot(imm.mx.xyz, vec3<f32>(pos.xy, 1.0)), dot(imm.my.xyz, vec3<f32>(pos.xy, 1.0)));
    if (uv.x < 0.0 || uv.y < 0.0 || uv.x > 1.0 || uv.y > 1.0) {
        discard;
    }
    var rgb = textureSample(tex, samp, uv).rgb;
    let n = imm.params.w;
    if (n > 1.0) {
        let coord = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)) * ((n - 1.0) / n) + vec3<f32>(0.5 / n);
        rgb = textureSample(lut_tex, samp, coord).rgb;
    }
    return vec4<f32>(rgb, 1.0);
}
"#;

const LINE_BYTES: u32 = 48;
const IMAGE_BYTES: u32 = 64;

/// A line segment in target pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Line {
    pub a: [f32; 2],
    pub b: [f32; 2],
    /// Premultiplied RGBA, 0..1.
    pub color: [f32; 4],
    pub width: f32,
}

/// An uploaded preview image.
pub struct Image {
    pub bind_group: wgpu::BindGroup,
    _texture: wgpu::Texture,
}

/// One draw of an image: `bounds` (target pixels) and the map from target
/// pixels to texture coordinates (`u = mx . (x, y, 1)`, `v = my . (x, y, 1)`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageDraw {
    pub bounds: [f32; 4],
    pub mx: [f32; 3],
    pub my: [f32; 3],
}

pub struct Painters {
    line: wgpu::RenderPipeline,
    image: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    lut_layout: wgpu::BindGroupLayout,
    lut_group: wgpu::BindGroup,
    _lut_tex: wgpu::Texture,
    lut_size: f32,
    sampler: wgpu::Sampler,
}

const IDENTITY_2X2X2: [u8; 32] = [
    0, 0, 0, 255, 255, 0, 0, 255, 0, 255, 0, 255, 255, 255, 0, 255,
    0, 0, 255, 255, 255, 0, 255, 255, 0, 255, 255, 255, 255, 255, 255, 255,
];

fn pipeline(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    src: &str,
    label: &str,
    groups: &[Option<&wgpu::BindGroupLayout>],
    imm: u32,
    blend: Option<wgpu::BlendState>,
) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(src.into()) });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some(label), bind_group_layouts: groups, immediate_size: imm });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn bytes<const N: usize>(values: [f32; N]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

impl Painters {
    /// `None` without immediates (the tools then draw nothing over pages).
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Option<Self> {
        if !device.features().contains(wgpu::Features::IMMEDIATES) || device.limits().max_immediate_size < IMAGE_BYTES {
            return None;
        }
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pdfrust prepress image"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let lut_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pdfrust prepress lut"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D3,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let line = pipeline(device, format, LINE_SHADER, "pdfrust prepress line", &[], LINE_BYTES, Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING));
        let image = pipeline(device, format, IMAGE_SHADER, "pdfrust prepress image", &[Some(&layout), Some(&lut_layout)], IMAGE_BYTES, None);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("pdfrust prepress"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let (lut_tex, lut_group) = Self::upload_lut(device, queue, &lut_layout, 2, &IDENTITY_2X2X2);
        Some(Self { line, image, layout, lut_layout, lut_group, _lut_tex: lut_tex, lut_size: 0.0, sampler })
    }

    fn upload_lut(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &wgpu::BindGroupLayout,
        size: u32,
        rgba: &[u8],
    ) -> (wgpu::Texture, wgpu::BindGroup) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pdfrust prepress display lut"),
            size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: size },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size * 4), rows_per_image: Some(size) },
            wgpu::Extent3d { width: size, height: size, depth_or_array_layers: size },
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D3),
            ..Default::default()
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pdfrust prepress display lut"),
            layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
        });
        (texture, group)
    }

    /// Install or clear an sRGB-to-display 3D colour lookup table for output
    /// preview and soft proofing.
    pub fn set_display_lut(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, lut: Option<(u32, &[u8])>) {
        match lut {
            Some((size, rgba)) if size >= 2 && rgba.len() == (size as usize).pow(3) * 4 => {
                let (tex, group) = Self::upload_lut(device, queue, &self.lut_layout, size, rgba);
                self._lut_tex = tex;
                self.lut_group = group;
                self.lut_size = size as f32;
            }
            _ => {
                self.lut_size = 0.0;
            }
        }
    }

    /// Upload an RGBA8 image (opaque, sRGB values passed through like the
    /// page tiles). `None` when it does not fit the device's texture limit
    /// (wgpu would panic) or the data does not match the size.
    pub fn upload(&self, device: &wgpu::Device, queue: &wgpu::Queue, w: u32, h: u32, rgba: &[u8]) -> Option<Image> {
        let max = device.limits().max_texture_dimension_2d;
        if w == 0 || h == 0 || w > max || h > max || rgba.len() as u64 != w as u64 * h as u64 * 4 {
            log::warn!("output preview image {w}x{h} does not fit the device (max {max})");
            return None;
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pdfrust output preview"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pdfrust output preview"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
            ],
        });
        Some(Image { bind_group, _texture: texture })
    }

    /// Draw images (clipped to `clip`, target pixels) then lines.
    pub fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        size: (u32, u32),
        clip: [u32; 4],
        images: &[(&Image, ImageDraw)],
        lines: &[Line],
    ) {
        if size.0 == 0 || size.1 == 0 {
            return;
        }
        pass.set_viewport(0.0, 0.0, size.0 as f32, size.1 as f32, 0.0, 1.0);
        let (cx0, cy0) = (clip[0].min(size.0), clip[1].min(size.1));
        let (cx1, cy1) = (clip[2].min(size.0).max(cx0), clip[3].min(size.1).max(cy0));
        if !images.is_empty() && cx1 > cx0 && cy1 > cy0 {
            pass.set_scissor_rect(cx0, cy0, cx1 - cx0, cy1 - cy0);
            pass.set_pipeline(&self.image);
            pass.set_bind_group(1, &self.lut_group, &[]);
            for (img, d) in images {
                pass.set_bind_group(0, &img.bind_group, &[]);
                let b = d.bounds;
                pass.set_immediates(
                    0,
                    &bytes([
                        b[0], b[1], b[2], b[3], d.mx[0], d.mx[1], d.mx[2], 0.0, d.my[0], d.my[1], d.my[2], 0.0, size.0 as f32, size.1 as f32, 1.0,
                        self.lut_size,
                    ]),
                );
                pass.draw(0..4, 0..1);
            }
        }
        if !lines.is_empty() {
            pass.set_scissor_rect(cx0, cy0, cx1 - cx0, cy1 - cy0);
            pass.set_pipeline(&self.line);
            for l in lines {
                let c = l.color;
                pass.set_immediates(0, &bytes([l.a[0], l.a[1], l.b[0], l.b[1], c[0], c[1], c[2], c[3], size.0 as f32, size.1 as f32, l.width * 0.5, 0.0]));
                pass.draw(0..4, 0..1);
            }
        }
    }
}
