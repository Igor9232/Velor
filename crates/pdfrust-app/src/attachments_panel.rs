//! The Attachments tab of the side panel: the files a document carries
//! (`/EmbeddedFiles`, associated files, file attachment annotations), with
//! "Save as…", "Save all…" and, for PDF attachments only, "Open" (as a new
//! tab, from a temporary copy in the reader's own temporary folder, deleted
//! when that tab closes). An attachment is never opened with another
//! program and never run. An e-invoice (Factur-X, ZUGFeRD, XRechnung, the
//! Croatian e-Račun, ...) gets a slim notice with "Save XML" and "View XML".

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use egui::{Button, CornerRadius, Frame, Margin, RichText, Sense, Stroke};
use pdfrust_scene::{AfRelationship, Attachment, AttachmentError, AttachmentId, AttachmentSource, Document, EInvoice};

use crate::docextras::{Action, DocExtras, T};
use crate::l10n::Text;
use crate::theme::{ACCENT, ACCENT_SOFT, CARD_BG, CARD_EDGE, HOVER_EDGE, RADIUS, TEXT, TEXT_DIM, TEXT_DISABLED};

/// Largest attachment saved.
pub const MAX_SAVE_BYTES: usize = 1 << 30;
/// Largest PDF attachment opened as a tab.
pub const MAX_OPEN_BYTES: usize = 512 << 20;
/// Largest XML read for viewing, and the part of it shown.
const MAX_VIEW_BYTES: usize = 32 << 20;
const MAX_VIEW_CHARS: usize = 1 << 20;
/// Attachments listed in the panel at most.
const MAX_LISTED: usize = 500;

// ------------------------------------------------------------------- logic

/// An attachment that may be an e-invoice's XML.
pub fn may_be_invoice(a: &Attachment) -> bool {
    a.id.is_some() && (a.file_name.to_ascii_lowercase().ends_with(".xml") || a.mime.as_deref().is_some_and(|m| m.contains("xml")))
}

/// Whether the attachment is a PDF (only those are offered "Open").
pub fn is_pdf(a: &Attachment) -> bool {
    a.id.is_some() && (a.file_name.to_ascii_lowercase().ends_with(".pdf") || a.mime.as_deref().is_some_and(|m| m.eq_ignore_ascii_case("application/pdf")))
}

/// Why an attachment's bytes could not be read, for the user.
pub fn error_text(e: &AttachmentError) -> String {
    match e {
        AttachmentError::TooLarge { size, limit } => T::TooLarge.fill(&[&crate::l10n::bytes(*size), &crate::l10n::bytes(*limit as u64)]),
        AttachmentError::NotFound => T::NotEmbedded.get().to_owned(),
        AttachmentError::Decryption => T::CannotDecrypt.get().to_owned(),
        AttachmentError::Decoding => T::Damaged.get().to_owned(),
        #[allow(unreachable_patterns)]
        other => other.to_string(),
    }
}

/// The relationship of an associated file, in words.
pub fn relationship_text(r: &AfRelationship) -> String {
    match r {
        AfRelationship::Source => T::RelSource.get().into(),
        AfRelationship::Data => T::RelData.get().into(),
        AfRelationship::Alternative => T::RelAlternative.get().into(),
        AfRelationship::Supplement => T::RelSupplement.get().into(),
        AfRelationship::Unspecified => T::RelUnspecified.get().into(),
        other => other.as_str().to_owned(),
    }
}

/// Where the document refers to the attachment; with the page for one on
/// a page.
pub fn source_text(s: &AttachmentSource, label: &dyn Fn(usize) -> String) -> (String, Option<usize>) {
    match s {
        AttachmentSource::EmbeddedFiles | AttachmentSource::DocumentAf => (T::SourceDocument.get().into(), None),
        AttachmentSource::PageAf { page } | AttachmentSource::Annotation { page, .. } | AttachmentSource::AnnotationAf { page } => {
            (T::SourcePage.fill(&[&label(*page)]), Some(*page))
        }
        #[allow(unreachable_patterns)]
        _ => (T::SourceDocument.get().into(), None),
    }
}

/// File names for saving several attachments into one folder: sanitized,
/// and made unique ("a.xml", "a (2).xml", ...) ignoring case.
pub fn unique_names(names: &[String]) -> Vec<String> {
    let mut used: Vec<String> = Vec::new();
    names
        .iter()
        .map(|n| {
            let clean = pdfrust_scene::sanitize_file_name(n);
            let (stem, ext) = match clean.rfind('.') {
                Some(i) if i > 0 => (&clean[..i], &clean[i..]),
                _ => (clean.as_str(), ""),
            };
            let mut candidate = clean.clone();
            let mut k = 2;
            while used.iter().any(|u| u.eq_ignore_ascii_case(&candidate)) {
                candidate = format!("{stem} ({k}){ext}");
                k += 1;
            }
            used.push(candidate.clone());
            candidate
        })
        .collect()
}

/// A short line about the e-invoice: "Factur-X EN16931", "HR e-Račun".
pub fn invoice_title(inv: &EInvoice) -> String {
    let standard = inv.standard.clone().unwrap_or_else(|| T::EInvoice.get().to_owned());
    match &inv.profile {
        Some(p) if !standard.contains(p.as_str()) => format!("{standard} {p}"),
        _ => standard,
    }
}

/// Decoded bytes of attachment `id`, at most `max`.
fn bytes(doc: &Document, id: AttachmentId, max: usize) -> Result<Vec<u8>, String> {
    doc.attachment_bytes(id, max).map_err(|e| error_text(&e))
}

/// Write attachment `id` to `to`.
pub fn write_attachment(doc: &Document, id: AttachmentId, to: &Path) -> Result<(), String> {
    let data = bytes(doc, id, MAX_SAVE_BYTES)?;
    std::fs::write(to, data).map_err(|e| T::WriteFailed.fill(&[&to.display(), &e]))
}

/// Save `list` (id, file name) into `folder`. Ok: how many were saved and
/// the ones that were not (with why).
pub fn save_all_into(doc: &Document, list: &[(AttachmentId, String)], folder: &Path) -> Result<(usize, Vec<String>), String> {
    if !folder.is_dir() {
        return Err(T::WriteFailed.fill(&[&folder.display(), &"not a folder"]));
    }
    let names = unique_names(&list.iter().map(|(_, n)| n.clone()).collect::<Vec<_>>());
    let mut saved = 0;
    let mut failed = Vec::new();
    for ((id, original), name) in list.iter().zip(names) {
        let mut target = folder.join(&name);
        // Never over an existing file: a free name next to it.
        let mut k = 2;
        while target.exists() {
            let (stem, ext) = match name.rfind('.') {
                Some(i) if i > 0 => (&name[..i], &name[i..]),
                _ => (name.as_str(), ""),
            };
            target = folder.join(format!("{stem} ({k}){ext}"));
            k += 1;
        }
        match write_attachment(doc, *id, &target) {
            Ok(()) => saved += 1,
            Err(e) => failed.push(format!("{original}: {e}")),
        }
    }
    Ok((saved, failed))
}

/// The text of an XML attachment for viewing (the first part of a large
/// one), with a note when it was cut.
pub fn read_text(doc: &Document, id: AttachmentId) -> Result<(String, Option<String>), String> {
    let data = bytes(doc, id, MAX_VIEW_BYTES)?;
    Ok(text_of(&data))
}

/// `data` as text (UTF-8, UTF-16 with a byte order mark), cut at
/// `MAX_VIEW_CHARS` characters.
pub fn text_of(data: &[u8]) -> (String, Option<String>) {
    let text = match data {
        [0xFF, 0xFE, rest @ ..] => String::from_utf16_lossy(&rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()),
        [0xFE, 0xFF, rest @ ..] => String::from_utf16_lossy(&rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>()),
        _ => String::from_utf8_lossy(data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data)).into_owned(),
    };
    let total = text.chars().count();
    if total <= MAX_VIEW_CHARS {
        return (text, None);
    }
    let cut: String = text.chars().take(MAX_VIEW_CHARS).collect();
    (cut, Some(T::TextCut.fill(&[&crate::l10n::num(MAX_VIEW_CHARS as f64, 0), &crate::l10n::num(total as f64, 0)])))
}

// ------------------------------------------------------- temporary copies

/// The reader's own temporary folder for opened attachments (this
/// process's part).
fn temp_dir() -> PathBuf {
    temp_root().join(std::process::id().to_string())
}

fn temp_root() -> PathBuf {
    std::env::temp_dir().join("pdfrust-attachments")
}

/// Copies whose deletion failed (the file was still open): tried again.
static LEFT_OVER: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static SWEPT: std::sync::Once = std::sync::Once::new();

/// Write a temporary copy of PDF attachment `id` (named `name`) and return
/// its path.
pub fn temp_copy(doc: &Document, id: AttachmentId, name: &str) -> Result<PathBuf, String> {
    let data = bytes(doc, id, MAX_OPEN_BYTES)?;
    if !data[..data.len().min(1024)].windows(5).any(|w| w == b"%PDF-") {
        return Err(T::NotPdf.get().to_owned());
    }
    let dir = temp_dir();
    SWEPT.call_once(|| {
        // Folders of earlier runs (one instance runs at a time).
        if let Ok(rd) = std::fs::read_dir(temp_root()) {
            for e in rd.flatten() {
                if e.path() != dir {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
    });
    // One folder per copy keeps the attachment's own file name.
    let mut k = 0u32;
    let folder = loop {
        let f = dir.join(format!("{k}"));
        if !f.exists() {
            break f;
        }
        k += 1;
        if k > 10_000 {
            return Err(T::WriteFailed.fill(&[&dir.display(), &"too many copies"]));
        }
    };
    std::fs::create_dir_all(&folder).map_err(|e| T::WriteFailed.fill(&[&folder.display(), &e]))?;
    let name = if name.to_ascii_lowercase().ends_with(".pdf") { name.to_owned() } else { format!("{name}.pdf") };
    let path = folder.join(name);
    std::fs::write(&path, data).map_err(|e| T::WriteFailed.fill(&[&path.display(), &e]))?;
    Ok(path)
}

/// Whether `path` is a temporary copy made here.
pub fn is_temp(path: &Path) -> bool {
    let root = temp_root();
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").to_lowercase();
    norm(path).starts_with(&(norm(&root) + "\\"))
}

/// A tab let go of `path`: a temporary copy is deleted (later, if it is
/// still open somewhere).
pub fn release_temp(path: &Path) {
    if !is_temp(path) {
        return;
    }
    if !remove_copy(path) {
        LEFT_OVER.lock().unwrap_or_else(|e| e.into_inner()).push(path.to_path_buf());
    }
    retry_cleanup();
}

fn remove_copy(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => {
            if let Some(dir) = path.parent() {
                let _ = std::fs::remove_dir(dir);
            }
            true
        }
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Try again to delete copies that were still open.
pub fn retry_cleanup() {
    let mut g = LEFT_OVER.lock().unwrap_or_else(|e| e.into_inner());
    if !g.is_empty() {
        g.retain(|p| !remove_copy(p));
    }
}

// --------------------------------------------------------------- interface

/// The Attachments tab.
pub fn panel(ui: &mut egui::Ui, x: &DocExtras, labels: &dyn Fn(usize) -> String, actions: &mut Vec<Action>) {
    ui.spacing_mut().item_spacing.y = 4.0;
    ui.spacing_mut().scroll.fade.strength = 0.0;
    if x.summary.is_loading() {
        return message(ui, T::Reading.get());
    }
    let list = x.attachments();
    if list.is_empty() {
        return message(ui, T::NoAttachments.get());
    }
    egui::ScrollArea::vertical().id_salt("attachments-list").auto_shrink(false).show(ui, |ui| {
        ui.add_space(4.0);
        if let Some(Some(inv)) = x.invoice.get() {
            invoice_banner(ui, inv, actions);
        }
        let embedded = list.iter().filter(|a| a.id.is_some()).count();
        if embedded > 1 {
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                if ui.add(Button::new(T::SaveAll.get()).small()).on_hover_text(T::SaveAllTip.get()).clicked() {
                    actions.push(Action::SaveAll);
                }
            });
        }
        for (i, a) in list.iter().enumerate().take(MAX_LISTED) {
            row(ui, i, a, labels, actions);
        }
        if list.len() > MAX_LISTED {
            message(ui, &T::MoreAttachments.fill(&[&(list.len() - MAX_LISTED)]));
        }
    });
}

fn message(ui: &mut egui::Ui, text: &str) {
    ui.add_space(18.0);
    ui.vertical_centered(|ui| {
        ui.add(egui::Label::new(RichText::new(text).color(TEXT_DIM)).wrap());
    });
}

fn invoice_banner(ui: &mut egui::Ui, inv: &EInvoice, actions: &mut Vec<Action>) {
    Frame::new()
        .fill(*ACCENT_SOFT)
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(Margin::symmetric(10, 8))
        .outer_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(invoice_title(inv)).size(crate::theme::LABEL).color(ACCENT)).wrap())
                .on_hover_text(inv.guideline.clone().unwrap_or_else(|| inv.file_name.clone()));
            ui.horizontal_wrapped(|ui| {
                if ui.add(Button::new(T::SaveXml.get()).small()).clicked() {
                    actions.push(Action::SaveInvoiceXml);
                }
                if ui.add(Button::new(T::ViewXml.get()).small()).clicked() {
                    actions.push(Action::ViewInvoiceXml);
                }
            });
        });
}

fn row(ui: &mut egui::Ui, i: usize, a: &Attachment, labels: &dyn Fn(usize) -> String, actions: &mut Vec<Action>) {
    // A card per attachment, 8 pt in from each side like the other tabs.
    let r = Frame::new()
        .fill(*CARD_BG)
        .stroke(Stroke::new(1.0, *CARD_EDGE))
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(Margin::symmetric(10, 8))
        .outer_margin(Margin::symmetric(8, 0))
        .show(ui, |ui| {
        ui.set_width(ui.available_width());
        let name = if a.file_name.is_empty() { a.name.as_str() } else { a.file_name.as_str() };
        let color = if a.id.is_some() { TEXT } else { TEXT_DISABLED };
        ui.add(egui::Label::new(RichText::new(name).size(crate::theme::LABEL).color(color)).truncate()).on_hover_text(name);
        let mut facts = Vec::new();
        if let Some(s) = a.size {
            facts.push(crate::l10n::bytes(s));
        }
        if let Some(d) = a.modified.or(a.created) {
            facts.push(crate::properties::date_text(&d));
        }
        if !facts.is_empty() {
            ui.add(egui::Label::new(RichText::new(facts.join(" · ")).size(crate::theme::CAPTION).color(TEXT_DIM)).truncate());
        }
        if let Some(d) = a.description.as_deref().filter(|d| !d.trim().is_empty() && *d != name) {
            ui.add(egui::Label::new(RichText::new(d).size(crate::theme::CAPTION).color(TEXT_DIM)).wrap());
        }
        if let Some(rel) = &a.relationship {
            ui.add(egui::Label::new(RichText::new(T::Relationship.fill(&[&relationship_text(rel)])).size(crate::theme::CAPTION).color(TEXT_DIM)).truncate());
        }
        // Every place that refers to it; one on a page leads there.
        let mut seen = Vec::new();
        for s in &a.sources {
            let (text, page) = source_text(s, labels);
            if seen.contains(&text) {
                continue;
            }
            seen.push(text.clone());
            match page {
                Some(p) => {
                    let l = ui.add(egui::Label::new(RichText::new(text).size(crate::theme::CAPTION).color(ACCENT)).sense(Sense::click()));
                    if l.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(T::GoToPageTip.get()).clicked() {
                        actions.push(Action::GoToPage(p));
                    }
                }
                None => {
                    ui.add(egui::Label::new(RichText::new(text).size(crate::theme::CAPTION).color(TEXT_DIM)));
                }
            }
        }
        if a.id.is_none() {
            ui.add(egui::Label::new(RichText::new(T::NotEmbedded.get()).size(crate::theme::CAPTION).color(TEXT_DIM)).wrap());
            return;
        }
        ui.horizontal(|ui| {
            if ui.add(Button::new(T::SaveAs.get()).small()).clicked() {
                actions.push(Action::SaveAttachment(i));
            }
            if is_pdf(a) && ui.add(Button::new(T::OpenPdf.get()).small()).on_hover_text(T::OpenPdfTip.get()).clicked() {
                actions.push(Action::OpenAttachment(i));
            }
        });
    });
    let rect = r.response.rect;
    if ui.rect_contains_pointer(rect) {
        ui.painter().rect_stroke(rect, CornerRadius::same(RADIUS), Stroke::new(1.0, *HOVER_EDGE), egui::StrokeKind::Inside);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_for_a_folder_are_safe_and_unique() {
        let names = ["factur-x.xml", "../../etc/passwd", "FACTUR-X.xml", "factur-x.xml", "CON.txt", ""].map(String::from);
        let out = unique_names(&names);
        assert_eq!(out[0], "factur-x.xml");
        assert!(!out[1].contains('/') && !out[1].contains(".."), "{}", out[1]);
        assert_eq!(out[2], "FACTUR-X (2).xml");
        assert_eq!(out[3], "factur-x (3).xml");
        assert!(!out[4].eq_ignore_ascii_case("CON.txt"), "{}", out[4]);
        assert!(!out[5].is_empty());
    }

    #[test]
    fn text_is_cut_and_decoded() {
        assert_eq!(text_of(b"\xEF\xBB\xBF<a/>").0, "<a/>");
        assert_eq!(text_of(&[0xFF, 0xFE, b'<', 0, b'b', 0, b'/', 0, b'>', 0]).0, "<b/>");
        let long = "x".repeat(MAX_VIEW_CHARS + 5);
        let (t, note) = text_of(long.as_bytes());
        assert_eq!(t.chars().count(), MAX_VIEW_CHARS);
        assert!(note.is_some());
    }

    #[test]
    fn temporary_copies_are_recognised() {
        let p = temp_dir().join("0").join("a.pdf");
        assert!(is_temp(&p));
        assert!(!is_temp(Path::new("C:/Users/x/Documents/a.pdf")));
        assert!(!is_temp(&temp_root()), "the folder itself is not a copy");
    }

    #[test]
    fn sources_and_relationships_read_naturally() {
        let label = |p: usize| format!("p{}", p + 1);
        assert_eq!(source_text(&AttachmentSource::Annotation { page: 1, rect: None }, &label), ("Page p2".to_owned(), Some(1)));
        assert_eq!(source_text(&AttachmentSource::EmbeddedFiles, &label).1, None);
        assert_eq!(relationship_text(&AfRelationship::Data), "Data");
        assert_eq!(error_text(&AttachmentError::TooLarge { size: 2048, limit: 1024 }), "The file is too large (2.0 KB; at most 1.0 KB).");
    }
}
