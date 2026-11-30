//! The application icon, drawn as vectors and rendered with Vello at every
//! size Windows asks for (`pdfrust-cli gen-icon`).
//!
//! A dark rounded tile (the colours of the interface) with a white page, a
//! folded corner and lines of text, and two orange chevrons over its lower
//! right corner: a document that opens fast.

use std::path::Path;

use anyhow::Result;
use pdfrust_core::kurbo::{Affine, BezPath, Cap, Join, Point, RoundedRect, Stroke};
use pdfrust_core::peniko::{Color, Fill, Gradient};
use pdfrust_core::vello::Scene;

use crate::gpu::Gpu;

/// Sizes of the Windows icon (pixels); also written as PNG files.
pub const ICON_SIZES: [u32; 10] = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

fn rgb(hex: u32) -> Color {
    Color::from_rgb8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// A closed polygon with its corners rounded by `radius` (per corner).
fn rounded_polygon(points: &[(f64, f64)], radius: &[f64]) -> BezPath {
    let n = points.len();
    let p = |i: usize| Point::new(points[i % n].0, points[i % n].1);
    let mut path = BezPath::new();
    for i in 0..n {
        let (prev, cur, next) = (p(i + n - 1), p(i), p(i + 1));
        let r = radius[i];
        let a = cur + (prev - cur).normalize() * r.min((prev - cur).hypot() * 0.5);
        let b = cur + (next - cur).normalize() * r.min((next - cur).hypot() * 0.5);
        if i == 0 {
            path.move_to(a);
        } else {
            path.line_to(a);
        }
        path.quad_to(cur, b);
    }
    path.close_path();
    path
}

/// The icon on a 256 x 256 grid.
pub fn draw(scene: &mut Scene, t: Affine) {
    // Tile.
    let tile = RoundedRect::new(12.0, 12.0, 244.0, 244.0, 54.0);
    let grad = Gradient::new_linear((0.0, 12.0), (0.0, 244.0)).with_stops([rgb(0x2E3F61), rgb(0x111827)]);
    scene.fill(Fill::NonZero, t, &grad, None, &tile);
    // A faint lighter rim at the top, for depth.
    scene.stroke(&Stroke::new(3.0), t, Color::from_rgba8(255, 255, 255, 26), None, &RoundedRect::new(13.5, 13.5, 242.5, 242.5, 53.0));

    // Page with a folded corner.
    let page = rounded_polygon(
        &[(68.0, 46.0), (146.0, 46.0), (186.0, 86.0), (186.0, 208.0), (68.0, 208.0)],
        &[12.0, 6.0, 6.0, 12.0, 12.0],
    );
    scene.fill(Fill::NonZero, t, rgb(0xF5F7FB), None, &page);
    let fold = rounded_polygon(&[(146.0, 46.0), (186.0, 86.0), (150.0, 86.0), (146.0, 82.0)], &[2.0, 2.0, 6.0, 4.0]);
    scene.fill(Fill::NonZero, t, rgb(0xC5D0E2), None, &fold);

    // Lines of text.
    for (y, x1) in [(106.0, 166.0), (128.0, 156.0), (150.0, 128.0)] {
        scene.fill(Fill::NonZero, t, rgb(0xA3B0C6), None, &RoundedRect::new(90.0, y, x1, y + 10.0, 5.0));
    }

    // Two chevrons over the lower right corner, cut out of the page by a
    // wider stroke in the tile's colour.
    let chevrons = {
        let mut p = BezPath::new();
        for x in [134.0, 168.0] {
            p.move_to((x, 160.0));
            p.line_to((x + 28.0, 186.0));
            p.line_to((x, 212.0));
        }
        p
    };
    let round = |w: f64| Stroke::new(w).with_caps(Cap::Round).with_join(Join::Round);
    scene.stroke(&round(34.0), t, rgb(0x172033), None, &chevrons);
    scene.stroke(&round(18.0), t, rgb(0xFF6B35), None, &chevrons);
}

/// Render the icon at `size` pixels (straight-alpha RGBA8).
pub fn render(gpu: &mut Gpu, size: u32) -> Result<Vec<u8>> {
    let mut scene = Scene::new();
    let s = size as f64 / 256.0;
    draw(&mut scene, Affine::scale(s));
    let (px, _) = gpu.render_on(&scene, size, size, Color::TRANSPARENT)?;
    Ok(px)
}

/// An `.ico` file holding the PNG images `images` (size, PNG bytes).
pub fn ico(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // icon
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (size, png) in images {
        let dim = if *size >= 256 { 0 } else { *size as u8 };
        out.extend_from_slice(&[dim, dim, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&(png.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += png.len() as u32;
    }
    for (_, png) in images {
        out.extend_from_slice(png);
    }
    out
}

pub fn png_bytes(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut buf, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::High);
        let mut writer = enc.write_header()?;
        writer.write_image_data(rgba)?;
    }
    Ok(buf)
}

/// Write `icon-<size>.png` for every size, `logo.png` (512 px) and
/// `pdfrust.ico` into `dir`.
pub fn generate(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut gpu = Gpu::new()?;
    let mut images = Vec::new();
    for size in ICON_SIZES {
        let png = png_bytes(size, size, &render(&mut gpu, size)?)?;
        std::fs::write(dir.join(format!("icon-{size}.png")), &png)?;
        images.push((size, png));
    }
    std::fs::write(dir.join("pdfrust.ico"), ico(&images))?;
    let logo = png_bytes(512, 512, &render(&mut gpu, 512)?)?;
    std::fs::write(dir.join("logo.png"), logo)?;
    println!("icon: {} sizes, pdfrust.ico and logo.png in {}", ICON_SIZES.len(), dir.display());
    Ok(())
}
