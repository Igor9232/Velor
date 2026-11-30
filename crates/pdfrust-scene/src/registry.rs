//! Document-wide registry of decoded images (1.4c).
//!
//! A logo or background drawn on many pages is decoded once for all of them,
//! not once per page: every page interpretation (and every decode of a
//! draft's deferred images) looks its images up here first, by a key that
//! determines the decoded pixels (see [`ImageKey`]). The registry holds weak
//! references, so an image is freed as soon as no loaded page uses it, and
//! decoded again when a page needs it after that.
//!
//! Two threads that need the same image at the same time do not both decode
//! it: the first one decodes, the others wait for it. Waiting must not
//! deadlock under rayon, whose threads run other jobs while they wait for
//! their own (the thread that asked for image X can, while X is decoded,
//! pick up a job that needs X). So the decode itself, with all its parallel
//! parts, runs on a separate pool, [`decode_pool`] (sized with the preview
//! pool to the number of cores, below normal priority), and publishes its result
//! from there: it never depends on what the threads that asked for it are
//! doing meanwhile, so any of them can wait for it, including the one that
//! asked first. The decode pool's threads only run decode work and never
//! wait for an image (the `decode` closures must not use the registry).
//! A thread of the global pool waits by running other pool jobs (sleeping
//! briefly when there are none), any other thread on a condition variable.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

use rustc_hash::FxHashMap;

use crate::image::ImageRes;
use crate::record::DecodedImage;

/// What identifies a decoded image: hayro's decode key of the image
/// (`RasterImage::decode_key` / `StencilImage::decode_key`), and for a
/// stencil mask the colour it is painted with (`[0; 4]` for raster images).
pub(crate) type ImageKey = (u128, [u8; 4]);

enum State {
    /// Decoded; `None` = it failed to decode (decoding is deterministic, so
    /// it is not tried again).
    Ready(Option<(Weak<ImageRes>, (f64, f64))>),
    /// Being decoded.
    Decoding(Arc<Pending>),
}

#[derive(Clone)]
enum Outcome {
    Done(Option<DecodedImage>),
    /// The decode panicked; waiters try again.
    Panicked,
}

#[derive(Default)]
struct Pending {
    outcome: Mutex<Option<Outcome>>,
    done: Condvar,
}

#[derive(Default)]
pub(crate) struct ImageRegistry {
    map: Mutex<FxHashMap<ImageKey, State>>,
    /// Entry count after the last removal of dead entries.
    pruned_at: AtomicUsize,
    /// Decodes run through the registry (for tests and measurements).
    decodes: AtomicU64,
}

/// Publishes the outcome of a decode (also when it panicked) and wakes
/// the waiters when dropped.
struct Publish<'r> {
    registry: &'r ImageRegistry,
    key: ImageKey,
    pending: Arc<Pending>,
    outcome: Outcome,
}

impl Drop for Publish<'_> {
    fn drop(&mut self) {
        {
            let mut map = self.registry.map.lock().unwrap_or_else(|e| e.into_inner());
            match &self.outcome {
                Outcome::Done(result) => {
                    let ready = result.as_ref().map(|(img, scale)| (Arc::downgrade(img), *scale));
                    map.insert(self.key, State::Ready(ready));
                }
                Outcome::Panicked => {
                    map.remove(&self.key);
                }
            }
        }
        *self.pending.outcome.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.outcome.clone());
        self.pending.done.notify_all();
    }
}

impl ImageRegistry {
    /// The decoded image of `key` if a loaded page holds it (no decoding).
    pub(crate) fn get(&self, key: &ImageKey) -> Option<DecodedImage> {
        if disabled() {
            return None;
        }
        match self.map.lock().unwrap().get(key) {
            Some(State::Ready(Some((img, scale)))) => img.upgrade().map(|img| (img, *scale)),
            _ => None,
        }
    }

    /// The decoded image of `key`, decoding it with `decode` if no loaded
    /// page holds it (see the module comment for concurrent callers).
    /// `decode` runs on the decode pool and must not use the registry.
    pub(crate) fn get_or_decode(
        &self,
        key: ImageKey,
        decode: impl FnOnce() -> Option<DecodedImage> + Send,
    ) -> Option<DecodedImage> {
        if disabled() {
            self.decodes.fetch_add(1, Ordering::Relaxed);
            return decode();
        }
        let on_decode_pool = decode_pool().current_thread_index().is_some();
        let pending = loop {
            let mut map = self.map.lock().unwrap();
            match map.get(&key) {
                Some(State::Ready(None)) => return None,
                Some(State::Ready(Some((img, scale)))) => {
                    if let Some(img) = img.upgrade() {
                        return Some((img, *scale));
                    }
                }
                Some(State::Decoding(p)) => {
                    let p = p.clone();
                    drop(map);
                    if on_decode_pool {
                        // Only reachable if a decode used the registry: a
                        // decode thread must not wait.
                        self.decodes.fetch_add(1, Ordering::Relaxed);
                        return decode();
                    }
                    match wait(&p) {
                        Outcome::Done(result) => return result,
                        Outcome::Panicked => continue,
                    }
                }
                None => {}
            }
            // Missing or freed: decode it.
            let p = Arc::new(Pending::default());
            map.insert(key, State::Decoding(p.clone()));
            self.prune(&mut map);
            break p;
        };
        self.decodes.fetch_add(1, Ordering::Relaxed);
        let publish = Publish { registry: self, key, pending, outcome: Outcome::Panicked };
        let job = move || {
            let mut publish = publish;
            let result = decode();
            publish.outcome = Outcome::Done(result.clone());
            // Published here, on the decode thread (see the module comment).
            drop(publish);
            result
        };
        if on_decode_pool {
            job()
        } else {
            // A panic in `decode` is published (as such) and re-raised here.
            decode_pool().install(job)
        }
    }

    /// Remove entries whose image was freed, whenever the map has doubled
    /// since the last time.
    fn prune(&self, map: &mut FxHashMap<ImageKey, State>) {
        if map.len() >= 64 && map.len() >= 2 * self.pruned_at.load(Ordering::Relaxed) {
            map.retain(|_, s| match s {
                State::Ready(Some((img, _))) => img.strong_count() > 0,
                _ => true,
            });
            self.pruned_at.store(map.len(), Ordering::Relaxed);
        }
    }

    /// Decodes run through the registry so far.
    pub(crate) fn decodes(&self) -> u64 {
        self.decodes.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.lock().unwrap().len()
    }
}

/// `PDFRUST_NO_IMAGE_REGISTRY=1`: every request decodes, on the calling
/// thread, as before the registry (to compare; decodes are still counted).
fn disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("PDFRUST_NO_IMAGE_REGISTRY").is_some())
}

/// Threads of the two pools of this module together: one per core, so
/// that their work never needs more threads than there are cores.
fn cores() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get())
}

/// Threads of [`preview_pool`]: an eighth of the cores, 1 to 4.
fn preview_threads() -> usize {
    (cores() / 8).clamp(1, 4)
}

/// The pool registry decodes run on: the cores less the preview pool's
/// threads (they are idle unless an image is being decoded). Its threads run
/// below normal priority, like the render engine's workers, so decoding
/// never preempts the UI thread.
fn decode_pool() -> &'static rayon::ThreadPool {
    static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(cores().saturating_sub(preview_threads()).max(1))
            .thread_name(|i| format!("pdfrust-decode-{i}"))
            .start_handler(|_| set_thread_priority(PRIORITY_BELOW_NORMAL))
            .build()
            .expect("image decode thread pool")
    })
}

/// The pool low-resolution previews are decoded on (see
/// `Document::refine`): a few threads at normal priority, one step above the
/// decode pool, so the short preview work goes first while the complete
/// decodes, started at the same time, take the other cores. Never above
/// normal: the UI thread is not preempted. Its jobs never wait for an image.
pub(crate) fn preview_pool() -> &'static rayon::ThreadPool {
    static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(preview_threads())
            .thread_name(|i| format!("pdfrust-preview-{i}"))
            .start_handler(|_| set_thread_priority(PRIORITY_NORMAL))
            .build()
            .expect("preview decode thread pool")
    })
}

const PRIORITY_BELOW_NORMAL: i32 = -1;
const PRIORITY_NORMAL: i32 = 0;

#[cfg(windows)]
extern "system" {
    fn GetCurrentThread() -> isize;
    fn GetThreadPriority(thread: isize) -> i32;
    fn SetThreadPriority(thread: isize, priority: i32) -> i32;
}

/// Set the calling thread's scheduling priority (Windows `THREAD_PRIORITY_*`
/// values; elsewhere nothing changes).
fn set_thread_priority(priority: i32) {
    debug_assert!(priority <= PRIORITY_NORMAL, "no thread runs above normal priority");
    #[cfg(windows)]
    // SAFETY: the pseudo handle of the current thread; a failure only
    // leaves the priority as it is.
    unsafe {
        SetThreadPriority(GetCurrentThread(), priority.min(PRIORITY_NORMAL));
    }
    #[cfg(not(windows))]
    let _ = priority;
}

/// While alive, the calling thread runs at least at normal priority (as the
/// preview pool does, never above); its previous priority is restored on
/// drop. For the thread that makes a preview page while the complete
/// decodes, started just before, keep the decode pool busy below normal: a
/// caller running lower (the engine's refine threads do) would otherwise
/// not get to run again until those decodes are done, and the preview would
/// arrive with the complete page.
pub(crate) struct PriorityBoost {
    #[cfg(windows)]
    previous: Option<i32>,
}

impl PriorityBoost {
    pub(crate) fn new() -> Self {
        #[cfg(windows)]
        {
            const THREAD_PRIORITY_ERROR_RETURN: i32 = 0x7FFF_FFFF;
            // SAFETY: the pseudo handle of the current thread.
            let previous = unsafe { GetThreadPriority(GetCurrentThread()) };
            if previous == THREAD_PRIORITY_ERROR_RETURN || previous >= PRIORITY_NORMAL {
                // Unknown, or already normal (or higher, set by someone else):
                // left alone.
                return Self { previous: None };
            }
            set_thread_priority(PRIORITY_NORMAL);
            Self { previous: Some(previous) }
        }
        #[cfg(not(windows))]
        Self {}
    }
}

impl Drop for PriorityBoost {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(previous) = self.previous {
            set_thread_priority(previous);
        }
    }
}

/// Wait for a decode running on the decode pool.
fn wait(p: &Pending) -> Outcome {
    let in_pool = rayon::current_thread_index().is_some();
    let mut outcome = p.outcome.lock().unwrap();
    loop {
        if let Some(o) = outcome.as_ref() {
            return o.clone();
        }
        if in_pool {
            // Keep the global pool going while waiting.
            drop(outcome);
            let ran = matches!(rayon::yield_now(), Some(rayon::Yield::Executed));
            outcome = p.outcome.lock().unwrap();
            if !ran && outcome.is_none() {
                outcome = p.done.wait_timeout(outcome, Duration::from_millis(1)).unwrap().0;
            }
        } else {
            outcome = p.done.wait(outcome).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(v: u8) -> DecodedImage {
        (Arc::new(ImageRes::new(2, 1, vec![v; 8], false)), (1.0, 1.0))
    }

    /// Many threads (inside and outside the pool) asking for the same
    /// images at once: each image is decoded once while it is alive, and
    /// again after it was freed.
    #[test]
    fn one_decode_per_live_image() {
        let reg = ImageRegistry::default();
        let decoded = AtomicU64::new(0);
        let held: Mutex<Vec<DecodedImage>> = Mutex::default();
        let ask = |k: u128| {
            let d = reg.get_or_decode((k, [0; 4]), || {
                decoded.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(20));
                Some(image(k as u8))
            });
            let d = d.unwrap();
            assert_eq!(d.0.base_pixels()[0], k as u8);
            held.lock().unwrap().push(d);
        };
        std::thread::scope(|s| {
            for t in 0..8 {
                let ask = &ask;
                s.spawn(move || ask(t % 3));
            }
            use rayon::prelude::*;
            (0..256u128).into_par_iter().for_each(|i| ask(i % 3));
        });
        assert_eq!(decoded.load(Ordering::Relaxed), 3);
        assert_eq!(reg.decodes(), 3);
        // Freed when no one holds it any more; decoded again then.
        held.lock().unwrap().clear();
        assert!(reg.get(&(0, [0; 4])).is_none());
        ask(0);
        assert_eq!(decoded.load(Ordering::Relaxed), 4);
        // A failure is remembered.
        assert!(reg.get_or_decode((9, [0; 4]), || None).is_none());
        assert!(reg.get_or_decode((9, [0; 4]), || panic!("decoded again")).is_none());
    }

    /// The module's pools together have one thread per core, and none of
    /// their threads, nor a boosted thread, runs above normal priority.
    #[test]
    fn pools_fit_the_cores_and_stay_at_or_below_normal_priority() {
        let n = decode_pool().current_num_threads() + preview_pool().current_num_threads();
        assert!(n <= cores().max(2), "{n} threads on {} cores", cores());
        #[cfg(windows)]
        {
            let priority = |pool: &rayon::ThreadPool| {
                // SAFETY: plain call on the current thread's pseudo handle.
                pool.install(|| unsafe { GetThreadPriority(GetCurrentThread()) })
            };
            assert_eq!(priority(decode_pool()), PRIORITY_BELOW_NORMAL);
            assert_eq!(priority(preview_pool()), PRIORITY_NORMAL);
            std::thread::spawn(|| {
                set_thread_priority(-2);
                {
                    let _boost = PriorityBoost::new();
                    // SAFETY: as above.
                    assert_eq!(unsafe { GetThreadPriority(GetCurrentThread()) }, PRIORITY_NORMAL);
                }
                // SAFETY: as above.
                assert_eq!(unsafe { GetThreadPriority(GetCurrentThread()) }, -2);
                // A thread at normal priority is left there.
                set_thread_priority(PRIORITY_NORMAL);
                let _boost = PriorityBoost::new();
                // SAFETY: as above.
                assert_eq!(unsafe { GetThreadPriority(GetCurrentThread()) }, PRIORITY_NORMAL);
            })
            .join()
            .unwrap();
        }
    }

    /// Pool jobs that wait for a decode which itself runs parallel work do
    /// not starve it (every global thread waits for it); requests from
    /// within a decode do not deadlock; a panicking decode leaves no waiter
    /// hanging.
    #[test]
    fn waiting_does_not_deadlock() {
        use rayon::prelude::*;
        let reg = ImageRegistry::default();
        let decoded = AtomicU64::new(0);
        let slow = || {
            decoded.fetch_add(1, Ordering::Relaxed);
            let s: u64 = (0..1_000_000u64).into_par_iter().map(|i| i % 7).sum();
            std::thread::sleep(Duration::from_millis(30));
            Some(image((s % 251) as u8))
        };
        let all: Vec<_> = (0..256u32).into_par_iter().map(|_| reg.get_or_decode((3, [0; 4]), slow)).collect();
        assert!(all.iter().all(|d| d.is_some()));
        assert_eq!(decoded.load(Ordering::Relaxed), 1);
        drop(all);

        let outer = reg.get_or_decode((1, [0; 4]), || {
            assert!(reg.get_or_decode((1, [0; 4]), || Some(image(1))).is_some());
            assert!(reg.get_or_decode((2, [0; 4]), || Some(image(2))).is_some());
            Some(image(1))
        });
        assert!(outer.is_some());

        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            reg.get_or_decode((5, [0; 4]), || panic!("boom"));
        }));
        assert!(r.is_err());
        assert!(reg.get_or_decode((5, [0; 4]), || Some(image(5))).is_some());
        assert!(reg.len() >= 3);
    }
}
