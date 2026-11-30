//! Where printed bands go: a printer (`win.rs`) or, for tests and
//! `--print-test` and previews, a sheet in memory that is drawn as GDI's
//! `StretchDIBits` would draw it on the printer (nearest pixel; the
//! printer itself stretches smoothly, `HALFTONE`).

use std::path::PathBuf;

use super::layout::{Paper, Placement};
use super::raster::Band;
use super::PrintError;

/// A printer-like device: sheets made of bands.
pub trait Target {
    fn paper(&self) -> Paper;
    fn begin_page(&mut self) -> Result<(), PrintError>;
    /// Draw one band of a page placed as `p`.
    fn band(&mut self, p: &Placement, band: &Band) -> Result<(), PrintError>;
    fn end_page(&mut self) -> Result<(), PrintError>;
    /// Whether [`Target::set_orientation`] can turn the paper between
    /// pages (a printer driver that allows it, outside duplex jobs).
    fn can_switch_orientation(&self) -> bool {
        false
    }
    /// Turn the paper to landscape or portrait for the following pages
    /// (between pages only); [`Target::paper`] reports the new sheet.
    fn set_orientation(&mut self, _landscape: bool) -> Result<(), PrintError> {
        Ok(())
    }
    /// The GDI device context pages are drawn on (between `begin_page`
    /// and `end_page`), for vector output; `None`: bands only.
    fn gdi(&mut self) -> Option<isize> {
        None
    }
}

/// The device rectangle a band covers: columns `x0..x1`, rows `y0..y1`
/// (printable-area pixels).
pub fn band_dest(p: &Placement, band: &Band) -> (i32, i32, i32, i32) {
    let (y0, y1) = p.dest_rows(band.y0, band.y0 + band.rows);
    (p.dest.x0, y0, p.dest.x1, y1)
}

/// Grey of the sheet outside the printable area in images of a sheet.
const MARGIN_GREY: u8 = 226;

/// A sheet in memory (RGBA, the whole sheet at device resolution, the
/// unprintable margin grey). Finished sheets are kept (`keep`) or written as
/// `sheet-NNN.png` into `dir`.
pub struct MemoryTarget {
    paper: Paper,
    sheet: Vec<u8>,
    pub dir: Option<PathBuf>,
    pub keep: bool,
    pub sheets: Vec<Vec<u8>>,
    /// Size of each kept sheet (it changes when the paper is turned).
    pub sizes: Vec<(u32, u32)>,
    pub count: usize,
    /// Simulate a driver that turns the paper between pages.
    pub switch_orientation: bool,
    /// Draw sheets with GDI on a memory DC (Windows), so that vector
    /// output can be drawn on them; bands are then drawn by GDI's
    /// `StretchDIBits` too.
    pub gdi: bool,
    #[cfg(windows)]
    dc: Option<super::gdi::MemoryDc>,
}

impl MemoryTarget {
    pub fn new(paper: Paper) -> Self {
        MemoryTarget {
            paper,
            sheet: Vec::new(),
            dir: None,
            keep: false,
            sheets: Vec::new(),
            sizes: Vec::new(),
            count: 0,
            switch_orientation: false,
            gdi: false,
            #[cfg(windows)]
            dc: None,
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.paper.size.0.max(1) as u32, self.paper.size.1.max(1) as u32)
    }
}

impl Target for MemoryTarget {
    fn paper(&self) -> Paper {
        self.paper
    }

    fn begin_page(&mut self) -> Result<(), PrintError> {
        let (w, h) = self.size();
        let (ox, oy) = (self.paper.offset.0.max(0) as u32, self.paper.offset.1.max(0) as u32);
        let (pw, ph) = (self.paper.printable.0.max(0) as u32, self.paper.printable.1.max(0) as u32);
        self.sheet.clear();
        self.sheet.resize(w as usize * h as usize * 4, 255);
        for y in 0..h {
            for x in 0..w {
                let inside = x >= ox && x < ox + pw && y >= oy && y < oy + ph;
                if !inside {
                    let i = (y as usize * w as usize + x as usize) * 4;
                    self.sheet[i..i + 3].fill(MARGIN_GREY);
                }
            }
        }
        #[cfg(windows)]
        if self.gdi {
            let mut dc = super::gdi::MemoryDc::new(w, h).ok_or_else(|| PrintError::Failed("memory DC".into()))?;
            let full = super::layout::IRect { x0: 0, y0: 0, x1: w as i32, y1: h as i32 };
            let printable = super::layout::IRect { x0: ox as i32, y0: oy as i32, x1: (ox + pw) as i32, y1: (oy + ph) as i32 };
            for r in [
                super::layout::IRect { y1: printable.y0, ..full },
                super::layout::IRect { y0: printable.y1, ..full },
                super::layout::IRect { x1: printable.x0, ..full },
                super::layout::IRect { x0: printable.x1, ..full },
            ] {
                dc.fill_pixels(r, [MARGIN_GREY; 3]);
            }
            dc.set_origin(self.paper.offset.0, self.paper.offset.1);
            self.dc = Some(dc);
        }
        Ok(())
    }

    fn band(&mut self, p: &Placement, band: &Band) -> Result<(), PrintError> {
        #[cfg(windows)]
        if let Some(dc) = &self.dc {
            let (x0, y0, x1, y1) = band_dest(p, band);
            let dest = super::layout::IRect { x0, y0, x1, y1 };
            return super::gdi::blit(dc.hdc, dest, band.width, band.rows, band.dib).map_err(PrintError::Failed);
        }
        let (w, h) = self.size();
        let (x0, y0, x1, y1) = band_dest(p, band);
        let (dw, dh) = (p.dest.w() as i64, p.dest.h() as i64);
        let (rw, rh) = (p.raster.0 as i64, p.raster.1 as i64);
        for dy in y0..y1 {
            // Nearest source row, as COLORONCOLOR stretching picks it.
            let sy = (((dy - p.dest.y0) as i64 * rh) / dh - band.y0 as i64).clamp(0, band.rows as i64 - 1) as usize;
            let ty = dy + self.paper.offset.1;
            if ty < 0 || ty >= h as i32 {
                continue;
            }
            for dx in x0..x1 {
                let sx = (((dx - p.dest.x0) as i64 * rw) / dw).clamp(0, rw - 1) as usize;
                let tx = dx + self.paper.offset.0;
                if tx < 0 || tx >= w as i32 {
                    continue;
                }
                let t = (ty as usize * w as usize + tx as usize) * 4;
                self.sheet[t..t + 3].copy_from_slice(&band.rgb(sx as u32, sy as u32));
            }
        }
        Ok(())
    }

    fn end_page(&mut self) -> Result<(), PrintError> {
        #[cfg(windows)]
        if let Some(dc) = self.dc.take() {
            self.sheet = dc.rgba();
        }
        self.count += 1;
        let (w, h) = self.size();
        if let Some(dir) = &self.dir {
            let path = dir.join(format!("sheet-{:03}.png", self.count));
            pdfrust_render::readback::save_png(&path, w, h, &self.sheet).map_err(|e| PrintError::Failed(format!("{}: {e}", path.display())))?;
        }
        if self.keep {
            self.sheets.push(std::mem::take(&mut self.sheet));
            self.sizes.push((w, h));
        }
        Ok(())
    }

    fn can_switch_orientation(&self) -> bool {
        self.switch_orientation
    }

    fn set_orientation(&mut self, landscape: bool) -> Result<(), PrintError> {
        if self.paper.landscape() != landscape {
            let p = self.paper;
            self.paper = Paper { dpi: (p.dpi.1, p.dpi.0), size: (p.size.1, p.size.0), offset: (p.offset.1, p.offset.0), printable: (p.printable.1, p.printable.0) };
        }
        Ok(())
    }

    fn gdi(&mut self) -> Option<isize> {
        #[cfg(windows)]
        if let Some(dc) = &self.dc {
            return Some(dc.hdc);
        }
        None
    }
}
