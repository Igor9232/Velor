//! pdfrust: what interpreting a page costs with a fresh interpreter cache
//! versus one kept across pages, and how much of that is decoding and
//! parsing the embedded font programs.
//!
//! cargo run --release --example font_bench -- <pdf> [pages]

use hayro_interpret::font::GlyphRun;
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::hayro_syntax::object::{Dict, Stream};
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::kurbo::{Affine, BezPath, Rect};
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, SharedObjectCache, SoftMask, interpret_page,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Null;

impl<'a> Device<'a> for Null {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {
        // Touch the outlines like a renderer would.
        for g in run.glyphs() {
            if let hayro_interpret::font::Glyph::Outline(o) = &**g {
                std::hint::black_box(o.outline());
            }
        }
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

/// `GlyphIdentifier` is a parsed font program (`hayro_font::FontProgram`,
/// crate-private) plus a glyph id: so font programs are `Send + Sync`.
#[allow(dead_code)]
fn _font_programs_are_thread_safe() {
    fn send_sync_static<T: Send + Sync + 'static>() {}
    send_sync_static::<hayro_interpret::font::GlyphIdentifier>();
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("pdf path");
    let pages: usize = args.next().map(|p| p.parse().unwrap()).unwrap_or(20);
    let pdf = Pdf::new(Arc::new(std::fs::read(&path).unwrap())).unwrap();
    let all = pdf.pages();
    let pages = pages.min(all.len());

    fn interpret<'a>(page: &Page<'a>, cache: &InterpreterCache<'a>) -> Duration {
        let mut ctx = Context::new(
            Affine::IDENTITY,
            Rect::new(0.0, 0.0, 1e4, 1e4),
            cache,
            page.xref(),
            InterpreterSettings::default(),
        );
        let t = Instant::now();
        interpret_page(page, &mut ctx, &mut Null);
        t.elapsed()
    }
    for round in 0..2 {
        let mut fresh = Duration::ZERO;
        let mut objects = Duration::ZERO;
        let mut reused = Duration::ZERO;
        let shared_objects = SharedObjectCache::new();
        let kept = InterpreterCache::new();
        for page in all.iter().take(pages) {
            fresh += interpret(page, &InterpreterCache::new());
            objects += interpret(page, &InterpreterCache::with_shared_objects(&shared_objects));
            reused += interpret(page, &kept);
        }
        println!(
            "round {round}: per page: fresh cache {:.3} ms, shared object cache {:.3} ms, whole cache kept {:.3} ms",
            fresh.as_secs_f64() * 1e3 / pages as f64,
            objects.as_secs_f64() * 1e3 / pages as f64,
            reused.as_secs_f64() * 1e3 / pages as f64,
        );
    }

    // The font programs of the first page: decoding their streams.
    let page = &all[0];
    for name in page.resources().fonts.keys() {
        let Some(font) = page.resources().fonts.get::<Dict<'_>>(name.clone()) else { continue };
        let descriptor = font
            .get::<Dict<'_>>(b"FontDescriptor")
            .or_else(|| {
                font.get::<hayro_interpret::hayro_syntax::object::Array<'_>>(b"DescendantFonts")
                    .and_then(|a| a.iter::<Dict<'_>>().next())
                    .and_then(|d| d.get::<Dict<'_>>(b"FontDescriptor"))
            });
        let Some(descriptor) = descriptor else { continue };
        for key in [&b"FontFile"[..], b"FontFile2", b"FontFile3"] {
            if let Some(stream) = descriptor.get::<Stream<'_>>(key) {
                let t = Instant::now();
                let data = stream.decoded_data().map(|d| d.len()).unwrap_or(0);
                println!(
                    "font {}: {} {} bytes decoded in {:.3} ms",
                    name.as_str(),
                    String::from_utf8_lossy(key),
                    data,
                    t.elapsed().as_secs_f64() * 1e3
                );
            }
        }
    }
}
