//! pdfrust: decodes every raster image of a PDF page through the old path
//! (`with_rgba` + the composition pdfrust-scene does) and/or the fused path
//! (`decode_rgba8_premultiplied`), and reports time, peak memory and whether
//! the bytes are equal.
//!
//! cargo run --release --example image_bench -- <old|new|compare|deferred> <pdf> [page]
//!
//! Run `old` and `new` in separate processes to compare peak memory.

use hayro_interpret::font::GlyphRun;
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::kurbo::{Affine, BezPath, Rect};
use hayro_interpret::{
    BlendMode, CacheKey, ClipPath, Context, DeferredImage, Device, DrawMode, DrawProps, Image,
    ImageData, ImageDrawProps, InterpreterCache, InterpreterSettings, LumaData, RasterImage,
    SoftMask, interpret_page,
};
use rayon::prelude::*;
use std::sync::Arc;
use std::time::Instant;

/// The decoded image: RGBA8 premultiplied, size, scale.
type Decoded = (Vec<u8>, u32, u32, (f64, f64), bool);

/// cf. `to_image` in pdfrust-scene's record.rs.
fn old_path(r: &RasterImage<'_>) -> Option<Decoded> {
    let mut out = None;
    r.with_rgba(|data, alpha| out = to_image(data, alpha), None);
    out
}

fn to_image(data: ImageData, alpha: Option<LumaData>) -> Option<Decoded> {
    let mut buf = Vec::new();
    let (w, h, scale, interpolate) = to_image_into(data, alpha, |len| {
        buf = vec![0u8; len];
        &mut buf[..]
    })?;
    Some((buf, w, h, scale, interpolate))
}

/// `to_image`, composing into the buffer `out` returns for the byte length.
fn to_image_into<'o>(
    data: ImageData,
    alpha: Option<LumaData>,
    out: impl FnOnce(usize) -> &'o mut [u8],
) -> Option<(u32, u32, (f64, f64), bool)> {
    let (sx, sy) = data.scale_factors();
    let interpolate = data.interpolate() || alpha.as_ref().is_some_and(|a| a.interpolate);
    let (w, h) = (data.width(), data.height());
    if w == 0 || h == 0 {
        return None;
    }
    let (tw, th) = match &alpha {
        Some(a) => (w.max(a.width), h.max(a.height)),
        None => (w, h),
    };
    let (src, n): (&[u8], usize) = match &data {
        ImageData::Rgb(rgb) => (&rgb.data, 3),
        ImageData::Luma(l) => (&l.data, 1),
    };
    if src.len() < w as usize * h as usize * n {
        return None;
    }
    let alpha_src = match &alpha {
        Some(a) if a.width > 0 && a.height > 0 && a.data.len() >= a.width as usize * a.height as usize => {
            Some((&a.data[..], a.width as usize, a.height as usize))
        }
        Some(_) => return None,
        None => None,
    };
    let rgba = out(tw as usize * th as usize * 4);
    compose_rgba(src, w as usize, h as usize, n, alpha_src, tw as usize, th as usize, rgba);
    let scale = (sx as f64 * w as f64 / tw as f64, sy as f64 * h as f64 / th as f64);
    Some((tw, th, scale, interpolate))
}

/// A copy of `compose_rgba` in pdfrust-scene's record.rs (writing into `out`).
#[allow(clippy::too_many_arguments)]
fn compose_rgba(
    src: &[u8],
    sw: usize,
    sh: usize,
    n: usize,
    alpha: Option<(&[u8], usize, usize)>,
    dw: usize,
    dh: usize,
    out: &mut [u8],
) {
    let same = dw == sw && dh == sh;
    let xmap: Vec<usize> = if same { Vec::new() } else { (0..dw).map(|x| (x * sw / dw).min(sw - 1)).collect() };
    let amap: Vec<usize> = match alpha {
        Some((_, aw, ah)) if aw != dw || ah != dh => (0..dw).map(|x| (x * aw / dw).min(aw - 1)).collect(),
        _ => Vec::new(),
    };
    out.par_chunks_mut(dw * 4).enumerate().for_each(|(y, row)| {
        let sy = if same { y } else { (y * sh / dh).min(sh - 1) };
        let srow = &src[sy * sw * n..(sy + 1) * sw * n];
        let px = row.as_chunks_mut::<4>().0;
        match (n, same) {
            (3, true) => {
                for (d, s) in px.iter_mut().zip(srow.as_chunks::<3>().0) {
                    *d = [s[0], s[1], s[2], 255];
                }
            }
            (3, false) => {
                for (d, &sx) in px.iter_mut().zip(&xmap) {
                    *d = [srow[sx * 3], srow[sx * 3 + 1], srow[sx * 3 + 2], 255];
                }
            }
            (_, true) => {
                for (d, &g) in px.iter_mut().zip(srow) {
                    *d = [g, g, g, 255];
                }
            }
            (_, false) => {
                for (d, &sx) in px.iter_mut().zip(&xmap) {
                    let g = srow[sx];
                    *d = [g, g, g, 255];
                }
            }
        }
        if let Some((a, aw, ah)) = alpha {
            let ay = (y * ah / dh).min(ah - 1);
            let arow = &a[ay * aw..(ay + 1) * aw];
            for (x, d) in px.iter_mut().enumerate() {
                let al = if amap.is_empty() { arow[x] } else { arow[amap[x]] } as u32;
                if al != 255 {
                    d[0] = ((d[0] as u32 * al + 127) / 255) as u8;
                    d[1] = ((d[1] as u32 * al + 127) / 255) as u8;
                    d[2] = ((d[2] as u32 * al + 127) / 255) as u8;
                    d[3] = al as u8;
                }
            }
        }
    });
}

fn new_path(r: &RasterImage<'_>) -> Option<Decoded> {
    let mut buf = Vec::new();
    let info = r.decode_rgba8_premultiplied(None, |info| {
        // Like a fresh memory-mapped file: zero pages, committed on first write.
        buf = vec![0u8; info.byte_len()];
        Some((&mut buf[..], true))
    })?;
    Some((buf, info.width, info.height, info.scale(), info.interpolate))
}

/// The fused path into a pagefile-backed section (what pdfrust-scene does
/// with a memory-mapped temporary file): not counted as private bytes.
/// Returns a description instead of the pixels.
#[cfg(windows)]
fn new_path_mapped(r: &RasterImage<'_>) -> String {
    let mut map = None;
    let info = r.decode_rgba8_premultiplied(None, |info| {
        // A new section reads as zeros.
        map = Some(Section::new(info.byte_len()));
        map.as_mut().map(|m| (m.as_mut(), true))
    });
    match (info, map) {
        (Some(info), Some(m)) => format!("{}x{} hash {:016x}", info.width, info.height, fnv(m.as_ref())),
        _ => "none".into(),
    }
}

/// cf. `old_path`, but the RGBA output in a section.
#[cfg(windows)]
fn old_path_mapped(r: &RasterImage<'_>) -> String {
    let mut out = String::from("none");
    r.with_rgba(
        |data, alpha| {
            let mut map = None;
            let decoded = to_image_into(data, alpha, |len| map.insert(Section::new(len)).as_mut());
            if let (Some((w, h, _, _)), Some(m)) = (decoded, map) {
                out = format!("{w}x{h} hash {:016x}", fnv(m.as_ref()));
            }
        },
        None,
    );
    out
}

#[cfg(windows)]
struct Section {
    handle: isize,
    ptr: *mut u8,
    len: usize,
}

#[cfg(windows)]
unsafe extern "system" {
    fn CreateFileMappingW(file: isize, attrs: *const u8, protect: u32, hi: u32, lo: u32, name: *const u16) -> isize;
    fn MapViewOfFile(map: isize, access: u32, hi: u32, lo: u32, len: usize) -> *mut u8;
    fn UnmapViewOfFile(ptr: *const u8) -> i32;
    fn CloseHandle(h: isize) -> i32;
}

#[cfg(windows)]
impl Section {
    fn new(len: usize) -> Self {
        const PAGE_READWRITE: u32 = 0x04;
        const FILE_MAP_WRITE: u32 = 0x02;
        // SAFETY: plain Win32 calls; the view is `len` bytes, zero-filled.
        unsafe {
            let handle = CreateFileMappingW(-1, std::ptr::null(), PAGE_READWRITE, (len >> 32) as u32, len as u32, std::ptr::null());
            assert!(handle != 0, "CreateFileMappingW");
            let ptr = MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, len);
            assert!(!ptr.is_null(), "MapViewOfFile");
            Self { handle, ptr, len }
        }
    }

    fn as_mut(&mut self) -> &mut [u8] {
        // SAFETY: the view is mapped read-write for `len` bytes while `self` lives.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    fn as_ref(&self) -> &[u8] {
        // SAFETY: as above.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

#[cfg(windows)]
impl Drop for Section {
    fn drop(&mut self) {
        // SAFETY: unmapping the view and closing the handle created in `new`.
        unsafe {
            UnmapViewOfFile(self.ptr);
            CloseHandle(self.handle);
        }
    }
}

fn fnv(data: &[u8]) -> u64 {
    let chunks: Vec<u64> = data
        .par_chunks(1 << 20)
        .map(|c| c.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01b3)))
        .collect();
    chunks.iter().fold(0, |a, b| a.rotate_left(5) ^ b)
}

fn describe(d: &Option<Decoded>) -> String {
    match d {
        Some((px, w, h, s, i)) => format!("{w}x{h} scale ({:.6}, {:.6}) interpolate {i} hash {:016x}", s.0, s.1, fnv(px)),
        None => "none".into(),
    }
}

struct Bench {
    mode: String,
    deferred: Vec<(DeferredImage, Option<Decoded>)>,
    failures: usize,
}

impl<'a> Device<'a> for Bench {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_image(&mut self, image: Image<'a, '_>, _: ImageDrawProps<'a>) {
        let Image::Raster(r) = image else { return };
        eprintln!("image {}x{} key {:x}", r.width(), r.height(), r.cache_key());
        match self.mode.as_str() {
            "old" | "new" => {
                let t = Instant::now();
                let d = if self.mode == "old" { old_path(&r) } else { new_path(&r) };
                eprintln!("  {}: {:.0} ms, {}", self.mode, t.elapsed().as_secs_f64() * 1e3, describe(&d));
            }
            #[cfg(windows)]
            "old-mapped" | "new-mapped" => {
                let t = Instant::now();
                let d = if self.mode == "old-mapped" { old_path_mapped(&r) } else { new_path_mapped(&r) };
                eprintln!("  {}: {:.0} ms, {d}", self.mode, t.elapsed().as_secs_f64() * 1e3);
            }
            "compare" => {
                let t = Instant::now();
                let old = old_path(&r);
                let t_old = t.elapsed();
                let old_desc = describe(&old);
                let t = Instant::now();
                let new = new_path(&r);
                let t_new = t.elapsed();
                let same = old == new;
                eprintln!("  old {:.0} ms, new {:.0} ms, identical: {same}", t_old.as_secs_f64() * 1e3, t_new.as_secs_f64() * 1e3);
                eprintln!("  {old_desc}");
                if !same {
                    eprintln!("  {}", describe(&new));
                    self.failures += 1;
                }
            }
            "deferred" => {
                let handle = r.deferred().expect("image without object id");
                self.deferred.push((handle, old_path(&r)));
            }
            m => panic!("unknown mode {m}"),
        }
    }
}

#[cfg(windows)]
fn peak_memory() -> String {
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged_pool: usize,
        quota_paged_pool: usize,
        quota_peak_non_paged_pool: usize,
        quota_non_paged_pool: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, cb: u32) -> i32;
    }
    let mut c = Counters { cb: std::mem::size_of::<Counters>() as u32, ..Default::default() };
    // SAFETY: plain Win32 call with a correctly sized PROCESS_MEMORY_COUNTERS.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    format!(
        "peak working set {:.0} MB, peak private bytes {:.0} MB",
        c.peak_working_set as f64 / 1e6,
        c.peak_pagefile_usage as f64 / 1e6
    )
}

#[cfg(not(windows))]
fn peak_memory() -> String {
    String::new()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next().expect("mode: old | new | compare | deferred");
    let path = args.next().expect("pdf path");
    let page_index: usize = args.next().map(|p| p.parse::<usize>().unwrap() - 1).unwrap_or(0);
    let data = std::fs::read(&path).unwrap();
    let pdf = Pdf::new(Arc::new(data)).unwrap();
    let pages = pdf.pages();
    let page = pages.get(page_index).unwrap();
    let cache = InterpreterCache::new();
    let mut ctx = Context::new(
        Affine::IDENTITY,
        Rect::new(0.0, 0.0, 1e6, 1e6),
        &cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut device = Bench { mode: mode.clone(), deferred: Vec::new(), failures: 0 };
    let t = Instant::now();
    interpret_page(page, &mut ctx, &mut device);
    eprintln!("total {:.0} ms; {}", t.elapsed().as_secs_f64() * 1e3, peak_memory());

    if mode == "deferred" {
        // Decode every captured image on another thread, through both paths.
        let xref = pdf.xref();
        std::thread::scope(|s| {
            for (handle, live) in &device.deferred {
                let failures = s
                    .spawn(move || {
                        let image = handle.resolve(xref).expect("resolve");
                        let old = old_path(&image);
                        let new = new_path(&image);
                        eprintln!("deferred {:x}: {}", handle.cache_key(), describe(&old));
                        (old != *live) as usize + (new != *live) as usize
                    })
                    .join()
                    .unwrap();
                device.failures += failures;
            }
        });
    }
    if device.failures > 0 {
        eprintln!("{} MISMATCHES", device.failures);
        std::process::exit(1);
    }
}
