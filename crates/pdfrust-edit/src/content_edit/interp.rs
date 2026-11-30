//! A content stream as objects: the operators are followed with the
//! graphics state they set (matrix, clip, colours, line style, ExtGStates,
//! text state and position, marked content), and every painting operator
//! becomes an [`Item`] with the state it is drawn in. Text is grouped into
//! lines (show operators of one text object, same font and size, one
//! baseline) and lines into paragraphs.

use std::rc::Rc;

use rustc_hash::FxHashMap;

use hayro_font::Font;

use super::fonts::{FontData, Fonts};
use super::{Abilities, ContentObject, ImageInfo, Kind, ObjectId, PageContent, Paint, Paragraph, Refusal, TextInfo};
use crate::content::{self, Op};
use crate::redact::model::{Dict, Model, Obj};
use crate::redact::{apply_m, invert, matrix_of, mul, rect_of, IDENTITY, M, R};

/// Form XObjects entered at most (nested).
pub(crate) const MAX_DEPTH: usize = 8;

// ------------------------------------------------------------------ state

/// A clipping path in effect.
#[derive(Debug, Clone)]
pub(crate) struct Clip {
    /// Unique within one interpretation (and its forms).
    pub seq: usize,
    pub path: Vec<Op>,
    /// `W` or `W*`.
    pub op: Op,
    pub ctm: M,
    /// The clip is this axis-aligned rectangle (user space).
    pub rect: Option<R>,
    pub bbox: R,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Space {
    Gray,
    Rgb,
    Cmyk,
    /// Separation, DeviceN, Indexed, Lab: its number of components.
    Other(usize),
    Pattern,
}

/// A fill or stroke colour and the operators that set it.
#[derive(Debug, Clone)]
pub(crate) struct Colour {
    pub space: Space,
    /// The space's name (DeviceRGB, ICCBased, Separation...).
    pub name: String,
    pub comps: Vec<f64>,
    /// `cs` / `scn`, `rg`, ... as they were (empty: the default colour).
    pub ops: Vec<Op>,
}

impl Colour {
    fn initial() -> Self {
        Colour { space: Space::Gray, name: "DeviceGray".into(), comps: vec![0.0], ops: Vec::new() }
    }

    pub fn paint(&self) -> Paint {
        match &self.space {
            Space::Pattern => Paint::Pattern,
            Space::Other(_) => Paint::Other { space: self.name.clone(), components: self.comps.clone() },
            s => {
                let c = |i: usize| self.comps.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0) as f32;
                let rgb = match s {
                    Space::Gray => [c(0); 3],
                    Space::Rgb => [c(0), c(1), c(2)],
                    _ => {
                        let k = c(3);
                        [(1.0 - c(0)) * (1.0 - k), (1.0 - c(1)) * (1.0 - k), (1.0 - c(2)) * (1.0 - k)]
                    }
                };
                Paint::Color { space: self.name.clone(), components: self.comps.clone(), rgb }
            }
        }
    }
}

/// The graphics state (with the text state).
#[derive(Debug, Clone)]
pub(crate) struct Gs {
    pub ctm: M,
    pub fill: Colour,
    pub stroke: Colour,
    pub lw: f64,
    pub cap: f64,
    pub join: f64,
    pub miter: f64,
    pub dash: Option<(Obj, Obj)>,
    pub ri: Option<Op>,
    pub flat: Option<Op>,
    /// ExtGState resources applied, in order.
    pub gs: Vec<Vec<u8>>,
    pub clips: Vec<Clip>,
    /// Font resource name (`None`: set by an ExtGState) and model object.
    pub font: Option<(Option<Vec<u8>>, Option<u32>)>,
    pub fs: f64,
    pub tc: f64,
    pub tw: f64,
    pub th: f64,
    pub tl: f64,
    pub tr: i64,
    pub rise: f64,
}

impl Gs {
    pub fn new(ctm: M) -> Self {
        Gs {
            ctm,
            fill: Colour::initial(),
            stroke: Colour::initial(),
            lw: 1.0,
            cap: 0.0,
            join: 0.0,
            miter: 10.0,
            dash: None,
            ri: None,
            flat: None,
            gs: Vec::new(),
            clips: Vec::new(),
            font: None,
            fs: 0.0,
            tc: 0.0,
            tw: 0.0,
            th: 1.0,
            tl: 0.0,
            tr: 0,
            rise: 0.0,
        }
    }
}

/// The text matrix, the text line matrix, and how far the text matrix is
/// from the line matrix (text space; `known`: the advances of the glyphs
/// shown since the line matrix was set are known).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TPos {
    pub tm: M,
    pub tlm: M,
    pub off: (f64, f64),
    pub known: bool,
}

impl TPos {
    fn start() -> Self {
        TPos { tm: IDENTITY, tlm: IDENTITY, off: (0.0, 0.0), known: true }
    }

    fn set_line(&mut self, tlm: M) {
        self.tlm = tlm;
        self.tm = tlm;
        self.off = (0.0, 0.0);
        self.known = true;
    }

    fn advance(&mut self, tx: f64, ty: f64) {
        self.off.0 += tx;
        self.off.1 += ty;
        self.tm = mul(&[1.0, 0.0, 0.0, 1.0, self.off.0, self.off.1], &self.tlm);
    }
}

/// A marked-content sequence.
#[derive(Debug, Clone)]
pub(crate) struct McSpan {
    pub begin: usize,
    pub end: Option<usize>,
    /// Its properties (inline or from /Properties).
    pub props: Option<Dict>,
    /// The /Properties resource name, when named.
    #[allow(dead_code)]
    pub named: Option<Vec<u8>>,
    pub mcid: Option<i64>,
    pub actual_text: bool,
    /// `/OC` (optional content).
    #[allow(dead_code)]
    pub optional: bool,
}

/// A text object.
#[derive(Debug, Clone)]
pub(crate) struct BtSpan {
    pub begin: usize,
    pub end: Option<usize>,
    /// The graphics state before its `BT` and after its `ET`.
    pub gs_before: Gs,
    pub gs_after: Option<Gs>,
}

/// One glyph of a line.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) struct Glyph {
    pub code: u32,
    pub bytes: Vec<u8>,
    pub text: String,
    /// Along the line from its start (text space).
    pub x0: f64,
    pub x1: f64,
}

/// A line of text.
#[derive(Debug, Clone)]
pub(crate) struct Line {
    /// Before its first operator, where its glyphs start, after its last.
    pub before: TPos,
    pub start: TPos,
    pub end: TPos,
    pub before_tc: f64,
    pub before_tw: f64,
    pub before_tl: f64,
    pub start_tc: f64,
    pub start_tw: f64,
    pub end_tc: f64,
    pub end_tw: f64,
    pub end_tl: f64,
    pub glyphs: Vec<Glyph>,
    pub text: String,
    /// Text space units from the start to the end.
    pub width: f64,
    pub font: Option<Rc<FontData>>,
    pub font_name: Option<Vec<u8>>,
    pub font_id: Option<u32>,
    pub vertical: bool,
    /// `TJ` adjustments inside the line (kerning, gaps).
    pub adjusted: bool,
    /// The usual gap of a word space as a `TJ` adjustment (thousandths of
    /// an em, positive), when the line has one.
    pub space_gap: Option<f64>,
    /// Text space at the start of its glyphs to user space.
    pub frame: M,
    /// Glyph box, text space: below and above the baseline.
    pub y0: f64,
    pub y1: f64,
    /// What follows the line needs its text matrix / line matrix as it was.
    pub needs_tm: bool,
    pub needs_tlm: bool,
}

/// A painted object.
#[derive(Debug, Clone)]
pub(crate) struct Item {
    pub kind: Kind,
    pub first: usize,
    pub last: usize,
    /// The state before its first operator.
    pub gs: Gs,
    /// Marked content around it (indices of `Stream::mcs`), outermost first.
    pub mcs: Vec<usize>,
    pub bt: Option<usize>,
    pub bbox: R,
    pub quad: [(f64, f64); 4],
    pub line: Option<Line>,
    pub clips_too: bool,
    pub fills: bool,
    pub strokes: bool,
    pub pattern: bool,
    /// `Do`: the resource name and model object.
    pub xobj: Option<(Vec<u8>, u32)>,
    /// A form: its matrix times the matrix it is drawn with, its /BBox.
    pub form_ctm: Option<M>,
    pub form_bbox: Option<R>,
    pub image: Option<ImageInfo>,
}

/// One interpreted content stream.
#[derive(Debug, Clone)]
pub(crate) struct Stream {
    pub ops: Vec<Op>,
    pub spans: Vec<(usize, usize)>,
    pub data: Vec<u8>,
    pub res: Dict,
    pub items: Vec<Item>,
    pub bts: Vec<BtSpan>,
    pub mcs: Vec<McSpan>,
    /// Indices of the show operators.
    pub shows: Vec<usize>,
    pub truncated: bool,
    /// A `Q` without its `q`.
    pub unbalanced: bool,
    /// `q` left open at the end.
    pub end_depth: usize,
    /// A form without resources of its own is drawn (it uses these).
    pub resourceless_form: bool,
    /// The area drawn into (crop box, or the form's box), user space.
    pub area: R,
}

/// Counter for clip identities.
#[derive(Default)]
pub(crate) struct Seq(pub usize);

impl Seq {
    fn next(&mut self) -> usize {
        self.0 += 1;
        self.0
    }
}

pub(crate) fn lookup(m: &Model<'_>, res: &Dict, cat: &[u8], name: &[u8]) -> Option<Obj> {
    let sub = m.resolve_dict(res.get(cat)?)?;
    sub.get(name).cloned()
}

fn num(o: &Obj) -> f64 {
    o.as_f64().unwrap_or(0.0)
}

fn quad_of(r: &R, m: &M) -> [(f64, f64); 4] {
    [apply_m(m, r.x0, r.y0), apply_m(m, r.x1, r.y0), apply_m(m, r.x1, r.y1), apply_m(m, r.x0, r.y1)]
}

pub(crate) fn quad_box(q: &[(f64, f64); 4]) -> R {
    let mut r = R::empty();
    for (x, y) in q {
        r.add(*x, *y);
    }
    r
}

/// The largest scale of a matrix's linear part.
pub(crate) fn scale_of(m: &M) -> f64 {
    let a = (m[0] * m[0] + m[1] * m[1]).sqrt();
    let b = (m[2] * m[2] + m[3] * m[3]).sqrt();
    a.max(b)
}

fn same_linear(a: &M, b: &M) -> bool {
    let s = scale_of(a).max(1e-9);
    (0..4).all(|i| (a[i] - b[i]).abs() <= s * 1e-6)
}

/// A colour space resource or name as a [`Space`], its name and number of
/// components.
fn space_of(m: &Model<'_>, res: &Dict, name: &[u8]) -> (Space, String, usize) {
    match name {
        b"DeviceGray" | b"G" => return (Space::Gray, "DeviceGray".into(), 1),
        b"DeviceRGB" | b"RGB" => return (Space::Rgb, "DeviceRGB".into(), 3),
        b"DeviceCMYK" | b"CMYK" => return (Space::Cmyk, "DeviceCMYK".into(), 4),
        b"Pattern" => return (Space::Pattern, "Pattern".into(), 0),
        _ => {}
    }
    let Some(cs) = lookup(m, res, b"ColorSpace", name) else { return (Space::Other(1), String::from_utf8_lossy(name).into_owned(), 1) };
    space_obj(m, m.resolve(&cs), 0)
}

fn space_obj(m: &Model<'_>, o: &Obj, depth: u32) -> (Space, String, usize) {
    if depth > 4 {
        return (Space::Other(1), "?".into(), 1);
    }
    match o {
        Obj::Name(n) => match n.as_slice() {
            b"DeviceGray" => (Space::Gray, "DeviceGray".into(), 1),
            b"DeviceRGB" => (Space::Rgb, "DeviceRGB".into(), 3),
            b"DeviceCMYK" => (Space::Cmyk, "DeviceCMYK".into(), 4),
            b"Pattern" => (Space::Pattern, "Pattern".into(), 0),
            other => (Space::Other(1), String::from_utf8_lossy(other).into_owned(), 1),
        },
        Obj::Arr(a) => {
            let kind = a.first().and_then(Obj::as_name).unwrap_or_default();
            match kind {
                b"ICCBased" => {
                    let n = a.get(1).and_then(|s| m.resolve_dict(s)).and_then(|d| d.get(b"N")).map(|v| num(m.resolve(v))).unwrap_or(0.0) as usize;
                    let sp = match n {
                        1 => Space::Gray,
                        3 => Space::Rgb,
                        4 => Space::Cmyk,
                        _ => Space::Other(n.max(1)),
                    };
                    (sp, "ICCBased".into(), n.max(1))
                }
                b"CalGray" => (Space::Gray, "CalGray".into(), 1),
                b"CalRGB" => (Space::Rgb, "CalRGB".into(), 3),
                b"Lab" => (Space::Other(3), "Lab".into(), 3),
                b"Separation" => (Space::Other(1), "Separation".into(), 1),
                b"DeviceN" => {
                    let n = a.get(1).and_then(|o| m.resolve_arr(o)).map_or(1, <[Obj]>::len);
                    (Space::Other(n), "DeviceN".into(), n)
                }
                b"Indexed" | b"I" => (Space::Other(1), "Indexed".into(), 1),
                b"Pattern" => (Space::Pattern, "Pattern".into(), 0),
                _ => (Space::Other(1), String::from_utf8_lossy(kind).into_owned(), 1),
            }
        }
        Obj::Ref(_) => space_obj(m, m.resolve(o), depth + 1),
        _ => (Space::Other(1), "?".into(), 1),
    }
}

/// A line being collected.
struct Open {
    item: Item,
    line: Line,
}

/// Interpret `data` drawn with resources `res`, starting from state `gs`,
/// into `area` (user space).
pub(crate) fn interpret<'a>(m: &Model<'a>, fonts: &mut Fonts<'a>, seq: &mut Seq, data: Vec<u8>, res: Dict, gs: Gs, area: R) -> Stream {
    let (parsed, spans) = content::parse_spans(&data);
    let truncated = parsed.error.is_some();
    let ops = parsed.ops;
    let mut s = Stream {
        ops: Vec::new(),
        spans,
        data,
        res,
        items: Vec::new(),
        bts: Vec::new(),
        mcs: Vec::new(),
        shows: Vec::new(),
        truncated,
        unbalanced: false,
        end_depth: 0,
        resourceless_form: false,
        area,
    };
    let mut g = gs;
    let mut stack: Vec<Gs> = Vec::new();
    let mut tpos = TPos::start();
    let mut in_text: Option<usize> = None;
    let mut path: Vec<Op> = Vec::new();
    let mut path_first: Option<usize> = None;
    let mut path_box = R::empty();
    let mut clip_op: Option<Op> = None;
    let mut mc_stack: Vec<usize> = Vec::new();
    let mut open: Option<Open> = None;

    let close = |open: &mut Option<Open>, s: &mut Stream| {
        if let Some(o) = open.take() {
            let mut item = o.item;
            let mut line = o.line;
            line.text = line_text(&line);
            let q = [(0.0, line.y0), (line.width.max(0.0), line.y0), (line.width.max(0.0), line.y1), (0.0, line.y1)];
            let quad = q.map(|(x, y)| apply_m(&line.frame, x, y));
            item.quad = quad;
            item.bbox = quad_box(&quad);
            item.line = Some(line);
            s.items.push(item);
        }
    };

    for (i, op) in ops.iter().enumerate() {
        let name = op.op.as_slice();
        // An open line goes on only with show and positioning operators.
        let continues = matches!(name, b"Tj" | b"TJ" | b"Td" | b"TD" | b"Tm" | b"T*");
        if !continues {
            close(&mut open, &mut s);
        }
        match name {
            b"q" => stack.push(g.clone()),
            b"Q" => match stack.pop() {
                Some(p) => g = p,
                None => s.unbalanced = true,
            },
            b"cm" if op.operands.len() == 6 => {
                let n = [op.num(0), op.num(1), op.num(2), op.num(3), op.num(4), op.num(5)];
                g.ctm = mul(&n, &g.ctm);
            }
            b"w" => g.lw = op.num(0),
            b"J" => g.cap = op.num(0),
            b"j" => g.join = op.num(0),
            b"M" => g.miter = op.num(0),
            b"d" if op.operands.len() == 2 => g.dash = Some((op.operands[0].clone(), op.operands[1].clone())),
            b"ri" => g.ri = Some(op.clone()),
            b"i" => g.flat = Some(op.clone()),
            b"gs" => ext_gstate(m, &s.res, &mut g, op),
            b"cs" | b"CS" => {
                let (sp, nm, n) = op.last_name().map(|n| space_of(m, &s.res, n)).unwrap_or((Space::Other(1), "?".into(), 1));
                let comps = match sp {
                    Space::Cmyk => vec![0.0, 0.0, 0.0, 1.0],
                    Space::Other(_) if nm == "Separation" || nm == "DeviceN" => vec![1.0; n],
                    _ => vec![0.0; n],
                };
                let c = Colour { space: sp, name: nm, comps, ops: vec![op.clone()] };
                if name == b"cs" {
                    g.fill = c;
                } else {
                    g.stroke = c;
                }
            }
            b"sc" | b"scn" | b"SC" | b"SCN" => {
                let c = if name[0] == b's' { &mut g.fill } else { &mut g.stroke };
                c.comps = op.operands.iter().filter_map(Obj::as_f64).collect();
                c.ops.retain(|o| o.is(b"cs") || o.is(b"CS"));
                c.ops.truncate(1);
                c.ops.push(op.clone());
            }
            b"g" | b"rg" | b"k" | b"G" | b"RG" | b"K" => {
                let (sp, nm) = match name {
                    b"g" | b"G" => (Space::Gray, "DeviceGray"),
                    b"rg" | b"RG" => (Space::Rgb, "DeviceRGB"),
                    _ => (Space::Cmyk, "DeviceCMYK"),
                };
                let c = Colour { space: sp, name: nm.into(), comps: op.operands.iter().filter_map(Obj::as_f64).collect(), ops: vec![op.clone()] };
                if name[0].is_ascii_lowercase() {
                    g.fill = c;
                } else {
                    g.stroke = c;
                }
            }
            // Paths.
            b"m" | b"l" | b"c" | b"v" | b"y" | b"re" | b"h" => {
                path_first.get_or_insert(i);
                let pts: Vec<(f64, f64)> = match name {
                    b"re" => {
                        let (x, y, w, h) = (op.num(0), op.num(1), op.num(2), op.num(3));
                        vec![(x, y), (x + w, y), (x, y + h), (x + w, y + h)]
                    }
                    b"h" => Vec::new(),
                    _ => op.operands.chunks_exact(2).map(|c| (num(&c[0]), num(&c[1]))).collect(),
                };
                for (x, y) in pts {
                    let (a, b) = apply_m(&g.ctm, x, y);
                    path_box.add(a, b);
                }
                path.push(op.clone());
            }
            b"W" | b"W*" => clip_op = Some(op.clone()),
            b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"n" => {
                let first = path_first.take().unwrap_or(i);
                let p = std::mem::take(&mut path);
                let bbox = std::mem::replace(&mut path_box, R::empty());
                let clip = clip_op.take();
                let paints = name != b"n";
                if paints {
                    let strokes = matches!(name, b"S" | b"s" | b"B" | b"B*" | b"b" | b"b*");
                    let fills = !matches!(name, b"S" | b"s");
                    let bbox = if strokes { bbox.grow((g.lw.abs() * scale_of(&g.ctm)).max(1.0) / 2.0) } else { bbox };
                    let pattern = (fills && g.fill.space == Space::Pattern) || (strokes && g.stroke.space == Space::Pattern);
                    let quad = [(bbox.x0, bbox.y0), (bbox.x1, bbox.y0), (bbox.x1, bbox.y1), (bbox.x0, bbox.y1)];
                    s.items.push(Item {
                        kind: Kind::Path,
                        first,
                        last: i,
                        gs: g.clone(),
                        mcs: mc_stack.clone(),
                        bt: None,
                        bbox,
                        quad,
                        line: None,
                        clips_too: clip.is_some(),
                        fills,
                        strokes,
                        pattern,
                        xobj: None,
                        form_ctm: None,
                        form_bbox: None,
                        image: None,
                    });
                }
                if let Some(c) = clip {
                    let rect = rect_clip(&p, &g.ctm);
                    g.clips.push(Clip { seq: seq.next(), path: p, op: c, ctm: g.ctm, rect, bbox });
                }
            }
            // Text.
            b"BT" => {
                tpos = TPos::start();
                in_text = Some(s.bts.len());
                s.bts.push(BtSpan { begin: i, end: None, gs_before: g.clone(), gs_after: None });
            }
            b"ET" => {
                if let Some(b) = in_text.take() {
                    s.bts[b].end = Some(i);
                    s.bts[b].gs_after = Some(g.clone());
                }
            }
            b"Tc" => g.tc = op.num(0),
            b"Tw" => g.tw = op.num(0),
            b"Tz" => g.th = op.num(0) / 100.0,
            b"TL" => g.tl = op.num(0),
            b"Tr" => g.tr = op.num(0) as i64,
            b"Ts" => g.rise = op.num(0),
            b"Tf" => {
                let n = op.operands.first().and_then(Obj::as_name).map(<[u8]>::to_vec);
                let id = n.as_ref().and_then(|n| lookup(m, &s.res, b"Font", n)).and_then(|o| o.as_ref_id());
                g.font = Some((n, id));
                g.fs = op.num(1);
            }
            b"Td" | b"TD" => {
                if name == b"TD" {
                    g.tl = -op.num(1);
                }
                let t = mul(&[1.0, 0.0, 0.0, 1.0, op.num(0), op.num(1)], &tpos.tlm);
                tpos.set_line(t);
            }
            b"Tm" if op.operands.len() == 6 => tpos.set_line([op.num(0), op.num(1), op.num(2), op.num(3), op.num(4), op.num(5)]),
            b"T*" => {
                let t = mul(&[1.0, 0.0, 0.0, 1.0, 0.0, -g.tl], &tpos.tlm);
                tpos.set_line(t);
            }
            b"Tj" | b"TJ" | b"'" | b"\"" => {
                s.shows.push(i);
                let before = tpos;
                let (btc, btw, btl) = (g.tc, g.tw, g.tl);
                let gs_before = g.clone();
                let items: Vec<Obj> = match name {
                    b"TJ" => match op.operands.first() {
                        Some(Obj::Arr(a)) => a.clone(),
                        _ => Vec::new(),
                    },
                    b"\"" => {
                        g.tw = op.num(0);
                        g.tc = op.num(1);
                        let t = mul(&[1.0, 0.0, 0.0, 1.0, 0.0, -g.tl], &tpos.tlm);
                        tpos.set_line(t);
                        op.operands.get(2).cloned().into_iter().collect()
                    }
                    b"'" => {
                        let t = mul(&[1.0, 0.0, 0.0, 1.0, 0.0, -g.tl], &tpos.tlm);
                        tpos.set_line(t);
                        op.operands.first().cloned().into_iter().collect()
                    }
                    _ => op.operands.first().cloned().into_iter().collect(),
                };
                let (font_name, font_id) = g.font.clone().unwrap_or((None, None));
                let loaded = font_id.and_then(|id| fonts.get(m, id));
                let fd: Option<Rc<FontData>> = loaded.as_ref().map(|l| l.1.clone());
                let start = tpos;
                let shown = show(&g, &mut tpos, &items, loaded.as_ref().and_then(|l| l.0.as_ref()));
                // Does it go on the open line?
                let joins = open.as_ref().is_some_and(|o| {
                    let l = &o.line;
                    if !(matches!(name, b"Tj" | b"TJ"))
                        || l.font_name != font_name
                        || l.font_id != font_id
                        || o.item.gs.fs != g.fs
                        || o.item.gs.th != g.th
                        || o.item.gs.rise != g.rise
                        || o.item.gs.tr != g.tr
                        || !same_linear(&start.tm, &l.start.tm)
                    {
                        return false;
                    }
                    let Some(inv) = invert(&l.frame) else { return false };
                    let u = apply_m(&mul(&start.tm, &g.ctm), 0.0, 0.0);
                    let (x, y) = apply_m(&inv, u.0, u.1);
                    let em = g.fs.abs().max(1e-9);
                    !l.vertical && y.abs() <= 0.02 * em && x >= l.width - 0.25 * em && x <= l.width + em
                });
                if !joins {
                    close(&mut open, &mut s);
                    let frame = mul(&start.tm, &g.ctm);
                    let (asc, desc) = fd.as_ref().map_or((0.75, -0.25), |f| (f.asc / 1000.0, f.desc / 1000.0));
                    let item = Item {
                        kind: Kind::Text,
                        first: i,
                        last: i,
                        gs: gs_before,
                        mcs: mc_stack.clone(),
                        bt: in_text,
                        bbox: R::empty(),
                        quad: [(0.0, 0.0); 4],
                        line: None,
                        clips_too: false,
                        fills: matches!(g.tr, 0 | 2 | 4 | 6),
                        strokes: matches!(g.tr, 1 | 2 | 5 | 6),
                        pattern: (matches!(g.tr, 0 | 2 | 4 | 6) && g.fill.space == Space::Pattern)
                            || (matches!(g.tr, 1 | 2 | 5 | 6) && g.stroke.space == Space::Pattern),
                        xobj: None,
                        form_ctm: None,
                        form_bbox: None,
                        image: None,
                    };
                    let line = Line {
                        before,
                        start,
                        end: start,
                        before_tc: btc,
                        before_tw: btw,
                        before_tl: btl,
                        start_tc: g.tc,
                        start_tw: g.tw,
                        end_tc: g.tc,
                        end_tw: g.tw,
                        end_tl: g.tl,
                        glyphs: Vec::new(),
                        text: String::new(),
                        width: 0.0,
                        vertical: fd.as_ref().is_some_and(|f| !f.horizontal),
                        font: fd.clone(),
                        font_name: font_name.clone(),
                        font_id,
                        adjusted: false,
                        space_gap: None,
                        frame,
                        y0: desc * g.fs + g.rise,
                        y1: asc * g.fs + g.rise,
                        needs_tm: false,
                        needs_tlm: false,
                    };
                    open = Some(Open { item, line });
                }
                let o = open.as_mut().expect("open line");
                let inv = invert(&o.line.frame);
                let to_line = |t: &M, x: f64| -> f64 {
                    let u = apply_m(&mul(t, &g.ctm), x, 0.0);
                    inv.map_or(0.0, |iv| apply_m(&iv, u.0, u.1).0)
                };
                // Glyph extents along the line.
                let mut gap_sum = (0.0, 0usize);
                for gl in shown.glyphs {
                    let x0 = to_line(&gl.tm, 0.0);
                    let x1 = x0 + gl.width * g.fs * g.th / 1000.0;
                    if let Some(gap) = gl.gap_before {
                        if gap > 150.0 {
                            gap_sum.0 += gap;
                            gap_sum.1 += 1;
                        }
                    }
                    o.line.glyphs.push(Glyph { code: gl.code, bytes: gl.bytes, text: gl.text, x0, x1 });
                }
                if gap_sum.1 > 0 {
                    o.line.space_gap = Some(gap_sum.0 / gap_sum.1 as f64);
                }
                o.line.adjusted |= shown.numbers;
                o.line.end = tpos;
                o.line.end_tc = g.tc;
                o.line.end_tw = g.tw;
                o.line.end_tl = g.tl;
                o.line.width = o.line.width.max(to_line(&tpos.tm, 0.0));
                o.item.last = i;
            }
            b"Do" => {
                if let Some(it) = x_object(m, &s, &g, &mc_stack, op, i) {
                    if it.kind == Kind::Form && it.form_ctm.is_some() {
                        let id = it.xobj.as_ref().map(|x| x.1).unwrap_or(0);
                        if m.dict(id).is_some_and(|d| !d.contains(b"Resources")) {
                            s.resourceless_form = true;
                        }
                    }
                    s.items.push(it);
                }
            }
            b"BI" => {
                let unit = R { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 };
                let quad = quad_of(&unit, &g.ctm);
                let d = op.inline.as_ref().map(|im| im.dict.clone()).unwrap_or_default();
                let get = |a: &[u8], b: &[u8]| d.get(a).or_else(|| d.get(b)).and_then(Obj::as_f64).unwrap_or(0.0);
                let stencil = matches!(d.get(b"IM").or_else(|| d.get(b"ImageMask")), Some(Obj::Bool(true)));
                let filters = filter_names(d.get(b"F").or_else(|| d.get(b"Filter")));
                s.items.push(Item {
                    kind: Kind::InlineImage,
                    first: i,
                    last: i,
                    gs: g.clone(),
                    mcs: mc_stack.clone(),
                    bt: None,
                    bbox: quad_box(&quad),
                    quad,
                    line: None,
                    clips_too: false,
                    fills: stencil,
                    strokes: false,
                    pattern: stencil && g.fill.space == Space::Pattern,
                    xobj: None,
                    form_ctm: None,
                    form_bbox: None,
                    image: Some(ImageInfo { width: get(b"W", b"Width") as u32, height: get(b"H", b"Height") as u32, stencil, soft_mask: false, filters }),
                });
            }
            b"sh" => {
                let bbox = op
                    .last_name()
                    .and_then(|n| lookup(m, &s.res, b"Shading", n))
                    .and_then(|o| m.resolve_dict(&o).and_then(|d| rect_of(m, d.get(b"BBox"))))
                    .map(|b| b.map(&g.ctm));
                let mut b = bbox.unwrap_or(s.area);
                for c in &g.clips {
                    b = intersect(&b, &c.bbox);
                }
                let quad = [(b.x0, b.y0), (b.x1, b.y0), (b.x1, b.y1), (b.x0, b.y1)];
                s.items.push(Item {
                    kind: Kind::Shading,
                    first: i,
                    last: i,
                    gs: g.clone(),
                    mcs: mc_stack.clone(),
                    bt: None,
                    bbox: b,
                    quad,
                    line: None,
                    clips_too: false,
                    fills: false,
                    strokes: false,
                    pattern: false,
                    xobj: None,
                    form_ctm: None,
                    form_bbox: None,
                    image: None,
                });
            }
            b"BMC" | b"BDC" => {
                let props: Option<Dict> = match op.operands.get(1) {
                    Some(Obj::Dict(d)) => Some(d.clone()),
                    Some(Obj::Name(n)) => lookup(m, &s.res, b"Properties", n).and_then(|o| m.resolve_dict(&o).cloned()),
                    _ => None,
                };
                let named = match op.operands.get(1) {
                    Some(Obj::Name(n)) => Some(n.clone()),
                    _ => None,
                };
                let tag = op.operands.first().and_then(Obj::as_name).unwrap_or_default();
                let mcid = props.as_ref().and_then(|p| p.get(b"MCID")).and_then(Obj::as_f64).map(|v| v as i64);
                let actual_text = props.as_ref().is_some_and(|p| p.contains(b"ActualText"));
                mc_stack.push(s.mcs.len());
                s.mcs.push(McSpan { begin: i, end: None, props, named, mcid, actual_text, optional: tag == b"OC" });
            }
            b"EMC" => {
                if let Some(k) = mc_stack.pop() {
                    s.mcs[k].end = Some(i);
                }
            }
            _ => {}
        }
    }
    close(&mut open, &mut s);
    s.end_depth = stack.len();
    s.ops = ops;
    // What follows each line needs of its text position.
    for it in &mut s.items {
        if let Some(l) = &mut it.line {
            let (tm, tlm) = needs_after(&s.ops, it.last);
            l.needs_tm = tm;
            l.needs_tlm = tlm;
        }
    }
    s
}

/// After operator `last` of a line: whether a later operator of the text
/// object depends on the text matrix (a show without new position first)
/// or on the line matrix (a relative move).
fn needs_after(ops: &[Op], last: usize) -> (bool, bool) {
    for op in &ops[last + 1..] {
        match op.op.as_slice() {
            b"Tj" | b"TJ" => return (true, true),
            b"'" | b"\"" | b"Td" | b"TD" | b"T*" => return (false, true),
            b"Tm" | b"ET" | b"BT" => return (false, false),
            _ => {}
        }
    }
    (false, false)
}

fn intersect(a: &R, b: &R) -> R {
    R { x0: a.x0.max(b.x0), y0: a.y0.max(b.y0), x1: a.x1.min(b.x1), y1: a.y1.min(b.y1) }
}

fn filter_names(o: Option<&Obj>) -> Vec<String> {
    match o {
        Some(Obj::Name(n)) => vec![String::from_utf8_lossy(n).into_owned()],
        Some(Obj::Arr(a)) => a.iter().filter_map(Obj::as_name).map(|n| String::from_utf8_lossy(n).into_owned()).collect(),
        _ => Vec::new(),
    }
}

/// A clip path that is an axis-aligned rectangle in user space.
fn rect_clip(path: &[Op], ctm: &M) -> Option<R> {
    let axis = (ctm[1].abs() < 1e-9 && ctm[2].abs() < 1e-9) || (ctm[0].abs() < 1e-9 && ctm[3].abs() < 1e-9);
    if !axis {
        return None;
    }
    let pts: Vec<(f64, f64)> = match path {
        [r] if r.is(b"re") => {
            let (x, y, w, h) = (r.num(0), r.num(1), r.num(2), r.num(3));
            vec![(x, y), (x + w, y + h)]
        }
        [m0, l1, l2, l3, rest @ ..] if m0.is(b"m") && l1.is(b"l") && l2.is(b"l") && l3.is(b"l") && rest.iter().all(|o| o.is(b"h") || o.is(b"l")) => {
            let p: Vec<(f64, f64)> = [m0, l1, l2, l3].iter().map(|o| (o.num(0), o.num(1))).collect();
            // Every edge along an axis.
            let ok = (0..4).all(|k| {
                let (a, b) = (p[k], p[(k + 1) % 4]);
                (a.0 - b.0).abs() < 1e-9 || (a.1 - b.1).abs() < 1e-9
            });
            if !ok || rest.iter().any(|o| o.is(b"l") && ((o.num(0), o.num(1)) != p[0])) {
                return None;
            }
            p
        }
        _ => return None,
    };
    let mut r = R::empty();
    for (x, y) in pts {
        let (a, b) = apply_m(ctm, x, y);
        r.add(a, b);
    }
    (!r.is_empty()).then_some(r)
}

fn ext_gstate(m: &Model<'_>, res: &Dict, g: &mut Gs, op: &Op) {
    let Some(name) = op.last_name() else { return };
    g.gs.push(name.to_vec());
    let Some(d) = lookup(m, res, b"ExtGState", name).and_then(|o| m.resolve_dict(&o).cloned()) else { return };
    let f = |k: &[u8]| d.get(k).map(|o| m.resolve(o)).and_then(Obj::as_f64);
    if let Some(v) = f(b"LW") {
        g.lw = v;
    }
    if let Some(v) = f(b"LC") {
        g.cap = v;
    }
    if let Some(v) = f(b"LJ") {
        g.join = v;
    }
    if let Some(v) = f(b"ML") {
        g.miter = v;
    }
    if let Some(Obj::Arr(a)) = d.get(b"D").map(|o| m.resolve(o)) {
        if a.len() == 2 {
            g.dash = Some((m.resolve(&a[0]).clone(), m.resolve(&a[1]).clone()));
        }
    }
    if let Some(Obj::Arr(a)) = d.get(b"Font").map(|o| m.resolve(o)) {
        if let (Some(id), Some(size)) = (a.first().and_then(Obj::as_ref_id), a.get(1).and_then(Obj::as_f64)) {
            g.font = Some((None, Some(id)));
            g.fs = size;
        }
    }
}

fn x_object(m: &Model<'_>, s: &Stream, g: &Gs, mcs: &[usize], op: &Op, i: usize) -> Option<Item> {
    let name = op.last_name()?.to_vec();
    let id = lookup(m, &s.res, b"XObject", &name).and_then(|o| o.as_ref_id())?;
    let d = m.dict(id)?;
    let mut it = Item {
        kind: Kind::Image,
        first: i,
        last: i,
        gs: g.clone(),
        mcs: mcs.to_vec(),
        bt: None,
        bbox: R::empty(),
        quad: [(0.0, 0.0); 4],
        line: None,
        clips_too: false,
        fills: false,
        strokes: false,
        pattern: false,
        xobj: Some((name, id)),
        form_ctm: None,
        form_bbox: None,
        image: None,
    };
    match d.name(b"Subtype") {
        Some(b"Image") => {
            let unit = R { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 };
            it.quad = quad_of(&unit, &g.ctm);
            let stencil = matches!(d.get(b"ImageMask"), Some(Obj::Bool(true)));
            let n = |k: &[u8]| d.get(k).map(|o| m.resolve(o)).and_then(Obj::as_f64).unwrap_or(0.0) as u32;
            it.image = Some(ImageInfo {
                width: n(b"Width"),
                height: n(b"Height"),
                stencil,
                soft_mask: d.contains(b"SMask") || d.contains(b"SMaskInData"),
                filters: filter_names(d.get(b"Filter").map(|o| m.resolve(o))),
            });
            it.fills = stencil;
            it.pattern = stencil && g.fill.space == Space::Pattern;
        }
        Some(b"Form") => {
            it.kind = Kind::Form;
            let fm = mul(&matrix_of(m, d.get(b"Matrix")), &g.ctm);
            let bb = rect_of(m, d.get(b"BBox"));
            let b = bb.unwrap_or(R { x0: 0.0, y0: 0.0, x1: 0.0, y1: 0.0 });
            it.quad = quad_of(&b, &fm);
            it.form_ctm = Some(fm);
            it.form_bbox = bb;
        }
        _ => return None,
    }
    it.bbox = quad_box(&it.quad);
    Some(it)
}

// ----------------------------------------------------------------- text

pub(crate) struct ShownGlyph {
    pub code: u32,
    pub bytes: Vec<u8>,
    pub text: String,
    /// Text matrix at its origin.
    pub tm: M,
    /// Advance width (thousandths of an em).
    pub width: f64,
    /// A `TJ` adjustment just before it (thousandths, positive: a gap).
    pub gap_before: Option<f64>,
}

pub(crate) struct Shown {
    pub glyphs: Vec<ShownGlyph>,
    pub numbers: bool,
}

/// The glyphs of a show operator's strings, advancing `tpos`.
fn show(g: &Gs, tpos: &mut TPos, items: &[Obj], font: Option<&Font<'_>>) -> Shown {
    let horizontal = font.is_none_or(|f| f.is_horizontal());
    let mut out = Shown { glyphs: Vec::new(), numbers: false };
    let mut gap: Option<f64> = None;
    for item in items {
        match item {
            Obj::Str(bytes) => {
                let mut i = 0;
                while i < bytes.len() {
                    let (code, len) = match font {
                        Some(f) => f.read_code(bytes, i),
                        None => (u32::from(bytes[i]), 1),
                    };
                    let len = len.clamp(1, bytes.len() - i);
                    let adv = font.map(|f| f.code_advance(code));
                    let ws = if code == 32 && len == 1 { g.tw } else { 0.0 };
                    let a = match adv {
                        Some(v) => {
                            if horizontal {
                                v.x
                            } else {
                                v.y
                            }
                        }
                        None => 0.0,
                    };
                    let text = font.map(|f| super::fonts::unicode(f, code)).unwrap_or_else(|| "\u{fffd}".into());
                    out.glyphs.push(ShownGlyph {
                        code,
                        bytes: bytes[i..i + len].to_vec(),
                        text,
                        tm: tpos.tm,
                        width: if horizontal { a } else { 0.0 },
                        gap_before: gap.take(),
                    });
                    let base = a / 1000.0 * g.fs + g.tc + ws;
                    if horizontal {
                        tpos.advance(base * g.th, 0.0);
                    } else {
                        tpos.advance(0.0, base);
                    }
                    if font.is_none() {
                        tpos.known = false;
                    }
                    i += len;
                }
            }
            o => {
                let n = o.as_f64().unwrap_or(0.0);
                if n != 0.0 {
                    out.numbers = true;
                    gap = Some(-n);
                }
                let d = -n / 1000.0 * g.fs;
                if horizontal {
                    tpos.advance(d * g.th, 0.0);
                } else {
                    tpos.advance(0.0, d);
                }
            }
        }
    }
    out
}

/// A line's text: its glyphs' Unicode, a space where the line has a gap
/// of a fifth of an em or more and no space of its own.
fn line_text(l: &Line) -> String {
    let em = (l.y1 - l.y0).abs().max(1e-9) * 0.8;
    let mut s = String::new();
    let mut last_end: Option<f64> = None;
    for g in &l.glyphs {
        if let Some(e) = last_end {
            if g.x0 - e > 0.2 * em && !s.ends_with(' ') && g.text != " " {
                s.push(' ');
            }
        }
        s.push_str(&g.text);
        last_end = Some(g.x1.max(g.x0));
    }
    s
}

// --------------------------------------------------------------- listing

/// The page's content, resources and area.
pub(crate) fn page_stream<'a>(m: &Model<'a>, fonts: &mut Fonts<'a>, seq: &mut Seq, page: usize) -> Result<Stream, Refusal> {
    let data = m.page_content(page).ok_or(Refusal::Unreadable)?;
    let pd = m.page_dict(page).ok_or(Refusal::NotFound)?;
    let res = pd.get(b"Resources").and_then(|r| m.resolve_dict(r)).cloned().unwrap_or_default();
    let area = crop_of(m, page);
    Ok(interpret(m, fonts, seq, data, res, Gs::new(IDENTITY), area))
}

/// The crop box of a page (within its media box).
pub(crate) fn crop_of(m: &Model<'_>, page: usize) -> R {
    let pd = m.page_dict(page);
    let media = pd.and_then(|d| rect_of(m, d.get(b"MediaBox"))).unwrap_or(R { x0: 0.0, y0: 0.0, x1: 612.0, y1: 792.0 });
    match pd.and_then(|d| rect_of(m, d.get(b"CropBox"))) {
        Some(c) => {
            let r = intersect(&c, &media);
            if r.is_empty() { media } else { r }
        }
        None => media,
    }
}

/// The content of form `item` of `parent` (as drawn there).
pub(crate) fn form_stream<'a>(m: &Model<'a>, fonts: &mut Fonts<'a>, seq: &mut Seq, parent: &Stream, item: &Item) -> Result<Stream, Refusal> {
    let (_, id) = item.xobj.clone().ok_or(Refusal::WrongKind)?;
    let d = m.dict(id).ok_or(Refusal::NotFound)?;
    let data = m.decoded(id).ok_or(Refusal::Unreadable)?;
    let res = match d.get(b"Resources").and_then(|r| m.resolve_dict(r)) {
        Some(r) => r.clone(),
        None => parent.res.clone(),
    };
    let fctm = item.form_ctm.unwrap_or(item.gs.ctm);
    let mut gs = item.gs.clone();
    gs.ctm = fctm;
    let mut area = parent.area;
    if let Some(bb) = item.form_bbox {
        let ub = bb.map(&fctm);
        let rect = (fctm[1].abs() < 1e-9 && fctm[2].abs() < 1e-9 || fctm[0].abs() < 1e-9 && fctm[3].abs() < 1e-9).then_some(ub);
        let path = vec![Op::new(b"re", vec![Obj::Real(bb.x0), Obj::Real(bb.y0), Obj::Real(bb.x1 - bb.x0), Obj::Real(bb.y1 - bb.y0)])];
        gs.clips.push(Clip { seq: seq.next(), path, op: Op::new(b"W", Vec::new()), ctm: fctm, rect, bbox: ub });
        area = intersect(&area, &ub);
    }
    Ok(interpret(m, fonts, seq, data, res, gs, area))
}

/// The stream an id's object is in, from the page down through its forms:
/// every stream on the way (the page first) and the object's index in the
/// last.
pub(crate) fn resolve<'a>(m: &Model<'a>, fonts: &mut Fonts<'a>, seq: &mut Seq, page: usize, id: &ObjectId) -> Result<(Vec<Stream>, usize), Refusal> {
    let mut streams = vec![page_stream(m, fonts, seq, page)?];
    for (k, &op) in id.0.iter().enumerate() {
        let s = streams.last().expect("stream");
        let idx = s.items.iter().position(|it| it.first == op as usize).ok_or(Refusal::NotFound)?;
        if k + 1 == id.0.len() {
            return Ok((streams, idx));
        }
        if streams.len() > MAX_DEPTH {
            return Err(Refusal::TooDeep);
        }
        let it = &s.items[idx];
        if it.kind != Kind::Form {
            return Err(Refusal::NotFound);
        }
        let f = form_stream(m, fonts, seq, s, it)?;
        streams.push(f);
    }
    Err(Refusal::NotFound)
}

/// [`super::list`].
pub(crate) fn list_page(m: &Model<'_>, page: usize, inside: Option<&ObjectId>) -> Result<PageContent, Refusal> {
    let mut fonts = Fonts::new();
    let mut seq = Seq::default();
    let refs = super::ref_counts(m);
    let (stream, prefix, uses) = match inside {
        None => (page_stream(m, &mut fonts, &mut seq, page)?, Vec::new(), 1),
        Some(id) => {
            let (mut streams, idx) = resolve(m, &mut fonts, &mut seq, page, id)?;
            let parent = streams.pop().expect("stream");
            let it = &parent.items[idx];
            if it.kind != Kind::Form {
                return Err(Refusal::WrongKind);
            }
            if streams.len() + 1 > MAX_DEPTH {
                return Err(Refusal::TooDeep);
            }
            let uses = form_uses(&parent, it, &refs);
            (form_stream(m, &mut fonts, &mut seq, &parent, it)?, id.0.clone(), uses)
        }
    };
    let paragraphs = paragraphs(&stream, uses > 1);
    let mut para_of: FxHashMap<usize, usize> = FxHashMap::default();
    for (k, p) in paragraphs.iter().enumerate() {
        for &l in &p.lines {
            para_of.insert(l, k);
        }
    }
    let mut objects = Vec::new();
    for (z, it) in stream.items.iter().enumerate() {
        let mut idv = prefix.clone();
        idv.push(it.first as u32);
        let id = ObjectId(idv);
        let can = abilities(&stream, it, para_of.get(&z).map(|&p| &paragraphs[p]));
        let text = it.line.as_ref().map(|l| {
            let fd = l.font.as_deref();
            let own = l.font_id.and_then(|fid| fonts.encoder(fid)).is_some_and(|e| e.covers(&l.text));
            let to_user = |x: f64| apply_m(&l.frame, x, 0.0);
            let s0 = to_user(0.0);
            let s1 = to_user(l.width);
            let dir = apply_m(&[l.frame[0], l.frame[1], l.frame[2], l.frame[3], 0.0, 0.0], 1.0, 0.0);
            let unit = scale_x(&l.frame);
            TextInfo {
                text: l.text.clone(),
                font_resource: l.font_name.as_deref().map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_default(),
                base_font: fd.map(|f| f.base.clone()).unwrap_or_default(),
                font_subtype: fd.map(|f| String::from_utf8_lossy(&f.subtype).into_owned()).unwrap_or_default(),
                embedded: fd.is_some_and(|f| f.embedded),
                size: it.gs.fs,
                em: (it.gs.fs * scale_y(&l.frame)).abs(),
                start: [s0.0, s0.1],
                end: [s1.0, s1.1],
                angle: dir.1.atan2(dir.0).to_degrees(),
                invisible: it.gs.tr == 3 || it.gs.tr == 7,
                paragraph: para_of.get(&z).copied(),
                own_font_editable: own,
                room: room(&stream, z) * unit,
                width: l.width * unit,
            }
        });
        objects.push(ContentObject {
            id,
            kind: it.kind,
            z,
            bbox: it.bbox.arr(),
            quad: it.quad.map(|(x, y)| [x, y]),
            ctm: it.gs.ctm,
            clipped: !it.gs.clips.is_empty(),
            fill: it.fills.then(|| it.gs.fill.paint()),
            stroke: it.strokes.then(|| it.gs.stroke.paint()),
            text,
            image: it.image.clone(),
            form_uses: if it.kind == Kind::Form { form_uses(&stream, it, &refs) } else { 0 },
            can,
        });
    }
    let paragraphs = paragraphs
        .into_iter()
        .map(|p| Paragraph {
            lines: p.lines.iter().map(|&z| objects[z].id.clone()).collect(),
            reflow: p.reflow,
            width: p.width,
            leading: p.leading,
        })
        .collect();
    let crop = crop_of(m, page);
    Ok(PageContent {
        page,
        inside: inside.cloned(),
        objects,
        paragraphs,
        to_shown: to_shown(m, page),
        crop: crop.arr(),
        unreadable: stream.truncated,
    })
}

/// How many times the form of `it` is used: references to it in the
/// document, and its uses in this stream.
pub(crate) fn form_uses(s: &Stream, it: &Item, refs: &FxHashMap<u32, usize>) -> usize {
    let Some((name, id)) = &it.xobj else { return 0 };
    let here = s.items.iter().filter(|o| o.xobj.as_ref().is_some_and(|x| &x.0 == name)).count();
    refs.get(id).copied().unwrap_or(1).max(1) + here.saturating_sub(1)
}

pub(crate) fn scale_x(m: &M) -> f64 {
    (m[0] * m[0] + m[1] * m[1]).sqrt()
}

pub(crate) fn scale_y(m: &M) -> f64 {
    (m[2] * m[2] + m[3] * m[3]).sqrt()
}

/// User space to the page as shown (points, y down).
pub(crate) fn to_shown(m: &Model<'_>, page: usize) -> M {
    let c = crop_of(m, page);
    let rot = m.page_dict(page).and_then(|d| d.get(b"Rotate")).map(|o| m.resolve(o)).and_then(Obj::as_f64).unwrap_or(0.0) as i64;
    let (x0, y0, x1, y1) = (c.x0, c.y0, c.x1, c.y1);
    // To shown, y up; then y flipped by the shown height.
    let (up, h): (M, f64) = match rot.rem_euclid(360) {
        90 => ([0.0, -1.0, 1.0, 0.0, -y0, x1], x1 - x0),
        180 => ([-1.0, 0.0, 0.0, -1.0, x1, y1], y1 - y0),
        270 => ([0.0, 1.0, -1.0, 0.0, y1, -x0], x1 - x0),
        _ => ([1.0, 0.0, 0.0, 1.0, -x0, -y0], y1 - y0),
    };
    mul(&up, &[1.0, 0.0, 0.0, -1.0, 0.0, h])
}

/// Room for the text of line `z` along its baseline: to the next object
/// on the line or the page's edge (text space units of the line).
pub(crate) fn room(s: &Stream, z: usize) -> f64 {
    let it = &s.items[z];
    let Some(l) = &it.line else { return 0.0 };
    let Some(inv) = invert(&l.frame) else { return 0.0 };
    let (b0, b1) = (l.y0 + (l.y1 - l.y0) * 0.2, l.y1 - (l.y1 - l.y0) * 0.2);
    let mut limit = edge(&l.frame, &s.area);
    for (k, o) in s.items.iter().enumerate() {
        if k == z || o.bbox.is_empty() {
            continue;
        }
        // Its box in the line's space.
        let mut r = R::empty();
        for (x, y) in o.quad {
            let (a, b) = apply_m(&inv, x, y);
            r.add(a, b);
        }
        if r.y1 < b0 || r.y0 > b1 {
            continue;
        }
        if r.x0 >= l.width - 0.01 {
            limit = limit.min(r.x0);
        }
    }
    limit.max(l.width)
}

/// How far the baseline (x axis of `frame`, from its origin) runs inside
/// `area`.
fn edge(frame: &M, area: &R) -> f64 {
    let (ox, oy) = (frame[4], frame[5]);
    let (dx, dy) = (frame[0], frame[1]);
    let mut t1 = f64::INFINITY;
    for (o, d, lo, hi) in [(ox, dx, area.x0, area.x1), (oy, dy, area.y0, area.y1)] {
        if d.abs() < 1e-12 {
            continue;
        }
        let a = (lo - o) / d;
        let b = (hi - o) / d;
        t1 = t1.min(a.max(b));
    }
    if t1.is_finite() { t1.max(0.0) } else { 1e9 }
}

// ------------------------------------------------------------ paragraphs

pub(crate) struct Para {
    /// Item indices.
    pub lines: Vec<usize>,
    pub reflow: Result<(), Refusal>,
    /// User space.
    pub width: f64,
    pub leading: f64,
    /// Text space of the first line: the line spacing.
    pub lead_text: f64,
    /// Text space: the widest line.
    pub width_text: f64,
}

/// Lines in a row of the stream with the same font, size, colour and
/// orientation, starting at the same place along their baselines, at
/// even distances: paragraphs.
pub(crate) fn paragraphs(s: &Stream, shared_form: bool) -> Vec<Para> {
    let mut out = Vec::new();
    let mut run: Vec<usize> = Vec::new();
    let flush = |run: &mut Vec<usize>, out: &mut Vec<Para>| {
        if run.len() >= 2 {
            out.push(para_of(s, std::mem::take(run), shared_form));
        }
        run.clear();
    };
    for (z, it) in s.items.iter().enumerate() {
        let Some(l) = &it.line else {
            flush(&mut run, &mut out);
            continue;
        };
        let fits = match run.last() {
            None => true,
            Some(&p) => {
                let pi = &s.items[p];
                let pl = pi.line.as_ref().expect("line");
                let first = s.items[run[0]].line.as_ref().expect("line");
                let same = pl.font_id == l.font_id
                    && pl.font_name == l.font_name
                    && pi.gs.fs == it.gs.fs
                    && pi.gs.th == it.gs.th
                    && pi.gs.tr == it.gs.tr
                    && same_colour(&pi.gs, &it.gs)
                    && same_linear(&pl.frame, &l.frame);
                same && invert(&first.frame).is_some_and(|inv| {
                    let (x, y) = apply_m(&inv, l.frame[4], l.frame[5]);
                    let (_, py) = apply_m(&inv, pl.frame[4], pl.frame[5]);
                    let em = it.gs.fs.abs().max(1e-9);
                    let step = py - y;
                    let even = if run.len() >= 2 {
                        let (_, y1) = apply_m(&inv, s.items[run[1]].line.as_ref().expect("line").frame[4], s.items[run[1]].line.as_ref().expect("line").frame[5]);
                        let lead = -y1;
                        (step - lead).abs() <= 0.02 * em
                    } else {
                        true
                    };
                    x.abs() <= 0.05 * em && step >= 0.8 * em && step <= 3.0 * em && even
                })
            }
        };
        if !fits {
            flush(&mut run, &mut out);
        }
        run.push(z);
    }
    flush(&mut run, &mut out);
    out
}

fn same_colour(a: &Gs, b: &Gs) -> bool {
    a.fill.space == b.fill.space && a.fill.comps == b.fill.comps && a.stroke.comps == b.stroke.comps
}

fn para_of(s: &Stream, lines: Vec<usize>, shared_form: bool) -> Para {
    let first = s.items[lines[0]].line.as_ref().expect("line");
    let inv = invert(&first.frame);
    let second = s.items[lines[1]].line.as_ref().expect("line");
    let lead_text = inv.map_or(0.0, |iv| -apply_m(&iv, second.frame[4], second.frame[5]).1);
    let width_text = lines.iter().map(|&z| s.items[z].line.as_ref().map_or(0.0, |l| l.width)).fold(0.0, f64::max);
    let unit = scale_x(&first.frame);
    let lead_user = lead_text * scale_y(&first.frame);
    let mut reflow = Ok(());
    let it0 = &s.items[lines[0]];
    let fd = first.font.as_deref();
    let dir = first.frame;
    let quarter = {
        let (a, b, c, d) = (dir[0], dir[1], dir[2], dir[3]);
        let axis = (b.abs() < 1e-9 && c.abs() < 1e-9) || (a.abs() < 1e-9 && d.abs() < 1e-9);
        axis && a * d - b * c > 0.0
    };
    // The last lines of justified text end together.
    let ends: Vec<f64> = lines[..lines.len() - 1].iter().map(|&z| s.items[z].line.as_ref().map_or(0.0, |l| l.width)).collect();
    let flush_right = ends.len() >= 2 && ends.iter().all(|e| (e - ends[0]).abs() <= 0.02 * it0.gs.fs.abs().max(1e-9));
    let spaced = lines.iter().any(|&z| {
        let it = &s.items[z];
        let l = it.line.as_ref().expect("line");
        l.before_tc != 0.0 || l.end_tc != 0.0 || l.before_tw != 0.0 || l.end_tw != 0.0 || it.gs.tc != 0.0 || it.gs.tw != 0.0
    });
    let adjusted = lines.iter().any(|&z| s.items[z].line.as_ref().is_some_and(|l| l.adjusted));
    if fd.is_none_or(|f| !f.readable) {
        reflow = Err(Refusal::FontUnreadable);
    } else if fd.is_some_and(|f| f.subtype == b"Type3") {
        reflow = Err(Refusal::Type3Font);
    } else if first.vertical {
        reflow = Err(Refusal::VerticalText);
    } else if !quarter {
        reflow = Err(Refusal::RotatedText);
    } else if matches!(it0.gs.tr, 4..=7) {
        reflow = Err(Refusal::ClipText);
    } else if it0.gs.font.as_ref().is_some_and(|f| f.0.is_none()) {
        reflow = Err(Refusal::FontFromGState);
    } else if spaced || (flush_right && adjusted) {
        reflow = Err(Refusal::Justified);
    } else if shared_form {
        reflow = Err(Refusal::SharedForm);
    } else if it0.pattern {
        reflow = Err(Refusal::Pattern);
    }
    Para { lines, reflow, width: width_text * unit, leading: lead_user, lead_text, width_text }
}

// ------------------------------------------------------------ abilities

pub(crate) fn abilities(s: &Stream, it: &Item, para: Option<&Para>) -> Abilities {
    if s.truncated {
        return Abilities::none(Refusal::Unreadable);
    }
    let mut a = Abilities::none(Refusal::WrongKind);
    match it.kind {
        Kind::Text => {
            let l = it.line.as_ref().expect("line");
            let clip = matches!(it.gs.tr, 4..=7);
            let known_end = !l.needs_tm || l.end.known;
            let text_size = it.gs.fs * it.gs.th != 0.0;
            a.delete = if clip {
                Err(Refusal::ClipText)
            } else if !known_end {
                Err(Refusal::FontUnreadable)
            } else if l.needs_tm && l.end.off != (0.0, 0.0) && !text_size {
                Err(Refusal::NoTextSize)
            } else {
                Ok(())
            };
            let movable = |a: &Result<(), Refusal>| -> Result<(), Refusal> {
                a.clone()?;
                if !l.before.known && l.before.off != (0.0, 0.0) {
                    return Err(Refusal::FontUnreadable);
                }
                if l.before.off != (0.0, 0.0) && !text_size {
                    return Err(Refusal::NoTextSize);
                }
                if it.pattern {
                    return Err(Refusal::Pattern);
                }
                Ok(())
            };
            a.transform = movable(&a.delete);
            a.reorder = movable(&a.delete).and_then(|_| {
                if it.gs.font.as_ref().is_some_and(|f| f.0.is_none()) {
                    Err(Refusal::FontFromGState)
                } else {
                    Ok(())
                }
            });
            a.recolor = if clip {
                Err(Refusal::ClipText)
            } else if it.pattern {
                Err(Refusal::Pattern)
            } else {
                Ok(())
            };
            a.edit_text = a.delete.clone().and_then(|_| {
                if it.gs.font.as_ref().is_some_and(|f| f.0.is_none()) {
                    Err(Refusal::FontFromGState)
                } else if !text_size {
                    Err(Refusal::NoTextSize)
                } else if it.pattern {
                    Err(Refusal::Pattern)
                } else {
                    Ok(())
                }
            });
            a.reflow = match para {
                Some(p) => a.edit_text.clone().and(p.reflow.clone()),
                None => Err(Refusal::NotParagraph),
            };
        }
        Kind::Path => {
            a.delete = if it.clips_too { Err(Refusal::AlsoClips) } else { Ok(()) };
            a.transform = a.delete.clone().and(if it.pattern { Err(Refusal::Pattern) } else { Ok(()) });
            a.reorder = a.delete.clone();
            a.recolor = a.delete.clone().and(if it.pattern { Err(Refusal::Pattern) } else { Ok(()) });
        }
        Kind::Image | Kind::InlineImage => {
            let im = it.image.as_ref();
            a.delete = Ok(());
            a.transform = if it.pattern { Err(Refusal::Pattern) } else { Ok(()) };
            a.reorder = Ok(());
            a.recolor = if im.is_some_and(|i| i.stencil) {
                if it.pattern { Err(Refusal::Pattern) } else { Ok(()) }
            } else {
                Err(Refusal::WrongKind)
            };
            a.replace_image = if im.is_some_and(|i| i.stencil) { Err(Refusal::StencilMask) } else { Ok(()) };
            a.extract_image = match im {
                Some(i) if i.filters.iter().any(|f| matches!(f.as_str(), "JPXDecode" | "JBIG2Decode" | "CCITTFaxDecode" | "CCF")) => Err(Refusal::ImageFormat),
                Some(_) => Ok(()),
                None => Err(Refusal::ImageFormat),
            };
        }
        Kind::Shading => {
            a.delete = Ok(());
            a.transform = Ok(());
            a.reorder = Ok(());
            a.recolor = Err(Refusal::ShadingColor);
        }
        Kind::Form => {
            a.delete = Ok(());
            a.transform = Ok(());
            a.reorder = Ok(());
            a.enter = true;
        }
    }
    a
}
