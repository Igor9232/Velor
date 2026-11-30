//! The always-on mutation-test harness used by `crates/*/tests/fuzz_*.rs`
//! (included with `#[path]`; each such file is its own test binary).
//!
//! * A counting global allocator: every case's peak live heap is measured,
//!   and a case that goes beyond [`Budget::mem_cap`] fails (the library
//!   allocated absurdly for a small input: the Flate OOM / SMask
//!   amplification class of bug).
//! * Each case runs on a fresh thread with a 2 MiB stack (rayon's and
//!   std's default worker stack, so a recursion that only fits a bigger
//!   main-thread stack still counts) under `catch_unwind`; a case that does
//!   not finish within [`Budget::case_timeout`] fails as a hang.
//! * A panic hook records every panic, also those the library contains
//!   with its own `catch_unwind` (reported as "contained"; they fail the
//!   test only with `PDFRUST_FUZZ_STRICT=1`).
//! * The failing input is minimized (in-process, for panics and memory
//!   blow-ups) and written to `target/tmp/fuzz-failures/`; the test
//!   panics with the seed, the iteration, the panic message and location.
//!
//! Environment: `PDFRUST_FUZZ_ITERS` (cases per test), `PDFRUST_FUZZ_SECS`
//! (wall budget per test), `PDFRUST_FUZZ_SEED` (base seed, decimal or
//! 0x-hex), `PDFRUST_FUZZ_STRICT=1`, `PDFRUST_FUZZ_ONLY=<iteration>` (run
//! one case, to reproduce).
//!
//! Cases are serialized (a global lock), so allocation counts are not mixed
//! between tests of the same binary.

#![allow(dead_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex, Once};
use std::time::{Duration, Instant};

use crate::mutate::{self, Flavor, Rng};

// ------------------------------------------------------------ allocator

pub struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
/// Above this much live heap every further allocation fails (the process
/// aborts with "memory allocation of N bytes failed"; the progress file
/// names the case). Protects the machine running the tests.
static HARD_LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);

thread_local! {
    /// Set while a refused allocation is being reported (the report itself
    /// allocates; those allocations pass).
    static REPORTING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[inline]
fn grow(n: usize) -> bool {
    let now = CURRENT.fetch_add(n, Ordering::Relaxed) + n;
    if now > HARD_LIMIT.load(Ordering::Relaxed) && !REPORTING.with(|r| r.get()) {
        CURRENT.fetch_sub(n, Ordering::Relaxed);
        refused(n);
        return false;
    }
    PEAK.fetch_max(now, Ordering::Relaxed);
    true
}

/// The process is about to abort (`handle_alloc_error`): say where the
/// absurd allocation came from, since no panic message will.
#[cold]
fn refused(n: usize) {
    REPORTING.with(|r| r.set(true));
    let bt = std::backtrace::Backtrace::force_capture();
    let _ = writeln!(
        std::io::stderr(),
        "[fuzz] refused an allocation of {n} bytes (live heap would exceed the hard limit); the case in progress is named in target/tmp/fuzz-failures/*.progress\n{bt}"
    );
    REPORTING.with(|r| r.set(false));
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if !grow(l.size()) {
            return std::ptr::null_mut();
        }
        let p = unsafe { System.alloc(l) };
        if p.is_null() {
            CURRENT.fetch_sub(l.size(), Ordering::Relaxed);
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        if !grow(l.size()) {
            return std::ptr::null_mut();
        }
        let p = unsafe { System.alloc_zeroed(l) };
        if p.is_null() {
            CURRENT.fetch_sub(l.size(), Ordering::Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        CURRENT.fetch_sub(l.size(), Ordering::Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        if new > l.size() && !grow(new - l.size()) {
            return std::ptr::null_mut();
        }
        let q = unsafe { System.realloc(p, l, new) };
        if q.is_null() {
            if new > l.size() {
                CURRENT.fetch_sub(new - l.size(), Ordering::Relaxed);
            }
        } else if new < l.size() {
            CURRENT.fetch_sub(l.size() - new, Ordering::Relaxed);
        }
        q
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

// ----------------------------------------------------------- panic hook

#[derive(Clone, Debug)]
pub struct PanicInfo {
    pub message: String,
    pub location: String,
}

thread_local! {
    static LAST_PANIC: RefCell<Option<PanicInfo>> = const { RefCell::new(None) };
}

static IN_CASE: AtomicBool = AtomicBool::new(false);
static CASE_SEED: AtomicU64 = AtomicU64::new(0);
/// Panics seen during cases (location -> (count, message, first seed)),
/// including the ones the library caught itself.
static SEEN: Mutex<BTreeMap<String, (usize, String, u64)>> = Mutex::new(BTreeMap::new());
/// The last panic on any thread (a panic on a rayon worker reaches the case
/// thread through `resume_unwind`, which does not run the hook again).
static LAST_ANY: Mutex<Option<PanicInfo>> = Mutex::new(None);

fn install_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let default = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if !IN_CASE.load(Ordering::Relaxed) {
                default(info);
                return;
            }
            let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_owned()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "(non-string panic payload)".to_owned()
            };
            let location = info.location().map_or_else(
                || "?".to_owned(),
                |l| format!("{}:{}:{}", l.file(), l.line(), l.column()),
            );
            let p = PanicInfo {
                message: message.clone(),
                location: location.clone(),
            };
            if let Ok(mut l) = LAST_ANY.lock() {
                *l = Some(p.clone());
            }
            LAST_PANIC.with(|c| *c.borrow_mut() = Some(p));
            if let Ok(mut seen) = SEEN.lock() {
                let e =
                    seen.entry(location)
                        .or_insert((0, message, CASE_SEED.load(Ordering::Relaxed)));
                e.0 += 1;
            }
        }));
    });
}

// ---------------------------------------------------------------- config

/// Limits of one test.
#[derive(Clone, Debug)]
pub struct Budget {
    /// Cases to run (unless the wall budget ends first).
    pub iterations: usize,
    /// Wall-clock budget of the whole test.
    pub wall: Duration,
    /// A case that takes longer is a hang.
    pub case_timeout: Duration,
    /// Peak live heap one case may add, in bytes.
    pub mem_cap: usize,
    /// Largest mutated input.
    pub max_len: usize,
    /// Mutations per case (1..=this).
    pub max_ops: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Budget {
            iterations: 600,
            wall: Duration::from_secs(4),
            // Generous: a loaded CI machine (or other builds) must not turn a
            // slow case into a "hang"; real hangs run forever.
            case_timeout: Duration::from_secs(60),
            mem_cap: 512 << 20,
            max_len: 256 << 10,
            max_ops: 4,
        }
    }
}

fn env_num(name: &str) -> Option<u64> {
    let v = std::env::var(name).ok()?;
    let v = v.trim();
    if let Some(h) = v.strip_prefix("0x") {
        u64::from_str_radix(h, 16).ok()
    } else {
        v.parse().ok()
    }
}

static LOCK: Mutex<()> = Mutex::new(());

fn failures_dir() -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("fuzz-failures");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Uncaptured line on stderr (libtest captures only the print macros).
fn say(s: &str) {
    let _ = writeln!(std::io::stderr(), "{s}");
}

// ----------------------------------------------------------------- case

#[derive(Debug, Clone)]
pub enum Outcome {
    Ok { peak: usize, elapsed: Duration },
    Panic(PanicInfo),
    Hang(Duration),
    Memory { peak: usize },
}

impl Outcome {
    fn is_failure(&self, cap: usize) -> bool {
        match self {
            Outcome::Ok { peak, .. } => *peak > cap,
            _ => true,
        }
    }
    fn same_kind(&self, other: &Outcome) -> bool {
        match (self, other) {
            (Outcome::Panic(a), Outcome::Panic(b)) => a.location == b.location,
            (Outcome::Memory { .. }, Outcome::Memory { .. }) => true,
            (Outcome::Hang(_), Outcome::Hang(_)) => true,
            _ => false,
        }
    }
}

/// Run `target(input)` once, measured. Serialized with every other case.
pub fn run_case(target: fn(&[u8]), input: &[u8], seed: u64, budget: &Budget) -> Outcome {
    install_hook();
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    CASE_SEED.store(seed, Ordering::Relaxed);
    let base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    // Far above the cap: only a runaway allocation reaches it.
    HARD_LIMIT.store(
        base.saturating_add(budget.mem_cap.saturating_mul(4))
            .max(2 << 30),
        Ordering::Relaxed,
    );
    if let Ok(mut l) = LAST_ANY.lock() {
        *l = None;
    }
    IN_CASE.store(true, Ordering::Relaxed);
    let data = input.to_vec();
    let (tx, rx) = mpsc::channel();
    let start = Instant::now();
    let spawned = std::thread::Builder::new()
        .name("fuzz-case".into())
        .stack_size(2 << 20)
        .spawn(move || {
            let r = panic::catch_unwind(AssertUnwindSafe(|| target(&data)));
            let p = match r {
                Ok(()) => None,
                Err(payload) => Some(
                    LAST_PANIC
                        .with(|c| c.borrow_mut().take())
                        .or_else(|| LAST_ANY.lock().ok().and_then(|mut l| l.take()))
                        .unwrap_or_else(|| PanicInfo {
                            message: payload
                                .downcast_ref::<String>()
                                .cloned()
                                .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
                                .unwrap_or_else(|| "?".into()),
                            location: "?".into(),
                        }),
                ),
            };
            drop(data);
            let _ = tx.send(p);
        });
    let out = match spawned {
        Err(e) => Outcome::Panic(PanicInfo {
            message: format!("could not start the case thread: {e}"),
            location: "harness".into(),
        }),
        Ok(handle) => match rx.recv_timeout(budget.case_timeout) {
            Ok(p) => {
                let _ = handle.join();
                let peak = PEAK.load(Ordering::Relaxed).saturating_sub(base);
                match p {
                    Some(p) => Outcome::Panic(p),
                    None if peak > budget.mem_cap => Outcome::Memory { peak },
                    None => Outcome::Ok {
                        peak,
                        elapsed: start.elapsed(),
                    },
                }
            }
            // A hang: the thread is left running (the test fails now).
            Err(_) => Outcome::Hang(start.elapsed()),
        },
    };
    IN_CASE.store(false, Ordering::Relaxed);
    HARD_LIMIT.store(usize::MAX, Ordering::Relaxed);
    out
}

/// Shrink `input` while it still fails the same way (delta debugging over
/// chunks, then bytes). Hangs are not minimized (each try would cost the
/// full timeout).
pub fn minimize(target: fn(&[u8]), input: &[u8], first: &Outcome, budget: &Budget) -> Vec<u8> {
    if matches!(first, Outcome::Hang(_)) {
        return input.to_vec();
    }
    let mut cur = input.to_vec();
    let quick = Budget {
        case_timeout: Duration::from_secs(5),
        ..budget.clone()
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut chunk = (cur.len() / 2).max(1);
    while chunk >= 1 && Instant::now() < deadline {
        let mut i = 0;
        let mut progress = false;
        while i < cur.len() && Instant::now() < deadline {
            let end = (i + chunk).min(cur.len());
            let mut cand = cur.clone();
            cand.drain(i..end);
            let o = run_case(target, &cand, 0, &quick);
            if o.is_failure(budget.mem_cap) && o.same_kind(first) {
                cur = cand;
                progress = true;
            } else {
                i += chunk;
            }
        }
        if !progress {
            if chunk == 1 {
                break;
            }
            chunk /= 2;
        }
    }
    cur
}

fn describe(o: &Outcome) -> String {
    match o {
        Outcome::Ok { peak, .. } => format!("ok (peak {} KiB)", peak >> 10),
        Outcome::Panic(p) => format!("panic at {}: {}", p.location, p.message),
        Outcome::Hang(d) => format!("hang (no result after {:.1} s)", d.as_secs_f64()),
        Outcome::Memory { peak } => format!("memory: peak live heap {} MiB", peak >> 20),
    }
}

/// What a mutation run found.
#[derive(Debug, Default)]
pub struct Report {
    pub cases: usize,
    pub slowest: Duration,
    /// Iteration of the slowest case.
    pub slowest_case: usize,
    pub peak: usize,
    pub contained: Vec<String>,
}

/// The mutation loop: `iterations` cases, each a seed mutated by
/// `mutate::mutate` with `flavor`, run through `target`. Fails (panics) on
/// the first uncontained panic, hang or memory blow-up, after writing the
/// minimized input. `extra` may append generated (non-mutation) cases:
/// called with the case's `Rng`, it returns `Some(input)` to use instead.
pub fn fuzz(
    name: &str,
    seeds: &[Vec<u8>],
    flavor: Flavor,
    budget: Budget,
    target: fn(&[u8]),
) -> Report {
    fuzz_with(name, seeds, flavor, budget, target, |_| None)
}

pub fn fuzz_with(
    name: &str,
    seeds: &[Vec<u8>],
    flavor: Flavor,
    mut budget: Budget,
    target: fn(&[u8]),
    mut extra: impl FnMut(&mut Rng) -> Option<Vec<u8>>,
) -> Report {
    assert!(!seeds.is_empty(), "{name}: no seeds");
    if let Some(n) = env_num("PDFRUST_FUZZ_ITERS") {
        budget.iterations = n as usize;
    }
    if let Some(s) = env_num("PDFRUST_FUZZ_SECS") {
        budget.wall = Duration::from_secs(s);
    }
    let base_seed = env_num("PDFRUST_FUZZ_SEED").unwrap_or(DEFAULT_SEED) ^ mutate::hash_str(name);
    let only = env_num("PDFRUST_FUZZ_ONLY").map(|v| v as usize);
    let strict = std::env::var_os("PDFRUST_FUZZ_STRICT").is_some_and(|v| v != "0");
    let progress = failures_dir().join(format!("{name}.progress"));
    say(&format!(
        "[fuzz] {name}: base seed {base_seed:#018x}, up to {} cases / {} s; last case in {}",
        budget.iterations,
        budget.wall.as_secs(),
        progress.display()
    ));
    SEEN.lock().unwrap_or_else(|e| e.into_inner()).clear();

    // The seeds themselves first (they must pass as they are).
    let mut report = Report::default();
    let start = Instant::now();
    let range: Box<dyn Iterator<Item = usize>> = match only {
        Some(i) => Box::new(std::iter::once(i)),
        None => Box::new(0..budget.iterations + seeds.len()),
    };
    for it in range {
        if only.is_none() && start.elapsed() > budget.wall && it >= seeds.len() {
            break;
        }
        let seed = base_seed.wrapping_add(it as u64);
        let input = if it < seeds.len() {
            seeds[it].clone()
        } else {
            let mut rng = Rng::new(seed);
            match extra(&mut rng) {
                Some(v) => v,
                None => {
                    let mut d = rng.pick(seeds).clone();
                    mutate::mutate(
                        &mut rng,
                        &mut d,
                        seeds,
                        flavor,
                        budget.max_ops,
                        budget.max_len,
                    );
                    d
                }
            }
        };
        let _ = std::fs::write(
            &progress,
            format!(
                "{name} iteration {it} seed {seed:#018x} len {}\n",
                input.len()
            ),
        );
        if only.is_some() {
            // Reproducing one case: keep its input even if the process aborts.
            let _ = std::fs::write(failures_dir().join(format!("{name}-case-{it}.bin")), &input);
        }
        let o = run_case(target, &input, seed, &budget);
        report.cases += 1;
        if let Outcome::Ok { peak, elapsed } = &o {
            if *elapsed > report.slowest {
                report.slowest = *elapsed;
                report.slowest_case = it;
            }
            report.peak = report.peak.max(*peak);
            continue;
        }
        // Failure: minimize, save, fail with everything needed to reproduce.
        let min = minimize(target, &input, &o, &budget);
        let dir = failures_dir();
        let full = dir.join(format!("{name}-{seed:016x}.bin"));
        let small = dir.join(format!("{name}-{seed:016x}.min.bin"));
        let _ = std::fs::write(&full, &input);
        let _ = std::fs::write(&small, &min);
        panic!(
            "{name}: case {it} (PDFRUST_FUZZ_SEED={:#x} PDFRUST_FUZZ_ONLY={it}, case seed {seed:#018x}) failed: {}\n  input {} bytes -> minimized {} bytes\n  saved: {}\n         {}",
            base_seed ^ mutate::hash_str(name),
            describe(&o),
            input.len(),
            min.len(),
            full.display(),
            small.display()
        );
    }
    let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for (loc, (count, msg, seed)) in &seen {
        report.contained.push(format!(
            "{count} x {loc}: {msg} (first case seed {seed:#018x})"
        ));
    }
    say(&format!(
        "[fuzz] {name}: {} cases in {:.2} s, slowest {:.0} ms (case {}), peak case heap {} KiB, contained panics: {}",
        report.cases,
        start.elapsed().as_secs_f64(),
        report.slowest.as_secs_f64() * 1e3,
        report.slowest_case,
        report.peak >> 10,
        report.contained.len()
    ));
    for c in &report.contained {
        say(&format!("[fuzz]   contained panic: {c}"));
    }
    if strict && !report.contained.is_empty() {
        panic!(
            "{name}: panics contained by the library's catch_unwind (PDFRUST_FUZZ_STRICT): {:#?}",
            report.contained
        );
    }
    report
}

/// The default base seed (a constant; the name of each test is mixed in).
const DEFAULT_SEED: u64 = 0x5EED_0F0D_F005;

/// Run a regression input (saved under `fuzz/regressions/`) once and fail
/// on anything but a clean result.
pub fn regression(name: &str, input: &[u8], target: fn(&[u8])) {
    let o = run_case(target, input, 0, &Budget::default());
    if o.is_failure(Budget::default().mem_cap) {
        panic!("{name}: {}", describe(&o));
    }
}

/// Bounded deterministic loop for properties of pure functions (no thread
/// per case: these are microseconds each). Panics carry the seed.
pub fn property(name: &str, iterations: usize, mut f: impl FnMut(&mut Rng)) {
    let iterations =
        env_num("PDFRUST_FUZZ_ITERS").map_or(iterations, |n| (n as usize).max(iterations));
    let base = env_num("PDFRUST_FUZZ_SEED").unwrap_or(0x5EED) ^ mutate::hash_str(name);
    for i in 0..iterations {
        let seed = base.wrapping_add(i as u64);
        let mut rng = Rng::new(seed);
        if let Err(e) = panic::catch_unwind(AssertUnwindSafe(|| f(&mut rng))) {
            let msg = e
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            panic!("{name}: property failed at iteration {i} (case seed {seed:#018x}): {msg}");
        }
    }
}
