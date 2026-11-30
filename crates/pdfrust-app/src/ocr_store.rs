//! What text recognition keeps on disk, under the data folder
//! (`previews::data_root`): the recognized text of documents (`ocr\`, one
//! `OcrCache::export` blob per document, at most [`CAP_BYTES`], the least
//! recently used dropped first) and the preferences of the OCR commands
//! (`ocr.txt`: the language, whether scans are suggested).
//!
//! Recognized text is stored only while history is kept
//! (`ocr_job::may_store`: not with `--no-history`, "remember recent
//! documents" off, or in the automation modes) and is deleted with the
//! recent list ("Clear recent", turning history off). The preferences follow
//! the settings file (`settings::persists`).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use pdfrust_ocr::{DocKey, LanguageChoice};

use crate::ocr_job::{evict, may_store, Stored};

/// The most stored recognized text, bytes.
pub const CAP_BYTES: u64 = 64 << 20;

const EXT: &str = "pocr";

/// The folder of stored results (`None`: no data folder).
pub fn dir() -> Option<PathBuf> {
    Some(crate::previews::data_root()?.join("ocr"))
}

/// Whether results are stored in this run (see the module).
pub fn allowed() -> bool {
    may_store(crate::settings::persists(), crate::startup::history_off())
}

/// The folder results go to now: `None` when they are not stored.
pub fn active_dir() -> Option<PathBuf> {
    if allowed() {
        dir()
    } else {
        None
    }
}

fn file_name(key: DocKey) -> String {
    format!("{:016x}-{:016x}.{EXT}", key.len, key.hash)
}

fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The stored result of `key` in `dir` (marked as used).
pub fn load(dir: &Path, key: DocKey) -> Option<Vec<u8>> {
    let path = dir.join(file_name(key));
    let data = std::fs::read(&path).ok()?;
    // Used now: kept longest.
    if let Ok(f) = std::fs::File::options().write(true).open(&path) {
        let _ = f.set_modified(SystemTime::now());
    }
    Some(data)
}

/// Store `blob` (the result of `key`) in `dir`, then drop the least recently
/// used results beyond `cap` bytes.
pub fn save(dir: &Path, key: DocKey, blob: &[u8], cap: u64) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let name = file_name(key);
    let target = dir.join(&name);
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, blob)?;
    std::fs::rename(&tmp, &target).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    let files: Vec<Stored> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == EXT))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some(Stored { name: e.file_name().to_string_lossy().into_owned(), size: m.len(), used: m.modified().map_or(0, secs) })
        })
        .collect();
    for old in evict(files, cap, Some(&name)) {
        let _ = std::fs::remove_file(dir.join(old));
    }
    Ok(())
}

/// Forget the stored result of `key`.
pub fn remove(dir: &Path, key: DocKey) {
    let _ = std::fs::remove_file(dir.join(file_name(key)));
}

/// Delete every stored result (with the history).
pub fn clear() {
    let Some(dir) = dir() else { return };
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => log::info!("deleted the stored recognized text in {}", dir.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("could not delete the stored recognized text in {}: {e}", dir.display()),
    }
}

// ------------------------------------------------------------ preferences

/// The OCR commands' choices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prefs {
    /// Offer "Recognize text" for documents that look scanned.
    pub suggest: bool,
    pub language: LanguageChoice,
    /// Also pages that have text of their own.
    pub force: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { suggest: true, language: LanguageChoice::UserProfile, force: false }
    }
}

impl Prefs {
    pub fn format(&self) -> String {
        let lang = match &self.language {
            LanguageChoice::Auto => "auto".to_owned(),
            LanguageChoice::UserProfile => "profile".to_owned(),
            LanguageChoice::Tag(t) => t.clone(),
        };
        format!(
            "# Velor text recognition (key=value)\nsuggest={}\nlanguage={lang}\nforce={}\n",
            if self.suggest { "yes" } else { "no" },
            if self.force { "yes" } else { "no" }
        )
    }

    pub fn parse(text: &str) -> Self {
        let mut p = Prefs::default();
        let yes = |v: &str| match v {
            "yes" | "true" | "1" | "on" => Some(true),
            "no" | "false" | "0" | "off" => Some(false),
            _ => None,
        };
        for line in text.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "suggest" => p.suggest = yes(&v.to_ascii_lowercase()).unwrap_or(p.suggest),
                "force" => p.force = yes(&v.to_ascii_lowercase()).unwrap_or(p.force),
                // A tag of letters, digits and hyphens only.
                "language" if !v.is_empty() && v.len() <= 32 && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => {
                    p.language = LanguageChoice::parse(v)
                }
                _ => {}
            }
        }
        p
    }
}

fn prefs_file() -> Option<PathBuf> {
    Some(crate::previews::data_root()?.join("ocr.txt"))
}

/// The stored preferences (defaults when settings are not kept).
pub fn load_prefs() -> Prefs {
    if !crate::settings::persists() {
        return Prefs::default();
    }
    prefs_file().and_then(|f| std::fs::read_to_string(f).ok()).map(|t| Prefs::parse(&t)).unwrap_or_default()
}

/// Keep the preferences (when settings are kept).
pub fn save_prefs(p: &Prefs) {
    if !crate::settings::persists() {
        return;
    }
    let Some(f) = prefs_file() else { return };
    let write = || -> std::io::Result<()> {
        if let Some(d) = f.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = f.with_extension(format!("tmp{}", std::process::id()));
        std::fs::write(&tmp, p.format())?;
        std::fs::rename(&tmp, &f).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    };
    if let Err(e) = write() {
        log::warn!("could not save {}: {e}", f.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_are_stored_and_the_oldest_go_beyond_the_cap() {
        let dir = std::env::temp_dir().join(format!("pdfrust-ocr-store-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let k = |n: u64| DocKey { len: n, hash: n * 7 };
        save(&dir, k(1), &[1u8; 100], 250).unwrap();
        // (Modification times of a second's resolution: make them differ.)
        let old = std::fs::File::options().write(true).open(dir.join(file_name(k(1)))).unwrap();
        old.set_modified(SystemTime::now() - std::time::Duration::from_secs(100)).unwrap();
        drop(old);
        save(&dir, k(2), &[2u8; 100], 250).unwrap();
        assert_eq!(load(&dir, k(2)).unwrap(), vec![2u8; 100]);
        assert_eq!(load(&dir, k(1)).unwrap(), vec![1u8; 100], "loading marks it as used");
        let f2 = std::fs::File::options().write(true).open(dir.join(file_name(k(2)))).unwrap();
        f2.set_modified(SystemTime::now() - std::time::Duration::from_secs(50)).unwrap();
        drop(f2);
        // A third: k(2), used longest ago, goes.
        save(&dir, k(3), &[3u8; 100], 250).unwrap();
        assert!(load(&dir, k(2)).is_none());
        assert!(load(&dir, k(1)).is_some() && load(&dir, k(3)).is_some());
        remove(&dir, k(3));
        assert!(load(&dir, k(3)).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preferences_round_trip_and_damage_means_defaults() {
        let p = Prefs { suggest: false, language: LanguageChoice::Tag("hr-HR".into()), force: true };
        assert_eq!(Prefs::parse(&p.format()), p);
        let auto = Prefs { language: LanguageChoice::Auto, ..Prefs::default() };
        assert_eq!(Prefs::parse(&auto.format()), auto);
        assert_eq!(Prefs::parse(&Prefs::default().format()), Prefs::default());
        assert_eq!(Prefs::parse("suggest=maybe\nlanguage=x y\n\u{0}"), Prefs::default());
    }
}
