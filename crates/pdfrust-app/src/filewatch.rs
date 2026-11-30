//! Noticing that the open document changed on disk (another program saved
//! over it, a sync client replaced it, it was deleted), so the app can offer
//! to reload it.
//!
//! A background thread compares the file's size and modification time every
//! [`POLL`]. Polling instead of `ReadDirectoryChangesW`: it works the same on
//! network drives, sync folders and removable media, costs one metadata call
//! a second, and needs no handle on the folder (which would keep it from
//! being renamed or ejected). A change is reported once the file has stayed
//! the same for one more poll, so a program still writing it is not
//! interrupted halfway.
//!
//! Hook for the app: [`FileWatch::start`] when a document is shown (with the
//! app's wake callback), [`FileWatch::take_change`] on the UI thread after a
//! wake (or each frame) to offer Reload, [`FileWatch::rebase`] after the app
//! itself saved the file or reloaded it. Dropping the watch stops the thread.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// How often the file is looked at.
pub const POLL: Duration = Duration::from_millis(1000);

/// What happened to the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Its contents changed (size or modification time).
    Modified,
    /// It is gone (deleted, renamed, the drive removed).
    Removed,
}

/// The parts of a file's metadata compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub len: u64,
    pub modified: Option<SystemTime>,
}

pub fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    m.is_file().then(|| Stamp { len: m.len(), modified: m.modified().ok() })
}

/// The comparison, without threads or files (see the tests).
#[derive(Debug, Clone)]
pub struct Tracker {
    /// The version the app shows.
    base: Option<Stamp>,
    /// A different version seen at the last poll, waiting to settle.
    candidate: Option<Option<Stamp>>,
    /// The version last reported (not reported again).
    reported: Option<Option<Stamp>>,
}

impl Tracker {
    pub fn new(base: Option<Stamp>) -> Self {
        Self { base, candidate: None, reported: None }
    }

    /// The app now shows `base` (it saved or reloaded the file).
    pub fn rebase(&mut self, base: Option<Stamp>) {
        *self = Self::new(base);
    }

    /// One poll that saw `now`; a change to report once it has settled.
    pub fn observe(&mut self, now: Option<Stamp>) -> Option<Change> {
        if now == self.base {
            // Changed back (or never changed): nothing pending.
            self.candidate = None;
            self.reported = None;
            return None;
        }
        if self.reported == Some(now) {
            return None;
        }
        if self.candidate != Some(now) {
            // New, or still being written: wait for the next poll.
            self.candidate = Some(now);
            return None;
        }
        self.reported = Some(now);
        Some(if now.is_some() { Change::Modified } else { Change::Removed })
    }
}

struct Shared {
    tracker: Mutex<Tracker>,
    pending: Mutex<Option<Change>>,
    stop: AtomicBool,
}

/// Watches one file on a thread of its own.
pub struct FileWatch {
    path: PathBuf,
    shared: Arc<Shared>,
}

impl FileWatch {
    /// Watch `path` (as it is now: the version the app shows). `wake` is
    /// called from the watch thread when a change is waiting.
    pub fn start(path: &Path, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::start_every(path, POLL, wake)
    }

    pub fn start_every(path: &Path, every: Duration, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let shared = Arc::new(Shared { tracker: Mutex::new(Tracker::new(stamp(path))), pending: Mutex::new(None), stop: AtomicBool::new(false) });
        let (s, p) = (shared.clone(), path.to_path_buf());
        let spawned = std::thread::Builder::new().name("pdfrust-filewatch".into()).spawn(move || {
            while !s.stop.load(Ordering::Relaxed) {
                std::thread::sleep(every);
                if s.stop.load(Ordering::Relaxed) {
                    break;
                }
                let now = stamp(&p);
                let change = s.tracker.lock().ok().and_then(|mut t| t.observe(now));
                if let Some(c) = change {
                    if let Ok(mut pending) = s.pending.lock() {
                        *pending = Some(c);
                    }
                    wake();
                }
            }
        });
        if let Err(e) = spawned {
            log::warn!("cannot watch the document for changes: {e}");
        }
        Self { path: path.to_path_buf(), shared }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A change since the last call (once per change).
    pub fn take_change(&self) -> Option<Change> {
        self.shared.pending.lock().ok().and_then(|mut p| p.take())
    }

    /// The file as it is now is what the app shows (after its own save or
    /// a reload): no change is reported for it.
    pub fn rebase(&self) {
        if let Ok(mut t) = self.shared.tracker.lock() {
            t.rebase(stamp(&self.path));
        }
        if let Ok(mut p) = self.shared.pending.lock() {
            *p = None;
        }
    }
}

impl Drop for FileWatch {
    fn drop(&mut self) {
        // The thread ends at its next poll.
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

// ------------------------------------------------------------------ notice

use crate::l10n::{texts, Text};

texts! { pub enum T {
    Changed = "This file was changed by another program.", "Ovu je datoteku promijenio drugi program.";
    ChangedDirty = "This file was changed on disk. Reloading it discards your unsaved changes.", "Datoteka je promijenjena na disku. Ponovnim učitavanjem gube se nespremljene promjene.";
    Removed = "This file was moved or deleted; the document stays open.", "Datoteka je premještena ili izbrisana; dokument ostaje otvoren.";
    Reload = "Reload", "Učitaj ponovno";
    ReloadTip = "Open the file again, at the same page and zoom  (F5)", "Ponovno otvori datoteku na istoj stranici i zumiranju  (F5)";
    Dismiss = "Dismiss", "Zatvori obavijest";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

/// What the notice over the page area answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeAction {
    Reload,
    Dismiss,
}

/// A small, non-modal notice at the top of the page area that the shown
/// file changed on disk (`dirty`: the document has unsaved changes) or is
/// gone. Returns the area it covers (points) and the user's answer.
pub fn notice(ctx: &egui::Context, viewport: egui::Rect, change: Change, dirty: bool) -> (egui::Rect, Option<NoticeAction>) {
    use crate::theme::TEXT;
    use egui::{Align2, Id, RichText};
    let mut answer = None;
    let frame = crate::toolkit::floating_frame(ctx);
    let text = match (change, dirty) {
        (Change::Removed, _) => T::Removed.get(),
        (Change::Modified, false) => T::Changed.get(),
        (Change::Modified, true) => T::ChangedDirty.get(),
    };
    let r = egui::Area::new(Id::unique("pdfrust-file-changed"))
        .order(egui::Order::Foreground)
        .pivot(Align2::CENTER_TOP)
        .fixed_pos(egui::pos2(viewport.center().x, viewport.top() + 10.0))
        .show(ctx, |ui| {
            frame.show(ui, |ui| {
                ui.set_max_width((viewport.width() - 40.0).clamp(200.0, 560.0));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let l = ui.add(egui::Label::new(RichText::new(text).color(*TEXT)).wrap());
                    crate::a11y::notice(&l, text);
                    ui.add_space(8.0);
                    if change == Change::Modified && ui.button(T::Reload.get()).on_hover_text(T::ReloadTip.get()).clicked() {
                        answer = Some(NoticeAction::Reload);
                    }
                    if crate::motion::icon_btn(ui, crate::icons::Icon::Close, egui::Vec2::splat(24.0), false, T::Dismiss.get()).clicked() {
                        answer = Some(NoticeAction::Dismiss);
                    }
                });
            });
        });
    (r.response.rect, answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(len: u64, secs: u64) -> Option<Stamp> {
        Some(Stamp { len, modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)) })
    }

    #[test]
    fn changes_are_reported_once_they_settle_and_only_once() {
        let mut t = Tracker::new(st(100, 1));
        assert_eq!(t.observe(st(100, 1)), None);
        // Being written: grows from poll to poll.
        assert_eq!(t.observe(st(50, 2)), None);
        assert_eq!(t.observe(st(120, 3)), None);
        // Settled.
        assert_eq!(t.observe(st(120, 3)), Some(Change::Modified));
        assert_eq!(t.observe(st(120, 3)), None, "reported once");
        // Changed again.
        assert_eq!(t.observe(st(130, 4)), None);
        assert_eq!(t.observe(st(130, 4)), Some(Change::Modified));
        // Gone.
        assert_eq!(t.observe(None), None);
        assert_eq!(t.observe(None), Some(Change::Removed));
        // The app reloaded (or saved) it: quiet again.
        t.rebase(st(140, 5));
        assert_eq!(t.observe(st(140, 5)), None);
        assert_eq!(t.observe(st(140, 5)), None);
        // Changed and changed back before it settled: nothing.
        assert_eq!(t.observe(st(1, 6)), None);
        assert_eq!(t.observe(st(140, 5)), None);
        assert_eq!(t.observe(st(140, 5)), None);
    }

    #[test]
    fn the_watch_thread_notices_a_file_saved_over() {
        let d = std::env::temp_dir().join(format!("pdfrust-filewatch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("doc.pdf");
        std::fs::write(&f, b"first").unwrap();
        let woke = Arc::new(AtomicBool::new(false));
        let w2 = woke.clone();
        let watch = FileWatch::start_every(&f, Duration::from_millis(30), Arc::new(move || w2.store(true, Ordering::SeqCst)));
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(watch.take_change(), None);
        std::fs::write(&f, b"second, longer").unwrap();
        let wait = |want: Change| {
            for _ in 0..100 {
                if let Some(c) = watch.take_change() {
                    return c == want;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        };
        assert!(wait(Change::Modified));
        assert!(woke.load(Ordering::SeqCst));
        // Our own save: rebased, not reported.
        std::fs::write(&f, b"saved by us").unwrap();
        watch.rebase();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(watch.take_change(), None);
        std::fs::remove_file(&f).unwrap();
        assert!(wait(Change::Removed));
        drop(watch);
        let _ = std::fs::remove_dir_all(&d);
    }
}
