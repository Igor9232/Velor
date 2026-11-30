//! Deterministic test corpus generator (pdf-writer).

use std::path::Path;

use anyhow::{Context, Result};
use pdf_writer::types::{
    BlendMode, ColorSpaceOperand, FunctionShadingType, MaskType, PaintType,
    TextRenderingMode, TilingType,
};
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref, Str};
use rayon::prelude::*;

/// Small deterministic PRNG (xorshift64*).
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn f(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }
    fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.f()
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[(self.next() % v.len() as u64) as usize]
    }
}

const WORDS: &[&str] = &[
    "lorem", "ipsum", "dolor", "sit", "amet", "consectetur", "adipiscing", "elit", "sed", "do",
    "eiusmod", "tempor", "incididunt", "ut", "labore", "et", "dolore", "magna", "aliqua", "enim",
    "ad", "minim", "veniam", "quis", "nostrud", "exercitation", "ullamco", "laboris", "nisi",
    "aliquip", "ex", "ea", "commodo", "consequat", "duis", "aute", "irure", "in", "reprehenderit",
    "voluptate", "velit", "esse", "cillum", "fugiat", "nulla", "pariatur", "excepteur", "sint",
    "occaecat", "cupidatat", "non", "proident", "sunt", "culpa", "qui", "officia", "deserunt",
    "mollit", "anim", "id", "est", "laborum", "GPU", "Vello", "tile", "render", "PDF", "Rust",
];

fn sentence(rng: &mut Rng, min_chars: usize) -> String {
    let mut s = String::new();
    while s.len() < min_chars {
        if !s.is_empty() {
            s.push(' ');
        }
        s.push_str(rng.pick(WORDS));
    }
    s
}

fn deflate(data: &[u8]) -> Vec<u8> {
    miniz_oxide::deflate::compress_to_vec_zlib(data, 6)
}

fn deflate_fast(data: &[u8]) -> Vec<u8> {
    miniz_oxide::deflate::compress_to_vec_zlib(data, 1)
}

/// Embedded TrueType font with WinAnsi widths for 32..=126.
struct FontInfo {
    data: Vec<u8>,
    widths: Vec<f32>,
    bbox: [f32; 4],
    ascent: f32,
    descent: f32,
    cap_height: f32,
}

/// The font embedded in the text of the corpus: Noto Sans Regular 2.007
/// (SIL Open Font License 1.1, `assets/fonts/OFL.txt`), committed with the
/// generator so the corpus is the same on every OS and never embeds a
/// system font that may not be redistributed.
const FONT: &[u8] = include_bytes!("../assets/fonts/NotoSans-Regular.ttf");

fn load_font() -> Result<FontInfo> {
    let data = FONT.to_vec();
    let face = ttf_parser::Face::parse(&data, 0).context("parsing assets/fonts/NotoSans-Regular.ttf")?;
    let upem = face.units_per_em() as f32;
    let scale = 1000.0 / upem;
    let widths = (32u8..=126)
        .map(|c| {
            face.glyph_index(c as char)
                .and_then(|g| face.glyph_hor_advance(g))
                .map_or(500.0, |a| a as f32 * scale)
        })
        .collect();
    let b = face.global_bounding_box();
    let info = FontInfo {
        bbox: [b.x_min as f32 * scale, b.y_min as f32 * scale, b.x_max as f32 * scale, b.y_max as f32 * scale],
        ascent: face.ascender() as f32 * scale,
        descent: face.descender() as f32 * scale,
        cap_height: face.capital_height().unwrap_or(700) as f32 * scale,
        widths,
        data,
    };
    Ok(info)
}

/// A PDF under construction.
struct Doc {
    pdf: Pdf,
    next: i32,
    catalog: Ref,
    pages: Ref,
    kids: Vec<Ref>,
}

impl Doc {
    fn new() -> Self {
        let mut d = Self { pdf: Pdf::new(), next: 1, catalog: Ref::new(1), pages: Ref::new(1), kids: Vec::new() };
        d.catalog = d.alloc();
        d.pages = d.alloc();
        d
    }

    fn alloc(&mut self) -> Ref {
        let r = Ref::new(self.next);
        self.next += 1;
        r
    }

    fn stream(&mut self, data: &[u8]) -> Ref {
        let id = self.alloc();
        let compressed = deflate(data);
        self.pdf.stream(id, &compressed).filter(Filter::FlateDecode);
        id
    }

    fn content(&mut self, c: Content) -> Ref {
        let bytes = c.finish().into_vec();
        self.stream(&bytes)
    }

    fn font(&mut self, f: &FontInfo) -> Ref {
        let file = self.alloc();
        let compressed = deflate(&f.data);
        self.pdf
            .stream(file, &compressed)
            .filter(Filter::FlateDecode)
            .pair(Name(b"Length1"), f.data.len() as i32);
        let desc = self.alloc();
        self.pdf
            .font_descriptor(desc)
            .name(Name(b"TestSans"))
            .flags(pdf_writer::types::FontFlags::NON_SYMBOLIC)
            .bbox(Rect::new(f.bbox[0], f.bbox[1], f.bbox[2], f.bbox[3]))
            .italic_angle(0.0)
            .ascent(f.ascent)
            .descent(f.descent)
            .cap_height(f.cap_height)
            .stem_v(80.0)
            .font_file2(file);
        let font = self.alloc();
        let mut d = self.pdf.indirect(font).dict();
        d.pair(Name(b"Type"), Name(b"Font"));
        d.pair(Name(b"Subtype"), Name(b"TrueType"));
        d.pair(Name(b"BaseFont"), Name(b"TestSans"));
        d.pair(Name(b"FirstChar"), 32);
        d.pair(Name(b"LastChar"), 126);
        d.insert(Name(b"Widths")).array().items(f.widths.iter().copied());
        d.pair(Name(b"FontDescriptor"), desc);
        d.pair(Name(b"Encoding"), Name(b"WinAnsiEncoding"));
        d.finish();
        font
    }

    /// Add a page; `res` fills in the resource dictionary.
    fn page(
        &mut self,
        media: Rect,
        crop: Option<Rect>,
        rotate: i32,
        content: Ref,
        res: impl FnOnce(&mut pdf_writer::writers::Resources<'_>),
    ) {
        let id = self.alloc();
        self.kids.push(id);
        let mut page = self.pdf.page(id);
        page.media_box(media).parent(self.pages).contents(content);
        if let Some(c) = crop {
            page.crop_box(c);
        }
        if rotate != 0 {
            page.rotate(rotate);
        }
        let mut r = page.resources();
        res(&mut r);
    }

    fn save(mut self, path: &Path) -> Result<()> {
        self.pdf.catalog(self.catalog).pages(self.pages);
        let n = self.kids.len() as i32;
        self.pdf.pages(self.pages).kids(self.kids.iter().copied()).count(n);
        let bytes = self.pdf.finish();
        std::fs::write(path, &bytes).with_context(|| format!("writing {}", path.display()))?;
        println!("  {} ({:.1} MB)", path.display(), bytes.len() as f64 / 1e6);
        Ok(())
    }
}

fn text_line(c: &mut Content, size: f32, x: f32, y: f32, s: &str) {
    c.begin_text();
    c.set_font(Name(b"F1"), size);
    c.set_text_matrix([1.0, 0.0, 0.0, 1.0, x, y]);
    c.show(Str(s.as_bytes()));
    c.end_text();
}

pub fn generate(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let font = load_font()?;
    println!("generating test corpus in {}", dir.display());
    gen_text(dir, &font)?;
    gen_vectors(dir)?;
    gen_poster(dir, &font)?;
    gen_images(dir)?;
    gen_transparency(dir, &font)?;
    gen_patterns(dir)?;
    gen_long(dir, &font)?;
    gen_rotated(dir, &font)?;
    gen_clipped(dir)?;
    Ok(())
}

/// Generate one file of the corpus by name (without extension).
pub fn generate_only(dir: &Path, name: &str) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let font = load_font()?;
    match name {
        "text" => gen_text(dir, &font),
        "vectors" => gen_vectors(dir),
        "poster" => gen_poster(dir, &font),
        "images" => gen_images(dir),
        "transparency" => gen_transparency(dir, &font),
        "patterns" => gen_patterns(dir),
        "long" => gen_long(dir, &font),
        "rotated" => gen_rotated(dir, &font),
        "clipped" => gen_clipped(dir),
        // Not part of the default corpus (measurements of 1.4a and 1.4c).
        "dense-image" => gen_dense_image(dir, &font),
        "shared-images" => gen_shared_images(dir, &font),
        // Navigation and encryption (`gen_links.rs`).
        "links" => crate::gen_links::links(dir),
        "locked" => crate::gen_links::locked(dir),
        _ => anyhow::bail!("unknown test file {name}"),
    }
}

/// The 6000 x 4000 image of `images.pdf` as an image XObject.
fn add_big_image(d: &mut Doc) -> Ref {
    let (bw, bh) = (6000usize, 4000usize);
    let big = big_image(bw, bh);
    let big_ref = d.alloc();
    let compressed = deflate_fast(&big);
    let mut img = d.pdf.image_xobject(big_ref, &compressed);
    img.width(bw as i32).height(bh as i32).bits_per_component(8).filter(Filter::FlateDecode);
    img.color_space().device_rgb();
    img.interpolate(true);
    big_ref
}

/// `dense-image.pdf`: the poster's 150 000 shapes and text blocks over one
/// large (24 Mpx) image, so a draft defers the image and completing it must
/// not interpret the dense page again.
fn gen_dense_image(dir: &Path, font: &FontInfo) -> Result<()> {
    let mut d = Doc::new();
    let f = d.font(font);
    let big = add_big_image(&mut d);
    let mut rng = Rng::new(3);
    let (w, h) = (5000.0, 3500.0);
    let mut c = Content::new();
    c.save_state();
    c.transform([4800.0, 0.0, 0.0, 3200.0, 100.0, 150.0]);
    c.x_object(Name(b"Big"));
    c.restore_state();
    random_shapes(&mut c, &mut rng, 150_000, w, h, 1.0, 14.0);
    c.set_fill_gray(0.05);
    for _ in 0..250 {
        let x = rng.range(0.0, w - 400.0);
        let y = rng.range(100.0, h - 50.0);
        let size = *rng.pick(&[6.0f32, 8.0, 10.0, 12.0, 18.0]);
        for l in 0..8 {
            let line = sentence(&mut rng, (300.0 / (size * 0.5)) as usize);
            text_line(&mut c, size, x, y - l as f32 * size * 1.3, &line);
        }
    }
    let cref = d.content(c);
    d.page(Rect::new(0.0, 0.0, w, h), None, 0, cref, |r| {
        r.fonts().pair(Name(b"F1"), f);
        r.x_objects().pair(Name(b"Big"), big);
    });
    d.save(&dir.join("dense-image.pdf"))
}

/// `shared-images.pdf`: six pages that all show the same large (24 Mpx)
/// background image and the same small logo, plus some text of their own.
fn gen_shared_images(dir: &Path, font: &FontInfo) -> Result<()> {
    let mut d = Doc::new();
    let f = d.font(font);
    let big = add_big_image(&mut d);
    let logo = d.alloc();
    {
        let mut px = Vec::with_capacity(400 * 300 * 3);
        for y in 0..300u32 {
            for x in 0..400u32 {
                px.extend_from_slice(&[(x * 255 / 399) as u8, (y * 255 / 299) as u8, ((x ^ y) & 255) as u8]);
            }
        }
        let compressed = deflate(&px);
        let mut img = d.pdf.image_xobject(logo, &compressed);
        img.width(400).height(300).bits_per_component(8).filter(Filter::FlateDecode);
        img.color_space().device_rgb();
    }
    let mut rng = Rng::new(9);
    for p in 0..6 {
        let mut c = Content::new();
        c.save_state();
        c.transform([1200.0, 0.0, 0.0, 800.0, 0.0, 0.0]);
        c.x_object(Name(b"Bg"));
        c.restore_state();
        c.save_state();
        c.transform([160.0, 0.0, 0.0, 120.0, 1000.0, 660.0]);
        c.x_object(Name(b"Logo"));
        c.restore_state();
        c.set_fill_gray(0.0);
        text_line(&mut c, 28.0, 60.0, 720.0, &format!("Page {} - {}", p + 1, sentence(&mut rng, 20)));
        let cref = d.content(c);
        d.page(Rect::new(0.0, 0.0, 1200.0, 800.0), None, 0, cref, |r| {
            r.fonts().pair(Name(b"F1"), f);
            let mut x = r.x_objects();
            x.pair(Name(b"Bg"), big);
            x.pair(Name(b"Logo"), logo);
        });
    }
    d.save(&dir.join("shared-images.pdf"))
}

fn gen_text(dir: &Path, font: &FontInfo) -> Result<()> {
    let mut d = Doc::new();
    let f = d.font(font);
    let mut rng = Rng::new(1);
    for p in 0..4 {
        let mut c = Content::new();
        c.set_fill_rgb(0.1, 0.1, 0.3);
        text_line(&mut c, 22.0, 56.0, 780.0, &format!("Chapter {}: {}", p + 1, sentence(&mut rng, 20)));
        c.set_fill_gray(0.0);
        let mut y = 750.0;
        let sizes = [10.5, 10.5, 9.0, 12.0, 8.0, 14.0];
        let mut k = 0;
        while y > 120.0 {
            let size = sizes[k % sizes.len()];
            for _ in 0..6 {
                if y < 120.0 {
                    break;
                }
                let line = sentence(&mut rng, (480.0 / (size * 0.5)) as usize);
                text_line(&mut c, size, 56.0, y, &line);
                y -= size * 1.35;
            }
            y -= 8.0;
            k += 1;
        }
        // Coloured, tiny, huge, stroked, fill+stroke, rotated and spaced text.
        c.set_fill_rgb(0.8, 0.1, 0.1);
        text_line(&mut c, 6.0, 56.0, 100.0, "tiny 6pt text: the quick brown fox jumps over the lazy dog 0123456789");
        c.set_fill_rgb(0.0, 0.4, 0.8);
        text_line(&mut c, 48.0, 56.0, 50.0, "Big 48pt");
        c.save_state();
        c.set_stroke_rgb(0.0, 0.5, 0.0);
        c.set_line_width(0.8);
        c.begin_text();
        c.set_font(Name(b"F1"), 36.0);
        c.set_text_rendering_mode(TextRenderingMode::Stroke);
        c.set_text_matrix([1.0, 0.0, 0.0, 1.0, 300.0, 50.0]);
        c.show(Str(b"Outline"));
        c.set_text_rendering_mode(TextRenderingMode::FillStroke);
        c.set_fill_rgb(1.0, 0.9, 0.2);
        c.set_text_matrix([1.0, 0.0, 0.0, 1.0, 300.0, 90.0]);
        c.show(Str(b"FillStroke"));
        c.end_text();
        c.restore_state();
        c.begin_text();
        c.set_fill_rgb(0.5, 0.0, 0.5);
        c.set_font(Name(b"F1"), 14.0);
        let (s, co) = (30f32.to_radians().sin(), 30f32.to_radians().cos());
        c.set_text_matrix([co, s, -s, co, 470.0, 120.0]);
        c.set_char_spacing(2.0);
        c.show(Str(b"rotated 30 deg"));
        c.end_text();
        let cref = d.content(c);
        d.page(Rect::new(0.0, 0.0, 595.0, 842.0), None, 0, cref, |r| {
            r.fonts().pair(Name(b"F1"), f);
        });
    }
    d.save(&dir.join("text.pdf"))
}

fn random_shapes(c: &mut Content, rng: &mut Rng, n: usize, w: f32, h: f32, min: f32, max: f32) {
    for i in 0..n {
        let x = rng.range(0.0, w);
        let y = rng.range(0.0, h);
        let s = rng.range(min, max);
        one_shape(c, rng, i, x, y, s);
    }
}

/// Shape `i % 5` of [`random_shapes`] at (x, y), size `s`.
fn one_shape(c: &mut Content, rng: &mut Rng, i: usize, x: f32, y: f32, s: f32) {
    {
        let (r, g, b) = (rng.f(), rng.f(), rng.f());
        match i % 5 {
            0 => {
                c.set_fill_rgb(r, g, b);
                c.rect(x, y, s, s * rng.range(0.4, 1.0));
                c.fill_nonzero();
            }
            1 => {
                c.set_fill_rgb(r, g, b);
                c.move_to(x, y);
                c.line_to(x + s, y + s * 0.3);
                c.line_to(x + s * 0.4, y + s);
                c.close_path();
                c.fill_nonzero();
            }
            2 => {
                c.set_stroke_rgb(r, g, b);
                c.set_line_width(rng.range(0.2, 1.5));
                c.move_to(x, y);
                c.line_to(x + rng.range(-s, s), y + rng.range(-s, s));
                c.stroke();
            }
            3 => {
                c.set_stroke_rgb(r, g, b);
                c.set_line_width(rng.range(0.3, 1.0));
                c.move_to(x, y);
                c.cubic_to(x + s, y + s, x + s, y - s, x + 2.0 * s, y);
                c.stroke();
            }
            _ => {
                // Circle, filled and stroked.
                let k = 0.5523 * s * 0.5;
                let rr = s * 0.5;
                c.set_fill_rgb(r, g, b);
                c.set_stroke_gray(0.1);
                c.set_line_width(0.3);
                c.move_to(x + rr, y);
                c.cubic_to(x + rr, y + k, x + k, y + rr, x, y + rr);
                c.cubic_to(x - k, y + rr, x - rr, y + k, x - rr, y);
                c.cubic_to(x - rr, y - k, x - k, y - rr, x, y - rr);
                c.cubic_to(x + k, y - rr, x + rr, y - k, x + rr, y);
                c.close_path();
                c.fill_nonzero_and_stroke();
            }
        }
    }
}

/// Many small items each wrapped in its own `q <rect> W n ... Q`, in groups
/// that are clipped again, as Illustrator, InDesign, Skia or Chrome write
/// them: a page with almost no two consecutive leaves at the same depth.
fn gen_clipped(dir: &Path) -> Result<()> {
    let mut d = Doc::new();
    let mut rng = Rng::new(4);
    let (w, h) = (5000.0, 3500.0);
    let mut c = Content::new();
    let mut i = 0;
    for _ in 0..30_000 {
        let gx = rng.range(0.0, w - 40.0);
        let gy = rng.range(0.0, h - 40.0);
        c.save_state();
        c.rect(gx, gy, 40.0, 40.0);
        c.clip_nonzero();
        c.end_path();
        for _ in 0..4 {
            let x = gx + rng.range(0.0, 40.0);
            let y = gy + rng.range(0.0, 40.0);
            let s = rng.range(1.0, 14.0);
            c.save_state();
            c.rect(x - s, y - s, 3.0 * s, 3.0 * s);
            c.clip_nonzero();
            c.end_path();
            one_shape(&mut c, &mut rng, i, x, y, s);
            c.restore_state();
            i += 1;
        }
        c.restore_state();
    }
    let cref = d.content(c);
    d.page(Rect::new(0.0, 0.0, w, h), None, 0, cref, |_| {});
    d.save(&dir.join("clipped.pdf"))
}

fn gen_vectors(dir: &Path) -> Result<()> {
    let mut d = Doc::new();
    let mut rng = Rng::new(2);
    let mut c = Content::new();
    random_shapes(&mut c, &mut rng, 200_000, 1200.0, 1200.0, 0.8, 6.0);
    let cref = d.content(c);
    d.page(Rect::new(0.0, 0.0, 1200.0, 1200.0), None, 0, cref, |_| {});
    d.save(&dir.join("vectors.pdf"))
}

fn gen_poster(dir: &Path, font: &FontInfo) -> Result<()> {
    let mut d = Doc::new();
    let f = d.font(font);
    let mut rng = Rng::new(3);
    let (w, h) = (5000.0, 3500.0);
    let mut c = Content::new();
    // Background panels.
    for i in 0..10 {
        let t = i as f32 / 10.0;
        c.set_fill_rgb(0.92 - 0.2 * t, 0.95, 0.9 + 0.08 * t);
        c.rect(i as f32 * w / 10.0, 0.0, w / 10.0, h);
        c.fill_nonzero();
    }
    random_shapes(&mut c, &mut rng, 150_000, w, h, 1.0, 14.0);
    // Text blocks of various sizes.
    c.set_fill_gray(0.05);
    for _ in 0..250 {
        let x = rng.range(0.0, w - 400.0);
        let y = rng.range(100.0, h - 50.0);
        let size = *rng.pick(&[6.0f32, 8.0, 10.0, 12.0, 18.0]);
        for l in 0..8 {
            let line = sentence(&mut rng, (300.0 / (size * 0.5)) as usize);
            text_line(&mut c, size, x, y - l as f32 * size * 1.3, &line);
        }
    }
    c.set_fill_rgb(0.7, 0.0, 0.2);
    text_line(&mut c, 200.0, 200.0, 3200.0, "POSTER HEADLINE");
    let cref = d.content(c);
    d.page(Rect::new(0.0, 0.0, w, h), None, 0, cref, |r| {
        r.fonts().pair(Name(b"F1"), f);
    });
    d.save(&dir.join("poster.pdf"))
}

/// Large procedural RGB image with orientation marks (red "up" bar at the
/// top, green block at top-left, blue block at bottom-right).
fn big_image(w: usize, h: usize) -> Vec<u8> {
    let mut data = vec![0u8; w * h * 3];
    data.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let fx = x as f32 / w as f32;
            let fy = y as f32 / h as f32;
            let dx = fx - 0.5;
            let dy = (fy - 0.5) * h as f32 / w as f32;
            let r2 = (dx * dx + dy * dy).sqrt();
            let ring = ((r2 * 60.0).sin() * 0.5 + 0.5) * 255.0;
            let mut px = [(fx * 255.0) as u8, ring as u8, (fy * 255.0) as u8];
            // Fine grid every 50 px.
            if x % 50 == 0 || y % 50 == 0 {
                px = [20, 20, 20];
            }
            // Orientation marks.
            if y < h / 20 && x > w * 2 / 5 && x < w * 3 / 5 {
                px = [230, 20, 20];
            }
            if x < w / 8 && y < h / 8 {
                px = [20, 200, 20];
            }
            if x > w * 7 / 8 && y > h * 7 / 8 {
                px = [20, 20, 220];
            }
            row[x * 3..x * 3 + 3].copy_from_slice(&px);
        }
    });
    data
}

fn gen_images(dir: &Path) -> Result<()> {
    let mut d = Doc::new();
    let (bw, bh) = (6000usize, 4000usize);
    let big = big_image(bw, bh);
    let big_ref = d.alloc();
    {
        let compressed = deflate_fast(&big);
        let mut img = d.pdf.image_xobject(big_ref, &compressed);
        img.width(bw as i32).height(bh as i32).bits_per_component(8).filter(Filter::FlateDecode);
        img.color_space().device_rgb();
        img.interpolate(true);
    }
    // Small: 32x32 checker, not interpolated (nearest when magnified).
    let checker_ref = d.alloc();
    {
        let mut px = Vec::with_capacity(32 * 32 * 3);
        for y in 0..32 {
            for x in 0..32 {
                let on = (x / 4 + y / 4) % 2 == 0;
                px.extend_from_slice(if on { &[250, 200, 0] } else { &[0, 60, 160] });
            }
        }
        let compressed = deflate(&px);
        let mut img = d.pdf.image_xobject(checker_ref, &compressed);
        img.width(32).height(32).bits_per_component(8).filter(Filter::FlateDecode);
        img.color_space().device_rgb();
    }
    // Small gray gradient.
    let gray_ref = d.alloc();
    {
        let mut px = Vec::with_capacity(200 * 150);
        for y in 0..150u32 {
            for x in 0..200u32 {
                px.push(((x * 255 / 199) ^ ((y & 16) * 4)) as u8);
            }
        }
        let compressed = deflate(&px);
        let mut img = d.pdf.image_xobject(gray_ref, &compressed);
        img.width(200).height(150).bits_per_component(8).filter(Filter::FlateDecode);
        img.color_space().device_gray();
        img.interpolate(true);
    }
    // RGB with a soft mask (radial alpha).
    let smask_ref = d.alloc();
    let alpha_img_ref = d.alloc();
    {
        let mut a = Vec::with_capacity(256 * 256);
        let mut rgb = Vec::with_capacity(256 * 256 * 3);
        for y in 0..256i32 {
            for x in 0..256i32 {
                let r = (((x - 128) * (x - 128) + (y - 128) * (y - 128)) as f32).sqrt();
                a.push((255.0 - (r * 2.0).min(255.0)) as u8);
                rgb.extend_from_slice(&[(x as u8), 40, (255 - y) as u8]);
            }
        }
        let ca = deflate(&a);
        let mut m = d.pdf.image_xobject(smask_ref, &ca);
        m.width(256).height(256).bits_per_component(8).filter(Filter::FlateDecode);
        m.color_space().device_gray();
        m.finish();
        let crgb = deflate(&rgb);
        let mut img = d.pdf.image_xobject(alpha_img_ref, &crgb);
        img.width(256).height(256).bits_per_component(8).filter(Filter::FlateDecode);
        img.color_space().device_rgb();
        img.s_mask(smask_ref);
        img.interpolate(true);
    }
    // 1-bit stencil mask (ring).
    let stencil_ref = d.alloc();
    {
        let n = 64usize;
        let mut bits = vec![0u8; n / 8 * n];
        for y in 0..n {
            for x in 0..n {
                let dx = x as f32 - 31.5;
                let dy = y as f32 - 31.5;
                let r = (dx * dx + dy * dy).sqrt();
                // 0 = paint for image masks with default decode.
                let paint = r < 30.0 && r > 16.0;
                if !paint {
                    bits[y * n / 8 + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        let cb = deflate(&bits);
        let mut img = d.pdf.image_xobject(stencil_ref, &cb);
        img.width(64).height(64).bits_per_component(1).image_mask(true).filter(Filter::FlateDecode);
    }

    // Page 1: big image heavily minified plus small images.
    let mut c = Content::new();
    c.set_fill_rgb(0.9, 0.95, 1.0);
    c.rect(0.0, 0.0, 1200.0, 900.0);
    c.fill_nonzero();
    c.save_state();
    c.transform([720.0, 0.0, 0.0, 480.0, 40.0, 380.0]);
    c.x_object(Name(b"Big"));
    c.restore_state();
    c.save_state();
    c.transform([160.0, 0.0, 0.0, 160.0, 800.0, 700.0]);
    c.x_object(Name(b"Checker"));
    c.restore_state();
    c.save_state();
    c.transform([200.0, 0.0, 0.0, 150.0, 800.0, 500.0]);
    c.x_object(Name(b"Gray"));
    c.restore_state();
    // Stripes behind the alpha image.
    for i in 0..8 {
        c.set_fill_rgb(i as f32 / 8.0, 0.6, 0.2);
        c.rect(800.0 + i as f32 * 25.0, 260.0, 12.0, 200.0);
        c.fill_nonzero();
    }
    c.save_state();
    c.transform([200.0, 0.0, 0.0, 200.0, 800.0, 260.0]);
    c.x_object(Name(b"Alpha"));
    c.restore_state();
    c.save_state();
    c.set_fill_rgb(0.85, 0.1, 0.2);
    c.transform([150.0, 0.0, 0.0, 150.0, 800.0, 60.0]);
    c.x_object(Name(b"Stencil"));
    c.restore_state();
    // Big image again, flipped and rotated.
    c.save_state();
    c.transform([0.0, 300.0, -450.0, 0.0, 500.0, 40.0]);
    c.x_object(Name(b"Big"));
    c.restore_state();
    let cref = d.content(c);
    let res = |r: &mut pdf_writer::writers::Resources<'_>| {
        let mut x = r.x_objects();
        x.pair(Name(b"Big"), big_ref);
        x.pair(Name(b"Checker"), checker_ref);
        x.pair(Name(b"Gray"), gray_ref);
        x.pair(Name(b"Alpha"), alpha_img_ref);
        x.pair(Name(b"Stencil"), stencil_ref);
    };
    d.page(Rect::new(0.0, 0.0, 1200.0, 900.0), None, 0, cref, res);

    // Page 2: big image filling the page at 4 image pixels per point.
    let mut c = Content::new();
    c.transform([1500.0, 0.0, 0.0, 1000.0, 0.0, 0.0]);
    c.x_object(Name(b"Big"));
    let cref = d.content(c);
    d.page(Rect::new(0.0, 0.0, 1500.0, 1000.0), None, 0, cref, |r| {
        r.x_objects().pair(Name(b"Big"), big_ref);
    });
    d.save(&dir.join("images.pdf"))
}

fn circle(c: &mut Content, x: f32, y: f32, r: f32) {
    let k = 0.5523 * r;
    c.move_to(x + r, y);
    c.cubic_to(x + r, y + k, x + k, y + r, x, y + r);
    c.cubic_to(x - k, y + r, x - r, y + k, x - r, y);
    c.cubic_to(x - r, y - k, x - k, y - r, x, y - r);
    c.cubic_to(x + k, y - r, x + r, y - k, x + r, y);
    c.close_path();
}

fn gen_transparency(dir: &Path, font: &FontInfo) -> Result<()> {
    let mut d = Doc::new();
    let f = d.font(font);
    let blends = [
        (b"BM0".as_slice(), BlendMode::Multiply),
        (b"BM1", BlendMode::Screen),
        (b"BM2", BlendMode::Overlay),
        (b"BM3", BlendMode::Difference),
        (b"BM4", BlendMode::Darken),
        (b"BM5", BlendMode::Lighten),
        (b"BM6", BlendMode::ColorBurn),
        (b"BM7", BlendMode::Hue),
    ];
    let mut gs_refs = Vec::new();
    for (name, bm) in &blends {
        let id = d.alloc();
        d.pdf.ext_graphics(id).blend_mode(*bm);
        gs_refs.push((name.to_vec(), id));
    }
    let half = d.alloc();
    d.pdf.ext_graphics(half).non_stroking_alpha(0.5).stroking_alpha(0.5);

    // Shading function: exponential RGB interpolation.
    let func = d.alloc();
    d.pdf.exponential_function(func).domain([0.0, 1.0]).c0([1.0, 0.2, 0.0]).c1([0.0, 0.3, 1.0]).n(1.0);
    let axial = d.alloc();
    {
        let mut s = d.pdf.function_shading(axial);
        s.shading_type(FunctionShadingType::Axial);
        s.color_space().device_rgb();
        s.function(func);
        s.coords([60.0, 0.0, 360.0, 0.0]);
        s.extend([true, true]);
    }
    let axial_pat = d.alloc();
    d.pdf.shading_pattern(axial_pat).shading_ref(axial);
    let radial = d.alloc();
    {
        let mut s = d.pdf.function_shading(radial);
        s.shading_type(FunctionShadingType::Radial);
        s.color_space().device_rgb();
        s.function(func);
        s.coords([560.0, 330.0, 10.0, 600.0, 300.0, 110.0]);
        s.extend([true, true]);
    }
    // Soft mask: luminosity group containing a gray axial shading.
    let gray_func = d.alloc();
    d.pdf.exponential_function(gray_func).domain([0.0, 1.0]).c0([0.0]).c1([1.0]).n(1.0);
    let gray_sh = d.alloc();
    {
        let mut s = d.pdf.function_shading(gray_sh);
        s.shading_type(FunctionShadingType::Axial);
        s.color_space().device_gray();
        s.function(gray_func);
        s.coords([450.0, 0.0, 750.0, 0.0]);
        s.extend([true, true]);
    }
    let mask_form = d.alloc();
    {
        let mut c = Content::new();
        c.shading(Name(b"G"));
        let bytes = c.finish().into_vec();
        let mut form = d.pdf.form_xobject(mask_form, &bytes);
        form.bbox(Rect::new(0.0, 0.0, 800.0, 800.0));
        form.group().transparency().color_space().device_gray();
        form.resources().shadings().pair(Name(b"G"), gray_sh);
    }
    let smask_gs = d.alloc();
    d.pdf.ext_graphics(smask_gs).soft_mask().subtype(MaskType::Luminosity).group(mask_form);
    // Transparency group XObject drawn at 60 % opacity.
    let group_form = d.alloc();
    {
        let mut c = Content::new();
        c.set_fill_rgb(0.1, 0.6, 0.1);
        circle(&mut c, 120.0, 120.0, 60.0);
        c.fill_nonzero();
        c.set_fill_rgb(0.9, 0.9, 0.1);
        circle(&mut c, 170.0, 120.0, 60.0);
        c.fill_nonzero();
        let bytes = c.finish().into_vec();
        let mut form = d.pdf.form_xobject(group_form, &bytes);
        form.bbox(Rect::new(0.0, 0.0, 800.0, 800.0));
        form.group().transparency().isolated(true);
    }
    let sixty = d.alloc();
    d.pdf.ext_graphics(sixty).non_stroking_alpha(0.6);

    let mut c = Content::new();
    // Background stripes.
    for i in 0..16 {
        let t = i as f32 / 15.0;
        c.set_fill_rgb(t, 1.0 - t, 0.5 + 0.5 * t);
        c.rect(i as f32 * 50.0, 0.0, 50.0, 800.0);
        c.fill_nonzero();
    }
    // Row 1: 50 % opacity circles.
    c.save_state();
    c.set_parameters(Name(b"Half"));
    for (i, col) in [[1.0, 0.0, 0.0], [0.0, 0.8, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, 0.0]].iter().enumerate() {
        c.set_fill_rgb(col[0], col[1], col[2]);
        circle(&mut c, 100.0 + i as f32 * 70.0, 700.0, 55.0);
        c.fill_nonzero();
    }
    c.set_stroke_rgb(0.0, 0.0, 0.0);
    c.set_line_width(6.0);
    c.move_to(420.0, 650.0);
    c.line_to(760.0, 760.0);
    c.stroke();
    c.restore_state();
    // Row 2: blend modes.
    for (i, (name, _)) in gs_refs.iter().enumerate() {
        c.save_state();
        c.set_parameters(Name(name));
        c.set_fill_rgb(0.9, 0.3, 0.6);
        c.rect(20.0 + i as f32 * 97.0, 520.0, 80.0, 80.0);
        c.fill_nonzero();
        c.restore_state();
    }
    // Row 3: axial gradient pattern fill, radial gradient via `sh` in a clip.
    c.save_state();
    c.set_fill_color_space(ColorSpaceOperand::Pattern);
    c.set_fill_pattern(None, Name(b"Ax"));
    c.rect(60.0, 330.0, 300.0, 150.0);
    c.fill_nonzero();
    c.restore_state();
    c.save_state();
    circle(&mut c, 580.0, 400.0, 90.0);
    c.clip_nonzero();
    c.end_path();
    c.shading(Name(b"Rad"));
    c.restore_state();
    // Row 4: soft mask over a red rect, even-odd star clip, blend in a clip.
    c.save_state();
    c.set_parameters(Name(b"SM"));
    c.set_fill_rgb(0.8, 0.0, 0.0);
    c.rect(450.0, 180.0, 300.0, 120.0);
    c.fill_nonzero();
    c.restore_state();
    c.save_state();
    let (cx, cy, r) = (120.0f32, 240.0f32, 90.0f32);
    for k in 0..5 {
        let a = std::f32::consts::FRAC_PI_2 + k as f32 * 4.0 * std::f32::consts::PI / 5.0;
        let (x, y) = (cx + r * a.cos(), cy + r * a.sin());
        if k == 0 {
            c.move_to(x, y);
        } else {
            c.line_to(x, y);
        }
    }
    c.close_path();
    c.clip_even_odd();
    c.end_path();
    for i in 0..10 {
        c.set_fill_rgb(0.1 * i as f32, 0.2, 1.0 - 0.1 * i as f32);
        c.rect(20.0 + i as f32 * 20.0, 140.0, 20.0, 200.0);
        c.fill_nonzero();
    }
    c.restore_state();
    c.save_state();
    circle(&mut c, 320.0, 240.0, 70.0);
    c.clip_nonzero();
    c.end_path();
    c.set_parameters(Name(b"BM0"));
    c.set_fill_rgb(0.2, 0.2, 0.9);
    c.rect(260.0, 180.0, 120.0, 120.0);
    c.fill_nonzero();
    c.restore_state();
    // Row 5: group at 60 % and dashed strokes, text label.
    c.save_state();
    c.set_parameters(Name(b"Sixty"));
    c.x_object(Name(b"Grp"));
    c.restore_state();
    c.set_stroke_rgb(0.0, 0.0, 0.0);
    c.set_line_width(3.0);
    c.set_dash_pattern([12.0, 6.0], 0.0);
    c.move_to(320.0, 60.0);
    c.line_to(780.0, 140.0);
    c.stroke();
    c.set_dash_pattern([], 0.0);
    c.set_fill_gray(0.0);
    text_line(&mut c, 18.0, 330.0, 40.0, "transparency, blending, masks, clips");
    let cref = d.content(c);
    d.page(Rect::new(0.0, 0.0, 800.0, 800.0), None, 0, cref, |r| {
        r.fonts().pair(Name(b"F1"), f);
        let mut g = r.ext_g_states();
        for (name, id) in &gs_refs {
            g.pair(Name(name), *id);
        }
        g.pair(Name(b"Half"), half);
        g.pair(Name(b"SM"), smask_gs);
        g.pair(Name(b"Sixty"), sixty);
        g.finish();
        r.patterns().pair(Name(b"Ax"), axial_pat);
        r.shadings().pair(Name(b"Rad"), radial);
        r.x_objects().pair(Name(b"Grp"), group_form);
    });
    d.save(&dir.join("transparency.pdf"))
}

fn gen_patterns(dir: &Path) -> Result<()> {
    let mut d = Doc::new();
    // Coloured tiling pattern: a checker cell with a circle.
    let tile = d.alloc();
    {
        let mut c = Content::new();
        c.set_fill_rgb(0.95, 0.85, 0.3);
        c.rect(0.0, 0.0, 20.0, 20.0);
        c.fill_nonzero();
        c.set_fill_rgb(0.2, 0.3, 0.8);
        circle(&mut c, 10.0, 10.0, 6.0);
        c.fill_nonzero();
        let bytes = c.finish().into_vec();
        let mut p = d.pdf.tiling_pattern(tile, &bytes);
        p.tiling_type(TilingType::ConstantSpacing)
            .paint_type(PaintType::Colored)
            .bbox(Rect::new(0.0, 0.0, 20.0, 20.0))
            .x_step(24.0)
            .y_step(24.0)
            .matrix([1.0, 0.3, 0.0, 1.0, 0.0, 0.0]);
        p.resources();
    }
    // Uncoloured hatch pattern.
    let hatch = d.alloc();
    {
        let mut c = Content::new();
        c.set_line_width(1.5);
        c.move_to(0.0, 0.0);
        c.line_to(8.0, 8.0);
        c.stroke();
        let bytes = c.finish().into_vec();
        let mut p = d.pdf.tiling_pattern(hatch, &bytes);
        p.tiling_type(TilingType::ConstantSpacing)
            .paint_type(PaintType::Uncolored)
            .bbox(Rect::new(0.0, 0.0, 8.0, 8.0))
            .x_step(8.0)
            .y_step(8.0);
        p.resources();
    }
    // Function-based shading (type 1) from a sampled function: CPU fallback.
    let sampled = d.alloc();
    let fsh = d.alloc();
    {
        let mut samples = Vec::with_capacity(16 * 16 * 3);
        for y in 0..16u32 {
            for x in 0..16u32 {
                samples.extend_from_slice(&[(x * 17) as u8, (y * 17) as u8, ((x ^ y) * 17) as u8]);
            }
        }
        let mut f = d.pdf.sampled_function(sampled, &samples);
        f.domain([0.0, 1.0, 0.0, 1.0]);
        f.range([0.0, 1.0, 0.0, 1.0, 0.0, 1.0]);
        f.size([16, 16]);
        f.bits_per_sample(8);
        f.finish();
        let mut s = d.pdf.function_shading(fsh);
        s.shading_type(FunctionShadingType::Function);
        s.color_space().device_rgb();
        s.domain([0.0, 1.0, 0.0, 1.0]);
        s.matrix([250.0, 0.0, 0.0, 200.0, 320.0, 60.0]);
        s.function(sampled);
    }
    // Free-form triangle mesh (type 4).
    let mesh = d.alloc();
    {
        let verts: [(u16, u16, [u8; 3]); 6] = [
            (0, 0, [255, 0, 0]),
            (65535, 0, [0, 255, 0]),
            (0, 65535, [0, 0, 255]),
            (65535, 0, [0, 255, 0]),
            (65535, 65535, [255, 255, 0]),
            (0, 65535, [0, 0, 255]),
        ];
        let mut data = Vec::new();
        for (x, y, c) in verts {
            data.push(0u8);
            data.extend_from_slice(&x.to_be_bytes());
            data.extend_from_slice(&y.to_be_bytes());
            data.extend_from_slice(&c);
        }
        let mut s = d.pdf.stream_shading(mesh, &data);
        s.pair(Name(b"ShadingType"), 4);
        s.color_space().device_rgb();
        s.bits_per_coordinate(16).bits_per_component(8).bits_per_flag(8);
        s.decode([320.0, 570.0, 300.0, 500.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0]);
    }

    let mut c = Content::new();
    c.set_fill_color_space(ColorSpaceOperand::Pattern);
    c.set_fill_pattern(None, Name(b"Tile"));
    c.rect(30.0, 300.0, 260.0, 260.0);
    c.fill_nonzero();
    circle(&mut c, 160.0, 160.0, 120.0);
    c.fill_nonzero();
    c.set_fill_color_space(ColorSpaceOperand::Named(Name(b"PCS")));
    c.set_fill_pattern([0.8, 0.1, 0.1], Name(b"Hatch"));
    c.rect(320.0, 600.0, 250.0, 150.0);
    c.fill_nonzero();
    c.save_state();
    c.rect(320.0, 60.0, 250.0, 200.0);
    c.clip_nonzero();
    c.end_path();
    c.shading(Name(b"Fn"));
    c.restore_state();
    c.shading(Name(b"Mesh"));
    let cref = d.content(c);
    d.page(Rect::new(0.0, 0.0, 600.0, 800.0), None, 0, cref, |r| {
        let mut p = r.patterns();
        p.pair(Name(b"Tile"), tile);
        p.pair(Name(b"Hatch"), hatch);
        p.finish();
        let mut s = r.shadings();
        s.pair(Name(b"Fn"), fsh);
        s.pair(Name(b"Mesh"), mesh);
        s.finish();
        r.color_spaces().insert(Name(b"PCS")).array().item(Name(b"Pattern")).item(Name(b"DeviceRGB"));
    });
    // Page 2: a large area of fine patterns (too many cell copies to replay
    // as vectors at low zoom: exercises the CPU raster fallback).
    let fine = d.alloc();
    {
        let mut c = Content::new();
        c.set_fill_rgb(0.1, 0.5, 0.2);
        circle(&mut c, 2.0, 2.0, 1.2);
        c.fill_nonzero();
        c.set_stroke_rgb(0.6, 0.1, 0.5);
        c.set_line_width(0.4);
        c.move_to(0.0, 4.0);
        c.line_to(4.0, 0.0);
        c.stroke();
        let bytes = c.finish().into_vec();
        let mut p = d.pdf.tiling_pattern(fine, &bytes);
        p.tiling_type(TilingType::ConstantSpacing)
            .paint_type(PaintType::Colored)
            .bbox(Rect::new(0.0, 0.0, 4.0, 4.0))
            .x_step(4.0)
            .y_step(4.0);
        p.resources();
    }
    let mut c = Content::new();
    c.set_fill_color_space(ColorSpaceOperand::Pattern);
    c.set_fill_pattern(None, Name(b"Fine"));
    c.rect(100.0, 100.0, 1800.0, 1800.0);
    c.fill_nonzero();
    c.set_fill_color_space(ColorSpaceOperand::Named(Name(b"PCS")));
    c.set_fill_pattern([0.1, 0.2, 0.9], Name(b"Hatch"));
    circle(&mut c, 1000.0, 1000.0, 500.0);
    c.fill_nonzero();
    let cref = d.content(c);
    d.page(Rect::new(0.0, 0.0, 2000.0, 2000.0), None, 0, cref, |r| {
        let mut p = r.patterns();
        p.pair(Name(b"Fine"), fine);
        p.pair(Name(b"Hatch"), hatch);
        p.finish();
        r.color_spaces().insert(Name(b"PCS")).array().item(Name(b"Pattern")).item(Name(b"DeviceRGB"));
    });
    d.save(&dir.join("patterns.pdf"))
}

fn gen_long(dir: &Path, font: &FontInfo) -> Result<()> {
    let mut d = Doc::new();
    let f = d.font(font);
    let mut rng = Rng::new(7);
    for p in 0..2000 {
        let mut c = Content::new();
        text_line(&mut c, 24.0, 56.0, 770.0, &format!("Page {}", p + 1));
        for l in 0..6 {
            text_line(&mut c, 11.0, 56.0, 730.0 - l as f32 * 16.0, &sentence(&mut rng, 70));
        }
        let cref = d.content(c);
        d.page(Rect::new(0.0, 0.0, 595.0, 842.0), None, 0, cref, |r| {
            r.fonts().pair(Name(b"F1"), f);
        });
    }
    d.save(&dir.join("long.pdf"))
}

fn gen_rotated(dir: &Path, font: &FontInfo) -> Result<()> {
    let mut d = Doc::new();
    let f = d.font(font);
    for rot in [0, 90, 180, 270] {
        let mut c = Content::new();
        // Red marks outside the crop box: must never be visible.
        c.set_fill_rgb(1.0, 0.0, 0.0);
        c.rect(0.0, 0.0, 600.0, 40.0);
        c.fill_nonzero();
        c.rect(0.0, 0.0, 40.0, 400.0);
        c.fill_nonzero();
        // Frame just inside the crop box (50 50 550 350).
        c.set_stroke_rgb(0.0, 0.0, 0.0);
        c.set_line_width(4.0);
        c.rect(54.0, 54.0, 492.0, 292.0);
        c.stroke();
        // Arrow pointing up (+y in PDF space).
        c.set_fill_rgb(0.1, 0.5, 0.9);
        c.move_to(300.0, 320.0);
        c.line_to(260.0, 260.0);
        c.line_to(285.0, 260.0);
        c.line_to(285.0, 100.0);
        c.line_to(315.0, 100.0);
        c.line_to(315.0, 260.0);
        c.line_to(340.0, 260.0);
        c.close_path();
        c.fill_nonzero();
        // Green square marks the lower-left corner of the crop box.
        c.set_fill_rgb(0.0, 0.7, 0.0);
        c.rect(60.0, 60.0, 30.0, 30.0);
        c.fill_nonzero();
        c.set_fill_gray(0.0);
        text_line(&mut c, 20.0, 70.0, 310.0, &format!("Rotate {rot}"));
        let cref = d.content(c);
        d.page(Rect::new(0.0, 0.0, 600.0, 400.0), Some(Rect::new(50.0, 50.0, 550.0, 350.0)), rot, cref, |r| {
            r.fonts().pair(Name(b"F1"), f);
        });
    }
    d.save(&dir.join("rotated.pdf"))
}
