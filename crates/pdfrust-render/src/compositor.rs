//! Textured-quad compositor drawn inside the caller's render pass.
//!
//! Preferred path: per-quad data goes through *immediates* (push constants)
//! recorded in the render pass, so `prepare`/`render` never call
//! `Queue::write_buffer`. That matters: wgpu holds the queue's pending-writes
//! lock for the whole duration of a `Queue::submit`, so a UI-thread buffer
//! write can stall behind a large Vello submission from the raster thread.
//! Fallback (adapter without `Features::IMMEDIATES`): one instanced draw per
//! texture from an instance buffer written with `Queue::write_buffer`.

use pdfrust_core::kurbo::Rect;
use pdfrust_core::wgpu;

const SHADER_IMMEDIATE: &str = r#"
struct Imm { dst: vec4<f32>, uv: vec4<f32>, size: vec4<f32> };
var<immediate> imm: Imm;
@group(0) @binding(0) var samp: sampler;
@group(0) @binding(2) var lut_tex: texture_3d<f32>;
@group(1) @binding(0) var tex: texture_2d<f32>;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> VOut {
    let c = vec2<f32>(f32(vi & 1u), f32(vi >> 1u));
    let p = mix(imm.dst.xy, imm.dst.zw, c);
    var out: VOut;
    out.pos = vec4<f32>(p.x / imm.size.x * 2.0 - 1.0, 1.0 - p.y / imm.size.y * 2.0, 0.0, 1.0);
    out.uv = mix(imm.uv.xy, imm.uv.zw, c);
    return out;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    // Tiles hold gamma-encoded sRGB and the target is a non-sRGB format.
    // When a display ICC 3D LUT is active (`imm.size.z > 1.0`), map sRGB to
    // the monitor's colour space via hardware trilinear interpolation.
    var rgb = resample(in.uv);
    let n = imm.size.z;
    if (n > 1.0) {
        let coord = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)) * ((n - 1.0) / n) + vec3<f32>(0.5 / n);
        rgb = textureSampleLevel(lut_tex, samp, coord, 0.0).rgb;
    }
    return vec4<f32>(rgb, 1.0);
}
"#;

const SHADER_INSTANCED: &str = r#"
struct Globals { size: vec2<f32>, pad: vec2<f32> };
@group(0) @binding(0) var samp: sampler;
@group(0) @binding(1) var<uniform> globals: Globals;
@group(0) @binding(2) var lut_tex: texture_3d<f32>;
@group(1) @binding(0) var tex: texture_2d<f32>;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32,
           @location(0) dst: vec4<f32>,
           @location(1) uv: vec4<f32>) -> VOut {
    let c = vec2<f32>(f32(vi & 1u), f32(vi >> 1u));
    let p = mix(dst.xy, dst.zw, c);
    var out: VOut;
    out.pos = vec4<f32>(p.x / globals.size.x * 2.0 - 1.0, 1.0 - p.y / globals.size.y * 2.0, 0.0, 1.0);
    out.uv = mix(uv.xy, uv.zw, c);
    return out;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    var rgb = resample(in.uv);
    let n = globals.pad.x;
    if (n > 1.0) {
        let coord = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)) * ((n - 1.0) / n) + vec3<f32>(0.5 / n);
        rgb = textureSampleLevel(lut_tex, samp, coord, 0.0).rgb;
    }
    return vec4<f32>(rgb, 1.0);
}
"#;

/// Shared by both shaders: the texture's colour at `uv`. A layer drawn at its
/// own scale is copied as it is. While zooming, layers of other scales stand
/// in: enlarged ones are interpolated with a Catmull-Rom cubic (bilinear
/// shows the texels as blocks), reduced ones averaged over the pixel's
/// footprint (bilinear skips texels, so thin lines and text flicker).
const SHADER_RESAMPLE: &str = r#"
fn texel(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(tex, samp, uv, 0.0).rgb;
}

fn resample(uv: vec2<f32>) -> vec3<f32> {
    let dims = vec2<f32>(textureDimensions(tex));
    let dx = dpdx(uv);
    let dy = dpdy(uv);
    // Texels per pixel.
    let step = max(length(dx * dims), length(dy * dims));
    if ((step > 0.98 && step < 1.02) || dims.x < 2.0) {
        return texel(uv);
    }
    if (step >= 1.02) {
        let n = i32(clamp(ceil(step), 2.0, 4.0));
        var sum = vec3<f32>(0.0);
        for (var j = 0; j < n; j++) {
            for (var i = 0; i < n; i++) {
                let o = (vec2<f32>(f32(i), f32(j)) + 0.5) / f32(n) - 0.5;
                sum += texel(uv + dx * o.x + dy * o.y);
            }
        }
        return sum / f32(n * n);
    }
    // Catmull-Rom in nine bilinear taps.
    let p = uv * dims;
    let c = floor(p - 0.5) + 0.5;
    let f = p - c;
    let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    let w12 = w1 + w2;
    let a = (c - 1.0) / dims;
    let b = (c + w2 / w12) / dims;
    let d = (c + 2.0) / dims;
    var rgb = texel(vec2<f32>(a.x, a.y)) * w0.x * w0.y;
    rgb += texel(vec2<f32>(b.x, a.y)) * w12.x * w0.y;
    rgb += texel(vec2<f32>(d.x, a.y)) * w3.x * w0.y;
    rgb += texel(vec2<f32>(a.x, b.y)) * w0.x * w12.y;
    rgb += texel(vec2<f32>(b.x, b.y)) * w12.x * w12.y;
    rgb += texel(vec2<f32>(d.x, b.y)) * w3.x * w12.y;
    rgb += texel(vec2<f32>(a.x, d.y)) * w0.x * w3.y;
    rgb += texel(vec2<f32>(b.x, d.y)) * w12.x * w3.y;
    rgb += texel(vec2<f32>(d.x, d.y)) * w3.x * w3.y;
    return clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
}
"#;

/// Size of the immediate block: dst, uv, viewport size (+ padding).
const IMMEDIATE_BYTES: u32 = 48;

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct Instance {
    /// Destination rectangle in viewport pixels (x0, y0, x1, y1).
    pub dst: [f32; 4],
    /// Texture coordinates (u0, v0, u1, v1).
    pub uv: [f32; 4],
}

impl Instance {
    /// Quad `dst` showing texture region `uv`, cut to `clip`. `None` if empty.
    pub fn clipped(dst: Rect, uv: Rect, clip: Rect) -> Option<Self> {
        let c = dst.intersect(clip);
        if c.width() <= 0.0 || c.height() <= 0.0 || dst.width() <= 0.0 || dst.height() <= 0.0 {
            return None;
        }
        let fx = |x: f64| uv.x0 + (x - dst.x0) / dst.width() * uv.width();
        let fy = |y: f64| uv.y0 + (y - dst.y0) / dst.height() * uv.height();
        Some(Self {
            dst: [c.x0 as f32, c.y0 as f32, c.x1 as f32, c.y1 as f32],
            uv: [fx(c.x0) as f32, fy(c.y0) as f32, fx(c.x1) as f32, fy(c.y1) as f32],
        })
    }
}

struct Draw {
    bind_group: wgpu::BindGroup,
    start: u32,
    count: u32,
}

/// Resources of the instance-buffer fallback.
struct Instanced {
    globals: wgpu::Buffer,
    buf: wgpu::Buffer,
    cap: usize,
    last_size: [f32; 2],
    last_lut: f32,
}

pub(crate) struct Compositor {
    pipeline: wgpu::RenderPipeline,
    pub texture_layout: wgpu::BindGroupLayout,
    g0_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    group0: wgpu::BindGroup,
    _lut_tex: wgpu::Texture,
    /// `0.0` when bypassed (sRGB monitor); `> 1.0` = 3D LUT edge length.
    lut_size: f32,
    pub white: wgpu::BindGroup,
    _white_tex: wgpu::Texture,
    instanced: Option<Instanced>,
    instances: Vec<Instance>,
    draws: Vec<Draw>,
    /// Viewport rectangle in target pixels (x, y, w, h).
    viewport: (u32, u32, u32, u32),
}

impl Compositor {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        cache: Option<&wgpu::PipelineCache>,
    ) -> Self {
        let use_immediates = device.features().contains(wgpu::Features::IMMEDIATES)
            && device.limits().max_immediate_size >= IMMEDIATE_BYTES;
        if !use_immediates {
            log::info!("compositor: immediates unavailable, using an instance buffer");
        }
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pdfrust compositor"),
            source: wgpu::ShaderSource::Wgsl(
                format!("{}{SHADER_RESAMPLE}", if use_immediates { SHADER_IMMEDIATE } else { SHADER_INSTANCED }).into(),
            ),
        });
        let mut g0_entries = vec![wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        }];
        if !use_immediates {
            g0_entries.push(wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            });
        }
        g0_entries.push(wgpu::BindGroupLayoutEntry {
            binding: 2,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D3,
                multisampled: false,
            },
            count: None,
        });
        let g0_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pdfrust compositor globals"),
            entries: &g0_entries,
        });
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pdfrust tile texture"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pdfrust compositor"),
            bind_group_layouts: &[Some(&g0_layout), Some(&texture_layout)],
            immediate_size: if use_immediates { IMMEDIATE_BYTES } else { 0 },
        });
        let instance_layout = [Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Instance>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4],
        })];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pdfrust compositor"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                buffers: if use_immediates { &[] } else { &instance_layout },
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            multiview_mask: None,
            cache,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("pdfrust linear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let instanced = (!use_immediates).then(|| Instanced {
            globals: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pdfrust globals"),
                size: 16,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            buf: Self::instance_buffer(device, 1024),
            cap: 1024,
            last_size: [0.0, 0.0],
            last_lut: -1.0,
        });
        let lut_tex = Self::upload_lut(device, queue, 2, &IDENTITY_2X2X2);
        let group0 = Self::make_group0(device, &g0_layout, &sampler, instanced.as_ref(), &lut_tex);
        let white_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pdfrust white"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &white_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &[255, 255, 255, 255],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: None },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        let white = texture_bind_group(device, &texture_layout, &white_tex.create_view(&Default::default()));
        Self {
            pipeline,
            texture_layout,
            g0_layout,
            sampler,
            group0,
            _lut_tex: lut_tex,
            lut_size: 0.0,
            white,
            _white_tex: white_tex,
            instanced,
            instances: Vec::with_capacity(1024),
            draws: Vec::new(),
            viewport: (0, 0, 0, 0),
        }
    }

    fn upload_lut(device: &wgpu::Device, queue: &wgpu::Queue, size: u32, rgba: &[u8]) -> wgpu::Texture {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pdfrust display lut"),
            size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: size },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size * 4), rows_per_image: Some(size) },
            wgpu::Extent3d { width: size, height: size, depth_or_array_layers: size },
        );
        tex
    }

    fn make_group0(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        instanced: Option<&Instanced>,
        lut_tex: &wgpu::Texture,
    ) -> wgpu::BindGroup {
        let lut_view = lut_tex.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D3),
            ..Default::default()
        });
        let mut entries = vec![wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Sampler(sampler) }];
        if let Some(i) = instanced {
            entries.push(wgpu::BindGroupEntry { binding: 1, resource: i.globals.as_entire_binding() });
        }
        entries.push(wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&lut_view) });
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pdfrust compositor globals"),
            layout,
            entries: &entries,
        })
    }

    /// Install or clear an sRGB-to-display 3D colour lookup table.
    pub fn set_display_lut(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, lut: Option<(u32, &[u8])>) {
        match lut {
            Some((size, rgba)) if size >= 2 && rgba.len() == (size as usize).pow(3) * 4 => {
                let tex = Self::upload_lut(device, queue, size, rgba);
                self.group0 = Self::make_group0(device, &self.g0_layout, &self.sampler, self.instanced.as_ref(), &tex);
                self._lut_tex = tex;
                self.lut_size = size as f32;
            }
            _ => {
                self.lut_size = 0.0;
            }
        }
    }

    fn instance_buffer(device: &wgpu::Device, cap: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pdfrust instances"),
            size: (cap * std::mem::size_of::<Instance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    pub fn begin(&mut self, viewport: (u32, u32, u32, u32)) {
        self.instances.clear();
        self.draws.clear();
        self.viewport = viewport;
    }

    pub fn push(&mut self, bind_group: &wgpu::BindGroup, inst: Instance) {
        let idx = self.instances.len() as u32;
        self.instances.push(inst);
        if let Some(last) = self.draws.last_mut() {
            if last.bind_group == *bind_group && last.start + last.count == idx {
                last.count += 1;
                return;
            }
        }
        self.draws.push(Draw { bind_group: bind_group.clone(), start: idx, count: 1 });
    }

    /// Colour of the 1 x 1 texture `push_white` draws (the paper of pages
    /// without content yet; `Engine::set_paper`).
    pub fn set_paper(&self, queue: &wgpu::Queue, rgba: [u8; 4]) {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self._white_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: None },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
    }

    pub fn push_white(&mut self, inst: Instance) {
        let white = self.white.clone();
        self.push(&white, inst);
    }

    pub fn instance_count(&self) -> usize {
        self.instances.len()
    }

    pub fn draw_calls(&self) -> usize {
        if self.instanced.is_some() {
            self.draws.len()
        } else {
            self.instances.len()
        }
    }

    /// Fallback path only: upload instance data and globals.
    pub fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let Some(inst) = &mut self.instanced else { return };
        let size = [self.viewport.2.max(1) as f32, self.viewport.3.max(1) as f32];
        if size != inst.last_size || self.lut_size != inst.last_lut {
            queue.write_buffer(&inst.globals, 0, bytemuck::cast_slice(&[size[0], size[1], self.lut_size, 0.0]));
            inst.last_size = size;
            inst.last_lut = self.lut_size;
        }
        if self.instances.is_empty() {
            return;
        }
        if self.instances.len() > inst.cap {
            inst.cap = self.instances.len().next_power_of_two();
            inst.buf = Self::instance_buffer(device, inst.cap);
        }
        queue.write_buffer(&inst.buf, 0, bytemuck::cast_slice(&self.instances));
    }

    pub fn render(&self, pass: &mut wgpu::RenderPass<'_>) {
        let (x, y, w, h) = self.viewport;
        if w == 0 || h == 0 {
            return;
        }
        pass.set_viewport(x as f32, y as f32, w as f32, h as f32, 0.0, 1.0);
        pass.set_scissor_rect(x, y, w, h);
        if self.draws.is_empty() {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.group0, &[]);
        match &self.instanced {
            Some(inst) => {
                let bytes = (self.instances.len() * std::mem::size_of::<Instance>()) as u64;
                pass.set_vertex_buffer(0, inst.buf.slice(..bytes));
                for d in &self.draws {
                    pass.set_bind_group(1, &d.bind_group, &[]);
                    pass.draw(0..4, d.start..d.start + d.count);
                }
            }
            None => {
                let size = [w as f32, h as f32, self.lut_size, 0.0];
                for d in &self.draws {
                    pass.set_bind_group(1, &d.bind_group, &[]);
                    for i in d.start..d.start + d.count {
                        let q = &self.instances[i as usize];
                        let data: [[f32; 4]; 3] = [q.dst, q.uv, size];
                        pass.set_immediates(0, bytemuck::cast_slice(&data));
                        pass.draw(0..4, 0..1);
                    }
                }
            }
        }
    }
}

/// 2 × 2 × 2 identity 3D LUT kept bound when display colour management is off.
const IDENTITY_2X2X2: [u8; 32] = [
    0, 0, 0, 255, 255, 0, 0, 255, 0, 255, 0, 255, 255, 255, 0, 255,
    0, 0, 255, 255, 255, 0, 255, 255, 0, 255, 255, 255, 255, 255, 255, 255,
];

pub(crate) fn texture_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    view: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("pdfrust tile"),
        layout,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) }],
    })
}
