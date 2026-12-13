//! The application icon, drawn as vectors and rendered with Vello at every
//! size Windows asks for (`pdfrust-cli gen-icon`).
//!
//! Two curved pages meet in a V. The silhouette is the same at 16 and 512 px.

use std::path::Path;

use anyhow::Result;
use pdfrust_core::kurbo::{Affine, BezPath, RoundedRect, Stroke};
use pdfrust_core::peniko::{Color, Fill, Gradient};
use pdfrust_core::vello::Scene;

use crate::gpu::Gpu;

/// Sizes of the Windows icon (pixels); also written as PNG files.
pub const ICON_SIZES: [u32; 10] = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

fn rgb(hex: u32) -> Color {
    Color::from_rgb8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// A bound pair of curved pages. The shared spine stays legible at 16 px.
pub fn draw(scene: &mut Scene, t: Affine) {
    let face = RoundedRect::new(6., 6., 250., 250., 64.);
    let ink = Gradient::new_linear((65., 6.), (202., 246.)).with_stops([rgb(0x163D44), rgb(0x0C252D), rgb(0x06161F)]);
    scene.fill(Fill::NonZero, t, &ink, None, &face);
    scene.stroke(&Stroke::new(2.), t, Color::from_rgba8(255, 255, 255, 40), None, &RoundedRect::new(7., 7., 249., 249., 63.));
    let sheet = |path: &str| BezPath::from_svg(path).unwrap();
    let light = Gradient::new_linear((88., 69.), (130., 205.)).with_stops([rgb(0xF5FFFA), rgb(0x99F7DD), rgb(0x32C5AD)]);
    let recto = sheet("M32 68 Q29 61 38 62 C91 65 113 105 130 153 L147 190 L112 211 Q109 212 105 205 Z");
    scene.fill(Fill::NonZero, t, &light, None, &recto);
    let verso = sheet("M108 209 C151 132 108 69 218 40 Q228 38 224 47 L170 172 Q161 195 113 211 Q107 213 108 209Z");
    let mint = Gradient::new_linear((202., 40.), (132., 211.)).with_stops([rgb(0xBDFFE9), rgb(0x43E6B9), rgb(0x08A995)]);
    scene.fill(Fill::NonZero, t, &mint, None, &verso);
    let fold = sheet("M109 210 Q123 160 185 123 L210 110 Q218 106 214 116 Q186 196 111 211Z");
    scene.fill(Fill::NonZero, t, &Gradient::new_linear((205., 121.), (112., 212.)).with_stops([rgb(0xEDFFF8), rgb(0x53F5D6)]), None, &fold);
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
