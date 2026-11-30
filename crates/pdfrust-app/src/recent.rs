//! Recently opened documents and the page each was left on.
//!
//! One small text file, `recent.txt`, in the data folder
//! (`%LOCALAPPDATA%\Velor` on Windows, `PDFRUST_CACHE_DIR` moves it): one
//! line per document, `page<TAB>path`, most recent first. It holds the paths
//! of the documents opened; `--no-history` or `PDFRUST_NO_HISTORY=1` turns it
//! off, and the automation modes (`--screenshot`, `--bench-scroll`,
//! `--quit-after`) never read or write it.

use std::path::{Path, PathBuf};

/// Documents remembered.
pub const MAX_ENTRIES: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    /// Page the document was left on (0-based).
    pub page: usize,
}

#[derive(Debug, Default)]
pub struct Recent {
    /// `None`: history is off; nothing is read or written.
    file: Option<PathBuf>,
    entries: Vec<Entry>,
}

/// Where the history lives: the data folder (`previews::data_root`, which is
/// there also when the preview cache is switched off).
pub fn history_file(disabled: bool) -> Option<PathBuf> {
    if disabled || std::env::var_os("PDFRUST_NO_HISTORY").is_some_and(|v| !v.is_empty()) {
        return None;
    }
    Some(crate::previews::data_root()?.join("recent.txt"))
}

/// Tell Windows the document was opened: it appears in the program's Jump
/// List (taskbar, Start) and Recent files. Only with history on; on a thread
/// of its own, as the shell can be slow (network paths).
fn add_to_jump_list(path: &Path) {
    #[cfg(all(windows, not(test)))]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "shell32")]
        extern "system" {
            fn SHAddToRecentDocs(flags: u32, item: *const std::ffi::c_void);
        }
        const SHARD_PATHW: u32 = 3;
        if !path.is_absolute() {
            return;
        }
        let w: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let _ = std::thread::Builder::new().name("pdfrust-jumplist".into()).spawn(move || {
            // SAFETY: NUL-terminated path that outlives the call.
            unsafe { SHAddToRecentDocs(SHARD_PATHW, w.as_ptr().cast()) };
        });
    }
    #[cfg(any(not(windows), test))]
    let _ = path;
}

/// Whether opening `path` goes into the history and the Jump List: not the
/// temporary copy of an opened attachment.
pub fn kept_in_history(path: &Path) -> bool {
    !crate::attachments_panel::is_temp(path)
}

pub fn parse(text: &str) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    for line in text.lines() {
        let Some((page, path)) = line.split_once('\t') else { continue };
        let (Ok(page), false) = (page.trim().parse::<usize>(), path.is_empty()) else { continue };
        let path = PathBuf::from(path);
        if out.iter().all(|e| e.path != path) {
            out.push(Entry { path, page });
        }
        if out.len() == MAX_ENTRIES {
            break;
        }
    }
    out
}

pub fn format(entries: &[Entry]) -> String {
    let mut s = String::new();
    for e in entries {
        // A path with a line break cannot be stored in this format.
        let p = e.path.to_string_lossy();
        if !p.contains(['\n', '\r']) {
            s.push_str(&format!("{}\t{}\n", e.page, p));
        }
    }
    s
}

impl Recent {
    pub fn load(file: Option<PathBuf>) -> Self {
        let entries = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).map(|t| parse(&t)).unwrap_or_default();
        Self { file, entries }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Page `path` was left on, if it is remembered.
    pub fn page_of(&self, path: &Path) -> Option<usize> {
        self.entries.iter().find(|e| e.path == path).map(|e| e.page)
    }

    /// `path` was opened (or is being left) on `page`: it becomes the most
    /// recent entry.
    pub fn touch(&mut self, path: &Path, page: usize) {
        if self.file.is_none() || !kept_in_history(path) {
            return;
        }
        if self.entries.first().is_none_or(|e| e.path != path) {
            add_to_jump_list(path);
        }
        self.entries.retain(|e| e.path != path);
        self.entries.insert(0, Entry { path: path.to_path_buf(), page });
        self.entries.truncate(MAX_ENTRIES);
        self.save();
    }

    /// Remember the page of an entry without reordering the list.
    pub fn set_page(&mut self, path: &Path, page: usize) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.path == path) {
            if e.page != page {
                e.page = page;
                self.save();
            }
        }
    }

    /// Drop `path` from the list (a temporary copy of an attachment).
    pub fn forget(&mut self, path: &Path) {
        let before = self.entries.len();
        self.entries.retain(|e| e.path != path);
        if self.entries.len() != before {
            self.save();
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        if let Some(f) = &self.file {
            let _ = std::fs::remove_file(f);
        }
    }

    fn save(&self) {
        let Some(f) = &self.file else { return };
        let write = || -> std::io::Result<()> {
            if let Some(dir) = f.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = f.with_extension(format!("tmp{}", std::process::id()));
            std::fs::write(&tmp, format(&self.entries))?;
            std::fs::rename(&tmp, f).inspect_err(|_| {
                let _ = std::fs::remove_file(&tmp);
            })
        };
        if let Err(e) = write() {
            log::warn!("could not save the list of recent documents {}: {e}", f.display());
        }
    }
}

/// The path as it is remembered: absolute, without resolving links.
pub fn normalize(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_opened_attachment_is_not_a_recent_document() {
        let temp = std::env::temp_dir().join("pdfrust-attachments").join("x1").join("invoice.pdf");
        assert!(!kept_in_history(&temp));
        assert!(kept_in_history(Path::new(r"C:\Users\a\Documents\invoice.pdf")));
        let mut r = Recent { file: Some(std::env::temp_dir().join("pdfrust-recent-test-never-written")), entries: Vec::new() };
        r.touch(&temp, 3);
        assert!(r.entries().is_empty(), "nor in the list");
    }

    #[test]
    fn text_format_round_trips_and_ignores_damage() {
        let entries = vec![
            Entry { path: PathBuf::from(r"C:\docs\a b.pdf"), page: 12 },
            Entry { path: PathBuf::from("/tmp/x\ty.pdf"), page: 0 },
        ];
        let text = format(&entries);
        assert_eq!(parse(&text), entries);
        let damaged = format!("garbage\n\nnot-a-number\tC:\\q.pdf\n7\t\n{text}3\tC:\\docs\\a b.pdf\n");
        assert_eq!(parse(&damaged), entries, "bad lines and duplicates are dropped");
        let many: String = (0..40).map(|i| format!("{i}\tfile{i}.pdf\n")).collect();
        assert_eq!(parse(&many).len(), MAX_ENTRIES);
    }

    #[test]
    fn touch_orders_saves_and_remembers_pages() {
        let dir = std::env::temp_dir().join(format!("pdfrust-recent-test-{}", std::process::id()));
        let file = dir.join("recent.txt");
        let _ = std::fs::remove_dir_all(&dir);
        let mut r = Recent::load(Some(file.clone()));
        assert!(r.entries().is_empty());
        r.touch(Path::new("a.pdf"), 0);
        r.touch(Path::new("b.pdf"), 4);
        r.touch(Path::new("a.pdf"), 9);
        assert_eq!(r.entries().iter().map(|e| e.path.to_str().unwrap()).collect::<Vec<_>>(), ["a.pdf", "b.pdf"]);
        r.set_page(Path::new("b.pdf"), 5);
        // A second instance reads what the first wrote.
        let r2 = Recent::load(Some(file.clone()));
        assert_eq!(r2.page_of(Path::new("a.pdf")), Some(9));
        assert_eq!(r2.page_of(Path::new("b.pdf")), Some(5));
        assert_eq!(r2.page_of(Path::new("c.pdf")), None);
        r.clear();
        assert!(!file.exists() && r.entries().is_empty());
        // History off: nothing is kept or written.
        let mut off = Recent::load(None);
        off.touch(Path::new("a.pdf"), 1);
        assert!(off.entries().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
