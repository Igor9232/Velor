//! The legal texts Velor carries, compiled in: the third-party notices
//! (`packaging/THIRD-PARTY-NOTICES.txt`, written by
//! `scripts/make-notices.ps1` from the dependency graph), the end user
//! license (`packaging/LICENSE.txt`: Velor's notes and the full GNU AGPL
//! 3.0; `packaging/LICENCA-hr.txt`: a Croatian summary) and the copyright
//! line (`COPYRIGHT` in
//! `build.rs`). The About dialog shows them ("Open-source licenses",
//! "License"), a portable copy included; an installation writes
//! them next to the program ([`write_files`]) and uninstalling removes them.
//!
//! The notices are some 0.6 MB of text, compiled in compressed (by
//! `build.rs`) and unpacked the first time they are asked for. A viewer cuts its text into
//! display lines once (slices of the text, nothing copied) and draws only
//! the rows in view (`ScrollArea::show_rows`), so scrolling stays smooth
//! however long the text is.

use std::path::Path;
use std::sync::OnceLock;

use egui::{CornerRadius, Frame, Margin, RichText, Stroke};

use crate::l10n::Lang;
use crate::theme::{FIELD_BG, FIELD_EDGE, TEXT};

static NOTICES_Z: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/notices.z"));
pub const EULA_EN: &str = include_str!("../../../../packaging/LICENSE.txt");
pub const EULA_HR: &str = include_str!("../../../../packaging/LICENCA-hr.txt");
/// "Copyright © 2026 Igor Lihtar": set in `build.rs` (`COPYRIGHT`), the one place
/// for it.
pub const COPYRIGHT: &str = env!("VELOR_COPYRIGHT");

pub const NOTICES_FILE: &str = "THIRD-PARTY-NOTICES.txt";
pub const EULA_FILE: &str = "LICENSE.txt";
pub const EULA_HR_FILE: &str = "LICENCA-hr.txt";
/// What releases before 0.2.4 put next to the program (the proprietary
/// EULA): removed when the files are written, and by uninstalling.
pub const LEGACY_FILES: [&str; 2] = ["EULA.txt", "EULA-hr.txt"];

/// The third-party notices (unpacked once, then kept).
pub fn notices() -> &'static str {
    static TEXT: OnceLock<String> = OnceLock::new();
    TEXT.get_or_init(|| {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut flate2::read::ZlibDecoder::new(NOTICES_Z), &mut s)
            .expect("the notices build.rs compressed");
        s
    })
}

/// The files an installation puts next to the program (name, text): the
/// same files the ZIP and `dist\Velor` have (`build-windows.ps1`).
pub fn files() -> [(&'static str, &'static str); 3] {
    [(NOTICES_FILE, notices()), (EULA_FILE, EULA_EN), (EULA_HR_FILE, EULA_HR)]
}

const FILE_NAMES: [&str; 3] = [NOTICES_FILE, EULA_FILE, EULA_HR_FILE];

/// Whether `name` is one of [`files`] (in the program folder).
pub fn is_legal_file(name: &str) -> bool {
    FILE_NAMES.iter().any(|n| n.eq_ignore_ascii_case(name)) || LEGACY_FILES.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// Writes [`files`] into `dir`: those missing or not as this program has
/// them (an update brings the notices of its own dependencies).
pub fn write_files(dir: &Path) -> std::io::Result<()> {
    for (name, text) in files() {
        let path = dir.join(name);
        if std::fs::read(&path).is_ok_and(|b| b == text.as_bytes()) {
            continue;
        }
        std::fs::write(&path, text)?;
    }
    for name in LEGACY_FILES {
        let _ = std::fs::remove_file(dir.join(name));
    }
    Ok(())
}

/// A text the About dialog shows in full.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Doc {
    Notices,
    /// In the interface language.
    Eula,
}

impl Doc {
    pub fn text(self) -> &'static str {
        match (self, crate::l10n::lang()) {
            (Doc::Notices, _) => notices(),
            (Doc::Eula, Lang::Hr) => EULA_HR,
            (Doc::Eula, Lang::En) => EULA_EN,
        }
    }

    pub fn file_name(self) -> &'static str {
        match (self, crate::l10n::lang()) {
            (Doc::Notices, _) => NOTICES_FILE,
            (Doc::Eula, Lang::Hr) => EULA_HR_FILE,
            (Doc::Eula, Lang::En) => EULA_FILE,
        }
    }

    /// The display lines of [`Doc::text`], cut the first time they are
    /// needed.
    pub fn lines(self) -> &'static [&'static str] {
        static NOTICES_LINES: OnceLock<Vec<&'static str>> = OnceLock::new();
        static EULA_EN_LINES: OnceLock<Vec<&'static str>> = OnceLock::new();
        static EULA_HR_LINES: OnceLock<Vec<&'static str>> = OnceLock::new();
        let cell = match (self, crate::l10n::lang()) {
            (Doc::Notices, _) => &NOTICES_LINES,
            (Doc::Eula, Lang::Hr) => &EULA_HR_LINES,
            (Doc::Eula, Lang::En) => &EULA_EN_LINES,
        };
        cell.get_or_init(|| display_lines(self.text()))
    }
}

/// Lines longer than this many characters are wrapped (at the last space
/// before it, where there is one); the texts are written for 78 columns,
/// only a few licence files have whole paragraphs on one line.
pub const WRAP: usize = 100;

/// `text` as display lines: split at line breaks, long lines wrapped at
/// [`WRAP`] characters; slices of `text`.
pub fn display_lines(text: &str) -> Vec<&str> {
    let mut out = Vec::with_capacity(text.len() / 48 + 1);
    for line in text.split('\n') {
        let mut rest = line.strip_suffix('\r').unwrap_or(line);
        loop {
            let Some((cut, _)) = rest.char_indices().nth(WRAP) else {
                out.push(rest);
                break;
            };
            let at = if rest[cut..].starts_with(' ') { cut } else { rest[..cut].rfind(' ').filter(|&i| i > 0).unwrap_or(cut) };
            out.push(&rest[..at]);
            rest = rest[at..].trim_start_matches(' ');
            if rest.is_empty() {
                break;
            }
        }
    }
    // (The final line break leaves an empty line behind it.)
    if out.len() > 1 && out.last() == Some(&"") {
        out.pop();
    }
    out
}

/// The text of `doc` in a field `height` points tall: monospaced rows,
/// scrolling both ways, only the rows in view laid out and drawn.
pub fn view(ui: &mut egui::Ui, doc: Doc, height: f32) {
    let lines = doc.lines();
    let width = ui.available_width();
    let frame = Frame::new()
        .fill(*FIELD_BG)
        .stroke(Stroke::new(1.0, *FIELD_EDGE))
        .corner_radius(CornerRadius::same(crate::theme::RADIUS))
        .inner_margin(Margin::same(8));
    frame.show(ui, |ui| {
        let inner = egui::vec2(width - 18.0, height - 18.0);
        ui.set_min_size(inner);
        ui.set_max_size(inner);
        ui.scope(|ui| {
            // Rows without gaps (`show_rows` counts the spacing set here).
            ui.spacing_mut().item_spacing.y = 0.0;
            let row_h = ui.text_style_height(&egui::TextStyle::Monospace);
            egui::ScrollArea::both().id_salt(("legal-text", doc)).auto_shrink([false, false]).show_rows(ui, row_h, lines.len(), |ui, rows| {
                for line in &lines[rows] {
                    let line = if line.is_empty() { " " } else { line };
                    ui.add(egui::Label::new(RichText::new(line).monospace().color(TEXT)).wrap_mode(egui::TextWrapMode::Extend));
                }
            });
        });
    });
}

/// Writes `doc` into this run's temporary folder (removed when Velor
/// closes) and opens it with the program Windows uses for text files.
pub fn open_copy(doc: Doc) -> Result<(), String> {
    let dir = crate::toolkit::temp_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(doc.file_name());
    std::fs::write(&path, doc.text()).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    {
        super::win::shell_open(&path.display().to_string(), None).map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        Err(super::text::ERR_ONLY_WINDOWS.get().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_texts_are_compiled_in() {
        assert!(notices().starts_with("THIRD-PARTY SOFTWARE NOTICES FOR VELOR"), "run scripts/make-notices.ps1");
        // A few of the notices that only notices-data.psd1 adds.
        for s in ["Ubuntu Font Licence", "Independent JPEG Group", "Copyright 1990-2023 Adobe", "PDFium Authors", "pdf.js", "Apache PDFBox"] {
            assert!(notices().contains(s), "the notices lack {s:?}");
        }
        assert_eq!(notices(), include_str!("../../../../packaging/THIRD-PARTY-NOTICES.txt"));
        assert!(files().iter().map(|(n, _)| *n).eq(FILE_NAMES));
        for license in [EULA_EN, EULA_HR] {
            assert!(license.contains("GNU Affero General Public License") && license.contains("THIRD-PARTY-NOTICES.txt"));
        }
        // The English file carries the whole licence, as in the repository.
        assert!(EULA_EN.ends_with(include_str!("../../../../LICENSE")), "packaging/LICENSE.txt must end with the root LICENSE");
        assert!(is_legal_file("EULA.txt"), "the old EULA is removed on uninstall");
        assert!(is_legal_file("third-party-notices.TXT") && is_legal_file(EULA_HR_FILE) && !is_legal_file("Velor.exe"));
    }

    /// The copyright line of build.rs is the one the EULAs and the shell
    /// extension's version information carry (the owner changes it in all
    /// four places).
    #[test]
    fn one_copyright_line_everywhere() {
        assert!(COPYRIGHT.starts_with("Copyright © "), "{COPYRIGHT}");
        assert!(EULA_EN.contains(COPYRIGHT), "packaging/LICENSE.txt does not say {COPYRIGHT:?}");
        assert!(EULA_HR.contains(COPYRIGHT), "packaging/LICENCA-hr.txt does not say {COPYRIGHT:?}");
        let shellext = include_str!("../../../pdfrust-shellext/build.rs");
        assert!(shellext.contains(&format!("const COPYRIGHT: &str = \"{COPYRIGHT}\";")), "pdfrust-shellext/build.rs has another COPYRIGHT");
    }

    #[test]
    fn long_lines_wrap_at_spaces() {
        let long = format!("{} {}\r\nshort\n\n", "a".repeat(60), "b ".repeat(40).trim_end());
        let lines = display_lines(&long);
        assert!(lines.iter().all(|l| l.chars().count() <= WRAP), "{lines:?}");
        assert_eq!(lines[0], "a".repeat(60) + " " + &"b ".repeat(19) + "b");
        assert_eq!(lines[lines.len() - 2..], ["short", ""]);
        // A word longer than a line is cut.
        let word = "x".repeat(WRAP * 2 + 5);
        assert_eq!(display_lines(&word).iter().map(|l| l.len()).collect::<Vec<_>>(), [WRAP, WRAP, 5]);
        // Multi-byte characters are counted as characters.
        let hr = "č".repeat(WRAP + 1);
        assert_eq!(display_lines(&hr).iter().map(|l| l.chars().count()).collect::<Vec<_>>(), [WRAP, 1]);
        assert!(Doc::Notices.lines().len() > 1000);
        assert!(Doc::Notices.lines().iter().all(|l| !l.contains('\r')));
    }

    #[test]
    fn files_are_written_once_and_kept_when_equal() {
        let dir = std::env::temp_dir().join(format!("pdfrust-legal-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(EULA_FILE), "old").unwrap();
        std::fs::write(dir.join(LEGACY_FILES[0]), "proprietary").unwrap();
        write_files(&dir).unwrap();
        assert!(!dir.join(LEGACY_FILES[0]).exists(), "the old EULA is removed");
        for (name, text) in files() {
            assert_eq!(std::fs::read_to_string(dir.join(name)).unwrap(), text, "{name}");
        }
        let before = std::fs::metadata(dir.join(NOTICES_FILE)).unwrap().modified().unwrap();
        write_files(&dir).unwrap();
        assert_eq!(std::fs::metadata(dir.join(NOTICES_FILE)).unwrap().modified().unwrap(), before, "unchanged files are not rewritten");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
