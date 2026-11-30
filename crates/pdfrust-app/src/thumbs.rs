//! Page thumbnails for the side panel.
//!
//! Most come from the whole-page previews the engine rasterizes anyway (and
//! from the previews read back from the disk cache): each page's preview is
//! captured once, scaled down and kept as an egui texture. The engine only
//! keeps previews of the pages around the view, though; for the pages the
//! side panel shows that have none yet (scrolling the panel of a 500-page
//! document), a low-priority thread renders small thumbnails on demand on
//! the CPU (hayro), newest request first: pages scrolled away before their
//! turn are dropped from its list. A thumbnail from the engine replaces
//! nothing and is never replaced (whichever comes first stays), except that
//! pages changed by an edit only take the engine's (the CPU renderer reads
//! the file as it was opened).
//!
//! Hooks for the app: [`set_wake`] once at start, [`Thumbs::set_document`]
//! when a document is shown, [`Thumbs::set_rotation`] when the view turns,
//! [`Thumbs::want`] from the panel for every row it draws, and
//! [`Thumbs::poll`] once per frame.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};

/// Longer side of a thumbnail texture, pixels.
pub const THUMB_SIDE: usize = 256;
/// Thumbnails kept (least recently shown dropped first): about 40 MB of
/// textures at most.
const MAX_THUMBS: usize = 160;
/// Pages rendered on demand per request at most (more rows than a panel
/// shows at once).
const MAX_WANTED: usize = 48;

type Wake = Arc<dyn Fn() + Send + Sync>;

static WAKE: OnceLock<Wake> = OnceLock::new();

/// How a finished on-demand thumbnail gets the next frame drawn (the app's
/// wake callback; set once).
pub fn set_wake(wake: Wake) {
    let _ = WAKE.set(wake);
}

/// The on-demand renderer's thread (ends when this is dropped).
struct Renderer {
    tx: Sender<Vec<u32>>,
    rx: Receiver<(u64, u32, usize, usize, Vec<u8>)>,
}

pub struct Thumbs {
    /// Pages that have a thumbnail (shared with the capture filter, which
    /// runs on the engine's raster thread).
    have: Arc<Mutex<HashSet<u32>>>,
    textures: HashMap<u32, egui::TextureHandle>,
    /// Least recently shown first.
    order: VecDeque<u32>,
    /// Bumped whenever the set of thumbnails changes.
    generation: u64,
    /// The document the CPU thumbnails are rendered from, and the view's
    /// turn (degrees clockwise).
    doc: Option<Arc<pdfrust_scene::Document>>,
    rotation: u32,
    renderer: Option<Renderer>,
    /// Requests of the current document and turn (older results are
    /// dropped).
    epoch: u64,
    /// Pages the panel drew since the last `poll`.
    wanted: Mutex<Vec<u32>>,
    wanted_changed: AtomicBool,
    /// The last list sent to the renderer.
    sent: Vec<u32>,
    /// Pages changed by an edit: only the engine's preview shows them right.
    engine_only: HashSet<u32>,
    /// How the document is shown (`docview.rs`): the CPU thumbnails are
    /// recoloured like it, or not made at all (`None`) while it shows
    /// layers otherwise than the file (the CPU renderer reads the file as
    /// it is).
    cpu: Option<Option<pdfrust_scene::Recolor>>,
}

impl Thumbs {
    pub fn new() -> Self {
        Self {
            have: Arc::new(Mutex::new(HashSet::new())),
            textures: HashMap::new(),
            order: VecDeque::new(),
            generation: 0,
            doc: None,
            rotation: 0,
            renderer: None,
            epoch: 0,
            wanted: Mutex::new(Vec::new()),
            wanted_changed: AtomicBool::new(false),
            sent: Vec::new(),
            engine_only: HashSet::new(),
            cpu: Some(None),
        }
    }

    /// How the shown view differs from the file (`app/views.rs`):
    /// `recolor`, the reading mode's colours; `layers_changed`, the user
    /// changed layers (CPU thumbnails would show the file's). A change
    /// makes the thumbnails anew.
    pub fn set_view(&mut self, recolor: Option<pdfrust_scene::Recolor>, layers_changed: bool) {
        let cpu = (!layers_changed).then_some(recolor);
        if cpu != self.cpu {
            self.cpu = cpu;
            self.clear();
        }
    }

    /// Forget every thumbnail (a new document, the view turned). Renders in
    /// flight are dropped.
    pub fn clear(&mut self) {
        if let Ok(mut h) = self.have.lock() {
            h.clear();
        }
        self.textures.clear();
        self.order.clear();
        self.generation += 1;
        self.restart_renderer();
    }

    fn restart_renderer(&mut self) {
        self.renderer = None;
        self.epoch += 1;
        self.sent.clear();
        if let Ok(mut w) = self.wanted.lock() {
            w.clear();
        }
    }

    /// The document shown (thumbnails of the previous one go), turned by
    /// `rotation` degrees clockwise.
    pub fn set_document(&mut self, doc: Option<Arc<pdfrust_scene::Document>>, rotation: u32) {
        self.clear();
        self.engine_only.clear();
        self.doc = doc;
        self.rotation = rotation % 360;
    }

    /// The view was turned: thumbnails are made turned from now on.
    pub fn set_rotation(&mut self, rotation: u32) {
        if rotation % 360 != self.rotation {
            self.rotation = rotation % 360;
            self.clear();
        }
    }

    /// The page changed (an edit): its thumbnail is made again from its
    /// next preview.
    pub fn forget(&mut self, page: u32) {
        self.engine_only.insert(page);
        if let Ok(mut h) = self.have.lock() {
            h.remove(&page);
        }
        if self.textures.remove(&page).is_some() {
            self.order.retain(|&p| p != page);
            self.generation += 1;
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn get(&self, page: u32) -> Option<&egui::TextureHandle> {
        self.textures.get(&page)
    }

    /// The panel shows `page` (call for every row drawn): it is kept longer,
    /// and rendered if it has no thumbnail yet.
    pub fn want(&self, page: u32) {
        if let Ok(mut w) = self.wanted.lock() {
            if w.len() < MAX_WANTED * 4 && !w.contains(&page) {
                w.push(page);
            }
        }
        self.wanted_changed.store(true, Ordering::Relaxed);
    }

    /// Once per frame: take finished thumbnails, and tell the renderer which
    /// pages the panel showed last (it drops the ones scrolled away).
    pub fn poll(&mut self, ctx: &egui::Context) {
        let mut done = Vec::new();
        if let Some(r) = &self.renderer {
            while let Ok(t) = r.rx.try_recv() {
                done.push(t);
            }
        }
        for (epoch, page, w, h, rgba) in done {
            if epoch == self.epoch && !self.engine_only.contains(&page) {
                self.add(ctx, page, w as u32, h as u32, &rgba);
            }
        }
        if !self.wanted_changed.swap(false, Ordering::Relaxed) {
            return;
        }
        let shown = self.wanted.lock().map(|mut w| std::mem::take(&mut *w)).unwrap_or_default();
        // Shown again: dropped last.
        for &p in &shown {
            if self.textures.contains_key(&p) {
                if let Some(i) = self.order.iter().position(|&o| o == p) {
                    self.order.remove(i);
                    self.order.push_back(p);
                }
            }
        }
        let Some(recolor) = self.cpu else { return };
        let missing: Vec<u32> =
            shown.into_iter().filter(|p| !self.textures.contains_key(p) && !self.engine_only.contains(p)).take(MAX_WANTED).collect();
        if missing == self.sent {
            return;
        }
        self.sent = missing.clone();
        if missing.is_empty() && self.renderer.is_none() {
            return;
        }
        let Some(doc) = self.doc.clone() else { return };
        if self.renderer.is_none() {
            self.renderer = spawn_renderer(doc, self.rotation, self.epoch, recolor);
        }
        if let Some(r) = &self.renderer {
            let _ = r.tx.send(missing);
        }
    }

    /// For `Engine::set_preview_capture`: pages without a thumbnail.
    pub fn capture_filter(&self) -> Arc<dyn Fn(u32) -> bool + Send + Sync> {
        let have = self.have.clone();
        Arc::new(move |page| have.lock().map(|h| !h.contains(&page)).unwrap_or(false))
    }

    /// Make the thumbnail of `page` from its preview (tightly packed RGBA8,
    /// `width` x `height`). Returns whether one was added.
    pub fn add(&mut self, ctx: &egui::Context, page: u32, width: u32, height: u32, rgba: &[u8]) -> bool {
        let (w, h) = (width as usize, height as usize);
        if w == 0 || h == 0 || rgba.len() != w * h * 4 || self.textures.contains_key(&page) {
            return false;
        }
        let (tw, th, pixels) = downscale(w, h, rgba, THUMB_SIDE);
        let image = egui::ColorImage::from_rgba_premultiplied([tw, th], &pixels);
        let tex = ctx.load_texture(format!("thumb-{page}"), image, egui::TextureOptions::LINEAR);
        self.textures.insert(page, tex);
        self.order.push_back(page);
        let mut dropped = Vec::new();
        while self.order.len() > MAX_THUMBS {
            if let Some(old) = self.order.pop_front() {
                self.textures.remove(&old);
                dropped.push(old);
            }
        }
        if let Ok(mut have) = self.have.lock() {
            have.insert(page);
            for old in dropped {
                // Captured again the next time its preview is rasterized.
                have.remove(&old);
            }
        }
        self.generation += 1;
        true
    }
}

/// The on-demand renderer: renders the latest list of pages, newest list
/// first; a new list replaces the rest of the old one.
fn spawn_renderer(doc: Arc<pdfrust_scene::Document>, rotation: u32, epoch: u64, recolor: Option<pdfrust_scene::Recolor>) -> Option<Renderer> {
    let (tx, jobs) = mpsc::channel::<Vec<u32>>();
    let (out, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("pdfrust-thumbs".into()).spawn(move || {
        lower_priority();
        let pdf = doc.raw_pdf();
        let cache = hayro::RenderCache::new();
        let mut list: VecDeque<u32> = VecDeque::new();
        loop {
            // The newest request wins. (Err(true): the `Thumbs` was dropped
            // or restarted.)
            let next = if list.is_empty() {
                jobs.recv().map_err(|_| true)
            } else {
                jobs.try_recv().map_err(|e| e == mpsc::TryRecvError::Disconnected)
            };
            match next {
                Ok(l) => {
                    list = l.into();
                    while let Ok(l) = jobs.try_recv() {
                        list = l.into();
                    }
                }
                Err(true) => return,
                Err(false) => {}
            }
            let Some(page) = list.pop_front() else { continue };
            if let Some((w, h, mut rgba)) = render(pdf, &cache, page, rotation) {
                if let Some(r) = &recolor {
                    recolor_pixels(&mut rgba, r);
                }
                if out.send((epoch, page, w, h, rgba)).is_err() {
                    return;
                }
                if let Some(wake) = WAKE.get() {
                    wake();
                }
            }
        }
    });
    match spawned {
        Ok(_) => Some(Renderer { tx, rx }),
        Err(e) => {
            log::warn!("no thumbnails on demand: {e}");
            None
        }
    }
}

/// One thumbnail on the CPU (premultiplied RGBA8 on white), turned by
/// `rotation`; `None` for a page that cannot be drawn.
fn render<'a>(pdf: &'a hayro::hayro_syntax::Pdf, cache: &hayro::RenderCache<'a>, page: u32, rotation: u32) -> Option<(usize, usize, Vec<u8>)> {
    let pages = pdf.pages();
    let p = pages.get(page as usize)?;
    let (w, h) = p.render_dimensions();
    if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
        return None;
    }
    let scale = THUMB_SIDE as f32 / w.max(h);
    // A malformed page must not take the thread down.
    let pix = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        hayro::render(
            p,
            cache,
            &hayro::hayro_interpret::InterpreterSettings::default(),
            &hayro::RenderSettings::default(),
            &hayro::PixmapSettings { x_scale: scale, y_scale: scale, bg_color: hayro::vello_cpu::color::palette::css::WHITE },
        )
    }))
    .ok()?;
    let (pw, ph) = (pix.width() as usize, pix.height() as usize);
    if pw == 0 || ph == 0 {
        return None;
    }
    Some(rotate(pw, ph, pix.data_as_u8_slice(), rotation))
}

/// A thumbnail in a reading mode's colours (opaque pixels on paper, so
/// premultiplied is straight). Images cannot be told from vector content
/// here: everything follows the mode, as the engine does for vectors.
pub fn recolor_pixels(rgba: &mut [u8], r: &pdfrust_scene::Recolor) {
    // Thumbnails have few distinct colours (text on paper): remember them.
    let mut last: Option<([u8; 3], [u8; 3])> = None;
    for px in rgba.chunks_exact_mut(4) {
        let c = [px[0], px[1], px[2]];
        let out = match last {
            Some((from, to)) if from == c => to,
            _ => {
                let m = r.map_rgb(c.map(|v| v as f32 / 255.0)).map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                last = Some((c, m));
                m
            }
        };
        px[..3].copy_from_slice(&out);
    }
}

/// An RGBA8 image turned clockwise by `degrees` (a multiple of 90).
pub fn rotate(w: usize, h: usize, rgba: &[u8], degrees: u32) -> (usize, usize, Vec<u8>) {
    let q = (degrees / 90) % 4;
    if q == 0 {
        return (w, h, rgba.to_vec());
    }
    let (ow, oh) = if q == 2 { (w, h) } else { (h, w) };
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let (nx, ny) = match q {
                1 => (h - 1 - y, x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (y, w - 1 - x),
            };
            let s = (y * w + x) * 4;
            let d = (ny * ow + nx) * 4;
            out[d..d + 4].copy_from_slice(&rgba[s..s + 4]);
        }
    }
    (ow, oh, out)
}

/// Thumbnails must never slow the view down.
fn lower_priority() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentThread() -> isize;
            fn SetThreadPriority(thread: isize, priority: i32) -> i32;
        }
        const THREAD_PRIORITY_LOWEST: i32 = -2;
        // SAFETY: the pseudo handle of this thread.
        unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
        }
    }
}

/// Scale an RGBA8 image down so that its longer side is at most `max_side`,
/// averaging the source pixels each result pixel covers. Images that are
/// already small enough are returned as they are. Uses AVX2 when the CPU
/// has it (the build baseline is x86-64-v2), else [`downscale_scalar`]; both
/// give the same bytes.
pub fn downscale(w: usize, h: usize, rgba: &[u8], max_side: usize) -> (usize, usize, Vec<u8>) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the CPU supports AVX2 (checked just above).
        return unsafe { downscale_avx2(w, h, rgba, max_side) };
    }
    downscale_scalar(w, h, rgba, max_side)
}

/// The portable [`downscale`] (and the AVX2 version's test oracle).
pub fn downscale_scalar(w: usize, h: usize, rgba: &[u8], max_side: usize) -> (usize, usize, Vec<u8>) {
    let long = w.max(h);
    if long <= max_side {
        return (w, h, rgba.to_vec());
    }
    let tw = (w * max_side).div_ceil(long).max(1);
    let th = (h * max_side).div_ceil(long).max(1);
    let mut out = vec![0u8; tw * th * 4];
    for ty in 0..th {
        let y0 = ty * h / th;
        let y1 = ((ty + 1) * h).div_ceil(th).clamp(y0 + 1, h);
        for tx in 0..tw {
            let x0 = tx * w / tw;
            let x1 = ((tx + 1) * w).div_ceil(tw).clamp(x0 + 1, w);
            let mut sum = [0u32; 4];
            for y in y0..y1 {
                let row = &rgba[(y * w + x0) * 4..(y * w + x1) * 4];
                for (i, &v) in row.iter().enumerate() {
                    sum[i % 4] += v as u32;
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            let o = (ty * tw + tx) * 4;
            for c in 0..4 {
                out[o + c] = ((sum[c] + n / 2) / n) as u8;
            }
        }
    }
    (tw, th, out)
}

/// [`downscale_scalar`] with the box sums done 4 pixels (16 bytes) at a
/// time: bytes widened to u32 lanes (`vpmovzxbd`, R G B A R G B A) and
/// added; the lanes and the 1-3 pixel tail folded into the same u32 sums
/// as the scalar code, so the result is bit-identical.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn downscale_avx2(w: usize, h: usize, rgba: &[u8], max_side: usize) -> (usize, usize, Vec<u8>) {
    use std::arch::x86_64::*;
    let long = w.max(h);
    if long <= max_side {
        return (w, h, rgba.to_vec());
    }
    let tw = (w * max_side).div_ceil(long).max(1);
    let th = (h * max_side).div_ceil(long).max(1);
    let mut out = vec![0u8; tw * th * 4];
    for ty in 0..th {
        let y0 = ty * h / th;
        let y1 = ((ty + 1) * h).div_ceil(th).clamp(y0 + 1, h);
        for tx in 0..tw {
            let x0 = tx * w / tw;
            let x1 = ((tx + 1) * w).div_ceil(tw).clamp(x0 + 1, w);
            let mut acc = _mm256_setzero_si256();
            let mut sum = [0u32; 4];
            for y in y0..y1 {
                let row = &rgba[(y * w + x0) * 4..(y * w + x1) * 4];
                let (quads, rest) = row.as_chunks::<16>();
                for q in quads {
                    // SAFETY: `q` has 16 bytes; 8-byte unaligned loads.
                    let (a, b) = unsafe { (_mm_loadl_epi64(q.as_ptr().cast()), _mm_loadl_epi64(q.as_ptr().add(8).cast())) };
                    acc = _mm256_add_epi32(acc, _mm256_add_epi32(_mm256_cvtepu8_epi32(a), _mm256_cvtepu8_epi32(b)));
                }
                for (i, &v) in rest.iter().enumerate() {
                    sum[i % 4] += v as u32;
                }
            }
            let mut lanes = [0u32; 8];
            // SAFETY: 32 bytes of `lanes`; unaligned store.
            unsafe { _mm256_storeu_si256(lanes.as_mut_ptr().cast(), acc) };
            for (c, s) in sum.iter_mut().enumerate() {
                *s += lanes[c] + lanes[c + 4];
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            let o = (ty * tw + tx) * 4;
            for c in 0..4 {
                out[o + c] = ((sum[c] + n / 2) / n) as u8;
            }
        }
    }
    (tw, th, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscale_keeps_the_aspect_and_averages() {
        // 400 x 200, left half black, right half white, opaque.
        let (w, h) = (400usize, 200usize);
        let mut img = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let v = if x < w / 2 { 0 } else { 255 };
                img[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let (tw, th, out) = downscale(w, h, &img, 100);
        assert_eq!((tw, th), (100, 50));
        assert_eq!(out.len(), tw * th * 4);
        assert_eq!(&out[0..4], &[0, 0, 0, 255]);
        assert_eq!(&out[(tw - 1) * 4..tw * 4], &[255, 255, 255, 255]);
        // Uniform areas stay uniform.
        assert!(out.chunks_exact(4).all(|p| p[3] == 255 && (p[0] == 0 || p[0] == 255)));

        // A size that does not divide evenly still covers every source pixel.
        let (tw, th, out) = downscale(7, 5, &vec![200u8; 7 * 5 * 4], 3);
        assert_eq!((tw, th), (3, 3));
        assert!(out.iter().all(|&v| v == 200));

        // Small images pass through.
        let small = vec![9u8; 4 * 3 * 4];
        assert_eq!(downscale(4, 3, &small, 256), (4, 3, small));
    }

    /// The dispatched downscale (AVX2 where available) equals the scalar
    /// one on random images: odd sizes, every tail length, portrait and
    /// landscape, small and large reductions.
    #[test]
    fn avx2_downscale_matches_the_scalar_one() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for (w, h, side) in [(400usize, 200usize, 100usize), (7, 5, 3), (13, 101, 10), (257, 3, 64), (1000, 1414, 172), (31, 33, 30), (9, 9, 1), (5, 600, 7)] {
            let img: Vec<u8> = (0..w * h * 4).map(|_| rnd() as u8).collect();
            let a = downscale(w, h, &img, side);
            assert_eq!(a, downscale_scalar(w, h, &img, side), "{w} x {h} -> {side}");
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: AVX2 is there.
                assert_eq!(unsafe { downscale_avx2(w, h, &img, side) }, a, "{w} x {h} -> {side}");
            }
        }
        // Saturated input: the u32 sums of the widest box do not differ either.
        let white = vec![255u8; 2000 * 30 * 4];
        assert_eq!(downscale(2000, 30, &white, 2), downscale_scalar(2000, 30, &white, 2));
    }

    #[test]
    fn capture_filter_wants_pages_without_a_thumbnail() {
        let ctx = egui::Context::default();
        let mut t = Thumbs::new();
        let f = t.capture_filter();
        assert!(f(3));
        let g0 = t.generation();
        assert!(t.add(&ctx, 3, 2, 2, &[255u8; 16]));
        assert!(!f(3), "captured once");
        assert!(f(4));
        assert!(t.get(3).is_some() && t.get(4).is_none());
        assert!(t.generation() > g0);
        assert!(!t.add(&ctx, 3, 2, 2, &[255u8; 16]), "no duplicate");
        assert!(!t.add(&ctx, 5, 2, 2, &[255u8; 15]), "wrong length");
        t.clear();
        assert!(f(3) && t.get(3).is_none());
    }

    #[test]
    fn rotation_turns_clockwise() {
        // 2 x 1: red, green.
        let img = [255, 0, 0, 255, 0, 255, 0, 255];
        let (w, h, r) = rotate(2, 1, &img, 90);
        assert_eq!((w, h), (1, 2));
        assert_eq!(&r[..4], &[255, 0, 0, 255], "the left pixel goes to the top");
        let (w, h, r) = rotate(2, 1, &img, 180);
        assert_eq!((w, h, &r[..4]), (2, 1, &[0, 255, 0, 255][..]));
        let (w, h, r) = rotate(2, 1, &img, 270);
        assert_eq!((w, h, &r[..4]), (1, 2, &[0, 255, 0, 255][..]));
        assert_eq!(rotate(2, 1, &img, 0).2, img.to_vec());
    }

    #[test]
    fn pages_shown_in_the_panel_are_rendered_on_demand() {
        let ctx = egui::Context::default();
        let bytes = pdfrust_scene::testpdf::simple(30, &[], |_| Vec::new()).finish(1);
        let doc = pdfrust_scene::Document::from_bytes(Arc::new(bytes)).unwrap();
        let mut t = Thumbs::new();
        t.set_document(Some(doc.clone()), 0);
        // The panel shows pages 20..24, far from any engine preview.
        let wait = |t: &mut Thumbs, pages: &[u32]| {
            for _ in 0..500 {
                for &p in pages {
                    t.want(p);
                }
                t.poll(&ctx);
                if pages.iter().all(|&p| t.get(p).is_some()) {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            false
        };
        assert!(wait(&mut t, &[20, 21, 22, 23]), "on-demand thumbnails");
        let [tw, th] = t.get(20).unwrap().size();
        assert_eq!(tw.max(th), THUMB_SIDE);
        // A page changed by an edit waits for the engine's preview.
        t.forget(21);
        for _ in 0..30 {
            t.want(21);
            t.poll(&ctx);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(t.get(21).is_none());
        // A new document: the old one's thumbnails go, results in flight too.
        t.set_document(Some(doc.clone()), 90);
        assert!(t.get(20).is_none());
        assert!(wait(&mut t, &[5]));
        let [tw, th] = t.get(5).unwrap().size();
        use pdfrust_core::PageSource as _;
        let s = doc.page_size(5);
        // Turned a quarter: the wider side swaps.
        assert_eq!(tw > th, s.height > s.width, "{tw}x{th} for {}x{}", s.width, s.height);
    }

    #[test]
    fn reading_modes_recolour_cpu_thumbnails_and_changed_layers_stop_them() {
        let mut px = vec![255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255, 255];
        recolor_pixels(&mut px, &pdfrust_scene::Recolor::night());
        assert!(px[0] < 40 && px[4] > 215, "white paper dark, black ink light: {px:?}");
        assert_eq!(&px[0..4], &px[8..12]);
        assert_eq!(px[3], 255);
        let mut t = Thumbs::new();
        let g = t.generation();
        t.set_view(None, false);
        assert_eq!(t.generation(), g, "nothing changed");
        t.set_view(Some(pdfrust_scene::Recolor::sepia()), false);
        assert!(t.generation() > g);
        t.set_view(None, true);
        assert_eq!(t.cpu, None);
    }
}
