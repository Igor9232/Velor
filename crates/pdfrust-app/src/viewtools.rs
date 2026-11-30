//! View tools: marquee zoom, the loupe and snapshots (the parts that are
//! not window glue; that is `app/workflow.rs`).
//!
//! The render engine keeps its tiles on the GPU and offers no way to read
//! them back, so the loupe and snapshots draw through the CPU renderer the
//! thumbnails use (hayro), on a thread of their own: the whole page at the
//! scale wanted (bounded by [`MAX_RENDER_PX`]), then cut. The loupe renders
//! the page under the pointer once per page and magnification and shows the
//! part around the pointer from that image.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use pdfrust_core::kurbo::{Point, Rect};

use crate::l10n::texts;

texts! { pub enum T {
    MarqueeHint = "Drag a rectangle to zoom to it (Esc cancels)", "Povucite pravokutnik za zumiranje na njega (Esc odustaje)";
    SnapshotHint = "Drag a rectangle to copy it as an image (Esc cancels)", "Povucite pravokutnik da biste ga kopirali kao sliku (Esc odustaje)";
    LoupeHint = "Loupe {0}× · wheel changes it · M or Esc closes", "Povećalo {0}× · kotačić ga mijenja · M ili Esc zatvara";
    Copied = "Copied {0} × {1} pixels to the clipboard.", "U međuspremnik kopirano {0} × {1} piksela.";
    SavePng = "Save as PNG…", "Spremi kao PNG…";
    SaveTitle = "Save snapshot", "Spremi snimku";
    PngImages = "PNG images", "PNG slike";
    Resolution = "Resolution", "Razlučivost";
    AtZoom = "As shown", "Kao na zaslonu";
    Rendering = "Rendering…", "Iscrtavanje…";
    CopyFailed = "The image could not be copied: {0}", "Sliku nije moguće kopirati: {0}";
    SaveFailed = "The image could not be saved: {0}", "Sliku nije moguće spremiti: {0}";
    Saved = "Saved {0}.", "Spremljeno: {0}.";
    TooLarge = "Reduced to {0} dpi (the page would be too large).", "Smanjeno na {0} dpi (stranica bi bila prevelika).";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

/// The CPU renderer draws at most this many pixels for one page.
pub const MAX_RENDER_PX: f64 = 32.0e6;
/// Loupe magnifications.
pub const LOUPE_MIN: f64 = 2.0;
pub const LOUPE_MAX: f64 = 8.0;
/// Resolutions offered for snapshots (`None`: as shown).
pub const SNAPSHOT_DPI: [Option<u32>; 4] = [None, Some(150), Some(300), Some(600)];

/// A rectangle dragged from `a` to `b` (either corner), or `None` when it
/// is too small to mean anything (`min` on each side).
pub fn drag_rect(a: Point, b: Point, min: f64) -> Option<Rect> {
    let r = Rect::from_points(a, b);
    (r.width() >= min && r.height() >= min).then_some(r)
}

/// The scale to render a page of `size` points at, for `wanted` pixels per
/// point, so that the page stays within `max_px` pixels.
pub fn bounded_scale(size: (f64, f64), wanted: f64, max_px: f64) -> f64 {
    let area = size.0.max(1.0) * size.1.max(1.0);
    let max_scale = (max_px / area).sqrt();
    wanted.min(max_scale).max(0.01)
}

/// The part `r` (pixels, may stick out) of a `w` × `h` image, clipped;
/// `None` when nothing is left.
pub fn crop(w: usize, h: usize, rgba: &[u8], r: Rect) -> Option<(usize, usize, Vec<u8>)> {
    let x0 = r.x0.floor().clamp(0.0, w as f64) as usize;
    let y0 = r.y0.floor().clamp(0.0, h as f64) as usize;
    let x1 = r.x1.ceil().clamp(0.0, w as f64) as usize;
    let y1 = r.y1.ceil().clamp(0.0, h as f64) as usize;
    if x1 <= x0 || y1 <= y0 || rgba.len() < w * h * 4 {
        return None;
    }
    let (cw, ch) = (x1 - x0, y1 - y0);
    let mut out = Vec::with_capacity(cw * ch * 4);
    for y in y0..y1 {
        out.extend_from_slice(&rgba[(y * w + x0) * 4..(y * w + x1) * 4]);
    }
    Some((cw, ch, out))
}

/// A device-independent bitmap (`CF_DIB`): a `BITMAPINFOHEADER` and the
/// pixels as BGRA rows, bottom row first.
pub fn dib(w: usize, h: usize, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(40 + w * h * 4);
    let le32 = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    le32(&mut out, 40);
    le32(&mut out, w as u32);
    le32(&mut out, h as u32); // positive: bottom-up
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    le32(&mut out, 0); // BI_RGB
    le32(&mut out, (w * h * 4) as u32);
    le32(&mut out, 2835); // 72 dpi
    le32(&mut out, 2835);
    le32(&mut out, 0);
    le32(&mut out, 0);
    for y in (0..h).rev() {
        for px in rgba[y * w * 4..(y + 1) * w * 4].chunks_exact(4) {
            out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }
    out
}

/// Put an image on the clipboard (`PDFRUST_CLIPBOARD_FILE`: written there
/// as PNG instead, for automated checks).
pub fn copy_image(w: usize, h: usize, rgba: &[u8]) -> Result<(), String> {
    if let Some(f) = std::env::var_os("PDFRUST_CLIPBOARD_FILE").filter(|v| !v.is_empty()) {
        let png = crate::previews::encode(w as u32, h as u32, rgba).map_err(|e| e.to_string())?;
        return std::fs::write(f, png).map_err(|e| e.to_string());
    }
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn OpenClipboard(hwnd: isize) -> i32;
            fn EmptyClipboard() -> i32;
            fn SetClipboardData(format: u32, mem: isize) -> isize;
            fn CloseClipboard() -> i32;
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GlobalAlloc(flags: u32, bytes: usize) -> isize;
            fn GlobalLock(mem: isize) -> *mut std::ffi::c_void;
            fn GlobalUnlock(mem: isize) -> i32;
            fn GlobalFree(mem: isize) -> isize;
        }
        const CF_DIB: u32 = 8;
        const GMEM_MOVEABLE: u32 = 2;
        let data = dib(w, h, rgba);
        // SAFETY: plain Win32 clipboard calls; the memory is handed to the
        // clipboard on success and freed by us otherwise.
        unsafe {
            let mem = GlobalAlloc(GMEM_MOVEABLE, data.len());
            if mem == 0 {
                return Err("out of memory".into());
            }
            let p = GlobalLock(mem) as *mut u8;
            if p.is_null() {
                GlobalFree(mem);
                return Err("out of memory".into());
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            GlobalUnlock(mem);
            if OpenClipboard(0) == 0 {
                GlobalFree(mem);
                return Err("the clipboard is in use".into());
            }
            EmptyClipboard();
            let ok = SetClipboardData(CF_DIB, mem) != 0;
            CloseClipboard();
            if !ok {
                GlobalFree(mem);
                return Err("the clipboard did not take the image".into());
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (w, h, rgba);
        Err("no clipboard for images on this system".into())
    }
}

/// Page `page` of `doc` on the CPU at `scale` pixels per point, turned by
/// `rotation` (premultiplied RGBA on white).
pub fn render_page(doc: &pdfrust_scene::Document, page: usize, rotation: u32, scale: f64) -> Option<(usize, usize, Vec<u8>)> {
    let pdf = doc.raw_pdf();
    let pages = pdf.pages();
    let p = pages.get(page)?;
    let (w, h) = p.render_dimensions();
    if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
        return None;
    }
    let scale = bounded_scale((w as f64, h as f64), scale, MAX_RENDER_PX) as f32;
    let cache = hayro::RenderCache::new();
    let pix = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        hayro::render(
            p,
            &cache,
            &hayro::hayro_interpret::InterpreterSettings::default(),
            &hayro::RenderSettings::default(),
            &hayro::PixmapSettings { x_scale: scale, y_scale: scale, bg_color: hayro::vello_cpu::color::palette::css::WHITE },
        )
    }))
    .ok()?;
    let (pw, ph) = (pix.width() as usize, pix.height() as usize);
    if pw == 0 || ph == 0 {
        return None;
    }
    Some(crate::thumbs::rotate(pw, ph, pix.data_as_u8_slice(), rotation))
}

/// A page drawn by [`Renderer`].
pub struct Rendered {
    pub id: u64,
    /// Pixels per point actually used (smaller than asked when bounded).
    pub scale: f64,
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

struct Job {
    id: u64,
    doc: Arc<pdfrust_scene::Document>,
    page: usize,
    rotation: u32,
    scale: f64,
}

/// Renders pages on a thread of its own; a newer job replaces the waiting ones.
pub struct Renderer {
    tx: Sender<Job>,
    rx: Receiver<Rendered>,
    next: u64,
}

impl Renderer {
    pub fn start(wake: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let (tx, jobs) = mpsc::channel::<Job>();
        let (out, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("pdfrust-viewtools".into())
            .spawn(move || {
                while let Ok(mut j) = jobs.recv() {
                    while let Ok(n) = jobs.try_recv() {
                        j = n;
                    }
                    let size = j.doc.raw_pdf().pages().get(j.page).map(|p| p.render_dimensions());
                    let used = size.map_or(j.scale, |(w, h)| bounded_scale((w as f64, h as f64), j.scale, MAX_RENDER_PX));
                    if let Some((w, h, rgba)) = render_page(&j.doc, j.page, j.rotation, j.scale) {
                        if out.send(Rendered { id: j.id, scale: used, width: w, height: h, rgba }).is_err() {
                            return;
                        }
                        wake();
                    }
                }
            })
            .map_err(|e| log::warn!("view tools: no renderer: {e}"))
            .ok()?;
        Some(Self { tx, rx, next: 1 })
    }

    /// Ask for a page; returns the job's id.
    pub fn request(&mut self, doc: Arc<pdfrust_scene::Document>, page: usize, rotation: u32, scale: f64) -> u64 {
        let id = self.next;
        self.next += 1;
        let _ = self.tx.send(Job { id, doc, page, rotation, scale });
        id
    }

    pub fn poll(&mut self) -> Option<Rendered> {
        let mut last = None;
        while let Ok(r) = self.rx.try_recv() {
            last = Some(r);
        }
        last
    }
}

/// The part of the rendered page (`scale` px/pt) the loupe shows around
/// the page point `at` (turned page space): a square of `side` screen
/// pixels at magnification `mag` of the view's `view_zoom` (px/pt), as
/// texture coordinates (0..1) of a `w` × `h` image.
pub fn loupe_uv(at: Point, side: f64, mag: f64, view_zoom: f64, scale: f64, w: usize, h: usize) -> Option<Rect> {
    if w == 0 || h == 0 || !(view_zoom > 0.0 && scale > 0.0 && mag > 0.0) {
        return None;
    }
    // Page points shown across the loupe.
    let pts = side / (view_zoom * mag);
    let half = pts * 0.5 * scale;
    let (cx, cy) = (at.x * scale, at.y * scale);
    Some(Rect::new((cx - half) / w as f64, (cy - half) / h as f64, (cx + half) / w as f64, (cy + half) / h as f64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangles_crops_and_scales() {
        assert_eq!(drag_rect(Point::new(10.0, 50.0), Point::new(2.0, 20.0), 4.0), Some(Rect::new(2.0, 20.0, 10.0, 50.0)));
        assert_eq!(drag_rect(Point::new(0.0, 0.0), Point::new(2.0, 20.0), 4.0), None, "a click is no rectangle");
        // 2x2 image, pixels 0..3.
        let img: Vec<u8> = (0..4u8).flat_map(|i| [i, i, i, 255]).collect();
        assert_eq!(crop(2, 2, &img, Rect::new(1.0, 0.0, 9.0, 1.0)), Some((1, 1, vec![1, 1, 1, 255])));
        assert_eq!(crop(2, 2, &img, Rect::new(-5.0, -5.0, 9.0, 9.0)).map(|c| (c.0, c.1)), Some((2, 2)));
        assert_eq!(crop(2, 2, &img, Rect::new(3.0, 0.0, 4.0, 1.0)), None);
        // A4 at 600 dpi would be 35 MP: bounded.
        let a4 = (595.0, 842.0);
        let s = bounded_scale(a4, 600.0 / 72.0, MAX_RENDER_PX);
        assert!(s < 600.0 / 72.0 && (a4.0 * s * a4.1 * s - MAX_RENDER_PX).abs() < 1.0);
        assert_eq!(bounded_scale(a4, 2.0, MAX_RENDER_PX), 2.0);
    }

    #[test]
    fn a_dib_is_bottom_up_bgra() {
        let img = [1, 2, 3, 255, 4, 5, 6, 255];
        let d = dib(1, 2, &img);
        assert_eq!(d.len(), 40 + 8);
        assert_eq!(&d[0..4], &40u32.to_le_bytes());
        assert_eq!(&d[8..12], &2u32.to_le_bytes());
        assert_eq!(&d[40..], &[6, 5, 4, 255, 3, 2, 1, 255], "bottom row first, blue first");
    }

    #[test]
    fn the_loupe_shows_the_part_around_the_pointer() {
        // A 100 x 100 pt page at 4 px/pt (400 px), shown at 1 px/pt; a 100 px
        // loupe at 2x shows 50 pt around the point.
        let uv = loupe_uv(Point::new(50.0, 50.0), 100.0, 2.0, 1.0, 4.0, 400, 400).unwrap();
        assert!((uv.x0 - 0.25).abs() < 1e-9 && (uv.x1 - 0.75).abs() < 1e-9 && (uv.y0 - 0.25).abs() < 1e-9);
        assert_eq!(loupe_uv(Point::ZERO, 100.0, 2.0, 0.0, 4.0, 400, 400), None);
    }

    #[test]
    fn pages_render_on_the_cpu_and_bounded() {
        let bytes = pdfrust_scene::testpdf::simple(1, &[], |_| Vec::new()).finish(1);
        let doc = pdfrust_scene::Document::from_bytes(Arc::new(bytes)).unwrap();
        let (w, h, rgba) = render_page(&doc, 0, 0, 1.0).unwrap();
        assert!(w > 10 && h > 10 && rgba.len() == w * h * 4);
        let (w2, h2, _) = render_page(&doc, 0, 90, 1.0).unwrap();
        assert_eq!((w2, h2), (h, w), "turned");
        assert!(render_page(&doc, 5, 0, 1.0).is_none());
        let png = crate::previews::encode(w as u32, h as u32, &rgba).unwrap();
        assert!(png.starts_with(b"\x89PNG"));
    }
}
