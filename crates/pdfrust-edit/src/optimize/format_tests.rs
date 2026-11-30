//! Tests of the encoders in `optimize`: lossy JPEG recompression, CCITT
//! Group 4 for one-bit images, TrueType subsetting. Every output is read
//! back with hayro-syntax (an independent decoder) and drawn by hayro and
//! pdfrust-scene.

use std::path::PathBuf;

use hayro_syntax::object::stream::ImageDecodeParams;
use hayro_syntax::object::{Dict as HDict, Name, Stream};
use hayro_syntax::Pdf;
use pdfrust_scene::testpdf::{Builder, V};

use crate::{optimize, Doc, ImageOptions, OptimizeOptions, Options, Output, Progress};

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pdfrust-optfmt-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

fn noise(n: usize, seed: u32) -> Vec<u8> {
    let mut s = seed;
    (0..n)
        .map(|_| {
            s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (s >> 16) as u8
        })
        .collect()
}

/// A photograph-like RGB image: smooth colours with fine noise (Flate
/// compresses it badly, JPEG well).
fn photo(w: usize, h: usize) -> Vec<u8> {
    let n = noise(w * h * 3, 99);
    let mut p = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 3;
            let base = [(x * 255 / w) as i32, (y * 255 / h) as i32, ((x + y) * 127 / (w + h)) as i32 + 64];
            for c in 0..3 {
                p.push((base[c] + (i32::from(n[i + c]) - 128) / 16).clamp(0, 255) as u8);
            }
        }
    }
    p
}

fn image_dict(w: usize, h: usize, cs: &str, bpc: i64, extra: &[(&str, V)]) -> Vec<(String, V)> {
    let mut d = vec![
        ("Type".to_string(), V::name("XObject")),
        ("Subtype".to_string(), V::name("Image")),
        ("Width".to_string(), V::Int(w as i64)),
        ("Height".to_string(), V::Int(h as i64)),
        ("ColorSpace".to_string(), V::name(cs)),
        ("BitsPerComponent".to_string(), V::Int(bpc)),
    ];
    d.extend(extra.iter().map(|(k, v)| (k.to_string(), v.clone())));
    d
}

fn stream_with(b: &mut Builder, id: u32, dict: Vec<(String, V)>, data: &[u8]) {
    let entries: Vec<(&str, V)> = dict.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    b.stream(id, &entries, data);
}

fn deflate(d: &[u8]) -> Vec<u8> {
    super::model::deflate_level(d, 6)
}

/// The decoded samples of image `name` of page 0.
fn samples(pdf: &Pdf, name: &[u8]) -> (Vec<u8>, String) {
    let r = pdf.pages()[0].raw().get::<HDict<'_>>(b"Resources").unwrap();
    let s = r.get::<HDict<'_>>(b"XObject").unwrap().get::<Stream<'_>>(name).unwrap();
    let w = s.dict().get::<u32>(b"Width").unwrap();
    let h = s.dict().get::<u32>(b"Height").unwrap();
    let filter = s.dict().get::<Name<'_>>(b"Filter").map(|n| String::from_utf8_lossy(&n).into_owned()).unwrap_or_default();
    let p = ImageDecodeParams { width: w, height: h, is_indexed: filter == "CCITTFaxDecode", ..Default::default() };
    (s.decoded_image(&p).unwrap().data.into_owned(), filter)
}

#[test]
fn images_become_jpeg_and_ccitt_where_smaller() {
    let (w, h) = (192usize, 128usize);
    let pic = photo(w, h);
    let alpha: Vec<u8> = (0..w * h).map(|i| if (i % w) < w / 2 { 255 } else { 90 }).collect();
    // A scanned page of "text" in one bit (1 white, 0 black): glyphs of
    // random bars with ragged edges.
    let (mw, mh) = (480usize, 160usize);
    let stride = mw.div_ceil(8);
    let mut mono = vec![0xFFu8; stride * mh];
    let rnd = noise(mw * mh, 7);
    for line in 0..mh / 20 {
        let mut x = 4;
        let mut k = line * 977;
        while x + 12 < mw {
            let gw = 4 + rnd[k % rnd.len()] as usize % 6;
            let bars = rnd[(k + 1) % rnd.len()];
            for gx in 0..gw {
                if bars & (1 << (gx % 8)) == 0 {
                    continue;
                }
                let top = line * 20 + 4 + rnd[(k + gx + 2) % rnd.len()] as usize % 3;
                let bottom = line * 20 + 15 - rnd[(k + gx + 5) % rnd.len()] as usize % 3;
                for y in top..bottom {
                    // Ragged edges, as scanned: a pixel more or less on
                    // either side of a bar, row by row.
                    let j = rnd[(y * mw + x + gx) % rnd.len()];
                    let (a, b) = (x + gx - usize::from(j & 1), x + gx + 1 + usize::from(j & 2 != 0));
                    for px in a..b {
                        mono[y * stride + px / 8] &= !(0x80 >> (px % 8));
                    }
                }
            }
            x += gw + 2 + rnd[(k + 3) % rnd.len()] as usize % 5;
            k += 11;
        }
    }
    let q95 = crate::encode_jpeg(&pic, w as u32, h as u32, crate::JpegColor::Rgb, &crate::JpegOptions { quality: 95, ..Default::default() }).unwrap();
    let q40 = crate::encode_jpeg(&pic, w as u32, h as u32, crate::JpegColor::Rgb, &crate::JpegOptions { quality: 40, ..Default::default() }).unwrap();

    let mut b = Builder::new();
    b.add(1, V::dict(&[("Type", V::name("Catalog")), ("Pages", V::Ref(2))]));
    b.add(2, V::dict(&[("Type", V::name("Pages")), ("Kids", V::Arr(vec![V::Ref(3)])), ("Count", V::Int(1))]));
    let xo = V::dict(&[("Photo", V::Ref(10)), ("Mono", V::Ref(12)), ("J95", V::Ref(13)), ("J40", V::Ref(14))]);
    b.add(
        3,
        V::dict(&[
            ("Type", V::name("Page")),
            ("Parent", V::Ref(2)),
            ("MediaBox", V::rect([0.0, 0.0, 600.0, 800.0])),
            ("Contents", V::Ref(4)),
            ("Resources", V::dict(&[("XObject", xo)])),
        ]),
    );
    // Placed at 72 ppi: nothing is resampled.
    b.stream(4, &[], b"q 192 0 0 128 10 10 cm /Photo Do Q q 480 0 0 160 10 200 cm /Mono Do Q q 192 0 0 128 210 10 cm /J95 Do Q q 192 0 0 128 410 10 cm /J40 Do Q");
    stream_with(&mut b, 10, image_dict(w, h, "DeviceRGB", 8, &[("Filter", V::name("FlateDecode")), ("SMask", V::Ref(11))]), &deflate(&pic));
    stream_with(&mut b, 11, image_dict(w, h, "DeviceGray", 8, &[("Filter", V::name("FlateDecode"))]), &deflate(&alpha));
    stream_with(&mut b, 12, image_dict(mw, mh, "DeviceGray", 1, &[("Filter", V::name("FlateDecode"))]), &deflate(&mono));
    stream_with(&mut b, 13, image_dict(w, h, "DeviceRGB", 8, &[("Filter", V::name("DCTDecode"))]), &q95);
    stream_with(&mut b, 14, image_dict(w, h, "DeviceRGB", 8, &[("Filter", V::name("DCTDecode"))]), &q40);
    let src = tmp("images.pdf");
    std::fs::write(&src, b.finish(1)).unwrap();

    let mut settings = OptimizeOptions::lossless();
    settings.images = ImageOptions { recompress: true, jpeg_quality: Some(75), mono_ccitt: true, ..ImageOptions::default() };
    let out = tmp("images-opt.pdf");
    let (_, report) = optimize(Doc::open(&src).unwrap(), &out, &Options::default(), &settings, &Output::default(), &Progress::new()).unwrap();
    let by_how = |how: &str| report.image_changes.iter().filter(|c| c.how == how).count();
    assert!(by_how("JPEG q75") >= 2, "the photo and the quality 95 JPEG: {:?}", report.image_changes);
    assert_eq!(by_how("CCITT G4"), 1, "{:?}", report.image_changes);
    assert!(report.image_changes.iter().all(|c| c.new.2 < c.old.2 && c.how != "JPEG q95"), "{:?}", report.image_changes);
    assert!(!report.image_changes.iter().any(|c| c.how.starts_with("JPEG q") && c.how != "JPEG q75" && c.how != "JPEG q40"), "never better than the source");

    let pdf = Pdf::new(std::fs::read(&out).unwrap()).unwrap();
    let (p, f) = samples(&pdf, b"Photo");
    assert_eq!(f, "DCTDecode");
    let psnr = crate::jpeg_enc::check::psnr(&pic, &p);
    assert!(psnr > 30.0, "{psnr:.1} dB");
    // The soft mask stays lossless and exact.
    let r = pdf.pages()[0].raw().get::<HDict<'_>>(b"Resources").unwrap();
    let photo = r.get::<HDict<'_>>(b"XObject").unwrap().get::<Stream<'_>>(b"Photo").unwrap();
    let sm = photo.dict().get::<Stream<'_>>(b"SMask").unwrap();
    assert_ne!(sm.dict().get::<Name<'_>>(b"Filter").as_deref(), Some(&b"DCTDecode"[..]));
    assert_eq!(sm.decoded().unwrap().as_ref(), &alpha[..]);
    // The one-bit image: CCITT, the same samples.
    let (m, f) = samples(&pdf, b"Mono");
    assert_eq!(f, "CCITTFaxDecode");
    assert_eq!(m, mono, "the one-bit image keeps every pixel");
    // Both drawn: hayro and pdfrust-scene.
    crate::render_page(&pdf, 0, 36.0).unwrap();
    pdfrust_scene::Document::open(&out).unwrap().load_page_list(0).unwrap();
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&out);
}

// ------------------------------------------------------------------ fonts

/// A TrueType font of `n` box glyphs (glyph i is i * 40 units wide) and,
/// as glyph `n`, a composite of glyph 2 moved right.
pub(crate) fn test_font(n: u16) -> Vec<u8> {
    let be16 = |v: &mut Vec<u8>, x: u16| v.extend_from_slice(&x.to_be_bytes());
    let be32 = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_be_bytes());
    let count = n + 1;
    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    for g in 0..count {
        be32(&mut loca, glyf.len() as u32);
        let mut d = Vec::new();
        if g < n {
            let wd = 40 + 40 * g as i16;
            be16(&mut d, 1);
            for v in [0i16, 0, wd, 700] {
                be16(&mut d, v as u16);
            }
            be16(&mut d, 3); // end point of the contour
            be16(&mut d, 0); // no instructions
            d.extend_from_slice(&[1, 1, 1, 1]); // on curve, long coordinates
            for dx in [0i16, wd, 0, -wd] {
                be16(&mut d, dx as u16);
            }
            for dy in [0i16, 0, 700, 0] {
                be16(&mut d, dy as u16);
            }
        } else {
            be16(&mut d, (-1i16) as u16);
            for v in [100i16, 0, 220, 700] {
                be16(&mut d, v as u16);
            }
            be16(&mut d, 0x0003); // words, x/y values
            be16(&mut d, 2);
            be16(&mut d, 100);
            be16(&mut d, 0);
        }
        glyf.extend_from_slice(&d);
        while glyf.len() % 4 != 0 {
            glyf.push(0);
        }
    }
    be32(&mut loca, glyf.len() as u32);
    let mut head = Vec::new();
    be32(&mut head, 0x0001_0000);
    be32(&mut head, 0x0001_0000);
    be32(&mut head, 0);
    be32(&mut head, 0x5F0F_3CF5);
    be16(&mut head, 0);
    be16(&mut head, 1000);
    head.extend_from_slice(&[0; 16]);
    for v in [0i16, 0, 1000, 700] {
        be16(&mut head, v as u16);
    }
    be16(&mut head, 0);
    be16(&mut head, 8);
    be16(&mut head, 2);
    be16(&mut head, 1); // long loca
    be16(&mut head, 0);
    let mut hhea = Vec::new();
    be32(&mut hhea, 0x0001_0000);
    for v in [800i16, -200, 0] {
        be16(&mut hhea, v as u16);
    }
    be16(&mut hhea, 1000);
    for v in [0i16, 0, 1000, 1, 0, 0, 0, 0, 0, 0, 0] {
        be16(&mut hhea, v as u16);
    }
    be16(&mut hhea, count);
    let mut maxp = Vec::new();
    be32(&mut maxp, 0x0001_0000);
    be16(&mut maxp, count);
    for v in [8u16, 1, 8, 1, 2, 0, 0, 0, 0, 0, 0, 1, 1] {
        be16(&mut maxp, v);
    }
    let mut hmtx = Vec::new();
    for _ in 0..count {
        be16(&mut hmtx, 600);
        be16(&mut hmtx, 0);
    }
    let mut cmap = Vec::new();
    for v in [0u16, 1, 3, 1] {
        be16(&mut cmap, v);
    }
    be32(&mut cmap, 12);
    for v in [4u16, 24, 0, 2, 2, 0, 0, 0xFFFF, 0, 0xFFFF, 1, 0] {
        be16(&mut cmap, v);
    }
    let mut post = Vec::new();
    be32(&mut post, 0x0003_0000);
    post.extend_from_slice(&[0; 28]);
    let tables: Vec<(&[u8; 4], Vec<u8>)> = vec![(b"cmap", cmap), (b"glyf", glyf), (b"head", head), (b"hhea", hhea), (b"hmtx", hmtx), (b"loca", loca), (b"maxp", maxp), (b"post", post)];
    let mut out = Vec::new();
    be32(&mut out, 0x0001_0000);
    be16(&mut out, tables.len() as u16);
    for v in [128u16, 3, 0] {
        be16(&mut out, v);
    }
    let mut off = 12 + 16 * tables.len();
    let mut body = Vec::new();
    for (tag, data) in &tables {
        out.extend_from_slice(*tag);
        be32(&mut out, 0);
        be32(&mut out, off as u32);
        be32(&mut out, data.len() as u32);
        body.extend_from_slice(data);
        while body.len() % 4 != 0 {
            body.push(0);
        }
        off = 12 + 16 * tables.len() + body.len();
    }
    out.extend_from_slice(&body);
    out
}

const TO_UNICODE: &[u8] = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def /CMapName /Adobe-Identity-UCS def /CMapType 2 def 1 begincodespacerange <0000> <FFFF> endcodespacerange 3 beginbfchar <0001> <0041> <0003> <0042> <0007> <0043> endbfchar endcmap CMapName currentdict /CMap defineresource pop end end";

/// A page showing glyphs 1, 3 and the composite 7 of an embedded
/// Identity-H font; `form`: the font is also the default font of an
/// interactive form; `gs`: it is also named by a graphics state.
fn font_doc(form: bool, gs: bool) -> Vec<u8> {
    let mut b = Builder::new();
    let mut cat = vec![("Type", V::name("Catalog")), ("Pages", V::Ref(2))];
    if form {
        cat.push(("AcroForm", V::dict(&[("Fields", V::Arr(vec![V::Ref(20)])), ("DR", V::dict(&[("Font", V::dict(&[("F0", V::Ref(5))]))])), ("DA", V::str("/F0 12 Tf 0 g"))])));
        b.add(
            20,
            V::dict(&[
                ("Type", V::name("Annot")),
                ("Subtype", V::name("Widget")),
                ("FT", V::name("Tx")),
                ("T", V::str("ime")),
                ("Rect", V::rect([20.0, 10.0, 200.0, 30.0])),
                ("P", V::Ref(3)),
                ("DA", V::str("/F0 12 Tf 0 g")),
            ]),
        );
    }
    b.add(1, V::dict(&cat));
    b.add(2, V::dict(&[("Type", V::name("Pages")), ("Kids", V::Arr(vec![V::Ref(3)])), ("Count", V::Int(1))]));
    b.add(
        3,
        V::dict(&[
            ("Type", V::name("Page")),
            ("Parent", V::Ref(2)),
            ("MediaBox", V::rect([0.0, 0.0, 400.0, 200.0])),
            ("Contents", V::Ref(4)),
            ("Annots", V::Arr(if form { vec![V::Ref(20)] } else { vec![] })),
            (
                "Resources",
                if gs {
                    V::dict(&[("Font", V::dict(&[("F0", V::Ref(5))])), ("ExtGState", V::dict(&[("G", V::dict(&[("Font", V::Arr(vec![V::Ref(5), V::Int(12)]))]))]))])
                } else {
                    V::dict(&[("Font", V::dict(&[("F0", V::Ref(5))]))])
                },
            ),
        ]),
    );
    b.stream(4, &[], b"BT /F0 60 Tf 20 100 Td <000100030007> Tj 0 -60 Td [<0003> -200 <0001>] TJ ET");
    b.add(
        5,
        V::dict(&[
            ("Type", V::name("Font")),
            ("Subtype", V::name("Type0")),
            ("BaseFont", V::name("TestSans")),
            ("Encoding", V::name("Identity-H")),
            ("DescendantFonts", V::Arr(vec![V::Ref(6)])),
            ("ToUnicode", V::Ref(9)),
        ]),
    );
    b.add(
        6,
        V::dict(&[
            ("Type", V::name("Font")),
            ("Subtype", V::name("CIDFontType2")),
            ("BaseFont", V::name("TestSans")),
            ("CIDSystemInfo", V::dict(&[("Registry", V::str("Adobe")), ("Ordering", V::str("Identity")), ("Supplement", V::Int(0))])),
            ("FontDescriptor", V::Ref(7)),
            ("CIDToGIDMap", V::name("Identity")),
            ("DW", V::Int(600)),
        ]),
    );
    b.add(
        7,
        V::dict(&[
            ("Type", V::name("FontDescriptor")),
            ("FontName", V::name("TestSans")),
            ("Flags", V::Int(4)),
            ("FontBBox", V::Arr(vec![V::Int(0), V::Int(-200), V::Int(1000), V::Int(800)])),
            ("ItalicAngle", V::Int(0)),
            ("Ascent", V::Int(800)),
            ("Descent", V::Int(-200)),
            ("CapHeight", V::Int(700)),
            ("StemV", V::Int(80)),
            ("FontFile2", V::Ref(8)),
        ]),
    );
    let font = test_font(7);
    b.stream(8, &[("Length1", V::Int(font.len() as i64))], &font);
    b.stream(9, &[], TO_UNICODE);
    b.finish(1)
}

#[test]
fn the_truetype_subset_keeps_ids_and_composite_parts() {
    let font = test_font(7);
    let keep = [1u16, 3, 7].into_iter().collect();
    let (sub, kept, total) = super::subset::subset_truetype(&font, &keep).unwrap();
    assert_eq!((kept, total), (5, 8), "0, 1, 3, 7 and the part 2 of 7");
    assert!(sub.len() < font.len());
    // The checksum adjustment makes the whole file sum to 0xB1B0AFBA.
    let sum = sub.chunks(4).fold(0u32, |a, c| {
        let mut w = [0u8; 4];
        w[..c.len()].copy_from_slice(c);
        a.wrapping_add(u32::from_be_bytes(w))
    });
    assert_eq!(sum, 0xB1B0_AFBA);
    // A collection or a CFF font is not handled.
    assert!(super::subset::subset_truetype(b"OTTO\0\0\0\0\0\0\0\0", &keep).is_none());
}

#[test]
fn fonts_are_subset_and_draw_the_same() {
    let src = tmp("font.pdf");
    std::fs::write(&src, font_doc(false, false)).unwrap();
    let mut settings = OptimizeOptions::lossless();
    settings.subset_fonts = true;
    let out = tmp("font-opt.pdf");
    let (_, report) = optimize(Doc::open(&src).unwrap(), &out, &Options::default(), &settings, &Output::default(), &Progress::new()).unwrap();
    assert_eq!(report.fonts_subset.len(), 1, "{:?}", report.fonts_not_subset);
    let f = &report.fonts_subset[0];
    assert!(f.name.len() == 6 + 1 + 8 && f.name.ends_with("+TestSans"), "{}", f.name);
    assert_eq!((f.glyphs_kept, f.glyphs_total), (5, 8));
    assert!(f.new_bytes < f.old_bytes);
    // Drawn the same by hayro (pixels) and by pdfrust-scene (text).
    let a = Pdf::new(std::fs::read(&src).unwrap()).unwrap();
    let b = Pdf::new(std::fs::read(&out).unwrap()).unwrap();
    for dpi in [72.0, 150.0] {
        let (pa, pb) = (crate::render_page(&a, 0, dpi).unwrap(), crate::render_page(&b, 0, dpi).unwrap());
        assert_eq!(pa, pb, "page drawn the same at {dpi} dpi");
        assert!(pa.2.iter().any(|&v| v < 128), "the glyphs are drawn");
    }
    let (sa, sb) = (pdfrust_scene::Document::open(&src).unwrap(), pdfrust_scene::Document::open(&out).unwrap());
    let (ta, tb) = (sa.page_text(0).unwrap(), sb.page_text(0).unwrap());
    assert_eq!(ta.text(), tb.text());
    assert!(ta.text().contains("ABC"), "{}", ta.text());
    assert_eq!(sa.load_page_list(0).unwrap().stats().glyphs, sb.load_page_list(0).unwrap().stats().glyphs);
    // The names carry the tag.
    let fonts = b.pages()[0].raw().get::<HDict<'_>>(b"Resources").unwrap().get::<HDict<'_>>(b"Font").unwrap();
    let t0 = fonts.get::<HDict<'_>>(b"F0").unwrap();
    assert_eq!(t0.get::<Name<'_>>(b"BaseFont").as_deref(), Some(f.name.as_bytes()));
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&out);
}

#[test]
fn form_fonts_are_left_whole() {
    let src = tmp("font-form.pdf");
    std::fs::write(&src, font_doc(true, false)).unwrap();
    let mut settings = OptimizeOptions::lossless();
    settings.subset_fonts = true;
    let out = tmp("font-form-opt.pdf");
    let (_, report) = optimize(Doc::open(&src).unwrap(), &out, &Options::default(), &settings, &Output::default(), &Progress::new()).unwrap();
    assert!(report.fonts_subset.is_empty());
    assert!(report.fonts_not_subset.iter().any(|w| w.contains("interactive form")), "{:?}", report.fonts_not_subset);
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&out);
}

#[test]
fn a_font_used_where_its_use_is_not_known_is_left_whole() {
    // The font is also named by an ExtGState's /Font entry.
    let src = tmp("font-gs.pdf");
    std::fs::write(&src, font_doc(false, true)).unwrap();
    let mut settings = OptimizeOptions::lossless();
    settings.subset_fonts = true;
    settings.remove_unused_resources = false;
    let out = tmp("font-gs-opt.pdf");
    let (_, report) = optimize(Doc::open(&src).unwrap(), &out, &Options::default(), &settings, &Output::default(), &Progress::new()).unwrap();
    assert!(report.fonts_subset.is_empty(), "{:?}", report.fonts_subset);
    assert!(!report.fonts_not_subset.is_empty());
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&out);
}
