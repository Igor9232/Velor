//! Images of edited content: new image XObjects from PNG or JPEG files
//! (`create.rs` makes them; here they become objects of the model), and
//! images written out as files.

use std::borrow::Cow;

use super::fonts::Fonts;
use super::interp::{self, Seq};
use super::{ExtractedImage, Kind, ObjectId, Refusal};
use crate::redact::model::{inflate, Dict, Item, Model, Obj, StreamObj};
use crate::writer::extras::{Body, Extras, Obj as XObj};

/// A new image XObject of `data` (PNG with its alpha as soft mask, or
/// JPEG as it is): its object and pixel size.
pub(crate) fn new_image(m: &mut Model<'_>, data: &[u8]) -> Result<(u32, u32, u32), Refusal> {
    let mut ex = Extras::default();
    let (k, info) = crate::create::image_xobject(&mut ex, data).map_err(Refusal::BadImage)?;
    let bodies = ex.take_objects();
    let ids: Vec<u32> = bodies.iter().map(|_| m.alloc()).collect();
    fn conv(o: &XObj, ids: &[u32]) -> Obj {
        match o {
            XObj::Null | XObj::PageAttr { .. } => Obj::Null,
            XObj::Int(i) => Obj::Int(*i),
            XObj::Real(r) => Obj::Real(*r),
            XObj::Name(n) => Obj::Name(n.clone()),
            XObj::Str(s) => Obj::Str(s.clone()),
            XObj::Array(a) => Obj::Arr(a.iter().map(|x| conv(x, ids)).collect()),
            XObj::Dict(d) => Obj::Dict(Dict(d.iter().map(|(k, v)| (k.clone(), conv(v, ids))).collect())),
            XObj::Ref(k) => ids.get(*k).map_or(Obj::Null, |&id| Obj::Ref(id)),
        }
    }
    for (i, b) in bodies.into_iter().enumerate() {
        let item = match b {
            Body::Obj(o) => Item::Obj(conv(&o, &ids)),
            Body::Stream(d, data) => Item::Stream(StreamObj {
                dict: Dict(d.iter().map(|(k, v)| (k.clone(), conv(v, &ids))).collect()),
                data: Cow::Owned(data),
                src: None,
            }),
            Body::Written => Item::Obj(Obj::Null),
        };
        m.items[ids[i] as usize] = item;
    }
    Ok((ids[k], info.width, info.height))
}

/// [`super::extract_image`].
pub(crate) fn extract(m: &Model<'_>, page: usize, id: &ObjectId) -> Result<ExtractedImage, Refusal> {
    let mut fonts = Fonts::new();
    let mut seq = Seq::default();
    let (streams, idx) = interp::resolve(m, &mut fonts, &mut seq, page, id)?;
    let s = streams.last().expect("stream");
    let it = &s.items[idx];
    match it.kind {
        Kind::Image => {
            let (_, xid) = it.xobj.clone().ok_or(Refusal::NotFound)?;
            image_file(m, xid)
        }
        Kind::InlineImage => inline_file(m, &s.res, &s.ops[it.first]),
        _ => Err(Refusal::WrongKind),
    }
}

/// How samples become PNG pixels.
enum Colors {
    Gray,
    Rgb,
    Cmyk,
    /// RGB palette.
    Palette(Vec<u8>),
}

fn filters(m: &Model<'_>, o: Option<&Obj>) -> Vec<Vec<u8>> {
    match o.map(|o| m.resolve(o)) {
        Some(Obj::Name(n)) => vec![n.clone()],
        Some(Obj::Arr(a)) => a.iter().filter_map(Obj::as_name).map(<[u8]>::to_vec).collect(),
        _ => Vec::new(),
    }
}

fn colors(m: &Model<'_>, cs: &Obj, depth: u32) -> Option<Colors> {
    if depth > 4 {
        return None;
    }
    match m.resolve(cs) {
        Obj::Name(n) => match n.as_slice() {
            b"DeviceGray" | b"G" | b"CalGray" => Some(Colors::Gray),
            b"DeviceRGB" | b"RGB" | b"CalRGB" => Some(Colors::Rgb),
            b"DeviceCMYK" | b"CMYK" => Some(Colors::Cmyk),
            _ => None,
        },
        Obj::Arr(a) => {
            let kind = a.first().and_then(Obj::as_name)?;
            match kind {
                b"ICCBased" => {
                    let n = m.resolve_dict(a.get(1)?)?.get(b"N").and_then(Obj::as_f64)? as i64;
                    match n {
                        1 => Some(Colors::Gray),
                        3 => Some(Colors::Rgb),
                        4 => Some(Colors::Cmyk),
                        _ => None,
                    }
                }
                b"CalGray" => Some(Colors::Gray),
                b"CalRGB" => Some(Colors::Rgb),
                b"Indexed" | b"I" => {
                    let base = colors(m, a.get(1)?, depth + 1)?;
                    let lookup: Vec<u8> = match a.get(3)? {
                        Obj::Str(s) => s.clone(),
                        Obj::Ref(r) => match m.get(*r) {
                            Some(Obj::Str(s)) => s.clone(),
                            _ => m.decoded(*r)?,
                        },
                        _ => return None,
                    };
                    let rgb: Vec<u8> = match base {
                        Colors::Rgb => lookup,
                        Colors::Gray => lookup.iter().flat_map(|&g| [g, g, g]).collect(),
                        Colors::Cmyk => lookup.chunks_exact(4).flat_map(|c| cmyk(c[0], c[1], c[2], c[3])).collect(),
                        Colors::Palette(_) => return None,
                    };
                    Some(Colors::Palette(rgb))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn cmyk(c: u8, m: u8, y: u8, k: u8) -> [u8; 3] {
    let f = |v: u8| ((255 - u32::from(v)) * (255 - u32::from(k)) / 255) as u8;
    [f(c), f(m), f(y)]
}

/// The samples as a PNG (8-bit RGB, gray or palette; alpha when given).
#[allow(clippy::too_many_arguments)]
fn png(w: u32, h: u32, bpc: u8, colors: Colors, data: &[u8], invert: bool, alpha: Option<Vec<u8>>) -> Result<Vec<u8>, Refusal> {
    let (wu, hu) = (w as usize, h as usize);
    if wu == 0 || hu == 0 {
        return Err(Refusal::ImageFormat);
    }
    let row = |n: usize| (wu * n * usize::from(bpc)).div_ceil(8);
    // Everything as 8-bit samples, then RGB(A) or gray(A).
    let unpack = |n: usize| -> Result<Vec<u8>, Refusal> {
        let r = row(n);
        let need = r * hu;
        let d = data.get(..need).ok_or(Refusal::ImageFormat)?;
        if bpc == 8 {
            return Ok(d.to_vec());
        }
        if bpc == 16 {
            return Ok(d.chunks_exact(2).map(|c| c[0]).collect());
        }
        let mut out = Vec::with_capacity(wu * hu * n);
        let max = (1u32 << bpc) - 1;
        for y in 0..hu {
            let line = &d[y * r..(y + 1) * r];
            for i in 0..wu * n {
                let bit = i * usize::from(bpc);
                let byte = line[bit / 8];
                let shift = 8 - usize::from(bpc) - bit % 8;
                let v = (u32::from(byte) >> shift) & max;
                out.push(v as u8);
            }
        }
        Ok(out)
    };
    let (pixels, ct) = match colors {
        Colors::Gray => {
            let mut p = unpack(1)?;
            let max = if bpc >= 8 { 255 } else { (1u32 << bpc) - 1 };
            if bpc < 8 {
                p.iter_mut().for_each(|v| *v = (u32::from(*v) * 255 / max) as u8);
            }
            if invert {
                p.iter_mut().for_each(|v| *v = 255 - *v);
            }
            (p, png::ColorType::Grayscale)
        }
        Colors::Rgb => {
            if bpc < 8 {
                return Err(Refusal::ImageFormat);
            }
            (unpack(3)?, png::ColorType::Rgb)
        }
        Colors::Cmyk => {
            if bpc < 8 {
                return Err(Refusal::ImageFormat);
            }
            (unpack(4)?.chunks_exact(4).flat_map(|c| cmyk(c[0], c[1], c[2], c[3])).collect(), png::ColorType::Rgb)
        }
        Colors::Palette(pal) => {
            let idx = unpack(1)?;
            let n = pal.len() / 3;
            let p: Vec<u8> = idx
                .iter()
                .flat_map(|&i| {
                    let i = usize::from(i).min(n.saturating_sub(1));
                    [pal.get(i * 3).copied().unwrap_or(0), pal.get(i * 3 + 1).copied().unwrap_or(0), pal.get(i * 3 + 2).copied().unwrap_or(0)]
                })
                .collect();
            (p, png::ColorType::Rgb)
        }
    };
    let (pixels, ct) = match alpha.filter(|a| a.len() == wu * hu) {
        Some(a) => {
            let n = if ct == png::ColorType::Rgb { 3 } else { 1 };
            let mut out = Vec::with_capacity(wu * hu * (n + 1));
            for (i, px) in pixels.chunks_exact(n).enumerate() {
                out.extend_from_slice(px);
                out.push(a[i]);
            }
            (out, if n == 3 { png::ColorType::Rgba } else { png::ColorType::GrayscaleAlpha })
        }
        None => (pixels, ct),
    };
    let mut out = Vec::new();
    {
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(ct);
        e.set_depth(png::BitDepth::Eight);
        let mut wr = e.write_header().map_err(|_| Refusal::ImageFormat)?;
        wr.write_image_data(&pixels).map_err(|_| Refusal::ImageFormat)?;
    }
    Ok(out)
}

/// The decoded samples of image stream `id`.
fn samples(m: &Model<'_>, id: u32) -> Option<Vec<u8>> {
    match m.source_stream(id) {
        Some(s) => s.decoded().ok().map(Cow::into_owned),
        None => m.decoded(id),
    }
}

fn image_file(m: &Model<'_>, id: u32) -> Result<ExtractedImage, Refusal> {
    let d = m.dict(id).ok_or(Refusal::NotFound)?.clone();
    let f = filters(m, d.get(b"Filter"));
    if f.iter().any(|f| matches!(f.as_slice(), b"JPXDecode" | b"JBIG2Decode" | b"CCITTFaxDecode" | b"CCF")) {
        return Err(Refusal::ImageFormat);
    }
    if f.len() == 1 && matches!(f[0].as_slice(), b"DCTDecode" | b"DCT") {
        let s = m.stream(id).ok_or(Refusal::NotFound)?;
        return Ok(ExtractedImage { data: s.data.to_vec(), ext: "jpg" });
    }
    if f.iter().any(|f| matches!(f.as_slice(), b"DCTDecode" | b"DCT")) {
        return Err(Refusal::ImageFormat);
    }
    let n = |k: &[u8]| d.get(k).map(|o| m.resolve(o)).and_then(Obj::as_f64);
    let (w, h) = (n(b"Width").unwrap_or(0.0) as u32, n(b"Height").unwrap_or(0.0) as u32);
    let mask = matches!(d.get(b"ImageMask"), Some(Obj::Bool(true)));
    let bpc = if mask { 1 } else { n(b"BitsPerComponent").unwrap_or(8.0) as u8 };
    if !matches!(bpc, 1 | 2 | 4 | 8 | 16) {
        return Err(Refusal::ImageFormat);
    }
    let colors = if mask { Colors::Gray } else { colors(m, d.get(b"ColorSpace").ok_or(Refusal::ImageFormat)?, 0).ok_or(Refusal::ImageFormat)? };
    let data = samples(m, id).ok_or(Refusal::ImageFormat)?;
    let invert = match d.get(b"Decode").and_then(|o| m.resolve_arr(o)) {
        Some(a) => a.first().and_then(Obj::as_f64) == Some(1.0),
        None => false,
    };
    // A stencil mask's 0 is painted: black on white.
    let invert = if mask { invert } else { invert };
    let alpha = d.get(b"SMask").and_then(Obj::as_ref_id).and_then(|sid| {
        let sd = m.dict(sid)?;
        let sn = |k: &[u8]| sd.get(k).and_then(Obj::as_f64);
        if sn(b"Width")? as u32 != w || sn(b"Height")? as u32 != h || sn(b"BitsPerComponent")? as u8 != 8 {
            return None;
        }
        let a = samples(m, sid)?;
        (a.len() >= (w * h) as usize).then(|| a[..(w * h) as usize].to_vec())
    });
    Ok(ExtractedImage { data: png(w, h, bpc, colors, &data, invert, alpha)?, ext: "png" })
}

fn inline_file(m: &Model<'_>, res: &Dict, op: &crate::content::Op) -> Result<ExtractedImage, Refusal> {
    let img = op.inline.as_ref().ok_or(Refusal::NotFound)?;
    let d = &img.dict;
    let get = |a: &[u8], b: &[u8]| d.get(a).or_else(|| d.get(b));
    let f: Vec<Vec<u8>> = match get(b"F", b"Filter") {
        Some(Obj::Name(n)) => vec![n.clone()],
        Some(Obj::Arr(a)) => a.iter().filter_map(Obj::as_name).map(<[u8]>::to_vec).collect(),
        _ => Vec::new(),
    };
    let data = match f.iter().map(Vec::as_slice).collect::<Vec<_>>().as_slice() {
        [] => img.data.clone(),
        [b"Fl" | b"FlateDecode"] => inflate(&img.data).ok_or(Refusal::ImageFormat)?,
        [b"DCT" | b"DCTDecode"] => return Ok(ExtractedImage { data: img.data.clone(), ext: "jpg" }),
        _ => return Err(Refusal::ImageFormat),
    };
    let n = |a: &[u8], b: &[u8]| get(a, b).and_then(Obj::as_f64);
    let (w, h) = (n(b"W", b"Width").unwrap_or(0.0) as u32, n(b"H", b"Height").unwrap_or(0.0) as u32);
    let mask = matches!(get(b"IM", b"ImageMask"), Some(Obj::Bool(true)));
    let bpc = if mask { 1 } else { n(b"BPC", b"BitsPerComponent").unwrap_or(8.0) as u8 };
    if !matches!(bpc, 1 | 2 | 4 | 8 | 16) {
        return Err(Refusal::ImageFormat);
    }
    let colors = if mask {
        Colors::Gray
    } else {
        let cs = get(b"CS", b"ColorSpace").ok_or(Refusal::ImageFormat)?;
        let cs = match cs {
            Obj::Name(n) if !matches!(n.as_slice(), b"G" | b"RGB" | b"CMYK" | b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK" | b"I" | b"Indexed") => {
                interp::lookup(m, res, b"ColorSpace", n).ok_or(Refusal::ImageFormat)?
            }
            o => o.clone(),
        };
        colors(m, &cs, 0).ok_or(Refusal::ImageFormat)?
    };
    let invert = match get(b"D", b"Decode") {
        Some(Obj::Arr(a)) => a.first().and_then(Obj::as_f64) == Some(1.0),
        _ => false,
    };
    Ok(ExtractedImage { data: png(w, h, bpc, colors, &data, invert, None)?, ext: "png" })
}
