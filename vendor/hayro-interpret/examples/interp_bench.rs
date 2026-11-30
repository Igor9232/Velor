//! pdfrust: interprets page 1 of a PDF repeatedly into a device that keeps
//! nothing (but clones what it is given, like a recording device would) and
//! prints the fastest and the median run. The same file builds against
//! upstream hayro-interpret 0.9.0, to compare.
//!
//! cargo run --release --example interp_bench -- <pdf> [runs]

use hayro_interpret::font::GlyphRun;
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::kurbo::{Affine, BezPath, Rect};
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, Paint, SoftMask, interpret_page,
};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Counts heap allocations (a deterministic measure, unlike wall time on a
/// busy machine).
struct Counting;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

// SAFETY: forwards to the system allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

struct Sink(u64);

impl Sink {
    fn props(&mut self, props: &DrawProps<'_>) {
        if let Paint::Color(c) = &props.paint {
            self.0 = self.0.wrapping_add(c.to_rgba().to_rgba8()[0] as u64);
        }
    }
}

impl<'a> Device<'a> for Sink {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, _: &DrawMode) {
        self.0 = self.0.wrapping_add(path.elements().len() as u64);
        self.props(&props);
    }
    fn draw_rect(&mut self, _: &Rect, props: DrawProps<'a>, _: &DrawMode) {
        self.props(&props);
    }
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        self.0 = self.0.wrapping_add(run.glyphs().len() as u64);
        self.props(&props);
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

fn interpret<'a>(page: &Page<'a>) -> (Duration, u64) {
    let cache = InterpreterCache::new();
    let mut ctx = Context::new(
        Affine::IDENTITY,
        Rect::new(0.0, 0.0, 1e4, 1e4),
        &cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut sink = Sink(0);
    let t = Instant::now();
    interpret_page(page, &mut ctx, &mut sink);
    (t.elapsed(), sink.0)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("pdf path");
    let runs: usize = args.next().map(|r| r.parse().unwrap()).unwrap_or(20);
    let pdf = Pdf::new(Arc::new(std::fs::read(&path).unwrap())).unwrap();
    let page = &pdf.pages()[0];
    let mut times = Vec::new();
    let mut check = 0;
    let mut allocations = 0;
    for _ in 0..runs {
        let before = ALLOCATIONS.load(Ordering::Relaxed);
        let (t, c) = interpret(page);
        allocations = ALLOCATIONS.load(Ordering::Relaxed) - before;
        times.push(t);
        check = c;
    }
    times.sort();
    println!(
        "{path}: min {:.3} ms, median {:.3} ms, {allocations} allocations (checksum {check})",
        times[0].as_secs_f64() * 1e3,
        times[times.len() / 2].as_secs_f64() * 1e3
    );
}
