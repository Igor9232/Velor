//! Blocking texture readback and PNG output, for tests, tools and the
//! application's screenshot mode. Never call these on a frame-critical path.

use std::path::Path;

use pdfrust_core::wgpu;

use crate::Gpu;

#[derive(Debug, thiserror::Error)]
pub enum ReadbackError {
    #[error("unsupported texture format {0:?} (need an 8-bit RGBA/BGRA format)")]
    Format(wgpu::TextureFormat),
    #[error("buffer mapping failed: {0}")]
    Map(String),
    #[error("png encoding failed: {0}")]
    Png(#[from] png::EncodingError),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

/// Read mip level 0 of `texture` back to tightly packed RGBA8 bytes
/// (`width * height * 4`). The texture needs `COPY_SRC` usage and an 8-bit
/// RGBA or BGRA format (BGRA is swizzled to RGBA). Blocks until the GPU is done.
pub fn read_texture_rgba(gpu: &Gpu, texture: &wgpu::Texture) -> Result<Vec<u8>, ReadbackError> {
    use wgpu::TextureFormat as F;
    let format = texture.format();
    let bgra = match format {
        F::Rgba8Unorm | F::Rgba8UnormSrgb => false,
        F::Bgra8Unorm | F::Bgra8UnormSrgb => true,
        f => return Err(ReadbackError::Format(f)),
    };
    let (w, h) = (texture.width(), texture.height());
    let row = w * 4;
    let padded = row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("pdfrust readback"),
        size: padded as u64 * h as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pdfrust readback") });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    crate::diag::set(crate::diag::St::UiReadback);
    gpu.queue.submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|e| ReadbackError::Map(e.to_string()))?;
    crate::diag::set(crate::diag::St::UiIdle);
    rx.recv()
        .map_err(|e| ReadbackError::Map(e.to_string()))?
        .map_err(|e| ReadbackError::Map(e.to_string()))?;
    let mut out = Vec::with_capacity((row * h) as usize);
    {
        let view = buffer.slice(..).get_mapped_range().map_err(|e| ReadbackError::Map(e.to_string()))?;
        for y in 0..h as usize {
            let start = y * padded as usize;
            out.extend_from_slice(&view[start..start + row as usize]);
        }
    }
    buffer.unmap();
    if bgra {
        for px in out.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
    }
    Ok(out)
}

/// Write tightly packed RGBA8 pixels as a PNG file.
pub fn save_png(path: impl AsRef<Path>, width: u32, height: u32, rgba: &[u8]) -> Result<(), ReadbackError> {
    if let Some(dir) = path.as_ref().parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut enc = png::Encoder::new(file, width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header()?;
    writer.write_image_data(rgba)?;
    writer.finish()?;
    Ok(())
}
