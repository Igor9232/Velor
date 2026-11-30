//! Soft proofing in the output preview: which CMYK output profile the
//! preview simulates (the document's output intent, a profile file, or
//! none: the plates mixed as today), with which options, and reading the
//! profile on a thread (parsing and checking an ICC profile builds colour
//! transforms).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use pdfrust_scene::Document;
use pdfrust_scene::prepress::{OutputProfile, ProofIntent, ProofOptions};

use super::worker::{ProofLook, Wake};
use crate::l10n::Text;

/// Where Windows keeps the colour profiles.
pub const SYSTEM_DIR: &str = r"C:\Windows\System32\spool\drivers\color";

/// What the preview simulates.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Source {
    /// The plates mixed by their ink colours (no profile).
    #[default]
    Off,
    /// The document's output intent profile.
    Intent,
    /// An ICC profile file.
    File(PathBuf),
}

/// Default colour marking pixels out of gamut.
pub const GAMUT_COLOR: [u8; 3] = [0, 255, 0];

pub struct ProofState {
    pub source: Source,
    /// The user has not chosen yet: the output intent is used when the
    /// document has one.
    pub auto: bool,
    pub intent: ProofIntent,
    pub bpc: bool,
    pub paper_white: bool,
    pub black_ink: bool,
    pub gamut: bool,
    pub gamut_color: [u8; 3],
    /// The profile of `source`, once read.
    pub profile: Option<OutputProfile>,
    pub error: Option<String>,
    /// A read in progress, for this source.
    loading: Option<(Source, Receiver<Result<Option<OutputProfile>, String>>)>,
    /// A file dialog in progress.
    picking: Option<Receiver<Option<PathBuf>>>,
    /// CMYK printer profiles of this computer (listed once).
    system: Option<Vec<PathBuf>>,
    /// A file chosen in the dialog, for the panel to choose.
    pub pending_file: Option<PathBuf>,
    /// The output intent was looked for (for `auto`).
    probed: bool,
}

impl Default for ProofState {
    fn default() -> Self {
        Self {
            source: Source::Off,
            auto: true,
            intent: ProofIntent::RelativeColorimetric,
            bpc: true,
            paper_white: false,
            black_ink: false,
            gamut: false,
            gamut_color: GAMUT_COLOR,
            profile: None,
            error: None,
            loading: None,
            picking: None,
            system: None,
            pending_file: None,
            probed: false,
        }
    }
}

impl ProofState {
    pub fn options(&self) -> ProofOptions {
        ProofOptions {
            intent: self.intent,
            black_point_compensation: self.bpc,
            simulate_paper_white: self.paper_white,
            simulate_black_ink: self.black_ink || self.paper_white,
            gamut_warning: self.gamut.then_some(self.gamut_color),
        }
    }

    /// What the worker renders with (`None`: no proof).
    pub fn look(&self) -> Option<ProofLook> {
        if self.source == Source::Off {
            return None;
        }
        Some(ProofLook { profile: self.profile.clone()?, options: self.options() })
    }

    pub fn loading(&self) -> bool {
        self.loading.is_some()
    }

    /// A new document: its output intent is looked for again.
    pub fn document_changed(&mut self) {
        self.loading = None;
        self.probed = false;
        if matches!(self.source, Source::Intent) || self.auto {
            self.profile = None;
            self.error = None;
            if self.auto {
                self.source = Source::Off;
            }
        }
    }

    /// Choose a source (from the panel). Files go to the recent list.
    pub fn choose(&mut self, s: Source, doc: Option<&Arc<Document>>, wake: &Wake) {
        self.auto = false;
        self.error = None;
        if let Source::File(p) = &s {
            let p = p.clone();
            super::prefs::update(|pr| pr.add_recent(p));
        }
        if s != self.source || self.profile.is_none() {
            self.profile = None;
            self.source = s.clone();
            if s != Source::Off {
                self.read(s, doc, wake);
            }
        }
    }

    fn read(&mut self, s: Source, doc: Option<&Arc<Document>>, wake: &Wake) {
        let (tx, rx) = channel();
        let doc = doc.cloned();
        let w = wake.clone();
        let what = s.clone();
        let spawned = std::thread::Builder::new().name("pdfrust-icc".into()).spawn(move || {
            let r = match what {
                Source::Off => Ok(None),
                Source::Intent => Ok(doc.and_then(|d| d.output_intent_profile())),
                Source::File(p) => OutputProfile::from_file(&p).map(Some),
            };
            let _ = tx.send(r);
            w();
        });
        if spawned.is_ok() {
            self.loading = Some((s, rx));
        }
    }

    /// Preview on with a new document and no choice made: look for the
    /// output intent.
    pub fn probe(&mut self, doc: &Arc<Document>, wake: &Wake) {
        if self.auto && !self.probed && self.profile.is_none() && self.loading.is_none() {
            self.probed = true;
            self.read(Source::Intent, Some(doc), wake);
        }
    }

    /// Answers of the threads; `true` when something changed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some((s, rx)) = &self.loading {
            match rx.try_recv() {
                Ok(r) => {
                    let s = s.clone();
                    self.loading = None;
                    changed = true;
                    match r {
                        Ok(Some(p)) => {
                            self.profile = Some(p);
                            self.source = s;
                        }
                        // No intent while choosing automatically: the plain
                        // preview, quietly.
                        Ok(None) if self.auto => {}
                        Ok(None) => self.error = Some(super::T::SimNoIntent.get().to_owned()),
                        Err(e) => self.error = Some(super::T::SimError.fill(&[&e])),
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.loading = None;
                    changed = true;
                }
            }
        }
        if let Some(rx) = &self.picking {
            match rx.try_recv() {
                Ok(Some(p)) => {
                    self.picking = None;
                    self.pending_file = Some(p);
                    changed = true;
                }
                Ok(None) | Err(TryRecvError::Disconnected) => {
                    self.picking = None;
                    changed = true;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        changed
    }

    /// Open the file dialog for a profile (on its own thread).
    pub fn pick_file(&mut self, wake: &Wake) {
        if self.picking.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let w = wake.clone();
        let spawned = std::thread::Builder::new().name("pdfrust-icc-dialog".into()).spawn(move || {
            let dir = PathBuf::from(SYSTEM_DIR);
            let p = crate::toolkit::open_dialog(super::T::ProofTitle.get(), super::T::IccFilter.get(), &["icc", "icm"], dir.is_dir().then_some(dir));
            let _ = tx.send(p);
            w();
        });
        if spawned.is_ok() {
            self.picking = Some(rx);
        }
    }

    /// The CMYK output profiles in Windows' colour folder (read once).
    pub fn system_profiles(&mut self) -> &[PathBuf] {
        self.system.get_or_insert_with(|| cmyk_profiles_in(Path::new(SYSTEM_DIR)))
    }
}

/// `.icc` / `.icm` files in `dir` whose header says CMYK output profile
/// (device class `prtr`, data colour space `CMYK`), by name.
pub fn cmyk_profiles_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("icc") || e.eq_ignore_ascii_case("icm")))
        .filter(|p| {
            use std::io::Read;
            let mut head = [0u8; 20];
            std::fs::File::open(p).and_then(|mut f| f.read_exact(&mut head)).is_ok() && &head[12..16] == b"prtr" && &head[16..20] == b"CMYK"
        })
        .collect();
    out.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    out
}

/// The name a profile file is listed under.
pub fn file_label(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_cmyk_printer_profiles_are_suggested() {
        let dir = std::env::temp_dir().join(format!("pdfrust-icc-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let head = |class: &[u8; 4], space: &[u8; 4]| {
            let mut h = vec![0u8; 128];
            h[12..16].copy_from_slice(class);
            h[16..20].copy_from_slice(space);
            h
        };
        std::fs::write(dir.join("b.icc"), head(b"prtr", b"CMYK")).unwrap();
        std::fs::write(dir.join("A.ICM"), head(b"prtr", b"CMYK")).unwrap();
        std::fs::write(dir.join("rgb.icc"), head(b"mntr", b"RGB ")).unwrap();
        std::fs::write(dir.join("short.icc"), b"tiny").unwrap();
        std::fs::write(dir.join("note.txt"), head(b"prtr", b"CMYK")).unwrap();
        let found: Vec<String> = cmyk_profiles_in(&dir).iter().map(|p| file_label(p)).collect();
        assert_eq!(found, vec!["A.ICM".to_owned(), "b.icc".to_owned()]);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(cmyk_profiles_in(Path::new(r"Z:\no\such\dir")).is_empty());
    }

    #[test]
    fn options_and_looks() {
        let mut s = ProofState::default();
        assert!(s.look().is_none(), "off: no proof");
        s.paper_white = true;
        s.gamut = true;
        let o = s.options();
        assert!(o.simulate_black_ink, "paper white implies black ink");
        assert_eq!(o.gamut_warning, Some(GAMUT_COLOR));
        s.source = Source::Intent;
        assert!(s.look().is_none(), "no profile read yet");
    }
}
