//! Rounded, anti-aliased solid quads drawn inside the main render pass
//! without touching any buffer: the quad (rectangle, colour, corner radius)
//! goes through *immediates*, the same way the page compositor passes its
//! per-quad data (see the header of `pdfrust-render/src/compositor.rs`: a
//! UI-thread `Queue::write_buffer` can stall behind a raster-thread submit).
//!
//! Used for the scrollbar (track and thumb), which moves on every scroll
//! frame, so egui does not have to re-run, re-tessellate and re-upload its
//! buffers just because the thumb moved.

use pdfrust_core::wgpu;

const SHADER: &str = r#"
struct Imm { rect: vec4<f32>, color: vec4<f32>, params: vec4<f32> };
var<immediate> imm: Imm;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let c = vec2<f32>(f32(vi & 1u), f32(vi >> 1u));
    // One pixel of margin for the anti-aliased edge.
    let lo = floor(imm.rect.xy) - 1.0;
    let hi = ceil(imm.rect.zw) + 1.0;
    let p = mix(lo, hi, c);
    return vec4<f32>(p.x / imm.params.x * 2.0 - 1.0, 1.0 - p.y / imm.params.y * 2.0, 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let centre = (imm.rect.xy + imm.rect.zw) * 0.5;
    let half = max((imm.rect.zw - imm.rect.xy) * 0.5, vec2<f32>(0.0));
    let r = min(imm.params.z, min(half.x, half.y));
    let q = abs(pos.xy - centre) - (half - vec2<f32>(r));
    let d = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
    // One-pixel-wide coverage ramp centred on the edge, like egui's feathering.
    let a = clamp(0.5 - d, 0.0, 1.0);
    return imm.color * a;
}
"#;

const IMMEDIATE_BYTES: u32 = 48;

/// A solid rounded rectangle in target pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quad {
    /// x0, y0, x1, y1 in physical pixels of the render target.
    pub rect: [f32; 4],
    /// Premultiplied RGBA, gamma-encoded (as egui's `Color32`), 0..1.
    pub color: [f32; 4],
    pub radius: f32,
}

pub struct QuadPainter {
    pipeline: wgpu::RenderPipeline,
}

impl QuadPainter {
    /// `None` when the device has no immediates; the caller then lets egui
    /// paint the scrollbar.
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Option<Self> {
        if !device.features().contains(wgpu::Features::IMMEDIATES) || device.limits().max_immediate_size < IMMEDIATE_BYTES {
            return None;
        }
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pdfrust overlay quads"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pdfrust overlay quads"),
            bind_group_layouts: &[],
            immediate_size: IMMEDIATE_BYTES,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pdfrust overlay quads"),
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
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        Some(Self { pipeline })
    }

    /// Draw `quads` over the whole target of `size` pixels. Sets its own
    /// viewport and scissor (the page compositor leaves its own set).
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, size: (u32, u32), quads: &[Quad]) {
        if quads.is_empty() || size.0 == 0 || size.1 == 0 {
            return;
        }
        pass.set_viewport(0.0, 0.0, size.0 as f32, size.1 as f32, 0.0, 1.0);
        pass.set_scissor_rect(0, 0, size.0, size.1);
        pass.set_pipeline(&self.pipeline);
        for q in quads {
            pass.set_immediates(0, &immediate_bytes(q, size));
            pass.draw(0..4, 0..1);
        }
    }
}

fn immediate_bytes(q: &Quad, size: (u32, u32)) -> [u8; IMMEDIATE_BYTES as usize] {
    let values = [
        q.rect[0], q.rect[1], q.rect[2], q.rect[3],
        q.color[0], q.color[1], q.color[2], q.color[3],
        size.0 as f32, size.1 as f32, q.radius, 0.0,
    ];
    let mut out = [0u8; IMMEDIATE_BYTES as usize];
    for (chunk, v) in out.as_chunks_mut::<4>().0.iter_mut().zip(values) {
        *chunk = v.to_le_bytes();
    }
    out
}

/// The same quads as egui shapes (points), for devices without immediates
/// (or `--egui-every-frame`): the app tessellates them with egui and draws
/// them through egui's renderer instead of [`QuadPainter`].
pub fn shapes(quads: &[Quad], ppp: f32) -> Vec<egui::epaint::ClippedShape> {
    let k = 1.0 / ppp.max(1e-6);
    quads
        .iter()
        .map(|q| {
            let rect = egui::Rect::from_min_max(egui::pos2(q.rect[0] * k, q.rect[1] * k), egui::pos2(q.rect[2] * k, q.rect[3] * k));
            let [r, g, b, a] = q.color.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
            let color = egui::Color32::from_rgba_premultiplied(r, g, b, a);
            let radius = egui::CornerRadius::same((q.radius * k).round().clamp(0.0, 255.0) as u8);
            egui::epaint::ClippedShape::new(rect.expand(1.0), egui::Shape::rect_filled(rect, radius, color))
        })
        .collect()
}

/// egui colour (premultiplied, gamma) to shader floats.
pub fn color(c: impl Into<egui::Color32>) -> [f32; 4] {
    let [r, g, b, a] = c.into().to_array();
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a as f32 / 255.0]
}

/// An egui rectangle (points) in target pixels, edges rounded to whole
/// pixels the way egui's tessellator rounds filled rectangles.
pub fn rect_px(r: egui::Rect, ppp: f32) -> [f32; 4] {
    [(r.min.x * ppp).round(), (r.min.y * ppp).round(), (r.max.x * ppp).round(), (r.max.y * ppp).round()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn immediates_layout_and_pixel_rounding() {
        let q = Quad { rect: [1.0, 2.0, 3.0, 4.0], color: [0.5, 0.25, 0.0, 1.0], radius: 4.0 };
        let b = immediate_bytes(&q, (800, 600));
        let f = |i: usize| f32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!([f(0), f(1), f(2), f(3)], q.rect);
        assert_eq!([f(4), f(5), f(6), f(7)], q.color);
        assert_eq!([f(8), f(9), f(10), f(11)], [800.0, 600.0, 4.0, 0.0]);

        let r = egui::Rect::from_min_max(egui::pos2(10.2, 20.5), egui::pos2(18.0, 40.7));
        assert_eq!(rect_px(r, 1.0), [10.0, 21.0, 18.0, 41.0]);
        assert_eq!(rect_px(r, 1.5), [15.0, 31.0, 27.0, 61.0]);
        assert_eq!(color(egui::Color32::from_gray(255)), [1.0, 1.0, 1.0, 1.0]);
    }

    #[test]
    fn fallback_shapes_match_the_quads() {
        let c = egui::Color32::from_rgba_premultiplied(20, 40, 80, 128);
        let q = Quad { rect: [10.0, 20.0, 30.0, 60.0], color: color(c), radius: 4.0 };
        let s = shapes(&[q], 2.0);
        assert_eq!(s.len(), 1);
        let egui::Shape::Rect(r) = &s[0].shape else { panic!("{:?}", s[0].shape) };
        assert_eq!(r.rect, egui::Rect::from_min_max(egui::pos2(5.0, 10.0), egui::pos2(15.0, 30.0)));
        assert_eq!(r.fill, c);
        assert_eq!(r.corner_radius, egui::CornerRadius::same(2));
        assert!(s[0].clip_rect.contains_rect(r.rect));
    }
}
