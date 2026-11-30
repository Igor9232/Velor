//! Undo for the tools that write the whole file anew over the open
//! document (content editing, page organizer, crop, stamps, bookmarks,
//! protection, ...). They go through `toolkit::WriteFlow`, which copies
//! the file aside before writing over it ([`snapshot`]) and hands the copy
//! here once the write succeeded ([`pushed`]). "Undo" then puts the copy
//! back ([`undo`]) and the application opens the file again; the version
//! it replaced is kept for "Redo".
//!
//! The copies live in the tools' temporary folder (`toolkit::temp_dir`,
//! removed at exit) and are never made while history is off. A step is
//! only undone while the file is still exactly as the step left it (same
//! length and modification time): anything written to it since (an
//! annotation saved, another program) ends that file's undo steps instead
//! of being silently thrown away.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// At most this many steps per file (the oldest copy goes).
const MAX_STEPS: usize = 10;
/// Files larger than this are not copied (no undo for them).
const MAX_BYTES: u64 = 1 << 30;

/// A file's length and modification time: "unchanged since".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp(u64, Option<SystemTime>);

fn stamp(path: &Path) -> Option<Stamp> {
    let m = fs::metadata(path).ok()?;
    Some(Stamp(m.len(), m.modified().ok()))
}

/// A copy of an earlier (undo) or later (redo) version of the file.
#[derive(Debug)]
struct Step {
    copy: PathBuf,
    /// The file as the step left it (undo: after the tool wrote; redo:
    /// after the undo put the old version back).
    after: Option<Stamp>,
}

#[derive(Debug, Default)]
struct Entry {
    path: PathBuf,
    undo: Vec<Step>,
    redo: Vec<Step>,
}

impl Entry {
    fn drop_all(&mut self) {
        for s in self.undo.drain(..).chain(self.redo.drain(..)) {
            let _ = fs::remove_file(&s.copy);
        }
    }
}

static STATE: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

fn with_entry<R>(path: &Path, f: impl FnOnce(&mut Entry) -> R) -> R {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let i = match st.iter().position(|e| crate::toolkit::same_file(&e.path, path)) {
        Some(i) => i,
        None => {
            st.push(Entry { path: path.to_owned(), ..Entry::default() });
            st.len() - 1
        }
    };
    f(&mut st[i])
}

fn dir() -> PathBuf {
    crate::toolkit::temp_dir().join("undo")
}

/// A copy of `path` in the undo folder.
fn copy_aside(path: &Path) -> std::io::Result<PathBuf> {
    fs::create_dir_all(dir())?;
    let to = dir().join(crate::toolkit::temp_file("version", "pdf").file_name().unwrap_or_default());
    fs::copy(path, &to)?;
    Ok(to)
}

/// Before a tool writes over `path`: a copy of the current file, or `None`
/// (history off, too large, unreadable). Runs on the tool's thread.
pub fn snapshot(path: &Path) -> Option<PathBuf> {
    if crate::startup::history_off() {
        return None;
    }
    let len = fs::metadata(path).ok()?.len();
    if len > MAX_BYTES {
        log::info!("undo: {} is too large to keep a copy of", path.display());
        return None;
    }
    match copy_aside(path) {
        Ok(p) => Some(p),
        Err(e) => {
            log::warn!("undo: no copy of the file before writing: {e}");
            None
        }
    }
}

/// The write over `path` succeeded: `copy` (from [`snapshot`]) is the
/// version before it. Clears the redo steps.
pub fn pushed(path: &Path, copy: PathBuf) {
    let after = stamp(path);
    with_entry(path, |e| {
        for s in e.redo.drain(..) {
            let _ = fs::remove_file(&s.copy);
        }
        e.undo.push(Step { copy, after });
        while e.undo.len() > MAX_STEPS {
            let s = e.undo.remove(0);
            let _ = fs::remove_file(&s.copy);
        }
    });
}

/// The write failed or was not made: the copy is not needed.
pub fn discard(copy: &Path) {
    let _ = fs::remove_file(copy);
}

/// Whether the top step of `stack` still matches the file.
fn top_valid(stack: &[Step], now: Option<Stamp>) -> bool {
    stack.last().is_some_and(|s| s.after.is_some() && s.after == now)
}

/// A tool's write over `path` can be undone (the file has not changed
/// since).
pub fn can_undo(path: &Path) -> bool {
    let now = stamp(path);
    with_entry(path, |e| top_valid(&e.undo, now))
}

/// An undone write can be made again.
pub fn can_redo(path: &Path) -> bool {
    let now = stamp(path);
    with_entry(path, |e| top_valid(&e.redo, now))
}

/// There are undo (`back`) or redo steps for `path`, but the file changed
/// since the last one: they can no longer be used and are dropped here.
pub fn stale(path: &Path, back: bool) -> bool {
    let now = stamp(path);
    with_entry(path, |e| {
        let stack = if back { &e.undo } else { &e.redo };
        let stale = !stack.is_empty() && !top_valid(stack, now);
        if stale {
            e.drop_all();
        }
        stale
    })
}

/// Why an undo or redo did not happen.
#[derive(Debug)]
pub enum Error {
    /// Nothing to undo or redo.
    Nothing,
    /// The file changed since the step: the steps of this file are gone.
    Changed,
    /// Copying or replacing failed (the file is as it was).
    Io(std::io::Error),
}

/// Put the version before the last tool write back into `path`; the
/// replaced version becomes a redo step. The caller has let go of the
/// document (the file is replaced) and opens it again afterwards.
pub fn undo(path: &Path) -> Result<(), Error> {
    step(path, true)
}

/// Make an undone write again.
pub fn redo(path: &Path) -> Result<(), Error> {
    step(path, false)
}

fn step(path: &Path, back: bool) -> Result<(), Error> {
    let now = stamp(path);
    with_entry(path, |e| {
        let (from, to) = if back { (&mut e.undo, &mut e.redo) } else { (&mut e.redo, &mut e.undo) };
        if from.is_empty() {
            return Err(Error::Nothing);
        }
        if !top_valid(from, now) {
            e.drop_all();
            return Err(Error::Changed);
        }
        // The current version, for the other direction.
        let current = copy_aside(path).map_err(Error::Io)?;
        let top = from.last().expect("checked");
        if let Err(err) = restore(&top.copy, path) {
            let _ = fs::remove_file(&current);
            return Err(Error::Io(err));
        }
        let top = from.pop().expect("checked");
        let _ = fs::remove_file(&top.copy);
        to.push(Step { copy: current, after: stamp(path) });
        Ok(())
    })
}

/// `copy`'s bytes as `path`: written next to it, flushed, then renamed
/// over it (the file is replaced whole or not at all).
fn restore(copy: &Path, path: &Path) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = parent.join(format!(".{name}.{}-undo.tmp", std::process::id()));
    fs::copy(copy, &tmp)?;
    if let Ok(f) = fs::OpenOptions::new().write(true).open(&tmp) {
        let _ = f.sync_all();
    }
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// The tab of `path` was closed: its steps go.
pub fn forget(path: &Path) {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = st.iter().position(|e| crate::toolkit::same_file(&e.path, path)) {
        st.remove(i).drop_all();
    }
}

/// History was switched off: every copy goes.
pub fn forget_all() {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    for mut e in st.drain(..) {
        e.drop_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pdfrust-file-undo-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d.join("doc.pdf")
    }

    /// A tool write: copy aside, write, hand the copy over.
    fn write(path: &Path, bytes: &[u8]) {
        let copy = snapshot(path).expect("a copy");
        // Distinct modification times on coarse file systems.
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(path, bytes).unwrap();
        pushed(path, copy);
    }

    #[test]
    fn undo_and_redo_put_the_versions_back() {
        let p = scratch("steps");
        fs::write(&p, b"v1").unwrap();
        write(&p, b"v2");
        write(&p, b"v3");
        assert!(can_undo(&p) && !can_redo(&p));
        undo(&p).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"v2");
        undo(&p).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"v1");
        assert!(!can_undo(&p) && can_redo(&p));
        assert!(matches!(undo(&p), Err(Error::Nothing)));
        redo(&p).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"v2");
        redo(&p).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"v3");
        assert!(!can_redo(&p));
        forget(&p);
        assert!(!can_undo(&p));
    }

    #[test]
    fn a_new_write_after_undo_drops_the_redo_steps() {
        let p = scratch("branch");
        fs::write(&p, b"v1").unwrap();
        write(&p, b"v2");
        undo(&p).unwrap();
        write(&p, b"other");
        assert!(!can_redo(&p));
        undo(&p).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"v1");
        forget(&p);
    }

    #[test]
    fn a_file_changed_since_is_never_overwritten() {
        let p = scratch("changed");
        fs::write(&p, b"v1").unwrap();
        write(&p, b"v2");
        std::thread::sleep(std::time::Duration::from_millis(20));
        // Something else wrote to the file (an annotation saved).
        fs::write(&p, b"v2 + note").unwrap();
        assert!(!can_undo(&p));
        assert!(matches!(undo(&p), Err(Error::Changed)));
        assert_eq!(fs::read(&p).unwrap(), b"v2 + note");
        forget(&p);
    }

    #[test]
    fn steps_are_capped() {
        let p = scratch("cap");
        fs::write(&p, b"0").unwrap();
        for i in 1..=MAX_STEPS + 3 {
            write(&p, i.to_string().as_bytes());
        }
        let mut n = 0;
        while undo(&p).is_ok() {
            n += 1;
        }
        assert_eq!(n, MAX_STEPS);
        assert_eq!(fs::read(&p).unwrap(), b"3");
        forget(&p);
    }
}
