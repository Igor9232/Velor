//! Time breakdown of `load_page` (a measurement, not a test):
//!
//!     PDFRUST_PROF_FILES="a.pdf;b.pdf" cargo test --release -p pdfrust-scene \
//!         prof::load_breakdown -- --ignored --nocapture
//!
//! For every file (page 1, or `file.pdf#N` for page N), several rounds on a
//! freshly opened document, each phase on its own, reporting the minimum and
//! median wall time and the minimum CPU cycles of the calling thread (on
//! Windows; much less disturbed by other load on the machine than wall time,
//! but blind to work on other threads):
//!
//! * `load_page (cold)`: `Document::load_page_list` on a fresh document, as
//!   the CLI's `bench` measures it;
//! * `decompress`: decoding the content stream (Flate) - `Page::page_stream`;
//! * `lex`: `TypedIter` over the decoded stream (operators and operands);
//! * `interp cold`/`interp warm`: the interpreter into a device that keeps
//!   nothing (cold = first interpretation of the document: fonts and
//!   colour spaces are loaded);
//! * `record cold`/`record warm`: the interpreter into the `Recorder`
//!   (minus `finish`); `record - interp` is the recorder's own cost;
//! * `finish`: `Recorder::finish_parts` (shrinking, `DisplayList::new`:
//!   bounding box, byte count, spatial index);
//! * `pagelist`: `PageList::new` (image list, statistics).
//!
//! `PDFRUST_PROF_INFO=1` also prints the size of the content stream, the
//! page faults of the phases and the sizes of the display list;
//! `PDFRUST_PROF_CALLBACKS=1` the time spent in each kind of recorder
//! callback (TSC ticks, x86-64 only); `PDFRUST_PROF_PAR=<workers>` times
//! lexing alone through `ParallelLexer` (typed and untyped) against the
//! sequential lexer. The interpreter's own switch `PDFRUST_SERIAL_LEX=1`
//! applies to the phases that interpret.

use std::time::{Duration, Instant};

use hayro_interpret::hayro_syntax::content::TypedIter;
use hayro_interpret::{DummyDevice, interpret_page};

use crate::list::PageList;
use crate::record::{ImageMap, Recorder};
use crate::Document;

/// CPU cycles of the calling thread so far.
#[cfg(windows)]
fn cycles() -> u64 {
    extern "system" {
        fn GetCurrentThread() -> isize;
        fn QueryThreadCycleTime(thread: isize, cycles: *mut u64) -> i32;
    }
    let mut c = 0u64;
    // SAFETY: a pseudo handle of the current thread and a valid out pointer.
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut c) };
    c
}

#[cfg(not(windows))]
fn cycles() -> u64 {
    0
}

/// Page faults of this process so far.
#[cfg(windows)]
fn page_faults() -> u64 {
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        page_faults: u32,
        rest: [usize; 8],
    }
    extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn K32GetProcessMemoryInfo(process: *mut std::ffi::c_void, counters: *mut Counters, cb: u32) -> i32;
    }
    let mut c = Counters { cb: std::mem::size_of::<Counters>() as u32, ..Default::default() };
    // SAFETY: a pseudo handle of this process and a properly sized struct.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.page_faults as u64
}

#[cfg(not(windows))]
fn page_faults() -> u64 {
    0
}

/// Wall time and cycles of the calling thread.
#[derive(Default, Clone, Copy)]
struct M(Duration, u64);

fn measure<T>(f: impl FnOnce() -> T) -> (T, M) {
    let (t, c) = (Instant::now(), cycles());
    let r = f();
    (r, M(t.elapsed(), cycles() - c))
}

#[derive(Default, Clone, Copy)]
struct Phases {
    load_page: M,
    decompress: M,
    lex: M,
    interp_cold: M,
    interp_warm: M,
    record_cold: M,
    record_warm: M,
    finish: M,
    pagelist: M,
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

fn round(path: &str, index: usize) -> Phases {
    let mut p = Phases::default();
    {
        let doc = Document::open(path).unwrap();
        let pf = page_faults();
        let (page, m) = measure(|| doc.load_page_list(index).unwrap());
        p.load_page = m;
        if std::env::var_os("PDFRUST_PROF_INFO").is_some() {
            println!("  [load_page: {} page faults]", page_faults() - pf);
        }
        drop(page);
    }
    let doc = Document::open(path).unwrap();
    let page = &doc.pdf.pages()[index];
    let pf = page_faults();
    let (stream, m) = measure(|| page.page_stream().unwrap_or(&[]));
    p.decompress = m;
    let info = std::env::var_os("PDFRUST_PROF_INFO").is_some();
    if info {
        println!("  [decompress: {} page faults]", page_faults() - pf);
    }

    let (n, m) = measure(|| {
        let mut ops = TypedIter::new(stream);
        let mut n = 0usize;
        while ops.next().is_some() {
            n += 1;
        }
        n
    });
    p.lex = m;
    if std::env::var_os("PDFRUST_PROF_PAR").is_some() {
        use hayro_interpret::hayro_syntax::content::ParallelLexer;
        let workers: usize = std::env::var("PDFRUST_PROF_PAR").unwrap().parse().unwrap_or(2);
        let (k, m) = measure(|| {
            let lexer = ParallelLexer::new(stream, workers);
            std::thread::scope(|s| {
                for _ in 0..workers {
                    s.spawn(|| lexer.work(stream));
                }
                let mut ops = TypedIter::parallel(stream, &lexer);
                let mut n = 0usize;
                while ops.next().is_some() {
                    n += 1;
                }
                lexer.cancel();
                n
            })
        });
        println!("  [lex parallel ({workers} workers): {:.2} ms, {:.1} Mcycles, {k} ops]", ms(m.0), m.1 as f64 / 1e6);
        use hayro_interpret::hayro_syntax::content::UntypedIter;
        let (k, m) = measure(|| {
            let lexer = ParallelLexer::new(stream, workers);
            std::thread::scope(|s| {
                for _ in 0..workers {
                    s.spawn(|| lexer.work(stream));
                }
                let mut ops = UntypedIter::parallel(stream, &lexer);
                let mut n = 0usize;
                while ops.next().is_some() {
                    n += 1;
                }
                lexer.cancel();
                n
            })
        });
        println!("  [untyped parallel: {:.2} ms, {:.1} Mcycles, {k} ops]", ms(m.0), m.1 as f64 / 1e6);
        let (k, m) = measure(|| {
            let mut ops = UntypedIter::new(stream);
            let mut n = 0usize;
            while ops.next().is_some() {
                n += 1;
            }
            n
        });
        println!("  [untyped serial: {:.2} ms, {:.1} Mcycles, {k} ops]", ms(m.0), m.1 as f64 / 1e6);
    }
    if std::env::var_os("PDFRUST_PROF_INFO").is_some() {
        println!("  [{} bytes decoded, {n} operators]", stream.len());
        let mid = stream.len() / 2;
        println!("  [{:?}]", String::from_utf8_lossy(&stream[..stream.len().min(400)]));
        println!("  [{:?}]", String::from_utf8_lossy(&stream[mid..stream.len().min(mid + 400)]));
    }

    let interp = || {
        doc.with_page(index, |page, ctx| measure(|| interpret_page(page, ctx, &mut DummyDevice)).1).unwrap()
    };
    p.interp_cold = interp();
    let pf = page_faults();
    p.interp_warm = interp();
    if info {
        println!("  [interp warm: {} page faults]", page_faults() - pf);
    }

    // A second document, so that the recorder also starts cold (glyph
    // outlines, fonts).
    {
        let doc2 = Document::open(path).unwrap();
        let _ = doc2.pdf.pages()[index].page_stream();
        p.record_cold = doc2
            .with_page(index, |page, ctx| {
                let mut recorder = Recorder::new(&doc2.shared, false);
                measure(|| interpret_page(page, ctx, &mut recorder)).1
            })
            .unwrap();
    }
    let (r, f, pl) = doc
        .with_page(index, |page, ctx| {
            let mut recorder = Recorder::new(&doc.shared, false).with_images(ImageMap::default());
            crate::reserve_for(&mut recorder, page.page_stream().map_or(0, |s| s.len()));
            let pf = page_faults();
            let r = measure(|| interpret_page(page, ctx, &mut recorder)).1;
            let pf1 = page_faults();
            let ((list, _, _), f) = measure(|| recorder.finish_parts());
            if info {
                println!("  [record warm: {} page faults, finish {}]", pf1 - pf, page_faults() - pf1);
            }
            if std::env::var_os("PDFRUST_PROF_INFO").is_some() {
                let s = page.page_stream().map_or(0, |s| s.len());
                println!(
                    "  [{} entries ({} stream bytes each), path arena {} bytes ({:.1} stream bytes each), {} runs]",
                    list.entries.len(),
                    s / list.entries.len().max(1),
                    list.paths.bytes(),
                    s as f64 / list.paths.bytes().max(1) as f64,
                    list.runs.len()
                );
            }
            let (page, pl) = measure(|| PageList::new(list, doc.page_rect(index)));
            drop(page);
            (r, f, pl)
        })
        .unwrap();
    p.record_warm = r;
    p.finish = f;
    p.pagelist = pl;
    if std::env::var_os("PDFRUST_PROF_CALLBACKS").is_some() {
        doc.with_page(index, |page, ctx| {
            let mut timed = Timed { inner: Recorder::new(&doc.shared, false), t: Default::default() };
            if std::env::var_os("PDFRUST_PROF_RESERVE").is_some() {
                timed.inner.reserve(500_000, 3_000_000, 6_000_000);
            }
            let total = measure(|| interpret_page(page, ctx, &mut timed)).1;
            let names = ["draw_path", "draw_rect", "push_clip_path", "push_clip_rect", "group", "glyph_run", "image", "pop"];
            let mut sum = 0;
            for (k, name) in names.iter().enumerate() {
                let (n, c) = timed.t[k];
                sum += c;
                if n > 0 {
                    println!("  [callback {name:<15} {n:>8} calls {:>8.1} Mtsc ({:.0} per call)]", c as f64 / 1e6, c as f64 / n as f64);
                }
            }
            println!(
                "  [callbacks {:.1} Mtsc of {:.1} Mcycles recording]",
                sum as f64 / 1e6,
                total.1 as f64 / 1e6
            );
        })
        .unwrap();
    }
    p
}

/// Times every callback into the recorder (TSC ticks, per kind).
struct Timed<'s> {
    inner: Recorder<'s>,
    t: [(u64, u64); 8],
}

#[inline(always)]
fn tsc() -> u64 {
    #[cfg(target_arch = "x86_64")]
    #[allow(unused_unsafe)]
    // SAFETY: reading the time stamp counter has no preconditions.
    unsafe {
        core::arch::x86_64::_rdtsc()
    }
    #[cfg(not(target_arch = "x86_64"))]
    0
}

impl Timed<'_> {
    #[inline(always)]
    fn time<R>(&mut self, k: usize, f: impl FnOnce(&mut Self) -> R) -> R {
        let t = tsc();
        let r = f(self);
        let e = &mut self.t[k];
        e.0 += 1;
        e.1 += tsc() - t;
        r
    }
}

impl<'a> hayro_interpret::Device<'a> for Timed<'_> {
    fn draw_path(&mut self, p: &pdfrust_core::kurbo::BezPath, props: hayro_interpret::DrawProps<'a>, m: &hayro_interpret::DrawMode) {
        self.time(0, |s| s.inner.draw_path(p, props, m))
    }
    fn draw_rect(&mut self, r: &pdfrust_core::kurbo::Rect, props: hayro_interpret::DrawProps<'a>, m: &hayro_interpret::DrawMode) {
        self.time(1, |s| s.inner.draw_rect(r, props, m))
    }
    fn push_clip_path(&mut self, c: &hayro_interpret::ClipPath) {
        self.time(2, |s| s.inner.push_clip_path(c))
    }
    fn push_clip_rect(&mut self, r: &pdfrust_core::kurbo::Rect) {
        self.time(3, |s| s.inner.push_clip_rect(r))
    }
    fn push_transparency_group(&mut self, o: f32, m: Option<hayro_interpret::SoftMask<'a>>, b: hayro_interpret::BlendMode) {
        self.time(4, |s| s.inner.push_transparency_group(o, m, b))
    }
    fn push_transparency_group_with(
        &mut self,
        o: f32,
        m: Option<hayro_interpret::SoftMask<'a>>,
        b: hayro_interpret::BlendMode,
        g: &hayro_interpret::GroupAttributes,
    ) {
        self.time(4, |s| s.inner.push_transparency_group_with(o, m, b, g))
    }
    fn begin_annotation(&mut self, info: &hayro_interpret::AnnotationInfo) {
        self.inner.begin_annotation(info)
    }
    fn end_annotation(&mut self) {
        self.inner.end_annotation()
    }
    fn draw_glyph_run(&mut self, g: &hayro_interpret::font::GlyphRun<'_, 'a>, props: hayro_interpret::DrawProps<'a>, m: &hayro_interpret::DrawMode) {
        self.time(5, |s| s.inner.draw_glyph_run(g, props, m))
    }
    fn draw_image(&mut self, i: hayro_interpret::Image<'a, '_>, props: hayro_interpret::ImageDrawProps<'a>) {
        self.time(6, |s| s.inner.draw_image(i, props))
    }
    fn pop_clip(&mut self) {
        self.time(7, |s| s.inner.pop_clip())
    }
    fn pop_transparency_group(&mut self) {
        self.time(7, |s| s.inner.pop_transparency_group())
    }
}

#[test]
#[ignore]
fn load_breakdown() {
    let Some(files) = std::env::var_os("PDFRUST_PROF_FILES") else {
        eprintln!("set PDFRUST_PROF_FILES");
        return;
    };
    let rounds: usize = std::env::var("PDFRUST_PROF_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(7);
    for spec in files.to_string_lossy().split(';').filter(|s| !s.is_empty()) {
        let (path, index) = match spec.rsplit_once('#') {
            Some((p, i)) => (p, i.parse::<usize>().unwrap() - 1),
            None => (spec, 0),
        };
        let runs: Vec<Phases> = (0..rounds).map(|_| round(path, index)).collect();
        println!("== {spec} ({rounds} rounds; wall min / median ms, Mcycles min of this thread)");
        let rows: [(&str, fn(&Phases) -> M); 9] = [
            ("load_page (cold)", |p| p.load_page),
            ("decompress", |p| p.decompress),
            ("lex (TypedIter)", |p| p.lex),
            ("interp cold (null device)", |p| p.interp_cold),
            ("interp warm (null device)", |p| p.interp_warm),
            ("record cold (Recorder)", |p| p.record_cold),
            ("record warm (Recorder)", |p| p.record_warm),
            ("finish_parts", |p| p.finish),
            ("PageList::new", |p| p.pagelist),
        ];
        for (name, f) in rows {
            let mut wall: Vec<Duration> = runs.iter().map(|p| f(p).0).collect();
            wall.sort();
            let cyc = runs.iter().map(|p| f(p).1).min().unwrap();
            println!(
                "  {name:<28} {:>9.2} {:>9.2} {:>9.1}",
                ms(wall[0]),
                ms(wall[wall.len() / 2]),
                cyc as f64 / 1e6
            );
        }
    }
}
