//! TrueType fonts of the system, for form field appearances with text the
//! standard fonts cannot show (Croatian č ć đ, Cyrillic, Greek, CJK, ...):
//! reading the tables the editor needs (character map, advance widths,
//! metrics, names) and writing a subset that keeps the glyph ids (so the
//! PDF font can use `/CIDToGIDMap /Identity`).
//!
//! Only fonts with TrueType outlines (`glyf`) are used, and only if their
//! license allows embedding (`OS/2 fsType`).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

fn u16_at(d: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(o..o + 2)?.try_into().ok()?))
}

fn i16_at(d: &[u8], o: usize) -> Option<i16> {
    u16_at(d, o).map(|v| v as i16)
}

fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(o..o + 4)?.try_into().ok()?))
}

/// A parsed TrueType font (the first font of a collection).
pub struct TtfFont {
    pub path: PathBuf,
    data: Vec<u8>,
    /// Tag -> (offset in `data`, length).
    tables: HashMap<[u8; 4], (usize, usize)>,
    pub units_per_em: u16,
    pub num_glyphs: u16,
    long_loca: bool,
    num_hmetrics: u16,
    cmap: HashMap<u32, u16>,
    /// In font units.
    pub ascent: i16,
    pub descent: i16,
    pub cap_height: i16,
    pub bbox: [i16; 4],
    pub italic_angle: f64,
    pub fixed_pitch: bool,
    pub bold: bool,
    pub italic: bool,
    pub ps_name: String,
}

impl std::fmt::Debug for TtfFont {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TtfFont({}, {})", self.ps_name, self.path.display())
    }
}

impl TtfFont {
    pub fn parse(data: Vec<u8>, path: PathBuf) -> Option<Self> {
        let mut dir = 0usize;
        if data.get(..4)? == b"ttcf" {
            dir = u32_at(&data, 12)? as usize;
        }
        let version = u32_at(&data, dir)?;
        if version != 0x0001_0000 && version != u32::from_be_bytes(*b"true") {
            return None; // CFF outlines (OTTO) or not a font
        }
        let n = u16_at(&data, dir + 4)? as usize;
        let mut tables = HashMap::new();
        for i in 0..n {
            let r = dir + 12 + i * 16;
            let tag: [u8; 4] = data.get(r..r + 4)?.try_into().ok()?;
            let off = u32_at(&data, r + 8)? as usize;
            let len = u32_at(&data, r + 12)? as usize;
            if off.checked_add(len)? > data.len() {
                return None;
            }
            tables.insert(tag, (off, len));
        }
        for t in [b"head", b"hhea", b"maxp", b"hmtx", b"loca", b"glyf", b"cmap"] {
            if !tables.contains_key(t) {
                return None;
            }
        }
        let t = |tag: &[u8; 4]| tables.get(tag).map(|&(o, l)| &data[o..o + l]);
        let head = t(b"head")?;
        let hhea = t(b"hhea")?;
        let maxp = t(b"maxp")?;
        let units_per_em = u16_at(head, 18)?.max(16);
        let bbox = [i16_at(head, 36)?, i16_at(head, 38)?, i16_at(head, 40)?, i16_at(head, 42)?];
        let mac_style = u16_at(head, 44)?;
        let long_loca = i16_at(head, 50)? != 0;
        let num_glyphs = u16_at(maxp, 4)?;
        let num_hmetrics = u16_at(hhea, 34)?.max(1);
        let (mut ascent, mut descent) = (i16_at(hhea, 4)?, i16_at(hhea, 6)?);
        let mut cap_height = (ascent as f64 * 0.7) as i16;
        let mut fs_selection = 0u16;
        if let Some(os2) = t(b"OS/2") {
            let fs_type = u16_at(os2, 8).unwrap_or(0);
            // Restricted license, or bitmap embedding only.
            if fs_type & 0x000f == 0x0002 || fs_type & 0x0200 != 0 {
                return None;
            }
            fs_selection = u16_at(os2, 62).unwrap_or(0);
            if let (Some(a), Some(d)) = (i16_at(os2, 68), i16_at(os2, 70)) {
                if a > 0 {
                    ascent = a;
                    descent = d;
                }
            }
            if u16_at(os2, 0).unwrap_or(0) >= 2 {
                if let Some(c) = i16_at(os2, 88).filter(|&c| c > 0) {
                    cap_height = c;
                }
            }
        }
        let (mut italic_angle, mut fixed_pitch) = (0.0, false);
        if let Some(post) = t(b"post") {
            italic_angle = u32_at(post, 4).map_or(0.0, |v| v as i32 as f64 / 65536.0);
            fixed_pitch = u32_at(post, 12).unwrap_or(0) != 0;
        }
        let cmap = parse_cmap(t(b"cmap")?)?;
        let ps_name = t(b"name").and_then(postscript_name).unwrap_or_else(|| {
            path.file_stem().map_or_else(|| "Font".into(), |s| s.to_string_lossy().chars().filter(char::is_ascii_alphanumeric).collect())
        });
        Some(Self {
            path,
            tables,
            units_per_em,
            num_glyphs,
            long_loca,
            num_hmetrics,
            cmap,
            ascent,
            descent,
            cap_height,
            bbox,
            italic_angle,
            fixed_pitch,
            bold: mac_style & 1 != 0 || fs_selection & 0x20 != 0,
            italic: mac_style & 2 != 0 || fs_selection & 1 != 0,
            ps_name,
            data,
        })
    }

    fn table(&self, tag: &[u8; 4]) -> Option<&[u8]> {
        self.tables.get(tag).map(|&(o, l)| &self.data[o..o + l])
    }

    /// The glyph of `c` (`None` when the font has none).
    pub fn gid(&self, c: char) -> Option<u16> {
        self.cmap.get(&(c as u32)).copied().filter(|&g| g != 0 && g < self.num_glyphs)
    }

    pub fn has(&self, c: char) -> bool {
        self.gid(c).is_some()
    }

    /// Advance width in font units.
    pub fn advance(&self, gid: u16) -> u16 {
        let Some(hmtx) = self.table(b"hmtx") else { return 0 };
        let i = gid.min(self.num_hmetrics - 1) as usize;
        u16_at(hmtx, i * 4).unwrap_or(0)
    }

    fn lsb(&self, gid: u16) -> i16 {
        let Some(hmtx) = self.table(b"hmtx") else { return 0 };
        let nh = self.num_hmetrics as usize;
        let g = gid as usize;
        if g < nh {
            i16_at(hmtx, g * 4 + 2).unwrap_or(0)
        } else {
            i16_at(hmtx, nh * 4 + (g - nh) * 2).unwrap_or(0)
        }
    }

    /// Advance width in 1/1000 em.
    pub fn width1000(&self, gid: u16) -> f64 {
        self.advance(gid) as f64 * 1000.0 / self.units_per_em as f64
    }

    pub fn scale1000(&self, v: i16) -> f64 {
        v as f64 * 1000.0 / self.units_per_em as f64
    }

    fn glyph_range(&self, gid: u16) -> Option<(usize, usize)> {
        let loca = self.table(b"loca")?;
        let g = gid as usize;
        let (a, b) = if self.long_loca {
            (u32_at(loca, g * 4)? as usize, u32_at(loca, g * 4 + 4)? as usize)
        } else {
            (u16_at(loca, g * 2)? as usize * 2, u16_at(loca, g * 2 + 2)? as usize * 2)
        };
        let glyf_len = self.tables.get(b"glyf")?.1;
        (a <= b && b <= glyf_len).then_some((a, b))
    }

    fn glyph_data(&self, gid: u16) -> &[u8] {
        let Some(glyf) = self.table(b"glyf") else { return &[] };
        match self.glyph_range(gid) {
            Some((a, b)) => &glyf[a..b],
            None => &[],
        }
    }

    /// The glyphs a composite glyph is made of.
    fn components(&self, gid: u16, out: &mut Vec<u16>) {
        let g = self.glyph_data(gid);
        if g.len() < 10 || i16_at(g, 0).unwrap_or(0) >= 0 {
            return;
        }
        let mut o = 10;
        for _ in 0..64 {
            let (Some(flags), Some(child)) = (u16_at(g, o), u16_at(g, o + 2)) else { return };
            out.push(child);
            o += 4 + if flags & 1 != 0 { 4 } else { 2 };
            o += if flags & 0x08 != 0 {
                2
            } else if flags & 0x40 != 0 {
                4
            } else if flags & 0x80 != 0 {
                8
            } else {
                0
            };
            if flags & 0x20 == 0 {
                return;
            }
        }
    }

    /// A font program with only `glyphs` (and .notdef and the parts of
    /// composite glyphs) and the same glyph ids.
    pub fn subset(&self, glyphs: &BTreeSet<u16>) -> Option<Vec<u8>> {
        let mut keep: BTreeSet<u16> = BTreeSet::new();
        let mut todo: Vec<u16> = glyphs.iter().copied().filter(|&g| g < self.num_glyphs).collect();
        todo.push(0);
        while let Some(g) = todo.pop() {
            if g < self.num_glyphs && keep.insert(g) {
                self.components(g, &mut todo);
            }
        }
        let count = keep.iter().next_back().map_or(1, |&g| g as usize + 1);
        let mut glyf = Vec::new();
        let mut loca = Vec::with_capacity((count + 1) * 4);
        let mut hmtx = Vec::with_capacity(count * 4);
        for g in 0..count as u16 {
            loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
            if keep.contains(&g) {
                glyf.extend_from_slice(self.glyph_data(g));
                while glyf.len() % 4 != 0 {
                    glyf.push(0);
                }
                hmtx.extend_from_slice(&self.advance(g).to_be_bytes());
                hmtx.extend_from_slice(&self.lsb(g).to_be_bytes());
            } else {
                hmtx.extend_from_slice(&[0; 4]);
            }
        }
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
        let mut head = self.table(b"head")?.to_vec();
        head.get_mut(8..12)?.copy_from_slice(&[0; 4]);
        head.get_mut(50..52)?.copy_from_slice(&1u16.to_be_bytes());
        let mut hhea = self.table(b"hhea")?.to_vec();
        hhea.get_mut(34..36)?.copy_from_slice(&(count as u16).to_be_bytes());
        let mut maxp = self.table(b"maxp")?.to_vec();
        maxp.get_mut(4..6)?.copy_from_slice(&(count as u16).to_be_bytes());
        let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"maxp", maxp),
            (*b"hmtx", hmtx),
            (*b"loca", loca),
            (*b"glyf", glyf),
        ];
        for tag in [b"cvt ", b"fpgm", b"prep", b"OS/2"] {
            if let Some(t) = self.table(tag) {
                tables.push((*tag, t.to_vec()));
            }
        }
        if let Some(post) = self.table(b"post").filter(|p| p.len() >= 32) {
            let mut p = post[..32].to_vec();
            p[..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
            tables.push((*b"post", p));
        }
        tables.sort_by(|a, b| a.0.cmp(&b.0));
        Some(write_font(&tables))
    }
}

fn checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    for c in data.chunks(4) {
        let mut w = [0u8; 4];
        w[..c.len()].copy_from_slice(c);
        sum = sum.wrapping_add(u32::from_be_bytes(w));
    }
    sum
}

fn write_font(tables: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let n = tables.len() as u16;
    let mut pow = 1u16;
    let mut log = 0u16;
    while pow * 2 <= n {
        pow *= 2;
        log += 1;
    }
    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&n.to_be_bytes());
    out.extend_from_slice(&(pow * 16).to_be_bytes());
    out.extend_from_slice(&log.to_be_bytes());
    out.extend_from_slice(&(n * 16 - pow * 16).to_be_bytes());
    let mut offset = 12 + 16 * tables.len();
    let mut head_at = None;
    for (tag, data) in tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum(data).to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        if tag == b"head" {
            head_at = Some(offset);
        }
        offset += data.len().div_ceil(4) * 4;
    }
    for (_, data) in tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    if let Some(h) = head_at {
        let adj = 0xB1B0_AFBAu32.wrapping_sub(checksum(&out));
        out[h + 8..h + 12].copy_from_slice(&adj.to_be_bytes());
    }
    out
}

fn parse_cmap(cmap: &[u8]) -> Option<HashMap<u32, u16>> {
    let n = u16_at(cmap, 2)? as usize;
    let mut best: Option<(u8, usize)> = None;
    for i in 0..n {
        let r = 4 + i * 8;
        let (pid, eid, off) = (u16_at(cmap, r)?, u16_at(cmap, r + 2)?, u32_at(cmap, r + 4)? as usize);
        let format = u16_at(cmap, off).unwrap_or(0);
        let rank = match (pid, eid, format) {
            (3, 10, 12) | (0, 4, 12) | (0, 6, 12) => 3,
            (3, 1, 4) | (0, 3, 4) | (0, _, 4) => 2,
            (3, 0, 4) => 1,
            _ => 0,
        };
        if rank > 0 && best.is_none_or(|(r, _)| rank > r) {
            best = Some((rank, off));
        }
    }
    let (_, off) = best?;
    let t = cmap.get(off..)?;
    let mut map = HashMap::new();
    match u16_at(t, 0)? {
        4 => {
            let segs = u16_at(t, 6)? as usize / 2;
            let ends = 14;
            let starts = ends + segs * 2 + 2;
            let deltas = starts + segs * 2;
            let ranges = deltas + segs * 2;
            for s in 0..segs {
                let (end, start) = (u16_at(t, ends + s * 2)? as u32, u16_at(t, starts + s * 2)? as u32);
                let delta = u16_at(t, deltas + s * 2)?;
                let ro = u16_at(t, ranges + s * 2)? as usize;
                if start > end || start == 0xffff {
                    continue;
                }
                for c in start..=end {
                    let g = if ro == 0 {
                        (c as u16).wrapping_add(delta)
                    } else {
                        let at = ranges + s * 2 + ro + (c - start) as usize * 2;
                        match u16_at(t, at) {
                            Some(0) | None => 0,
                            Some(g) => g.wrapping_add(delta),
                        }
                    };
                    if g != 0 {
                        map.insert(c, g);
                    }
                }
            }
        }
        12 => {
            let groups = u32_at(t, 12)? as usize;
            for i in 0..groups.min(1 << 20) {
                let r = 16 + i * 12;
                let (s, e, g) = (u32_at(t, r)?, u32_at(t, r + 4)?, u32_at(t, r + 8)?);
                if s > e || e > 0x10ffff || e - s > 0x10000 {
                    continue;
                }
                for c in s..=e {
                    let gid = g + (c - s);
                    if gid != 0 && gid < 0x10000 {
                        map.insert(c, gid as u16);
                    }
                }
            }
        }
        _ => return None,
    }
    Some(map)
}

/// The PostScript name (name ID 6), without characters a PDF name or a
/// font name should not have.
fn postscript_name(name: &[u8]) -> Option<String> {
    let count = u16_at(name, 2)? as usize;
    let strings = u16_at(name, 4)? as usize;
    let mut found: Option<String> = None;
    for i in 0..count {
        let r = 6 + i * 12;
        let (pid, id, len, off) = (u16_at(name, r)?, u16_at(name, r + 6)?, u16_at(name, r + 8)? as usize, u16_at(name, r + 10)? as usize);
        if id != 6 {
            continue;
        }
        let raw = name.get(strings + off..strings + off + len)?;
        let s: String = if pid == 3 || pid == 0 {
            let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units)
        } else {
            raw.iter().map(|&b| b as char).collect()
        };
        let s: String = s.chars().filter(|c| c.is_ascii_graphic() && !"()<>[]{}/%#".contains(*c)).collect();
        if !s.is_empty() {
            found = Some(s);
            if pid == 3 {
                break;
            }
        }
    }
    found
}

// ------------------------------------------------------------ system fonts

/// Font files tried for a style, then for any text: regular, bold, italic,
/// bold italic file names per family, then general fallbacks.
fn candidates(serif: bool, mono: bool, bold: bool, italic: bool) -> Vec<&'static str> {
    let pick = |f: [&'static str; 4]| f[(bold as usize) + 2 * (italic as usize)];
    let mut v = Vec::new();
    if mono {
        v.push(pick(["cour.ttf", "courbd.ttf", "couri.ttf", "courbi.ttf"]));
        v.push(pick(["LiberationMono-Regular.ttf", "LiberationMono-Bold.ttf", "LiberationMono-Italic.ttf", "LiberationMono-BoldItalic.ttf"]));
        v.push(pick(["DejaVuSansMono.ttf", "DejaVuSansMono-Bold.ttf", "DejaVuSansMono-Oblique.ttf", "DejaVuSansMono-BoldOblique.ttf"]));
        v.push(pick(["Courier New.ttf", "Courier New Bold.ttf", "Courier New Italic.ttf", "Courier New Bold Italic.ttf"]));
    } else if serif {
        v.push(pick(["times.ttf", "timesbd.ttf", "timesi.ttf", "timesbi.ttf"]));
        v.push(pick(["LiberationSerif-Regular.ttf", "LiberationSerif-Bold.ttf", "LiberationSerif-Italic.ttf", "LiberationSerif-BoldItalic.ttf"]));
        v.push(pick(["DejaVuSerif.ttf", "DejaVuSerif-Bold.ttf", "DejaVuSerif-Italic.ttf", "DejaVuSerif-BoldItalic.ttf"]));
        v.push(pick(["Times New Roman.ttf", "Times New Roman Bold.ttf", "Times New Roman Italic.ttf", "Times New Roman Bold Italic.ttf"]));
    }
    v.push(pick(["arial.ttf", "arialbd.ttf", "ariali.ttf", "arialbi.ttf"]));
    v.push(pick(["LiberationSans-Regular.ttf", "LiberationSans-Bold.ttf", "LiberationSans-Italic.ttf", "LiberationSans-BoldItalic.ttf"]));
    v.push(pick(["DejaVuSans.ttf", "DejaVuSans-Bold.ttf", "DejaVuSans-Oblique.ttf", "DejaVuSans-BoldOblique.ttf"]));
    v.push(pick(["Arial.ttf", "Arial Bold.ttf", "Arial Italic.ttf", "Arial Bold Italic.ttf"]));
    v.push(pick(["segoeui.ttf", "segoeuib.ttf", "segoeuii.ttf", "segoeuiz.ttf"]));
    // Scripts the Latin fonts lack.
    v.extend([
        "tahoma.ttf",
        "Nirmala.ttf",
        "msyh.ttc",
        "simsun.ttc",
        "msgothic.ttc",
        "YuGothR.ttc",
        "malgun.ttf",
        "seguisym.ttf",
        "NotoSans-Regular.ttf",
        "DroidSansFallbackFull.ttf",
        "Arial Unicode.ttf",
    ]);
    v
}

fn font_dirs() -> Vec<PathBuf> {
    let mut d = Vec::new();
    if cfg!(windows) {
        for var in ["WINDIR", "SystemRoot"] {
            if let Some(w) = std::env::var_os(var) {
                d.push(Path::new(&w).join("Fonts"));
            }
        }
        if let Some(l) = std::env::var_os("LOCALAPPDATA") {
            d.push(Path::new(&l).join("Microsoft").join("Windows").join("Fonts"));
        }
    } else if cfg!(target_os = "macos") {
        d.extend(["/System/Library/Fonts/Supplemental", "/Library/Fonts", "/System/Library/Fonts"].map(PathBuf::from));
    } else {
        d.extend(
            [
                "/usr/share/fonts/truetype/msttcorefonts",
                "/usr/share/fonts/truetype/liberation",
                "/usr/share/fonts/truetype/liberation2",
                "/usr/share/fonts/liberation",
                "/usr/share/fonts/truetype/dejavu",
                "/usr/share/fonts/dejavu",
                "/usr/share/fonts/TTF",
                "/usr/share/fonts/truetype/noto",
                "/usr/share/fonts/truetype/droid",
            ]
            .map(PathBuf::from),
        );
    }
    d.dedup();
    d
}

/// Fonts loaded so far, by path (`None`: not usable).
fn cache() -> &'static Mutex<HashMap<PathBuf, Option<Arc<TtfFont>>>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Option<Arc<TtfFont>>>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

pub fn load(path: &Path) -> Option<Arc<TtfFont>> {
    if let Some(f) = cache().lock().ok()?.get(path) {
        return f.clone();
    }
    let font = std::fs::read(path).ok().and_then(|d| TtfFont::parse(d, path.to_path_buf())).map(Arc::new);
    if font.is_none() {
        log::debug!("form font {}: not usable", path.display());
    }
    if let Ok(mut c) = cache().lock() {
        c.insert(path.to_path_buf(), font.clone());
    }
    font
}

/// The system font that best shows `chars` in the style asked for: the
/// first candidate that has all of them, else the one that has the most.
/// `PDFRUST_FORM_FONT` (a `.ttf` path) is tried first.
pub fn system_font(serif: bool, mono: bool, bold: bool, italic: bool, chars: &[char]) -> Option<Arc<TtfFont>> {
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("PDFRUST_FORM_FONT") {
        paths.push(PathBuf::from(p));
    }
    let dirs = font_dirs();
    for name in candidates(serif, mono, bold, italic) {
        for d in &dirs {
            paths.push(d.join(name));
        }
    }
    best_of(paths.iter().filter(|p| p.is_file()), chars)
}

pub fn best_of<'a>(paths: impl Iterator<Item = &'a PathBuf>, chars: &[char]) -> Option<Arc<TtfFont>> {
    let mut best: Option<(usize, Arc<TtfFont>)> = None;
    for p in paths {
        let Some(f) = load(p) else { continue };
        let have = chars.iter().filter(|&&c| c.is_whitespace() || f.has(c)).count();
        if have == chars.len() {
            return Some(f);
        }
        if have > 0 && best.as_ref().is_none_or(|(n, _)| have > *n) {
            best = Some((have, f));
        }
    }
    best.map(|(_, f)| f)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A minimal TrueType font: .notdef, "A" (a triangle), "B" (a composite
    /// of A), "Č" mapped to B; 1000 units per em.
    pub(crate) fn tiny_font() -> Vec<u8> {
        let simple = {
            // 1 contour, 3 points, all on curve, coordinates as words.
            let mut g = Vec::new();
            g.extend_from_slice(&1i16.to_be_bytes());
            g.extend_from_slice(&[0, 0, 0, 0, 0x01, 0xf4, 0x02, 0xbc]); // bbox 0 0 500 700
            g.extend_from_slice(&2u16.to_be_bytes()); // end point
            g.extend_from_slice(&0u16.to_be_bytes()); // no instructions
            g.extend_from_slice(&[1, 1, 1]); // flags: on curve
            for x in [0i16, 500, -250] {
                g.extend_from_slice(&x.to_be_bytes());
            }
            for y in [0i16, 0, 700] {
                g.extend_from_slice(&y.to_be_bytes());
            }
            while g.len() % 4 != 0 {
                g.push(0);
            }
            g
        };
        let composite = {
            let mut g = Vec::new();
            g.extend_from_slice(&(-1i16).to_be_bytes());
            g.extend_from_slice(&[0, 0, 0, 0, 0x01, 0xf4, 0x02, 0xbc]);
            g.extend_from_slice(&(0x0001u16 | 0x0002).to_be_bytes()); // words, xy values
            g.extend_from_slice(&1u16.to_be_bytes()); // glyph A
            g.extend_from_slice(&[0, 0, 0, 0]);
            g
        };
        let glyf = [simple.clone(), composite.clone()].concat();
        let mut loca = Vec::new();
        for o in [0u32, 0, simple.len() as u32, glyf.len() as u32] {
            loca.extend_from_slice(&o.to_be_bytes());
        }
        let mut head = vec![0u8; 54];
        head[..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        head[40..42].copy_from_slice(&500i16.to_be_bytes());
        head[42..44].copy_from_slice(&700i16.to_be_bytes());
        head[50..52].copy_from_slice(&1u16.to_be_bytes());
        let mut hhea = vec![0u8; 36];
        hhea[..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
        hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
        hhea[34..36].copy_from_slice(&3u16.to_be_bytes());
        let mut maxp = vec![0u8; 6];
        maxp[..4].copy_from_slice(&0x0000_5000u32.to_be_bytes());
        maxp[4..6].copy_from_slice(&3u16.to_be_bytes());
        let mut hmtx = Vec::new();
        for (w, l) in [(500u16, 0i16), (600, 0), (650, 0)] {
            hmtx.extend_from_slice(&w.to_be_bytes());
            hmtx.extend_from_slice(&l.to_be_bytes());
        }
        // cmap: (3,1) format 4 with segments A..B (delta), Č (delta), 0xFFFF.
        let segs: [(u16, u16, i16); 3] = [(0x41, 0x42, 1 - 0x41), (0x10c, 0x10c, 2 - 0x10c), (0xffff, 0xffff, 1)];
        let mut sub = Vec::new();
        sub.extend_from_slice(&4u16.to_be_bytes());
        sub.extend_from_slice(&((16 + segs.len() * 8) as u16).to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&((segs.len() * 2) as u16).to_be_bytes());
        sub.extend_from_slice(&[0, 4, 0, 1, 0, 2]);
        for s in segs {
            sub.extend_from_slice(&s.1.to_be_bytes());
        }
        sub.extend_from_slice(&0u16.to_be_bytes());
        for s in segs {
            sub.extend_from_slice(&s.0.to_be_bytes());
        }
        for s in segs {
            sub.extend_from_slice(&s.2.to_be_bytes());
        }
        for _ in segs {
            sub.extend_from_slice(&0u16.to_be_bytes());
        }
        let mut cmap = Vec::new();
        cmap.extend_from_slice(&[0, 0, 0, 1, 0, 3, 0, 1, 0, 0, 0, 12]);
        cmap.extend_from_slice(&sub);
        let mut tables = vec![
            (*b"cmap", cmap),
            (*b"glyf", glyf),
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"hmtx", hmtx),
            (*b"loca", loca),
            (*b"maxp", maxp),
        ];
        tables.sort_by(|a, b| a.0.cmp(&b.0));
        write_font(&tables)
    }

    #[test]
    fn reads_and_subsets_a_font() {
        let f = TtfFont::parse(tiny_font(), PathBuf::from("tiny.ttf")).unwrap();
        assert_eq!(f.units_per_em, 1000);
        assert_eq!((f.gid('A'), f.gid('B'), f.gid('Č'), f.gid('x')), (Some(1), Some(2), Some(2), None));
        assert_eq!(f.width1000(2), 650.0);
        assert_eq!((f.ascent, f.descent), (800, -200));
        // B is a composite of A: subsetting B keeps A, and the glyph ids.
        let sub = f.subset(&[2].into_iter().collect()).unwrap();
        assert_eq!(checksum(&sub), 0xB1B0_AFBA, "the head checksum adjustment is right");
        let n = u16_at(&sub, 4).unwrap() as usize;
        let mut t = HashMap::new();
        for i in 0..n {
            let r = 12 + i * 16;
            let tag: [u8; 4] = sub[r..r + 4].try_into().unwrap();
            let (o, l) = (u32_at(&sub, r + 8).unwrap() as usize, u32_at(&sub, r + 12).unwrap() as usize);
            if &tag != b"head" {
                assert_eq!(checksum(&sub[o..o + l]), u32_at(&sub, r + 4).unwrap(), "checksum of {:?}", std::str::from_utf8(&tag));
            }
            t.insert(tag, &sub[o..o + l]);
        }
        assert_eq!(u16_at(t[b"maxp"], 4), Some(3));
        let loca: Vec<u32> = t[b"loca"].chunks(4).map(|c| u32::from_be_bytes(c.try_into().unwrap())).collect();
        assert_eq!(loca.len(), 4);
        assert!(loca[1] == loca[0], ".notdef is empty here");
        assert!(loca[2] > loca[1] && loca[3] > loca[2], "A (a part of B) and B are kept");
        assert_eq!(&t[b"glyf"][..loca[2] as usize], f.glyph_data(1));
        assert_eq!(u16_at(t[b"hmtx"], 8), Some(650));
        // Only A: B is dropped (empty), the ids stay.
        let sub = f.subset(&[1].into_iter().collect()).unwrap();
        assert!(sub.len() < f.data.len() + 64);
    }
}
