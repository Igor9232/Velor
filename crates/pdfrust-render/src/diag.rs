//! Stall diagnostics (measurement only). With `PDFRUST_WATCHDOG=<seconds>`
//! every engine thread records the last stage it reached (an atomic store,
//! nothing else), and a watchdog thread writes a dump of all threads and of
//! every engine's scheduler once nothing has made progress (no frame
//! prepared, no GPU wait finished) for that many seconds. The dump goes to
//! the file named by `PDFRUST_WATCHDOG_FILE` (default: stderr). Without the
//! variable every call here is one relaxed atomic load.

use std::cell::OnceCell;
use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::worker::Shared;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum St {
    Unknown,
    PumpLock,
    PumpWait,
    Load,
    Encode,
    Piece,
    RefineWait,
    Refine,
    VelloInit,
    RasterNext,
    RasterTry,
    RasterAcquire,
    RasterCreateTex,
    RasterRender,
    RasterFlush,
    RasterPreempt,
    WaitRegister,
    WaitPoll,
    WaitSleep,
    WaitYield,
    WaitBackoff,
    WaitCv,
    ProbeRead,
    Deliver,
    Wake,
    RasterExit,
    UiPrepare,
    UiRecord,
    UiSubmit,
    UiPollWait,
    UiReadback,
    UiDrop,
    UiIdle,
    PumpExit,
    GpuCreate,
    GpuAdapter,
    GpuDevice,
}

struct ThreadDiag {
    name: String,
    stage: AtomicU8,
    /// Milliseconds since the watchdog start when `stage` was set.
    since_ms: AtomicU64,
    /// Stage changes so far.
    changes: AtomicU64,
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static PROGRESS: AtomicU64 = AtomicU64::new(0);
static INIT: OnceLock<Option<Duration>> = OnceLock::new();
static START: OnceLock<Instant> = OnceLock::new();
static THREADS: Mutex<Vec<Arc<ThreadDiag>>> = Mutex::new(Vec::new());
static ENGINES: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

thread_local! {
    static ME: OnceCell<Arc<ThreadDiag>> = const { OnceCell::new() };
}

fn now_ms() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Read the environment once and start the watchdog if asked to.
pub(crate) fn init() {
    INIT.get_or_init(|| {
        let secs: f64 = std::env::var("PDFRUST_WATCHDOG").ok()?.parse().ok()?;
        let limit = Duration::from_secs_f64(secs.max(0.5));
        START.get_or_init(Instant::now);
        ENABLED.store(true, Ordering::Relaxed);
        std::thread::Builder::new().name("pdfrust-watchdog".into()).spawn(move || watchdog(limit)).ok()?;
        Some(limit)
    });
}

#[inline]
pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Record that the calling thread reached `st`.
#[inline]
pub(crate) fn set(st: St) {
    if enabled() {
        set_slow(st);
    }
}

#[cold]
fn set_slow(st: St) {
    let _ = ME.try_with(|me| {
        let d = me.get_or_init(|| {
            let t = std::thread::current();
            let d = Arc::new(ThreadDiag {
                name: format!("{} {:?}", t.name().unwrap_or("?"), t.id()),
                stage: AtomicU8::new(0),
                since_ms: AtomicU64::new(0),
                changes: AtomicU64::new(0),
            });
            THREADS.lock().push(d.clone());
            d
        });
        if d.stage.load(Ordering::Relaxed) != st as u8 {
            d.stage.store(st as u8, Ordering::Relaxed);
            d.since_ms.store(now_ms(), Ordering::Relaxed);
        }
        d.changes.fetch_add(1, Ordering::Relaxed);
    });
}

/// Something finished (a frame was prepared, a GPU wait returned).
#[inline]
pub(crate) fn progress() {
    if enabled() {
        PROGRESS.fetch_add(1, Ordering::Relaxed);
    }
}

static EVENTS: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());

/// Log a rare event (device created, engine dropped, ...) for the dump.
pub(crate) fn event(msg: impl FnOnce() -> String) {
    if enabled() {
        let t = now_ms();
        let name = std::thread::current().name().unwrap_or("?").to_string();
        EVENTS.lock().push((t, format!("{name}: {}", msg())));
    }
}

pub(crate) fn register_engine(shared: &Arc<Shared>) {
    if enabled() {
        let mut e = ENGINES.lock();
        e.retain(|w| w.strong_count() > 0);
        e.push(Arc::downgrade(shared));
    }
}

fn stage_name(v: u8) -> String {
    // Discriminants are dense from 0.
    const ALL: [St; 37] = [
        St::Unknown,
        St::PumpLock,
        St::PumpWait,
        St::Load,
        St::Encode,
        St::Piece,
        St::RefineWait,
        St::Refine,
        St::VelloInit,
        St::RasterNext,
        St::RasterTry,
        St::RasterAcquire,
        St::RasterCreateTex,
        St::RasterRender,
        St::RasterFlush,
        St::RasterPreempt,
        St::WaitRegister,
        St::WaitPoll,
        St::WaitSleep,
        St::WaitYield,
        St::WaitBackoff,
        St::WaitCv,
        St::ProbeRead,
        St::Deliver,
        St::Wake,
        St::RasterExit,
        St::UiPrepare,
        St::UiRecord,
        St::UiSubmit,
        St::UiPollWait,
        St::UiReadback,
        St::UiDrop,
        St::UiIdle,
        St::PumpExit,
        St::GpuCreate,
        St::GpuAdapter,
        St::GpuDevice,
    ];
    ALL.iter().find(|s| **s as u8 == v).map_or_else(|| format!("#{v}"), |s| format!("{s:?}"))
}

fn watchdog(limit: Duration) {
    let mut last = PROGRESS.load(Ordering::Relaxed);
    let mut last_change = Instant::now();
    let mut dumps = 0u32;
    let mut next_dump = limit;
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let p = PROGRESS.load(Ordering::Relaxed);
        if p != last {
            last = p;
            last_change = Instant::now();
            next_dump = limit;
            continue;
        }
        let quiet = last_change.elapsed();
        if quiet >= next_dump && dumps < 6 {
            dumps += 1;
            next_dump = quiet + limit * 2;
            dump(quiet);
        }
    }
}

fn dump(quiet: Duration) {
    let now = now_ms();
    let mut s = String::new();
    let _ = writeln!(s, "==== pdfrust watchdog: no progress for {:.1} s (t = {:.1} s) ====", quiet.as_secs_f64(), now as f64 / 1e3);
    let threads: Vec<Arc<ThreadDiag>> = THREADS.lock().clone();
    // Group identical (stage, roughly same age) worker threads to keep it short.
    for d in &threads {
        let st = d.stage.load(Ordering::Relaxed);
        if st == St::PumpExit as u8 || st == St::RasterExit as u8 {
            continue;
        }
        let since = d.since_ms.load(Ordering::Relaxed);
        let _ = writeln!(
            s,
            "  {:<44} {:<16} for {:>8.1} s  ({} changes)",
            d.name,
            stage_name(st),
            now.saturating_sub(since) as f64 / 1e3,
            d.changes.load(Ordering::Relaxed)
        );
    }
    for (t, e) in EVENTS.lock().iter() {
        let _ = writeln!(s, "  event {:>8.3} s  {e}", *t as f64 / 1e3);
    }
    let engines: Vec<Arc<Shared>> = ENGINES.lock().iter().filter_map(|w| w.upgrade()).collect();
    for (i, sh) in engines.iter().enumerate() {
        let _ = write!(s, "  engine {i}: ");
        match sh.sched.try_lock_for(Duration::from_millis(500)) {
            Some(g) => {
                let mut by_stage = [0usize; 4];
                for st in g.active.values() {
                    by_stage[*st as usize] += 1;
                }
                let _ = writeln!(
                    s,
                    "epoch {} shutdown {} wishes {} (visible {}) active enc/ready/raster/sent {:?} ready {} encoding {} pieces {} loading {} pages {} refine_pending {}",
                    g.epoch,
                    g.shutdown,
                    g.wishes.len(),
                    g.n_visible,
                    by_stage,
                    g.ready.len(),
                    g.encoding,
                    g.pieces.len(),
                    g.loading.len(),
                    g.pages.len(),
                    g.refine_pending.len()
                );
            }
            None => {
                let _ = writeln!(s, "SCHEDULER LOCK HELD for > 500 ms");
            }
        }
        let _ = writeln!(
            s,
            "    vram {} need {} stats {:?}",
            sh.vram.load(Ordering::Relaxed),
            sh.raster_need.load(Ordering::Relaxed),
            sh.stats.try_lock().map(|st| *st)
        );
    }
    match std::env::var_os("PDFRUST_WATCHDOG_FILE") {
        Some(path) => {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = f.write_all(s.as_bytes());
            }
        }
        None => {
            let _ = std::io::stderr().write_all(s.as_bytes());
        }
    }
}
