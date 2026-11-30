//! A page as SVG 1.1 (with the CSS `mix-blend-mode` property), from its
//! complete display list:
//!
//! - fills and strokes as `<path>` elements in their own space (the item
//!   transform as the element's `transform`), with every join, cap, miter
//!   limit and dash; zero-width strokes as one-pixel hairlines
//!   (`vector-effect: non-scaling-stroke`);
//! - clips as `<clipPath>` (non-zero or even-odd);
//! - solid colours, and native linear and radial gradients (those the
//!   interpreter made into SVG-equivalent gradients; radial ones only
//!   when the start circle lies inside the end circle, where SVG's focal
//!   form is the same) as `<linearGradient>` / `<radialGradient>` in user
//!   space with their spread method;
//! - groups as `<g>` with `opacity` and `mix-blend-mode` (CSS Compositing
//!   defines all sixteen PDF blend modes with the same formulas);
//! - text as glyph outlines (`<path>` definitions used through `<use>`),
//!   exact whatever the font; there is no `<text>` output (the display
//!   list keeps glyph outlines, not the characters and font programs);
//! - images as embedded image data (the caller encodes them: PNG, or JPEG
//!   for opaque pictures);
//! - what SVG cannot express exactly: groups with soft masks, shadings
//!   other than native gradients, tiling patterns, sweep gradients and
//!   radial gradients of another geometry, rasterized (the item or the
//!   whole group, by the CPU rasterizer, at the resolution of
//!   [`SvgOptions::raster_dpi`]) into an embedded image at its place.

use std::fmt::Write as _;
use std::sync::Arc;

use pdfrust_core::kurbo::{Affine, Cap, Join, PathEl, Point, Rect};
use pdfrust_core::peniko::{Color, Extend, Fill, GradientKind};
use pdfrust_core::SourceError;
use rustc_hash::FxHashMap;

use crate::list::{Brush, DisplayList, Entry, GlyphInstance, GradientBrush, Item, Shape};
use crate::path::PathArena;
use crate::record::ImageMap;
use crate::Document;

/// How a page is written as SVG.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SvgOptions {
    /// Resolution of the parts that are rasterized (dots per inch).
    pub raster_dpi: f32,
}

impl Default for SvgOptions {
    fn default() -> Self {
        Self { raster_dpi: 150.0 }
    }
}

/// What a page's SVG holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SvgStats {
    pub fills: usize,
    pub strokes: usize,
    /// Glyphs drawn (as outlines).
    pub glyphs: usize,
    pub images: usize,
    pub clips: usize,
    pub groups: usize,
    pub gradients: usize,
    /// Items or groups rasterized into images.
    pub rasterized: usize,
}

/// An image to embed: `width x height` straight (not premultiplied) RGBA
/// pixels; `opaque` when every alpha is 255. The encoder returns the MIME
/// type and the file data.
pub struct SvgImage<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
    pub opaque: bool,
}

/// Encodes an embedded image (see [`SvgImage`]).
pub type SvgImageEncoder<'e> = dyn FnMut(&SvgImage<'_>) -> Option<(&'static str, Vec<u8>)> + 'e;

fn num(s: &mut String, v: f64) {
    let v = if v.abs() < 5e-4 { 0.0 } else { v };
    let mut t = format!("{v:.3}");
    if t.contains('.') {
        while t.ends_with('0') {
            t.pop();
        }
        if t.ends_with('.') {
            t.pop();
        }
    }
    if t == "-0" {
        t = "0".into();
    }
    s.push_str(&t);
}

fn matrix(a: &Affine) -> String {
    let c = a.as_coeffs();
    let mut s = String::from("matrix(");
    for (i, v) in c.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        num(&mut s, *v);
    }
    s.push(')');
    s
}

fn transform_attr(a: &Affine) -> String {
    if *a == Affine::IDENTITY {
        String::new()
    } else {
        format!(" transform=\"{}\"", matrix(a))
    }
}

fn path_d(els: impl Iterator<Item = PathEl>) -> String {
    let mut s = String::new();
    let pt = |s: &mut String, p: Point| {
        num(s, p.x);
        s.push(' ');
        num(s, p.y);
    };
    for el in els {
        match el {
            PathEl::MoveTo(p) => {
                s.push('M');
                pt(&mut s, p);
            }
            PathEl::LineTo(p) => {
                s.push('L');
                pt(&mut s, p);
            }
            PathEl::QuadTo(a, b) => {
                s.push('Q');
                pt(&mut s, a);
                s.push(' ');
                pt(&mut s, b);
            }
            PathEl::CurveTo(a, b, c) => {
                s.push('C');
                pt(&mut s, a);
                s.push(' ');
                pt(&mut s, b);
                s.push(' ');
                pt(&mut s, c);
            }
            PathEl::ClosePath => s.push('Z'),
        }
    }
    s
}

fn shape_d(shape: &Shape, paths: &PathArena) -> String {
    match shape {
        Shape::Rect(r) => {
            let r = r.abs();
            let mut s = String::from("M");
            num(&mut s, r.x0);
            s.push(' ');
            num(&mut s, r.y0);
            s.push('H');
            num(&mut s, r.x1);
            s.push('V');
            num(&mut s, r.y1);
            s.push('H');
            num(&mut s, r.x0);
            s.push('Z');
            s
        }
        Shape::Path(p) => path_d(paths.get(p).iter()),
    }
}

fn color_attrs(kind: &str, c: &Color) -> String {
    let [r, g, b, a] = c.components;
    let to = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut s = format!(" {kind}=\"#{:02x}{:02x}{:02x}\"", to(r), to(g), to(b));
    if a < 1.0 {
        s.push_str(&format!(" {kind}-opacity=\""));
        num(&mut s, f64::from(a.clamp(0.0, 1.0)));
        s.push('"');
    }
    s
}

fn rule_attr(kind: &str, rule: Fill) -> String {
    match rule {
        Fill::EvenOdd => format!(" {kind}-rule=\"evenodd\""),
        Fill::NonZero => String::new(),
    }
}

fn blend_css(b: hayro_interpret::BlendMode) -> Option<&'static str> {
    use hayro_interpret::BlendMode as B;
    Some(match b {
        B::Normal => return None,
        B::Multiply => "multiply",
        B::Screen => "screen",
        B::Overlay => "overlay",
        B::Darken => "darken",
        B::Lighten => "lighten",
        B::ColorDodge => "color-dodge",
        B::ColorBurn => "color-burn",
        B::HardLight => "hard-light",
        B::SoftLight => "soft-light",
        B::Difference => "difference",
        B::Exclusion => "exclusion",
        B::Hue => "hue",
        B::Saturation => "saturation",
        B::Color => "color",
        B::Luminosity => "luminosity",
    })
}

/// A copy of a brush (the shared parts shared).
fn clone_brush(b: &Brush) -> Brush {
    match b {
        Brush::Solid(c) => Brush::Solid(*c),
        Brush::Gradient(g) => Brush::Gradient(Box::new(GradientBrush { gradient: g.gradient.clone(), transform: g.transform, clip: g.clip.clone() })),
        Brush::Shading { pattern, clip } => Brush::Shading { pattern: pattern.clone(), clip: clip.clone() },
        Brush::Tiling(c) => Brush::Tiling(c.clone()),
    }
}

fn clone_shape(s: &Shape, from: &PathArena, to: &mut PathArena) -> Shape {
    match s {
        Shape::Rect(r) => Shape::Rect(*r),
        Shape::Path(p) => Shape::Path(to.push(from.get(p).iter())),
    }
}

fn clone_entry(e: &Entry, from: &PathArena, to: &mut PathArena, base: usize) -> Entry {
    let item = match &e.item {
        Item::Fill { shape, transform, rule, brush } => {
            Item::Fill { shape: clone_shape(shape, from, to), transform: *transform, rule: *rule, brush: clone_brush(brush) }
        }
        Item::Stroke { shape, transform, style, brush, min_width } => Item::Stroke {
            shape: clone_shape(shape, from, to),
            transform: *transform,
            style: *style,
            brush: clone_brush(brush),
            min_width: *min_width,
        },
        Item::Glyphs { glyphs, brush } => Item::Glyphs {
            glyphs: glyphs.iter().map(|g| GlyphInstance { outline: g.outline.clone(), transform: g.transform, bbox: g.bbox }).collect(),
            brush: clone_brush(brush),
        },
        Item::Image { image, transform } => Item::Image { image: image.clone(), transform: *transform },
        Item::Deferred { placeholder, .. } => return clone_entry(placeholder, from, to, base),
        Item::PushClip { shape, rule, end } => Item::PushClip { shape: clone_shape(shape, from, to), rule: *rule, end: end - base },
        Item::PushGroup { opacity, blend, mask, end } => Item::PushGroup { opacity: *opacity, blend: *blend, mask: mask.clone(), end: end - base },
        Item::Pop => Item::Pop,
    };
    Entry { bbox: e.bbox, item }
}

struct Svg<'x, 'e> {
    list: &'x DisplayList,
    page: Rect,
    opts: SvgOptions,
    defs: String,
    body: String,
    next_id: usize,
    glyph_ids: FxHashMap<usize, usize>,
    stats: SvgStats,
    encode: &'x mut SvgImageEncoder<'e>,
}

impl Svg<'_, '_> {
    fn id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("{prefix}{}", self.next_id)
    }

    fn image_href(&mut self, w: u32, h: u32, premultiplied: &[u8]) -> Option<String> {
        let mut rgba = premultiplied.to_vec();
        let mut opaque = true;
        for p in rgba.chunks_exact_mut(4) {
            let a = p[3];
            if a < 255 {
                opaque = false;
                if a > 0 {
                    for c in &mut p[..3] {
                        *c = ((u32::from(*c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
                    }
                }
            }
        }
        let (mime, data) = (self.encode)(&SvgImage { width: w, height: h, rgba: &rgba, opaque })?;
        Some(format!("data:{mime};base64,{}", base64(&data)))
    }

    /// Entries `a..=b` rasterized into an image at their place.
    fn rasterize(&mut self, a: usize, b: usize) {
        let list = self.list;
        let mut paths = PathArena::default();
        let entries: Vec<Entry> = list.entries[a..=b].iter().map(|e| clone_entry(e, &list.paths, &mut paths, a)).collect();
        let bbox = list.entries[a].bbox.intersect(self.page);
        if !(bbox.width() > 0.0 && bbox.height() > 0.0) {
            return;
        }
        let sub = DisplayList::new(entries, paths, list.strokes.clone());
        let mut s = f64::from(self.opts.raster_dpi.clamp(9.0, 2400.0)) / 72.0;
        // At most 8000 pixels on an edge.
        s = s.min(8000.0 / bbox.width().max(bbox.height()));
        let r = Rect::new((bbox.x0 * s).floor(), (bbox.y0 * s).floor(), (bbox.x1 * s).ceil(), (bbox.y1 * s).ceil());
        let (w, h) = (r.width().max(1.0) as u16, r.height().max(1.0) as u16);
        let t = Affine::translate((-r.x0, -r.y0)) * Affine::scale(s);
        let px = crate::cpu::rasterize(&sub, w, h, &[t]);
        let Some(href) = self.image_href(u32::from(w), u32::from(h), &px) else { return };
        self.stats.rasterized += 1;
        let blend = match &list.entries[a].item {
            Item::PushGroup { blend, .. } => blend_css(*blend),
            _ => None,
        };
        let mut e = String::from("<image x=\"");
        num(&mut e, r.x0 / s);
        e.push_str("\" y=\"");
        num(&mut e, r.y0 / s);
        e.push_str("\" width=\"");
        num(&mut e, f64::from(w) / s);
        e.push_str("\" height=\"");
        num(&mut e, f64::from(h) / s);
        e.push_str("\" preserveAspectRatio=\"none\"");
        if let Some(b) = blend {
            e.push_str(&format!(" style=\"mix-blend-mode:{b}\""));
        }
        e.push_str(&format!(" xlink:href=\"{href}\"/>\n"));
        self.body.push_str(&e);
    }

    /// The paint attribute of a solid or native gradient brush for an
    /// element drawn in space `m` (item space → list space); `None` when
    /// SVG cannot paint it exactly.
    fn paint(&mut self, kind: &str, brush: &Brush, m: &Affine) -> Option<(String, Option<String>)> {
        match brush {
            Brush::Solid(c) => Some((color_attrs(kind, c), None)),
            Brush::Gradient(g) => {
                let det = m.determinant();
                if !(det.is_finite() && det.abs() > 1e-12) {
                    return None;
                }
                let spread = match g.gradient.extend {
                    Extend::Pad => "pad",
                    Extend::Repeat => "repeat",
                    Extend::Reflect => "reflect",
                };
                let id = self.id("g");
                let gt = m.inverse() * g.transform;
                let mut d = match g.gradient.kind {
                    GradientKind::Linear(l) => {
                        let mut s = format!("<linearGradient id=\"{id}\" gradientUnits=\"userSpaceOnUse\" spreadMethod=\"{spread}\" x1=\"");
                        num(&mut s, l.start.x);
                        s.push_str("\" y1=\"");
                        num(&mut s, l.start.y);
                        s.push_str("\" x2=\"");
                        num(&mut s, l.end.x);
                        s.push_str("\" y2=\"");
                        num(&mut s, l.end.y);
                        s.push('"');
                        s
                    }
                    GradientKind::Radial(r) => {
                        let (r0, r1) = (f64::from(r.start_radius), f64::from(r.end_radius));
                        // SVG's focal form equals the two-circle gradient
                        // when the start circle lies inside the end one.
                        if r0 < 0.0 || r1 <= 0.0 || r.start_center.distance(r.end_center) + r0 > r1 + 1e-9 {
                            return None;
                        }
                        let mut s = format!("<radialGradient id=\"{id}\" gradientUnits=\"userSpaceOnUse\" spreadMethod=\"{spread}\" cx=\"");
                        num(&mut s, r.end_center.x);
                        s.push_str("\" cy=\"");
                        num(&mut s, r.end_center.y);
                        s.push_str("\" r=\"");
                        num(&mut s, r1);
                        s.push_str("\" fx=\"");
                        num(&mut s, r.start_center.x);
                        s.push_str("\" fy=\"");
                        num(&mut s, r.start_center.y);
                        s.push('"');
                        // The focal radius is SVG 2; written only when the
                        // start circle is not a point.
                        if r0 > 0.0 {
                            s.push_str(" fr=\"");
                            num(&mut s, r0);
                            s.push('"');
                        }
                        s
                    }
                    GradientKind::Sweep(_) => return None,
                };
                if gt != Affine::IDENTITY {
                    d.push_str(&format!(" gradientTransform=\"{}\"", matrix(&gt)));
                }
                d.push_str(">");
                let tag = if d.starts_with("<linear") { "linearGradient" } else { "radialGradient" };
                for st in g.gradient.stops.0.iter() {
                    let c: Color = st.color.to_alpha_color();
                    d.push_str("<stop offset=\"");
                    num(&mut d, f64::from(st.offset.clamp(0.0, 1.0)));
                    d.push('"');
                    d.push_str(&color_attrs("stop-color", &c).replace("stop-color-opacity", "stop-opacity"));
                    d.push_str("/>");
                }
                d.push_str(&format!("</{tag}>\n"));
                self.defs.push_str(&d);
                self.stats.gradients += 1;
                let clip = g.clip.as_ref().map(|c| {
                    let cid = self.id("c");
                    self.defs.push_str(&format!("<clipPath id=\"{cid}\" clipPathUnits=\"userSpaceOnUse\"><path d=\"{}\"/></clipPath>\n", path_d(c.elements().iter().copied())));
                    cid
                });
                Some((format!(" {kind}=\"url(#{id})\""), clip))
            }
            Brush::Shading { .. } | Brush::Tiling(_) => None,
        }
    }

    fn wrap_clip(&mut self, clip: &Option<String>, inner: String) {
        match clip {
            Some(c) => {
                self.body.push_str(&format!("<g clip-path=\"url(#{c})\">{}</g>\n", inner.trim_end()));
            }
            None => self.body.push_str(&inner),
        }
    }

    fn stroke_attrs(&self, style: u32, m: &Affine) -> String {
        let st = &self.list.strokes[style as usize];
        let mut s = String::from(" fill=\"none\"");
        if st.width <= 0.0 {
            s.push_str(" stroke-width=\"1\" vector-effect=\"non-scaling-stroke\"");
        } else {
            s.push_str(" stroke-width=\"");
            num(&mut s, st.width);
            s.push('"');
        }
        let _ = m;
        match st.join {
            Join::Miter => {
                if (st.miter_limit - 4.0).abs() > 1e-9 {
                    s.push_str(" stroke-miterlimit=\"");
                    num(&mut s, st.miter_limit.max(1.0));
                    s.push('"');
                }
            }
            Join::Round => s.push_str(" stroke-linejoin=\"round\""),
            Join::Bevel => s.push_str(" stroke-linejoin=\"bevel\""),
        }
        match st.start_cap {
            Cap::Butt => {}
            Cap::Round => s.push_str(" stroke-linecap=\"round\""),
            Cap::Square => s.push_str(" stroke-linecap=\"square\""),
        }
        if !st.dash_pattern.is_empty() && st.dash_pattern.iter().any(|&d| d > 0.0) {
            s.push_str(" stroke-dasharray=\"");
            for (i, d) in st.dash_pattern.iter().enumerate() {
                if i > 0 {
                    s.push(' ');
                }
                num(&mut s, d.max(0.0));
            }
            s.push('"');
            if st.dash_offset != 0.0 {
                s.push_str(" stroke-dashoffset=\"");
                num(&mut s, st.dash_offset);
                s.push('"');
            }
        }
        s
    }

    fn glyph_def(&mut self, g: &GlyphInstance) -> usize {
        let key = Arc::as_ptr(&g.outline) as usize;
        if let Some(&id) = self.glyph_ids.get(&key) {
            return id;
        }
        self.next_id += 1;
        let id = self.next_id;
        self.glyph_ids.insert(key, id);
        self.defs.push_str(&format!("<path id=\"t{id}\" d=\"{}\"/>\n", path_d(g.outline.path.elements().iter().copied())));
        id
    }

    fn walk(&mut self) {
        let list = self.list;
        let mut open = 0usize;
        let mut i = 0;
        while i < list.entries.len() {
            let e = &list.entries[i];
            match &e.item {
                Item::PushClip { shape, rule, .. } => {
                    let id = self.id("c");
                    self.defs.push_str(&format!(
                        "<clipPath id=\"{id}\" clipPathUnits=\"userSpaceOnUse\"><path d=\"{}\"{}/></clipPath>\n",
                        shape_d(shape, &list.paths),
                        rule_attr("clip", *rule)
                    ));
                    self.body.push_str(&format!("<g clip-path=\"url(#{id})\">\n"));
                    self.stats.clips += 1;
                    open += 1;
                }
                Item::PushGroup { opacity, blend, mask, end } => {
                    if mask.is_some() {
                        self.rasterize(i, *end);
                        i = *end + 1;
                        continue;
                    }
                    let mut g = String::from("<g");
                    if *opacity < 1.0 {
                        g.push_str(" opacity=\"");
                        num(&mut g, f64::from(opacity.clamp(0.0, 1.0)));
                        g.push('"');
                    }
                    if let Some(b) = blend_css(*blend) {
                        g.push_str(&format!(" style=\"mix-blend-mode:{b}\""));
                    }
                    g.push_str(">\n");
                    self.body.push_str(&g);
                    self.stats.groups += 1;
                    open += 1;
                }
                Item::Pop => {
                    if open > 0 {
                        self.body.push_str("</g>\n");
                        open -= 1;
                    }
                }
                Item::Fill { shape, transform, rule, brush } => match self.paint("fill", brush, transform) {
                    Some((paint, clip)) => {
                        let el = format!("<path d=\"{}\"{}{}{}/>\n", shape_d(shape, &list.paths), transform_attr(transform), paint, rule_attr("fill", *rule));
                        self.wrap_clip(&clip, el);
                        self.stats.fills += 1;
                    }
                    None => self.rasterize(i, i),
                },
                Item::Stroke { shape, transform, style, brush, .. } => match self.paint("stroke", brush, transform) {
                    Some((paint, clip)) => {
                        let el = format!("<path d=\"{}\"{}{}{}/>\n", shape_d(shape, &list.paths), transform_attr(transform), self.stroke_attrs(*style, transform), paint);
                        self.wrap_clip(&clip, el);
                        self.stats.strokes += 1;
                    }
                    None => self.rasterize(i, i),
                },
                Item::Glyphs { glyphs, brush } => match brush {
                    Brush::Solid(c) => {
                        let mut s = format!("<g{}>\n", color_attrs("fill", c));
                        for g in glyphs {
                            let id = self.glyph_def(g);
                            s.push_str(&format!("<use xlink:href=\"#t{id}\"{}/>\n", transform_attr(&g.transform)));
                        }
                        s.push_str("</g>\n");
                        self.body.push_str(&s);
                        self.stats.glyphs += glyphs.len();
                    }
                    _ => match self.paint("fill", brush, &Affine::IDENTITY) {
                        Some((paint, clip)) => {
                            // All glyphs in list space as one path (the paint
                            // is in list space).
                            let d: String = glyphs.iter().map(|g| path_d(g.outline.path.elements().iter().map(|el| g.transform * *el))).collect();
                            self.wrap_clip(&clip, format!("<path d=\"{d}\"{paint}/>\n"));
                            self.stats.glyphs += glyphs.len();
                        }
                        None => self.rasterize(i, i),
                    },
                },
                Item::Image { image, transform } => {
                    let full = Rect::new(0.0, 0.0, f64::from(image.width), f64::from(image.height));
                    if let Some(p) = image.prepare(Affine::IDENTITY, full) {
                        let (w, h) = (p.image.width, p.image.height);
                        if let Some(href) = self.image_href(w, h, p.image.data.data()) {
                            let t = *transform * p.transform;
                            let pixelated = if p.quality == pdfrust_core::peniko::ImageQuality::Low { " style=\"image-rendering:pixelated\"" } else { "" };
                            self.body.push_str(&format!(
                                "<image width=\"{w}\" height=\"{h}\" preserveAspectRatio=\"none\"{}{pixelated} xlink:href=\"{href}\"/>\n",
                                transform_attr(&t)
                            ));
                            self.stats.images += 1;
                        }
                    }
                }
                Item::Deferred { .. } => self.rasterize(i, i),
            }
            i += 1;
        }
        for _ in 0..open {
            self.body.push_str("</g>\n");
        }
    }
}

/// Standard base64 (RFC 4648, with padding).
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

impl Document {
    /// Page `index` as an SVG document (see the module documentation);
    /// `encode` writes the embedded images.
    pub fn page_svg(&self, index: usize, opts: &SvgOptions, encode: &mut SvgImageEncoder<'_>) -> Result<(String, SvgStats), SourceError> {
        let (list, _, _) = self.record(index, ImageMap::default(), None)?;
        let page = self.page_rect(index);
        let mut svg = Svg {
            list: &list,
            page,
            opts: *opts,
            defs: String::new(),
            body: String::new(),
            next_id: 0,
            glyph_ids: FxHashMap::default(),
            stats: SvgStats::default(),
            encode,
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| svg.walk()))
            .map_err(|_| SourceError::Page { page: index, reason: "the page could not be written as SVG".into() })?;
        let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        let (w, h) = (page.width(), page.height());
        let mut dims = String::new();
        num(&mut dims, w);
        let mut hs = String::new();
        num(&mut hs, h);
        let _ = write!(
            out,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" version=\"1.1\" width=\"{dims}pt\" height=\"{hs}pt\" viewBox=\"0 0 {dims} {hs}\">\n"
        );
        if !svg.defs.is_empty() {
            out.push_str("<defs>\n");
            out.push_str(&svg.defs);
            out.push_str("</defs>\n");
        }
        // The paper.
        out.push_str(&format!("<rect width=\"{dims}\" height=\"{hs}\" fill=\"#ffffff\"/>\n"));
        out.push_str(&svg.body);
        out.push_str("</svg>\n");
        Ok((out, svg.stats))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testpdf::{Builder, V};

    fn doc() -> Arc<Document> {
        let mut b = Builder::new();
        b.add(1, V::dict(&[("Type", V::name("Catalog")), ("Pages", V::Ref(2))]));
        b.add(2, V::dict(&[("Type", V::name("Pages")), ("Kids", V::Arr(vec![V::Ref(3)])), ("Count", V::Int(1))]));
        b.add(5, V::dict(&[("Type", V::name("Font")), ("Subtype", V::name("Type1")), ("BaseFont", V::name("Helvetica"))]));
        b.add(6, V::dict(&[("Type", V::name("ExtGState")), ("ca", V::Real(0.5)), ("BM", V::name("Multiply"))]));
        b.add(
            3,
            V::dict(&[
                ("Type", V::name("Page")),
                ("Parent", V::Ref(2)),
                ("MediaBox", V::rect([0.0, 0.0, 300.0, 200.0])),
                ("Contents", V::Ref(4)),
                ("Resources", V::dict(&[("Font", V::dict(&[("F1", V::Ref(5))])), ("ExtGState", V::dict(&[("G1", V::Ref(6))]))])),
            ]),
        );
        let content = b"1 0 0 rg 10 10 100 50 re f \
            0 0 1 RG 4 w 1 J 1 j [6 3] 0 d 20 100 m 200 150 l S \
            q 150 20 100 100 re W n 0 1 0 rg 100 0 200 200 re f Q \
            q /G1 gs 0 0 0 rg 50 50 80 80 re f Q \
            BT /F1 24 Tf 20 170 Td (Hi) Tj ET \
            q 40 0 0 20 200 150 cm BI /W 2 /H 1 /CS /RGB /BPC 8 ID \xff\x00\x00\x00\x00\xff EI Q";
        b.stream(4, &[], content);
        Document::from_bytes(Arc::new(b.finish(1))).unwrap()
    }

    #[test]
    fn a_page_becomes_svg() {
        let d = doc();
        let mut images = 0;
        let mut enc = |img: &SvgImage<'_>| {
            images += 1;
            assert_eq!(img.rgba.len(), img.width as usize * img.height as usize * 4);
            Some(("image/png", vec![1, 2, 3]))
        };
        let (svg, st) = d.page_svg(0, &SvgOptions::default(), &mut enc).unwrap();
        assert!(svg.contains("viewBox=\"0 0 300 200\"") && svg.contains("width=\"300pt\""));
        // The red rectangle (page y-down: top at 200 - 60 = 140).
        assert!(svg.contains("fill=\"#ff0000\""), "{svg}");
        // Stroke with cap, join and dash.
        assert!(svg.contains("stroke=\"#0000ff\"") && svg.contains("stroke-linecap=\"round\"") && svg.contains("stroke-linejoin=\"round\""));
        assert!(svg.contains("stroke-dasharray=\"6 3\"") && svg.contains("stroke-width=\"4\""));
        assert!(svg.contains("<clipPath") && svg.contains("clip-path=\"url(#"));
        assert!(svg.contains("mix-blend-mode:multiply") || svg.contains("fill-opacity=\"0.5\""), "{svg}");
        assert!(svg.contains("<use xlink:href=\"#t"));
        assert!(svg.contains("data:image/png;base64,AQID"));
        assert_eq!(st.glyphs, 2);
        assert_eq!(st.images, 1);
        assert_eq!(images, 1);
        assert!(st.clips >= 1 && st.fills >= 3 && st.strokes == 1, "{st:?}");
        // The counts match the drawn elements.
        assert_eq!(svg.matches("<use ").count(), st.glyphs);
        assert_eq!(svg.matches("<image ").count(), st.images + st.rasterized);
        assert_eq!(svg.matches("<clipPath ").count(), st.clips + st.gradients.min(0));
        // Balanced groups.
        assert_eq!(svg.matches("<g").count() - svg.matches("<g/").count(), svg.matches("</g>").count());
    }

    /// Counts of the display list's items, to compare with the SVG.
    fn list_counts(list: &DisplayList) -> (usize, usize, usize, usize) {
        let (mut fills, mut strokes, mut glyphs, mut clips) = (0, 0, 0, 0);
        for e in &list.entries {
            match &e.item {
                Item::Fill { .. } => fills += 1,
                Item::Stroke { .. } => strokes += 1,
                Item::Glyphs { glyphs: g, .. } => glyphs += g.len(),
                Item::PushClip { .. } => clips += 1,
                _ => {}
            }
        }
        (fills, strokes, glyphs, clips)
    }

    #[test]
    fn element_counts_match_the_display_list() {
        let d = doc();
        let (list, _, _) = d.record(0, ImageMap::default(), None).unwrap();
        let (fills, strokes, glyphs, clips) = list_counts(&list);
        let (svg, st) = d.page_svg(0, &SvgOptions::default(), &mut |_: &SvgImage<'_>| Some(("image/png", vec![0]))).unwrap();
        assert_eq!((st.fills + st.rasterized, st.strokes, st.glyphs, st.clips), (fills, strokes, glyphs, clips), "{svg}");
        // Fill and stroke paths, one each (glyph outlines are in <defs>).
        let body = &svg[svg.find("</defs>").unwrap()..];
        assert_eq!(body.matches("<path ").count(), st.fills + st.strokes);
    }

    #[test]
    fn soft_masks_and_gradients() {
        let mut b = Builder::new();
        b.add(1, V::dict(&[("Type", V::name("Catalog")), ("Pages", V::Ref(2))]));
        b.add(2, V::dict(&[("Type", V::name("Pages")), ("Kids", V::Arr(vec![V::Ref(3)])), ("Count", V::Int(1))]));
        // A luminosity soft mask (a white square in the mask group).
        b.stream(
            7,
            &[
                ("Type", V::name("XObject")),
                ("Subtype", V::name("Form")),
                ("BBox", V::rect([0.0, 0.0, 200.0, 200.0])),
                ("Group", V::dict(&[("S", V::name("Transparency")), ("CS", V::name("DeviceRGB"))])),
            ],
            b"1 g 20 20 60 60 re f",
        );
        b.add(6, V::dict(&[("Type", V::name("ExtGState")), ("SMask", V::dict(&[("S", V::name("Luminosity")), ("G", V::Ref(7))]))]));
        b.add(
            8,
            V::dict(&[
                ("ShadingType", V::Int(2)),
                ("ColorSpace", V::name("DeviceRGB")),
                ("Coords", V::Arr(vec![V::Int(0), V::Int(0), V::Int(200), V::Int(0)])),
                ("Function", V::dict(&[("FunctionType", V::Int(2)), ("Domain", V::Arr(vec![V::Int(0), V::Int(1)])), ("C0", V::Arr(vec![V::Int(1), V::Int(0), V::Int(0)])), ("C1", V::Arr(vec![V::Int(0), V::Int(0), V::Int(1)])), ("N", V::Int(1))])),
                ("Extend", V::Arr(vec![V::Bool(true), V::Bool(true)])),
            ]),
        );
        b.add(
            3,
            V::dict(&[
                ("Type", V::name("Page")),
                ("Parent", V::Ref(2)),
                ("MediaBox", V::rect([0.0, 0.0, 200.0, 200.0])),
                ("Contents", V::Ref(4)),
                ("Resources", V::dict(&[("ExtGState", V::dict(&[("M", V::Ref(6))])), ("Shading", V::dict(&[("S0", V::Ref(8))]))])),
            ]),
        );
        b.stream(4, &[], b"q 0 0 200 100 re W n /S0 sh Q q /M gs 0 0 1 rg 0 100 200 100 re f Q");
        let d = Document::from_bytes(Arc::new(b.finish(1))).unwrap();
        let mut sizes = Vec::new();
        let (svg, st) = d
            .page_svg(0, &SvgOptions { raster_dpi: 72.0 }, &mut |img: &SvgImage<'_>| {
                sizes.push((img.width, img.height, img.opaque));
                Some(("image/png", vec![9]))
            })
            .unwrap();
        assert!(st.rasterized >= 1, "the masked group is rasterized: {svg}");
        // At 72 dpi the masked group's box is one pixel per point; its
        // content outside the mask's square is transparent.
        assert!(sizes.iter().any(|&(w, h, opaque)| w <= 200 && h <= 200 && !opaque), "{sizes:?}");
        assert!(st.gradients == 1 && svg.contains("<linearGradient") || st.rasterized >= 2, "{svg}");
        if st.gradients == 1 {
            assert!(svg.contains("stop-color=\"#ff0000\"") && svg.contains("stop-color=\"#0000ff\""), "{svg}");
        }
    }

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }
}
