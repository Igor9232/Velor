//! Encoding shading patterns for easy sampling.

use crate::color::{AlphaColor, ColorComponents, ColorSpace};
use crate::function::MAX_COMPONENTS;
use crate::interpret::state::ActiveTransferFunction;
use crate::pattern::ShadingPattern;
use crate::shading::{ShadingFunction, ShadingType, Triangle};
use crate::util::x_y_advances;
use kurbo::{Affine, Point, Rect};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use std::sync::{Arc, OnceLock};

/// A shading pattern that was encoded so it can be sampled.
#[derive(Clone, Debug)]
pub struct EncodedShadingPattern {
    /// The base transform of the shading pattern.
    pub base_transform: Affine,
    pub(crate) color_space: ColorSpace,
    pub(crate) background_color: AlphaColor,
    /// The encoded shading type.
    pub shading_type: EncodedShadingType,
    pub(crate) opacity: f32,
    pub(crate) transfer_function: Option<ActiveTransferFunction>,
    /// pdfrust: the rendering intent of the colour conversions (see
    /// [`ShadingPattern::rendering_intent`]).
    pub(crate) intent: Option<crate::RenderingIntent>,
}

/// pdfrust: `values` of `color_space` in sRGB, with `intent` when given
/// (else as `to_rgba`).
#[inline]
pub(crate) fn convert(color_space: &ColorSpace, values: &[f32], intent: Option<crate::RenderingIntent>) -> AlphaColor {
    match intent {
        Some(i) => color_space.to_rgba_with_intent(values, 1.0, i),
        None => color_space.to_rgba(values, 1.0),
    }
}

/// The encoded shading type.
#[derive(Clone, Debug)]
pub enum EncodedShadingType {
    /// Function-based shading.
    FunctionBased(EncodedFunctionBasedShading),
    /// Axial or radial shading.
    RadialAxial(EncodedRadialAxialShading),
    /// Mesh-based shading sampled into device pixels.
    Sampled(EncodedSampledShading),
    /// Empty dummy shading.
    Dummy(EncodedDummyShading),
}

/// Encoded function-based shading.
#[derive(Clone, Debug)]
pub struct EncodedFunctionBasedShading {
    pub(crate) domain: Rect,
    pub(crate) function: ShadingFunction,
}

/// Encoded axial or radial shading.
#[derive(Clone, Debug)]
pub struct EncodedRadialAxialShading {
    pub(crate) function: ShadingFunction,
    pub(crate) params: RadialAxialParams,
    pub(crate) domain: [f32; 2],
    pub(crate) extend: [bool; 2],
}

/// Encoded sampled mesh shading.
#[derive(Clone, Debug)]
pub struct EncodedSampledShading {
    /// pdfrust: the mesh triangles in the space the shading is sampled in.
    /// They used to be rasterized into `samples` right away; now that only
    /// happens when [`EncodedShadingPattern::sample`] needs it, and
    /// [`EncodedShadingPattern::sample_texture`] rasterizes just the pixels it
    /// samples (see `sample_mesh_texture`).
    pub(crate) triangles: Arc<Vec<Triangle>>,
    pub(crate) samples: Arc<OnceLock<FxHashMap<(u16, u16), ColorComponents>>>,
    pub(crate) function: Option<ShadingFunction>,
}

impl EncodedSampledShading {
    fn new(triangles: Vec<Triangle>, function: Option<ShadingFunction>) -> Self {
        Self {
            triangles: Arc::new(triangles),
            samples: Arc::new(OnceLock::new()),
            function,
        }
    }

    /// The rasterized mesh, as upstream's `sample_triangles` built it.
    fn samples(&self) -> &FxHashMap<(u16, u16), ColorComponents> {
        self.samples
            .get_or_init(|| rasterize_triangles(&self.triangles))
    }

    /// The colour of a mesh sample (`None` outside the mesh), cf. `eval`.
    #[inline]
    fn color(
        &self,
        sample: Option<&ColorComponents>,
        bg_color: AlphaColor,
        color_space: &ColorSpace,
        intent: Option<crate::RenderingIntent>,
    ) -> Option<AlphaColor> {
        if let Some(color) = sample {
            if let Some(function) = &self.function {
                let mut val = [0.0; MAX_COMPONENTS];
                let val = &mut val[..function.num_outputs()];
                function.eval(color, val)?;
                Some(convert(color_space, val, intent))
            } else {
                Some(convert(color_space, color, intent))
            }
        } else {
            Some(bg_color)
        }
    }
}

/// Encoded dummy shading.
#[derive(Clone, Debug)]
pub struct EncodedDummyShading;

/// A shading that was rasterized into a texture.
pub struct ShadingTexture {
    /// The straight (non-premultiplied) RGBA8 pixel data, row-major.
    pub data: Vec<u8>,
    /// The width of the texture in pixels.
    pub width: u32,
    /// The height of the texture in pixels.
    pub height: u32,
    /// The transform from texture space to the space of the rasterized
    /// bounding box.
    pub transform: Affine,
    /// Whether any pixel of the texture is not fully opaque.
    pub has_transparency: bool,
}

/// Return the texture dimensions [`EncodedShadingPattern::sample_texture`]
/// uses for the given bounding box and scale factor.
///
/// Exposed so that callers can bound the size of the resulting texture
/// before sampling.
pub fn texture_dimensions(bbox: Rect, scale: f32) -> (u32, u32) {
    (
        (bbox.width() as f32 * scale).max(1.0).ceil() as u32,
        (bbox.height() as f32 * scale).max(1.0).ceil() as u32,
    )
}

impl EncodedShadingPattern {
    /// Sample the shading at the given position.
    #[inline]
    pub fn sample(&self, pos: Point) -> [f32; 4] {
        self.finish_sample(
            self.shading_type
                .eval(pos, self.background_color, &self.color_space, self.intent),
        )
    }

    /// Opacity and transfer function applied to an evaluated colour.
    #[inline]
    fn finish_sample(&self, color: Option<AlphaColor>) -> [f32; 4] {
        color
            .map(|v| {
                let mut components = v.components();
                components[3] *= self.opacity;

                if let Some(tf) = &self.transfer_function {
                    return tf.apply(&AlphaColor::new(components)).components();
                }

                components
            })
            .unwrap_or([0.0, 0.0, 0.0, 0.0])
    }

    /// Sample the shading on a pixel grid covering `bbox`, with `scale`
    /// pixels per unit of `bbox`.
    ///
    /// The callback is invoked once per pixel in row-major order with the
    /// straight (non-premultiplied) RGBA sample, letting callers apply their
    /// own conversion. Returns the dimensions of the grid (see
    /// [`texture_dimensions`]) and the transform from grid space to the space
    /// of `bbox`. No size cap is applied — callers that need to bound the
    /// texture size should check [`texture_dimensions`] first.
    pub fn sample_texture(
        &self,
        bbox: Rect,
        scale: f32,
        mut f: impl FnMut([f32; 4]),
    ) -> (u32, u32, Affine) {
        let (width, height) = texture_dimensions(bbox, scale);
        let inv_scale = 1.0 / scale as f64;

        let (x_advance, y_advance) =
            x_y_advances(&(Affine::scale(inv_scale) * self.base_transform));

        let start_point = self.base_transform
            * Affine::translate((0.5 * inv_scale, 0.5 * inv_scale))
            * Point::new(bbox.x0, bbox.y0);

        let transform = Affine::translate((bbox.x0, bbox.y0)) * Affine::scale(inv_scale);
        let grid = SampleGrid {
            width: width as usize,
            height: height as usize,
            start_point,
            x_advance,
            y_advance,
        };

        // pdfrust: large textures are sampled in parallel bands of rows (and
        // mesh shadings from a mesh rasterized only where it is sampled),
        // then handed to `f` in row-major order. Every sample is computed
        // from the same point as before (the points are accumulated in the
        // same order), so `f` sees the same values.
        let is_mesh = matches!(self.shading_type, EncodedShadingType::Sampled(_));
        if is_mesh || grid.width * grid.height >= PARALLEL_MIN_SAMPLES {
            self.sample_parallel(&grid, &mut f);
        } else {
            let mut start_point = start_point;
            for _ in 0..height {
                let mut point = start_point;

                for _ in 0..width {
                    f(self.sample(point));

                    point += x_advance;
                }

                start_point += y_advance;
            }
        }

        (width, height, transform)
    }

    fn sample_parallel(&self, grid: &SampleGrid, f: &mut impl FnMut([f32; 4])) {
        // The first point of every row, accumulated like the serial loop does.
        let mut row_starts = Vec::with_capacity(grid.height);
        let mut start_point = grid.start_point;
        for _ in 0..grid.height {
            row_starts.push(start_point);
            start_point += grid.y_advance;
        }

        let mesh = match &self.shading_type {
            EncodedShadingType::Sampled(s) => Some((s, MeshGrid::new(s, grid, &row_starts))),
            _ => None,
        };

        let band_rows = (PARALLEL_BAND_SAMPLES / grid.width).max(1);
        let mut band = vec![[0.0_f32; 4]; band_rows * grid.width];
        for (b, starts) in row_starts.chunks(band_rows).enumerate() {
            let band = &mut band[..starts.len() * grid.width];
            band.par_chunks_mut(grid.width)
                .zip(starts.par_iter())
                .enumerate()
                .for_each(|(r, (out, start))| {
                    let row = b * band_rows + r;
                    match &mesh {
                        // Mesh shadings only look at the integer sample position.
                        Some((s, Some(mesh))) => {
                            for (x, out) in out.iter_mut().enumerate() {
                                let color = s.color(
                                    mesh.get(x, row),
                                    self.background_color,
                                    &self.color_space,
                                    self.intent,
                                );
                                *out = self.finish_sample(color);
                            }
                        }
                        _ => {
                            let mut point = *start;
                            for out in out.iter_mut() {
                                *out = self.sample(point);
                                point += grid.x_advance;
                            }
                        }
                    }
                });
            for sample in band.iter() {
                f(*sample);
            }
        }
    }

    /// Rasterize the shading into a straight (non-premultiplied) RGBA8
    /// texture covering `bbox`, with `scale` pixels per unit of `bbox`.
    ///
    /// See [`sample_texture`](Self::sample_texture) for the grid semantics.
    pub fn render_texture(&self, bbox: Rect, scale: f32) -> ShadingTexture {
        let (width, height) = texture_dimensions(bbox, scale);
        let mut data = Vec::with_capacity(width as usize * height as usize * 4);
        let mut has_transparency = false;

        let (_, _, transform) = self.sample_texture(bbox, scale, |sample| {
            let converted = [
                (sample[0] * 255.0 + 0.5) as u8,
                (sample[1] * 255.0 + 0.5) as u8,
                (sample[2] * 255.0 + 0.5) as u8,
                (sample[3] * 255.0 + 0.5) as u8,
            ];

            has_transparency |= converted[3] != 255;
            data.extend_from_slice(&converted);
        });

        ShadingTexture {
            data,
            width,
            height,
            transform,
            has_transparency,
        }
    }
}

impl ShadingPattern {
    /// Encode the shading pattern.
    pub fn encode(&self) -> EncodedShadingPattern {
        let base_transform;

        let shading_type = match self.shading.shading_type.as_ref() {
            ShadingType::FunctionBased {
                domain,
                matrix,
                function,
            } => {
                base_transform = (self.matrix * *matrix).inverse();
                encode_function_shading(domain, function)
            }
            ShadingType::RadialAxial {
                coords,
                domain,
                function,
                extend,
                axial,
            } => {
                let (encoded, initial_transform) =
                    encode_axial_shading(*coords, *domain, function, *extend, *axial);

                base_transform = initial_transform * self.matrix.inverse();

                encoded
            }
            ShadingType::TriangleMesh {
                triangles,
                function,
            } => {
                let full_transform = self.matrix;
                let triangles = transform_triangles(triangles, full_transform);

                base_transform = Affine::IDENTITY;

                EncodedShadingType::Sampled(EncodedSampledShading::new(
                    triangles,
                    function.clone(),
                ))
            }
            ShadingType::CoonsPatchMesh { patches, function } => {
                let mut triangles = vec![];
                for patch in patches {
                    patch.to_triangles(&mut triangles);
                }

                let full_transform = self.matrix;
                let triangles = transform_triangles(&triangles, full_transform);

                base_transform = Affine::IDENTITY;

                EncodedShadingType::Sampled(EncodedSampledShading::new(
                    triangles,
                    function.clone(),
                ))
            }
            ShadingType::TensorProductPatchMesh { patches, function } => {
                let mut triangles = vec![];
                for patch in patches {
                    patch.to_triangles(&mut triangles);
                }

                let full_transform = self.matrix;
                let triangles = transform_triangles(&triangles, full_transform);

                base_transform = Affine::IDENTITY;

                EncodedShadingType::Sampled(EncodedSampledShading::new(
                    triangles,
                    function.clone(),
                ))
            }
            ShadingType::Dummy => {
                base_transform = Affine::IDENTITY;

                EncodedShadingType::Dummy(EncodedDummyShading)
            }
        };

        let color_space = self.shading.color_space.clone();
        let intent = self.rendering_intent;

        let background_color = self
            .shading
            .background
            .as_ref()
            .map(|b| convert(&color_space, b, intent))
            .unwrap_or(AlphaColor::TRANSPARENT);

        EncodedShadingPattern {
            color_space,
            background_color,
            shading_type,
            base_transform,
            opacity: self.opacity,
            transfer_function: self.transfer_function.clone(),
            intent,
        }
    }
}

fn encode_axial_shading(
    coords: [f32; 6],
    domain: [f32; 2],
    function: &ShadingFunction,
    extend: [bool; 2],
    is_axial: bool,
) -> (EncodedShadingType, Affine) {
    let initial_transform;

    let params = if is_axial {
        let [x_0, y_0, x_1, y_1, _, _] = coords;

        initial_transform = ts_from_line_to_line(
            Point::new(x_0 as f64, y_0 as f64),
            Point::new(x_1 as f64, y_1 as f64),
            Point::ZERO,
            Point::new(1.0, 0.0),
        );

        RadialAxialParams::Axial
    } else {
        let [x_0, y_0, r0, x_1, y_1, r_1] = coords;

        initial_transform = Affine::translate((-x_0 as f64, -y_0 as f64));
        let new_x1 = x_1 - x_0;
        let new_y1 = y_1 - y_0;

        let p1 = Point::new(new_x1 as f64, new_y1 as f64);
        let r = Point::new(r0 as f64, r_1 as f64);

        RadialAxialParams::Radial { p1, r }
    };

    (
        EncodedShadingType::RadialAxial(EncodedRadialAxialShading {
            function: function.clone(),
            params,
            domain,
            extend,
        }),
        initial_transform,
    )
}

/// pdfrust: textures of at least this many samples are sampled in parallel.
const PARALLEL_MIN_SAMPLES: usize = 1 << 14;
/// Samples per band of [`EncodedShadingPattern::sample_parallel`].
const PARALLEL_BAND_SAMPLES: usize = 1 << 16;

/// The sampling grid of [`EncodedShadingPattern::sample_texture`].
struct SampleGrid {
    width: usize,
    height: usize,
    start_point: Point,
    x_advance: kurbo::Vec2,
    y_advance: kurbo::Vec2,
}

/// The mesh of a mesh shading rasterized only at the integer positions a
/// texture samples (upstream rasterizes every triangle over its whole extent
/// into a hash map; the values at the sampled positions are the same).
struct MeshGrid {
    /// The sampled integer x positions, ascending, and the index into them of
    /// each texture column.
    xs: Vec<u16>,
    slot_x: Vec<usize>,
    /// For each texture row, the index of its y position among the sampled
    /// ones (ascending).
    slot_y: Vec<usize>,
    /// `ys.len() x xs.len()`; `None` outside the mesh.
    cells: Vec<Option<ColorComponents>>,
}

impl MeshGrid {
    /// `None` unless every row samples the same x positions and every column
    /// the same y positions (an axis-aligned grid, which is what the
    /// identity base transform of a mesh shading gives).
    fn new(s: &EncodedSampledShading, grid: &SampleGrid, row_starts: &[Point]) -> Option<Self> {
        if grid.x_advance.y != 0.0 || grid.y_advance.x != 0.0 || grid.width == 0 {
            return None;
        }

        // A sample at `pos` reads the mesh at `(pos.x as u16, pos.y as u16)`.
        // Along a row only x changes (by the same steps as in the serial
        // loop); between rows only y.
        let mut kx = Vec::with_capacity(grid.width);
        let mut point = row_starts[0];
        for _ in 0..grid.width {
            kx.push(point.x as u16);
            point += grid.x_advance;
        }
        let ky: Vec<u16> = row_starts.iter().map(|p| p.y as u16).collect();

        let distinct = |keys: &[u16]| {
            let mut v = keys.to_vec();
            v.sort_unstable();
            v.dedup();
            v
        };
        let xs = distinct(&kx);
        let ys = distinct(&ky);
        let slot_x = kx.iter().map(|k| xs.binary_search(k).unwrap()).collect();
        let slot_y = ky.iter().map(|k| ys.binary_search(k).unwrap()).collect();
        let cells = rasterize_cells(&s.triangles, &xs, &ys);

        Some(Self {
            xs,
            slot_x,
            slot_y,
            cells,
        })
    }

    #[inline]
    fn get(&self, x: usize, row: usize) -> Option<&ColorComponents> {
        self.cells[self.slot_y[row] * self.xs.len() + self.slot_x[x]].as_ref()
    }
}

/// Rasterize the triangles at the positions `xs x ys` (both ascending): the
/// same point tests and colours as `rasterize_triangles`, later triangles
/// overwriting earlier ones, restricted to those positions. Bands of rows
/// run in parallel, each going through all triangles in order.
fn rasterize_cells(triangles: &[Triangle], xs: &[u16], ys: &[u16]) -> Vec<Option<ColorComponents>> {
    let nx = xs.len();
    let mut cells = vec![None; nx * ys.len()];
    if nx == 0 || ys.is_empty() {
        return cells;
    }
    // Index range of the keys in `lo..hi`.
    let range = |keys: &[u16], lo: u16, hi: u16| {
        keys.partition_point(|&k| k < lo)..keys.partition_point(|&k| k < hi)
    };
    let band_rows = ys
        .len()
        .div_ceil(rayon::current_num_threads() * 4)
        .max(1);

    cells
        .par_chunks_mut(band_rows * nx)
        .enumerate()
        .for_each(|(band, cells)| {
            let r0 = band * band_rows;
            let band_ys = &ys[r0..r0 + cells.len() / nx];
            for t in triangles {
                let bbox = t.bounding_box();
                let rows = range(band_ys, bbox.y0.floor() as u16, bbox.y1.ceil() as u16);
                if rows.is_empty() {
                    continue;
                }
                let cols = range(xs, bbox.x0.floor() as u16, bbox.x1.ceil() as u16);
                for r in rows {
                    let y = band_ys[r];
                    for c in cols.clone() {
                        let point = Point::new(xs[c] as f64, y as f64);
                        if t.contains_point(point) {
                            cells[r * nx + c] = Some(t.interpolate(point));
                        }
                    }
                }
            }
        });

    cells
}

/// The triangles with their points transformed (the first half of upstream's
/// `sample_triangles`).
fn transform_triangles(triangles: &[Triangle], transform: Affine) -> Vec<Triangle> {
    triangles
        .iter()
        .map(|t| {
            let p0 = transform * t.p0.point;
            let p1 = transform * t.p1.point;
            let p2 = transform * t.p2.point;

            let mut v0 = t.p0.clone();
            v0.point = p0;
            let mut v1 = t.p1.clone();
            v1.point = p1;
            let mut v2 = t.p2.clone();
            v2.point = p2;

            Triangle::new(v0, v1, v2)
        })
        .collect()
}

/// The second half of upstream's `sample_triangles`: every pixel of every
/// (transformed) triangle, later triangles overwriting earlier ones.
fn rasterize_triangles(triangles: &[Triangle]) -> FxHashMap<(u16, u16), ColorComponents> {
    let mut map = FxHashMap::default();

    for t in triangles {
        let bbox = t.bounding_box();

        for y in (bbox.y0.floor() as u16)..(bbox.y1.ceil() as u16) {
            for x in (bbox.x0.floor() as u16)..(bbox.x1.ceil() as u16) {
                let point = Point::new(x as f64, y as f64);
                if t.contains_point(point) {
                    map.insert((x, y), t.interpolate(point));
                }
            }
        }
    }

    map
}

fn encode_function_shading(domain: &[f32; 4], function: &ShadingFunction) -> EncodedShadingType {
    let domain = Rect::new(
        domain[0] as f64,
        domain[2] as f64,
        domain[1] as f64,
        domain[3] as f64,
    );

    EncodedShadingType::FunctionBased(EncodedFunctionBasedShading {
        domain,
        function: function.clone(),
    })
}

#[derive(Clone, Debug)]
pub(crate) enum RadialAxialParams {
    Axial,
    Radial { p1: Point, r: Point },
}

impl EncodedShadingType {
    pub(crate) fn eval(
        &self,
        pos: Point,
        bg_color: AlphaColor,
        color_space: &ColorSpace,
        intent: Option<crate::RenderingIntent>,
    ) -> Option<AlphaColor> {
        match self {
            Self::FunctionBased(EncodedFunctionBasedShading { domain, function }) => {
                if !domain.contains(pos) {
                    Some(bg_color)
                } else {
                    let mut out = [0.0; MAX_COMPONENTS];
                    let out = &mut out[..function.num_outputs()];
                    function.eval(&[pos.x as f32, pos.y as f32], out)?;
                    // TODO: Clamp out-of-range values.
                    Some(convert(color_space, out, intent))
                }
            }
            Self::RadialAxial(EncodedRadialAxialShading {
                function,
                params,
                domain,
                extend,
            }) => {
                let (t0, t1) = (domain[0], domain[1]);

                let mut t = match params {
                    RadialAxialParams::Axial => pos.x as f32,
                    RadialAxialParams::Radial { p1, r } => {
                        radial_pos(&pos, p1, *r, extend[0], extend[1]).unwrap_or(f32::MIN)
                    }
                };

                if t == f32::MIN {
                    return Some(bg_color);
                }

                if t < 0.0 {
                    if extend[0] {
                        t = 0.0;
                    } else {
                        return Some(bg_color);
                    }
                } else if t > 1.0 {
                    if extend[1] {
                        t = 1.0;
                    } else {
                        return Some(bg_color);
                    }
                }

                let t = t0 + (t1 - t0) * t;

                let mut val = [0.0; MAX_COMPONENTS];
                let val = &mut val[..function.num_outputs()];
                function.eval(&[t], val)?;

                Some(convert(color_space, val, intent))
            }
            Self::Sampled(sampled) => {
                let sample_point = (pos.x as u16, pos.y as u16);

                sampled.color(sampled.samples().get(&sample_point), bg_color, color_space, intent)
            }
            Self::Dummy(_) => Some(AlphaColor::TRANSPARENT),
        }
    }
}

fn ts_from_line_to_line(src1: Point, src2: Point, dst1: Point, dst2: Point) -> Affine {
    let unit_to_line1 = unit_to_line(src1, src2);
    let line1_to_unit = unit_to_line1.inverse();
    let unit_to_line2 = unit_to_line(dst1, dst2);

    unit_to_line2 * line1_to_unit
}

fn unit_to_line(p0: Point, p1: Point) -> Affine {
    Affine::new([
        p1.y - p0.y,
        p0.x - p1.x,
        p1.x - p0.x,
        p1.y - p0.y,
        p0.x,
        p0.y,
    ])
}

fn radial_pos(
    pos: &Point,
    p1: &Point,
    r: Point,
    min_extend: bool,
    max_extend: bool,
) -> Option<f32> {
    let r0 = r.x as f32;
    let dx = p1.x as f32;
    let dy = p1.y as f32;
    let dr = r.y as f32 - r0;

    let px = pos.x as f32;
    let py = pos.y as f32;

    let a = dx * dx + dy * dy - dr * dr;
    let b = -2.0 * (px * dx + py * dy + r0 * dr);
    let c = px * px + py * py - r0 * r0;

    let discriminant = b * b - 4.0 * a * c;

    // No solution available.
    if discriminant < 0.0 {
        return None;
    }

    if a.abs() < 1e-6 {
        if b.abs() < 1e-6 {
            return None;
        }

        let t = -c / b;

        if (!min_extend && t < 0.0) || (!max_extend && t > 1.0) {
            return None;
        }

        let r_t = r0 + dr * t;
        if r_t < 0.0 {
            return None;
        }

        return Some(t);
    }

    let sqrt_d = discriminant.sqrt();
    let t1 = (-b - sqrt_d) / (2.0 * a);
    let t2 = (-b + sqrt_d) / (2.0 * a);

    let max = t1.max(t2);
    let mut take_max = Some(max);
    let min = t1.min(t2);
    let mut take_min = Some(min);

    if (!min_extend && min < 0.0) || r0 + dr * min < 0.0 {
        take_min = None;
    }

    if (!max_extend && max > 1.0) || r0 + dr * max < 0.0 {
        take_max = None;
    }

    match (take_min, take_max) {
        (Some(_), Some(max)) => Some(max),
        (Some(min), None) => Some(min),
        (None, Some(max)) => Some(max),
        (None, None) => None,
    }
}

#[cfg(test)]
mod pdfrust_tests {
    use super::*;
    use crate::font::GlyphRun;
    use crate::pattern::Pattern;
    use crate::{
        BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
        InterpreterCache, InterpreterSettings, Paint, SoftMask, interpret_page,
    };
    use hayro_syntax::Pdf;
    use kurbo::BezPath;

    /// The upstream sampling loop (one `sample` per point; meshes through the
    /// full rasterized map).
    fn reference(e: &EncodedShadingPattern, bbox: Rect, scale: f32) -> Vec<[f32; 4]> {
        let (width, height) = texture_dimensions(bbox, scale);
        let inv_scale = 1.0 / scale as f64;
        let (x_advance, y_advance) = x_y_advances(&(Affine::scale(inv_scale) * e.base_transform));
        let mut start_point = e.base_transform
            * Affine::translate((0.5 * inv_scale, 0.5 * inv_scale))
            * Point::new(bbox.x0, bbox.y0);
        let mut out = Vec::new();
        for _ in 0..height {
            let mut point = start_point;
            for _ in 0..width {
                out.push(e.sample(point));
                point += x_advance;
            }
            start_point += y_advance;
        }
        out
    }

    struct Shadings(Vec<ShadingPattern>);

    impl Shadings {
        fn take(&mut self, props: &DrawProps<'_>) {
            if let Paint::Pattern(p) = &props.paint
                && let Pattern::Shading(s) = &**p
            {
                self.0.push(s.clone());
            }
        }
    }

    impl<'a> Device<'a> for Shadings {
        fn draw_path(&mut self, _: &BezPath, props: DrawProps<'a>, _: &DrawMode) {
            self.take(&props);
        }
        fn draw_rect(&mut self, _: &Rect, props: DrawProps<'a>, _: &DrawMode) {
            self.take(&props);
        }
        fn push_clip_path(&mut self, _: &ClipPath) {}
        fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
        fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {}
        fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
        fn pop_clip(&mut self) {}
        fn pop_transparency_group(&mut self) {}
    }

    fn pdf(shadings: &[Vec<u8>]) -> Vec<u8> {
        let mut objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        ];
        let mut res = String::new();
        let mut content = String::new();
        for i in 0..shadings.len() {
            res.push_str(&format!("/Sh{i} {} 0 R ", 5 + i));
            content.push_str(&format!("q /Sh{i} sh Q\n"));
        }
        objects.push(
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Shading << {res}>> >> /Contents 4 0 R >>")
                .into_bytes(),
        );
        let mut c = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        c.extend_from_slice(content.as_bytes());
        c.extend_from_slice(b"\nendstream");
        objects.push(c);
        objects.extend(shadings.iter().cloned());

        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(o);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for o in offsets {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1)
                .as_bytes(),
        );
        out
    }

    fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
        let mut body = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\nendstream");
        body
    }

    /// A free-form triangle mesh of overlapping triangles, partly outside
    /// the page (negative coordinates).
    fn mesh(function: bool) -> Vec<u8> {
        let mut data = Vec::new();
        let mut seed = 12345_u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 8) as u16
        };
        for _ in 0..40 * 3 {
            data.push(0); // flag: every three vertices form a new triangle
            data.extend_from_slice(&next().to_be_bytes());
            data.extend_from_slice(&next().to_be_bytes());
            let comps = if function { 1 } else { 3 };
            for _ in 0..comps {
                data.push(next() as u8);
            }
        }
        let (cs, decode, func) = if function {
            (
                "/DeviceRGB",
                "[-50 150 -50 150 0 1]",
                "/Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [0 0.5 1] /N 1.5 >>",
            )
        } else {
            ("/DeviceRGB", "[-50 150 -50 150 0 1 0 1 0 1]", "")
        };
        stream(
            &format!("/ShadingType 4 /ColorSpace {cs} /BitsPerCoordinate 16 /BitsPerComponent 8 /BitsPerFlag 8 /Decode {decode} {func}"),
            &data,
        )
    }

    #[test]
    fn sample_texture_matches_upstream_loop() {
        // A function-based shading with a PostScript function (object 9,
        // drawn by a failing `/Sh4 sh`), an axial one with background, and
        // two meshes.
        let function_based = b"<< /ShadingType 1 /ColorSpace /DeviceRGB /Domain [0 1 0 1] /Matrix [150 0 0 150 20 10] /Function 9 0 R >>".to_vec();
        let axial = b"<< /ShadingType 2 /ColorSpace /DeviceCMYK /Coords [10 20 180 150] /Background [0 0.2 0.5 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0 0] /C1 [0 1 0 0.3] /N 1 >> >>".to_vec();
        let ps = stream("/FunctionType 4 /Domain [0 1 0 1] /Range [0 1 0 1 0 1]", b"{ 2 copy add 2 div }");
        let doc = pdf(&[function_based, axial, mesh(false), mesh(true), ps]);

        let pdf = Pdf::new(std::sync::Arc::new(doc)).unwrap();
        let page = &pdf.pages()[0];
        let cache = InterpreterCache::new();
        let mut ctx = Context::new(
            Affine::IDENTITY,
            Rect::new(0.0, 0.0, 200.0, 200.0),
            &cache,
            page.xref(),
            InterpreterSettings::default(),
        );
        let mut device = Shadings(Vec::new());
        interpret_page(page, &mut ctx, &mut device);
        assert_eq!(device.0.len(), 4);

        let cases = [
            // Small (serial path for non-meshes) and large textures, scales
            // below and above 1, boxes starting left of / above the origin.
            (Affine::IDENTITY, Rect::new(3.0, 4.0, 40.0, 33.0), 1.0),
            (Affine::IDENTITY, Rect::new(-20.3, -10.7, 180.2, 170.9), 1.0),
            (Affine::scale(2.0), Rect::new(-40.5, -21.25, 361.0, 342.5), 0.37),
            (Affine::translate((5.5, -3.25)) * Affine::scale(0.8), Rect::new(0.0, 0.0, 160.0, 160.0), 2.5),
        ];
        for (i, s) in device.0.iter().enumerate() {
            for (c, (t, bbox, scale)) in cases.iter().enumerate() {
                let mut p = s.clone();
                p.matrix = *t * p.matrix;
                let encoded = p.encode();
                let expected = reference(&encoded, *bbox, *scale);
                let mut got = Vec::new();
                let (w, h, _) = encoded.sample_texture(*bbox, *scale, |s| got.push(s));
                assert_eq!(got.len(), w as usize * h as usize);
                // Bitwise, so NaN samples would compare too.
                let bits = |v: &[[f32; 4]]| v.iter().flatten().map(|f| f.to_bits()).collect::<Vec<_>>();
                assert!(bits(&got) == bits(&expected), "shading {i} case {c}");
            }
        }
    }
}
