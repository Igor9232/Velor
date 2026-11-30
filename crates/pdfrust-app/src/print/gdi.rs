//! Drawing a [`Plan`](super::vector::Plan) on a GDI device context: a
//! printer DC, or a memory DC with a DIB section (tests, `--print-test
//! --vector`). See `vector.rs` for what is drawn and why.
//!
//! * `GM_ADVANCED` with a world transform of 1/16: logical coordinates are
//!   1/16 device pixel (`SUB`), the precision of the driver interface.
//! * Brushes and pens are made per colour and deselected (stock objects
//!   selected back) before every `SaveDC`/`RestoreDC`, so that no saved DC
//!   state ever refers to an object that is deleted later.
//! * Every call that can fail is checked; a failure fails the job (which
//!   then abandons the spooled document, `AbortDoc`).

#![allow(clippy::upper_case_acronyms, non_snake_case)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::{null, null_mut};

use pdfrust_core::kurbo::{Affine, BezPath, PathEl, Point};
use pdfrust_scene::vector_walk::FillRule;

use super::layout::IRect;
use super::vector::{Op, TextRun};

pub type HDC = isize;
type HGDIOBJ = isize;

/// Logical units per device pixel.
pub const SUB: f64 = 16.0;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct POINT {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XFORM {
    eM11: f32,
    eM12: f32,
    eM21: f32,
    eM22: f32,
    eDx: f32,
    eDy: f32,
}

#[repr(C)]
struct BITMAPINFOHEADER {
    biSize: u32,
    biWidth: i32,
    biHeight: i32,
    biPlanes: u16,
    biBitCount: u16,
    biCompression: u32,
    biSizeImage: u32,
    biXPelsPerMeter: i32,
    biYPelsPerMeter: i32,
    biClrUsed: u32,
    biClrImportant: u32,
}

#[repr(C)]
struct LOGBRUSH {
    lbStyle: u32,
    lbColor: u32,
    lbHatch: usize,
}

#[repr(C)]
struct LOGFONTW {
    lfHeight: i32,
    lfWidth: i32,
    lfEscapement: i32,
    lfOrientation: i32,
    lfWeight: i32,
    lfItalic: u8,
    lfUnderline: u8,
    lfStrikeOut: u8,
    lfCharSet: u8,
    lfOutPrecision: u8,
    lfClipPrecision: u8,
    lfQuality: u8,
    lfPitchAndFamily: u8,
    lfFaceName: [u16; 32],
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateCompatibleDC(hdc: HDC) -> HDC;
    fn CreateDIBSection(hdc: HDC, info: *const BITMAPINFOHEADER, usage: u32, bits: *mut *mut c_void, section: isize, offset: u32) -> HGDIOBJ;
    fn SelectObject(hdc: HDC, h: HGDIOBJ) -> HGDIOBJ;
    fn DeleteObject(h: HGDIOBJ) -> i32;
    fn DeleteDC(hdc: HDC) -> i32;
    fn GetStockObject(i: i32) -> HGDIOBJ;
    fn SetGraphicsMode(hdc: HDC, mode: i32) -> i32;
    fn SetWorldTransform(hdc: HDC, xf: *const XFORM) -> i32;
    fn SetMapMode(hdc: HDC, mode: i32) -> i32;
    fn SetViewportOrgEx(hdc: HDC, x: i32, y: i32, old: *mut POINT) -> i32;
    fn SaveDC(hdc: HDC) -> i32;
    fn RestoreDC(hdc: HDC, saved: i32) -> i32;
    fn BeginPath(hdc: HDC) -> i32;
    fn EndPath(hdc: HDC) -> i32;
    fn CloseFigure(hdc: HDC) -> i32;
    fn FillPath(hdc: HDC) -> i32;
    fn StrokeAndFillPath(hdc: HDC) -> i32;
    fn MoveToEx(hdc: HDC, x: i32, y: i32, old: *mut POINT) -> i32;
    fn PolylineTo(hdc: HDC, pts: *const POINT, n: u32) -> i32;
    fn PolyBezierTo(hdc: HDC, pts: *const POINT, n: u32) -> i32;
    fn SetPolyFillMode(hdc: HDC, mode: i32) -> i32;
    fn SelectClipPath(hdc: HDC, mode: i32) -> i32;
    fn IntersectClipRect(hdc: HDC, l: i32, t: i32, r: i32, b: i32) -> i32;
    fn CreateSolidBrush(color: u32) -> HGDIOBJ;
    fn ExtCreatePen(style: u32, width: u32, brush: *const LOGBRUSH, count: u32, styles: *const u32) -> HGDIOBJ;
    fn SetStretchBltMode(hdc: HDC, mode: i32) -> i32;
    fn SetBrushOrgEx(hdc: HDC, x: i32, y: i32, old: *mut c_void) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn StretchDIBits(hdc: HDC, xd: i32, yd: i32, wd: i32, hd: i32, xs: i32, ys: i32, ws: i32, hs: i32, bits: *const c_void, info: *const BITMAPINFOHEADER, usage: u32, rop: u32) -> i32;
    fn CreateFontIndirectW(lf: *const LOGFONTW) -> HGDIOBJ;
    fn SetTextColor(hdc: HDC, color: u32) -> u32;
    fn SetBkMode(hdc: HDC, mode: i32) -> i32;
    fn SetTextAlign(hdc: HDC, align: u32) -> u32;
    #[allow(clippy::too_many_arguments)]
    fn ExtTextOutW(hdc: HDC, x: i32, y: i32, options: u32, rect: *const c_void, text: *const u16, n: u32, dx: *const i32) -> i32;
    fn GdiFlush() -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
}

const GM_ADVANCED: i32 = 2;
const MM_TEXT: i32 = 1;
const ALTERNATE: i32 = 1;
const WINDING: i32 = 2;
const RGN_AND: i32 = 1;
const NULL_BRUSH: i32 = 5;
const NULL_PEN: i32 = 8;
const SYSTEM_FONT: i32 = 13;
const PS_COSMETIC_SOLID: u32 = 0;
const BS_SOLID: u32 = 0;
const COLORONCOLOR: i32 = 3;
const HALFTONE: i32 = 4;
const DIB_RGB_COLORS: u32 = 0;
const SRCCOPY: u32 = 0x00CC_0020;
const GDI_ERROR: i32 = -1;
const TRANSPARENT: i32 = 1;
const TA_TOP_LEFT: u32 = 0;
const DEFAULT_CHARSET: u8 = 1;
const OUT_TT_ONLY_PRECIS: u8 = 7;

fn colorref(rgb: [u8; 3]) -> u32 {
    rgb[0] as u32 | (rgb[1] as u32) << 8 | (rgb[2] as u32) << 16
}

fn xform(a: Affine) -> XFORM {
    let c = a.as_coeffs();
    XFORM { eM11: c[0] as f32, eM12: c[1] as f32, eM21: c[2] as f32, eM22: c[3] as f32, eDx: c[4] as f32, eDy: c[5] as f32 }
}

/// The world transform under which logical units are [`SUB`]ths of a pixel.
fn base() -> XFORM {
    xform(Affine::scale(1.0 / SUB))
}

/// GDI fills a pixel when the point at its integer coordinates is inside
/// a shape (pixel centres at integers); the renderer covers pixel `i`
/// over `i..i + 1` (centre at `i + 0.5`). Shapes and images are moved by
/// this much so that both sample the same point (measured: without it,
/// vector output lies half a pixel right of and below the raster). Edges
/// on whole pixels fill the same pixels either way (top-left rule).
const CENTRE: f64 = -0.5;

#[inline]
fn lp(p: Point) -> POINT {
    POINT { x: ((p.x + CENTRE) * SUB).round() as i32, y: ((p.y + CENTRE) * SUB).round() as i32 }
}

fn err(what: &str) -> String {
    // SAFETY: plain call.
    let code = unsafe { GetLastError() };
    format!("{what} ({code})")
}

fn dib_info(w: u32, h: i32, bits: u16, size: usize) -> BITMAPINFOHEADER {
    BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        biHeight: h,
        biPlanes: 1,
        biBitCount: bits,
        biCompression: 0,
        biSizeImage: size as u32,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    }
}

/// A raster rectangle drawn over the vector drawing: a bottom-up 24-bit
/// DIB of `width x height` pixels stretched over `dest` (device pixels).
pub struct Overlay {
    pub dest: IRect,
    pub width: u32,
    pub height: u32,
    pub dib: Vec<u8>,
}

/// Draws on one DC; brushes and pens of the current colour.
struct Painter {
    hdc: HDC,
    brush: Option<([u8; 3], HGDIOBJ)>,
    pen: Option<([u8; 3], HGDIOBJ)>,
    /// The null pen is selected.
    null_pen: bool,
}

impl Painter {
    fn new(hdc: HDC) -> Self {
        Painter { hdc, brush: None, pen: None, null_pen: false }
    }

    /// Select stock objects and delete ours (before `SaveDC`/`RestoreDC`
    /// and at the end).
    fn release(&mut self) {
        // SAFETY: stock objects are always valid; ours are deselected
        // before they are deleted.
        unsafe {
            SelectObject(self.hdc, GetStockObject(NULL_BRUSH));
            SelectObject(self.hdc, GetStockObject(NULL_PEN));
            if let Some((_, b)) = self.brush.take() {
                DeleteObject(b);
            }
            if let Some((_, p)) = self.pen.take() {
                DeleteObject(p);
            }
        }
        self.null_pen = true;
    }

    fn select_brush(&mut self, rgb: [u8; 3]) -> Result<(), String> {
        if self.brush.is_some_and(|b| b.0 == rgb) {
            return Ok(());
        }
        // SAFETY: a new brush selected, the old one deleted once deselected.
        unsafe {
            let b = CreateSolidBrush(colorref(rgb));
            if b == 0 {
                return Err(err("CreateSolidBrush"));
            }
            SelectObject(self.hdc, b);
            if let Some((_, old)) = self.brush.replace((rgb, b)) {
                DeleteObject(old);
            }
        }
        Ok(())
    }

    /// A one-pixel cosmetic pen in `rgb`, or the null pen.
    fn select_pen(&mut self, rgb: Option<[u8; 3]>) -> Result<(), String> {
        // SAFETY: as `select_brush`.
        unsafe {
            match rgb {
                None => {
                    if !self.null_pen {
                        SelectObject(self.hdc, GetStockObject(NULL_PEN));
                        self.null_pen = true;
                    }
                }
                Some(c) => {
                    if self.pen.is_some_and(|p| p.0 == c) && !self.null_pen {
                        return Ok(());
                    }
                    if let Some(p) = self.pen.filter(|p| p.0 == c) {
                        SelectObject(self.hdc, p.1);
                    } else {
                        let lb = LOGBRUSH { lbStyle: BS_SOLID, lbColor: colorref(c), lbHatch: 0 };
                        let p = ExtCreatePen(PS_COSMETIC_SOLID, 1, &lb, 0, null());
                        if p == 0 {
                            return Err(err("ExtCreatePen"));
                        }
                        SelectObject(self.hdc, p);
                        if let Some((_, old)) = self.pen.replace((c, p)) {
                            DeleteObject(old);
                        }
                    }
                    self.null_pen = false;
                }
            }
        }
        Ok(())
    }

    /// Define `p` (device pixels) as the DC's path.
    fn path(&mut self, p: &BezPath) -> Result<(), String> {
        let hdc = self.hdc;
        let mut pts: Vec<POINT> = Vec::new();
        // 1: lines pending, 2: curves pending.
        let mut kind = 0u8;
        let flush = |pts: &mut Vec<POINT>, kind: &mut u8| -> Result<(), String> {
            if pts.is_empty() {
                return Ok(());
            }
            // SAFETY: `pts` holds `len` points (a multiple of 3 for curves).
            let ok = unsafe {
                if *kind == 1 {
                    PolylineTo(hdc, pts.as_ptr(), pts.len() as u32)
                } else {
                    PolyBezierTo(hdc, pts.as_ptr(), pts.len() as u32)
                }
            };
            pts.clear();
            *kind = 0;
            if ok == 0 {
                return Err(err("PolylineTo/PolyBezierTo"));
            }
            Ok(())
        };
        // SAFETY: path calls on a valid DC.
        if unsafe { BeginPath(hdc) } == 0 {
            return Err(err("BeginPath"));
        }
        let (mut cur, mut start) = (Point::ZERO, Point::ZERO);
        for el in p.elements() {
            match *el {
                PathEl::MoveTo(a) => {
                    flush(&mut pts, &mut kind)?;
                    let q = lp(a);
                    // SAFETY: valid DC, no old point wanted.
                    unsafe { MoveToEx(hdc, q.x, q.y, null_mut()) };
                    cur = a;
                    start = a;
                }
                PathEl::LineTo(a) => {
                    if kind == 2 {
                        flush(&mut pts, &mut kind)?;
                    }
                    kind = 1;
                    pts.push(lp(a));
                    cur = a;
                }
                PathEl::QuadTo(q, a) => {
                    if kind == 1 {
                        flush(&mut pts, &mut kind)?;
                    }
                    kind = 2;
                    // The same curve as a cubic.
                    let c1 = cur + (q - cur) * (2.0 / 3.0);
                    let c2 = a + (q - a) * (2.0 / 3.0);
                    pts.extend([lp(c1), lp(c2), lp(a)]);
                    cur = a;
                }
                PathEl::CurveTo(c1, c2, a) => {
                    if kind == 1 {
                        flush(&mut pts, &mut kind)?;
                    }
                    kind = 2;
                    pts.extend([lp(c1), lp(c2), lp(a)]);
                    cur = a;
                }
                PathEl::ClosePath => {
                    flush(&mut pts, &mut kind)?;
                    // SAFETY: valid DC with an open path.
                    unsafe { CloseFigure(hdc) };
                    cur = start;
                }
            }
        }
        flush(&mut pts, &mut kind)?;
        // SAFETY: valid DC with an open path.
        if unsafe { EndPath(hdc) } == 0 {
            return Err(err("EndPath"));
        }
        Ok(())
    }

    fn fill(&mut self, p: &BezPath, rule: FillRule, rgb: [u8; 3], thin: bool) -> Result<(), String> {
        self.path(p)?;
        self.select_brush(rgb)?;
        self.select_pen(thin.then_some(rgb))?;
        // SAFETY: valid DC with a closed path.
        let ok = unsafe {
            SetPolyFillMode(self.hdc, if rule == FillRule::EvenOdd { ALTERNATE } else { WINDING });
            if thin {
                StrokeAndFillPath(self.hdc)
            } else {
                FillPath(self.hdc)
            }
        };
        if ok == 0 {
            return Err(err("FillPath"));
        }
        Ok(())
    }

    fn push_clip(&mut self, p: Option<&BezPath>, rule: FillRule) -> Result<(), String> {
        self.release();
        // SAFETY: valid DC.
        if unsafe { SaveDC(self.hdc) } == 0 {
            return Err(err("SaveDC"));
        }
        if let Some(p) = p {
            self.path(p)?;
            // SAFETY: valid DC with a closed path.
            unsafe {
                SetPolyFillMode(self.hdc, if rule == FillRule::EvenOdd { ALTERNATE } else { WINDING });
                if SelectClipPath(self.hdc, RGN_AND) == 0 {
                    // A path without area (GDI makes no region of it):
                    // nothing inside it is visible.
                    IntersectClipRect(self.hdc, 0, 0, 0, 0);
                }
            }
        }
        Ok(())
    }

    fn pop_clip(&mut self) -> Result<(), String> {
        self.release();
        // SAFETY: valid DC with a saved state (pushes and pops balance).
        if unsafe { RestoreDC(self.hdc, -1) } == 0 {
            return Err(err("RestoreDC"));
        }
        Ok(())
    }

    fn image(&mut self, w: u32, h: u32, dib: &[u8], to_device: Affine) -> Result<(), String> {
        let info = dib_info(w, h as i32, 24, dib.len());
        let xf = xform(Affine::translate((CENTRE, CENTRE)) * to_device);
        let b = base();
        // SAFETY: `dib` holds `h` bottom-up rows of `w` 24-bit pixels as
        // `info` says; the world transform is put back afterwards.
        let r = unsafe {
            if SetWorldTransform(self.hdc, &xf) == 0 {
                return Err(err("SetWorldTransform"));
            }
            SetStretchBltMode(self.hdc, COLORONCOLOR);
            let r = StretchDIBits(self.hdc, 0, 0, w as i32, h as i32, 0, 0, w as i32, h as i32, dib.as_ptr() as *const c_void, &info, DIB_RGB_COLORS, SRCCOPY);
            SetWorldTransform(self.hdc, &b);
            r
        };
        // 0: nothing copied (entirely clipped away); not an error.
        if r == GDI_ERROR {
            return Err(err("StretchDIBits"));
        }
        Ok(())
    }

    fn blit(&mut self, o: &Overlay) -> Result<(), String> {
        let d = o.dest;
        if d.w() <= 0 || d.h() <= 0 {
            return Ok(());
        }
        let info = dib_info(o.width, o.height as i32, 24, o.dib.len());
        let stretched = d.w() as u32 != o.width || d.h() as u32 != o.height;
        let s = SUB as i32;
        // SAFETY: `dib` holds `height` bottom-up rows of `width` 24-bit pixels.
        let r = unsafe {
            SetStretchBltMode(self.hdc, if stretched { HALFTONE } else { COLORONCOLOR });
            if stretched {
                SetBrushOrgEx(self.hdc, 0, 0, null_mut());
            }
            StretchDIBits(self.hdc, d.x0 * s, d.y0 * s, d.w() * s, d.h() * s, 0, 0, o.width as i32, o.height as i32, o.dib.as_ptr() as *const c_void, &info, DIB_RGB_COLORS, SRCCOPY)
        };
        if r == GDI_ERROR {
            return Err(err("StretchDIBits"));
        }
        Ok(())
    }

    fn rect(&mut self, r: IRect, rgb: [u8; 3]) -> Result<(), String> {
        let mut p = BezPath::new();
        p.move_to((r.x0 as f64, r.y0 as f64));
        p.line_to((r.x1 as f64, r.y0 as f64));
        p.line_to((r.x1 as f64, r.y1 as f64));
        p.line_to((r.x0 as f64, r.y1 as f64));
        p.close_path();
        self.fill(&p, FillRule::NonZero, rgb, false)
    }
}

/// Enter the drawing state: saved DC, advanced mode, 1/16 pixel units,
/// clipped to `clip` (device pixels). Returns the saved state.
fn enter(hdc: HDC, clip: IRect) -> Result<i32, String> {
    let s = SUB as i32;
    // SAFETY: valid DC.
    unsafe {
        let saved = SaveDC(hdc);
        if saved == 0 {
            return Err(err("SaveDC"));
        }
        SetMapMode(hdc, MM_TEXT);
        if SetGraphicsMode(hdc, GM_ADVANCED) == 0 || SetWorldTransform(hdc, &base()) == 0 {
            RestoreDC(hdc, saved);
            return Err(err("SetWorldTransform"));
        }
        if IntersectClipRect(hdc, clip.x0 * s, clip.y0 * s, clip.x1 * s, clip.y1 * s) == 0 {
            RestoreDC(hdc, saved);
            return Err(err("IntersectClipRect"));
        }
        Ok(saved)
    }
}

/// Draw `ops` clipped to `clip`, then `overlays` over them, then, with
/// `border`, a frame of that width (device pixels) on the edges of `clip`
/// (n-up page borders, as the raster draws them).
pub fn draw_cell(hdc: HDC, ops: &[Op], clip: IRect, overlays: &[Overlay], border: Option<(i32, i32)>) -> Result<(), String> {
    let saved = enter(hdc, clip)?;
    let mut p = Painter::new(hdc);
    let mut depth = 0usize;
    let mut result = Ok(());
    for op in ops {
        result = match op {
            Op::Fill { path, rule, rgb, thin } => p.fill(path, *rule, *rgb, *thin),
            Op::PushClip { path, rule } => {
                depth += 1;
                p.push_clip(path.as_ref(), *rule)
            }
            Op::PopClip => {
                if depth == 0 {
                    Ok(())
                } else {
                    depth -= 1;
                    p.pop_clip()
                }
            }
            Op::Image { width, height, dib, to_device } => p.image(*width, *height, dib, *to_device),
        };
        if result.is_err() {
            break;
        }
    }
    while result.is_ok() && depth > 0 {
        depth -= 1;
        result = p.pop_clip();
    }
    if result.is_ok() {
        for o in overlays {
            result = p.blit(o);
            if result.is_err() {
                break;
            }
        }
    }
    if let (Ok(()), Some((bw, bh))) = (&result, border) {
        const GREY: [u8; 3] = [96, 96, 96];
        let c = clip;
        let (bw, bh) = (bw.max(1), bh.max(1));
        for r in [
            IRect { x0: c.x0, y0: c.y0, x1: c.x0 + bw, y1: c.y1 },
            IRect { x0: c.x1 - bw, y0: c.y0, x1: c.x1, y1: c.y1 },
            IRect { x0: c.x0, y0: c.y0, x1: c.x1, y1: c.y0 + bh },
            IRect { x0: c.x0, y0: c.y1 - bh, x1: c.x1, y1: c.y1 },
        ] {
            result = p.rect(r, GREY);
            if result.is_err() {
                break;
            }
        }
    }
    p.release();
    // SAFETY: the state saved by `enter`.
    unsafe { RestoreDC(hdc, saved) };
    result
}

/// Fill `r` (device pixels) white: the paper over the text layer.
pub fn cover(hdc: HDC, r: IRect) -> Result<(), String> {
    let saved = enter(hdc, r)?;
    let mut p = Painter::new(hdc);
    let result = p.rect(r, [255, 255, 255]);
    p.release();
    // SAFETY: the state saved by `enter`.
    unsafe { RestoreDC(hdc, saved) };
    result
}

/// Draw `runs` (page space, `page_to_device`) as white Unicode text in
/// Arial, clipped to `clip`: the searchable text layer.
pub fn text_layer(hdc: HDC, runs: &[TextRun], page_to_device: Affine, clip: IRect) -> Result<(), String> {
    text_runs_in(hdc, runs, page_to_device, clip, [255, 255, 255])
}

fn text_runs_in(hdc: HDC, runs: &[TextRun], page_to_device: Affine, clip: IRect, rgb: [u8; 3]) -> Result<(), String> {
    if runs.is_empty() {
        return Ok(());
    }
    let saved = enter(hdc, clip)?;
    let mut fonts: HashMap<i32, HGDIOBJ> = HashMap::new();
    let face: Vec<u16> = "Arial".encode_utf16().collect();
    let mut result = Ok(());
    // SAFETY: valid DC; fonts are deselected before they are deleted.
    unsafe {
        let t = xform(page_to_device * Affine::scale(1.0 / SUB));
        if SetWorldTransform(hdc, &t) == 0 {
            result = Err(err("SetWorldTransform"));
        }
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, colorref(rgb));
        SetTextAlign(hdc, TA_TOP_LEFT);
        let mut dx: Vec<i32> = Vec::new();
        for run in runs {
            if result.is_err() {
                break;
            }
            let height = (run.height * SUB).round() as i32;
            if height <= 0 || run.text.is_empty() {
                continue;
            }
            let font = match fonts.get(&height) {
                Some(f) => *f,
                None => {
                    let mut lf = LOGFONTW {
                        lfHeight: height,
                        lfWidth: 0,
                        lfEscapement: 0,
                        lfOrientation: 0,
                        lfWeight: 400,
                        lfItalic: 0,
                        lfUnderline: 0,
                        lfStrikeOut: 0,
                        lfCharSet: DEFAULT_CHARSET,
                        lfOutPrecision: OUT_TT_ONLY_PRECIS,
                        lfClipPrecision: 0,
                        lfQuality: 0,
                        lfPitchAndFamily: 0,
                        lfFaceName: [0; 32],
                    };
                    lf.lfFaceName[..face.len()].copy_from_slice(&face);
                    let f = CreateFontIndirectW(&lf);
                    if f == 0 {
                        result = Err(err("CreateFontIndirectW"));
                        break;
                    }
                    fonts.insert(height, f);
                    f
                }
            };
            SelectObject(hdc, font);
            dx.clear();
            dx.extend(run.dx.iter().map(|d| (d * SUB).round() as i32));
            let (x, y) = ((run.x * SUB).round() as i32, (run.top * SUB).round() as i32);
            if ExtTextOutW(hdc, x, y, 0, null(), run.text.as_ptr(), run.text.len() as u32, dx.as_ptr()) == 0 {
                result = Err(err("ExtTextOutW"));
            }
        }
        SelectObject(hdc, GetStockObject(SYSTEM_FONT));
        RestoreDC(hdc, saved);
        for f in fonts.into_values() {
            DeleteObject(f);
        }
    }
    result
}

/// A memory DC drawing into a top-down 32-bit DIB section, white, for
/// tests and simulated sheets.
pub struct MemoryDc {
    pub hdc: HDC,
    bitmap: HGDIOBJ,
    old: HGDIOBJ,
    bits: *mut u8,
    pub width: u32,
    pub height: u32,
}

// SAFETY: used by one thread at a time (owned by its target).
unsafe impl Send for MemoryDc {}

impl MemoryDc {
    pub fn new(width: u32, height: u32) -> Option<Self> {
        let (width, height) = (width.max(1), height.max(1));
        let info = dib_info(width, -(height as i32), 32, 0);
        // SAFETY: a new memory DC and DIB section, owned by the result.
        unsafe {
            let hdc = CreateCompatibleDC(0);
            if hdc == 0 {
                return None;
            }
            let mut bits: *mut c_void = null_mut();
            let bitmap = CreateDIBSection(hdc, &info, DIB_RGB_COLORS, &mut bits, 0, 0);
            if bitmap == 0 || bits.is_null() {
                DeleteDC(hdc);
                return None;
            }
            let old = SelectObject(hdc, bitmap);
            std::ptr::write_bytes(bits as *mut u8, 255, width as usize * height as usize * 4);
            Some(MemoryDc { hdc, bitmap, old, bits: bits as *mut u8, width, height })
        }
    }

    /// Device coordinates (0, 0) land on pixel `(x, y)` of the bitmap.
    pub fn set_origin(&mut self, x: i32, y: i32) {
        // SAFETY: valid DC.
        unsafe { SetViewportOrgEx(self.hdc, x, y, null_mut()) };
    }

    /// The pixels as RGBA (alpha 255), rows top to bottom.
    pub fn rgba(&self) -> Vec<u8> {
        // SAFETY: GDI is done drawing (flushed); the DIB section holds
        // `width * height` BGRA pixels while this lives.
        unsafe {
            GdiFlush();
            let n = self.width as usize * self.height as usize * 4;
            let src = std::slice::from_raw_parts(self.bits, n);
            let mut out = vec![255u8; n];
            for (d, s) in out.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
            }
            out
        }
    }

    /// Fill device rectangle `r` (bitmap pixels, no origin) with `rgb`.
    pub fn fill_pixels(&mut self, r: IRect, rgb: [u8; 3]) {
        // SAFETY: as `rgba`; writes stay inside the bitmap.
        unsafe {
            GdiFlush();
            let (w, h) = (self.width as i32, self.height as i32);
            for y in r.y0.max(0)..r.y1.min(h) {
                for x in r.x0.max(0)..r.x1.min(w) {
                    let p = self.bits.add((y as usize * w as usize + x as usize) * 4);
                    *p = rgb[2];
                    *p.add(1) = rgb[1];
                    *p.add(2) = rgb[0];
                }
            }
        }
    }
}

impl Drop for MemoryDc {
    fn drop(&mut self) {
        // SAFETY: ours; the bitmap is deselected before it is deleted.
        unsafe {
            SelectObject(self.hdc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.hdc);
        }
    }
}

/// Draw a band or overlay DIB over `dest` (device pixels) on a DC in its
/// default state (the raster path's `StretchDIBits`, for memory DCs).
pub fn blit(hdc: HDC, dest: IRect, width: u32, height: u32, dib: &[u8]) -> Result<(), String> {
    let saved = enter(hdc, dest)?;
    let mut p = Painter::new(hdc);
    let r = p.blit(&Overlay { dest, width, height, dib: dib.to_vec() });
    // SAFETY: the state saved by `enter`.
    unsafe { RestoreDC(hdc, saved) };
    r
}

#[cfg(test)]
pub(crate) mod experiment {
    //! The "Microsoft Print to PDF" experiment (`#[ignore]`d; run by hand
    //! with `cargo test -p pdfrust-app print::gdi -- --ignored --nocapture`).

    use super::*;

    #[link(name = "winspool")]
    extern "system" {
        fn EnumPrintersW(flags: u32, name: *const u16, level: u32, buf: *mut u8, cb: u32, needed: *mut u32, returned: *mut u32) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn AddFontMemResourceEx(font: *const c_void, len: u32, pdv: *const c_void, count: *mut u32) -> isize;
        fn RemoveFontMemResourceEx(h: isize) -> i32;
        fn GetGlyphIndicesW(hdc: HDC, text: *const u16, n: i32, out: *mut u16, flags: u32) -> u32;
    }

    #[repr(C)]
    struct PRINTER_INFO_4W {
        name: *const u16,
        server: *const u16,
        attributes: u32,
    }

    pub const PRINT_TO_PDF: &str = "Microsoft Print to PDF";

    /// The names of the local and connected printers.
    pub fn printers() -> Vec<String> {
        const PRINTER_ENUM_LOCAL: u32 = 2;
        const PRINTER_ENUM_CONNECTIONS: u32 = 4;
        let (mut need, mut n) = (0u32, 0u32);
        // SAFETY: the first call asks for the size, the second fills `buf`,
        // whose strings are read while it lives.
        unsafe {
            EnumPrintersW(PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS, null(), 4, null_mut(), 0, &mut need, &mut n);
            if need == 0 {
                return Vec::new();
            }
            let mut buf = vec![0u64; (need as usize).div_ceil(8)];
            if EnumPrintersW(PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS, null(), 4, buf.as_mut_ptr() as *mut u8, need, &mut need, &mut n) == 0 {
                return Vec::new();
            }
            let infos = std::slice::from_raw_parts(buf.as_ptr() as *const PRINTER_INFO_4W, n as usize);
            infos
                .iter()
                .filter(|i| !i.name.is_null())
                .map(|i| {
                    let mut len = 0;
                    while *i.name.add(len) != 0 {
                        len += 1;
                    }
                    String::from_utf16_lossy(std::slice::from_raw_parts(i.name, len))
                })
                .collect()
        }
    }

    /// Visible Unicode text with an installed font.
    pub fn unicode_text(hdc: HDC, text: &str, at: (f64, f64), height: f64) -> Result<(), String> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let run = TextRun { dx: vec![height * 0.55; units.len()], text: units, x: at.0, top: at.1, height };
        text_runs_in(hdc, &[run], Affine::IDENTITY, IRect { x0: 0, y0: 0, x1: 1 << 20, y1: 1 << 20 }, [0, 0, 0])
    }

    /// Visible glyph-index text (`ETO_GLYPH_INDEX`) in a font registered
    /// privately from its bytes (`AddFontMemResourceEx`), as embedded
    /// TrueType fonts would be printed.
    pub fn glyph_index_text(hdc: HDC, font_bytes: &[u8], face: &str, text: &str, at: (i32, i32), height: i32) -> Result<(), String> {
        const ETO_GLYPH_INDEX: u32 = 0x10;
        let mut count = 0u32;
        // SAFETY: the font bytes outlive the registration, removed below;
        // the font is deselected before it is deleted.
        unsafe {
            let h = AddFontMemResourceEx(font_bytes.as_ptr() as *const c_void, font_bytes.len() as u32, null(), &mut count);
            if h == 0 {
                return Err(err("AddFontMemResourceEx"));
            }
            let mut lf = LOGFONTW {
                lfHeight: -height,
                lfWidth: 0,
                lfEscapement: 0,
                lfOrientation: 0,
                lfWeight: 400,
                lfItalic: 0,
                lfUnderline: 0,
                lfStrikeOut: 0,
                lfCharSet: DEFAULT_CHARSET,
                lfOutPrecision: OUT_TT_ONLY_PRECIS,
                lfClipPrecision: 0,
                lfQuality: 0,
                lfPitchAndFamily: 0,
                lfFaceName: [0; 32],
            };
            let f: Vec<u16> = face.encode_utf16().collect();
            lf.lfFaceName[..f.len()].copy_from_slice(&f);
            let font = CreateFontIndirectW(&lf);
            let old = SelectObject(hdc, font);
            let units: Vec<u16> = text.encode_utf16().collect();
            let mut glyphs = vec![0u16; units.len()];
            GetGlyphIndicesW(hdc, units.as_ptr(), units.len() as i32, glyphs.as_mut_ptr(), 0);
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, 0);
            let ok = ExtTextOutW(hdc, at.0, at.1, ETO_GLYPH_INDEX, null(), glyphs.as_ptr(), glyphs.len() as u32, null());
            SelectObject(hdc, old);
            DeleteObject(font);
            RemoveFontMemResourceEx(h);
            if ok == 0 {
                return Err(err("ExtTextOutW"));
            }
        }
        Ok(())
    }
}
