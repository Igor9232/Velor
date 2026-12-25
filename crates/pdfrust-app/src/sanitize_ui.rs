//! "Remove hidden information": the scan of the saved file
//! (`pdfrust_edit::scan_doc`), one row per finding with a check box for the
//! matching `SanitizeOptions` entry, the boxes that only cover content
//! ("this box does not remove what is under it", with "Mark for
//! redaction"), and the rewrite into a new file ("<name>-sanitized.pdf" by
//! default) with its report. The workers are those of `redact_ui.rs`; the
//! application side is `rewrite_app.rs`.

use std::path::PathBuf;
use std::sync::Arc;

use egui::{Align, Layout, RichText, Vec2};
use pdfrust_edit::{AnnotationFilter, Category, CoverWarning, FieldAction, Notices, Progress, SanitizeOptions, SanitizeOutcome, SanitizeReport};

use crate::edit::EditAction;
use crate::l10n::Text;
use crate::redact_ui::{default_output, file_label, modal, notice_lines, primary, same_file};
use crate::theme::{DANGER, TEXT, TEXT_DIM, WARN};
use crate::ui::UiAction;

pub use text::T;

#[derive(Debug, Clone, PartialEq)]
pub enum SanitizeCmd {
    Open,
    ChooseOutput,
    Apply,
    Cancel,
    Close,
    /// Mark cover `i` of the scan for redaction (in the session).
    MarkCover(usize),
}

/// Whether `c` is removed with `o` (`None`: no option for it).
pub fn option(o: &SanitizeOptions, c: Category) -> Option<bool> {
    Some(match c {
        Category::Metadata => o.metadata,
        Category::Attachments => o.attachments,
        Category::JavaScript => o.javascript,
        Category::Actions => o.actions,
        Category::RemoteActions => o.remote_actions,
        Category::HiddenLayers => o.hidden_layers,
        Category::Layers => o.flatten_layers,
        Category::Annotations => o.annotations != AnnotationFilter::Keep,
        Category::FormFields => o.form_fields != FieldAction::Keep,
        Category::HiddenText => o.hidden_text,
        Category::OutsideCrop => o.outside_crop,
        Category::Thumbnails => o.thumbnails,
        Category::PrivateData => o.private_data,
        Category::SearchIndex => o.search_index,
        Category::ExternalLinks => o.external_links,
        Category::Structure => o.structure,
        Category::PreviousRevisions | Category::UnreferencedObjects | Category::PendingRedactions | Category::DocumentId => return None,
    })
}

/// Turn the option of `c` on or off (comments: removed; form fields:
/// flattened). Returns whether `c` has one.
pub fn set_option(o: &mut SanitizeOptions, c: Category, on: bool) -> bool {
    match c {
        Category::Metadata => o.metadata = on,
        Category::Attachments => o.attachments = on,
        Category::JavaScript => o.javascript = on,
        Category::Actions => o.actions = on,
        Category::RemoteActions => o.remote_actions = on,
        Category::HiddenLayers => o.hidden_layers = on,
        Category::Layers => o.flatten_layers = on,
        Category::Annotations => o.annotations = if on { AnnotationFilter::Comments } else { AnnotationFilter::Keep },
        Category::FormFields => o.form_fields = if on { FieldAction::Flatten } else { FieldAction::Keep },
        Category::HiddenText => o.hidden_text = on,
        Category::OutsideCrop => o.outside_crop = on,
        Category::Thumbnails => o.thumbnails = on,
        Category::PrivateData => o.private_data = on,
        Category::SearchIndex => o.search_index = on,
        Category::ExternalLinks => o.external_links = on,
        Category::Structure => o.structure = on,
        _ => return false,
    }
    true
}

/// The options that remove everything `report` found.
pub fn options_for(report: &SanitizeReport) -> SanitizeOptions {
    let mut o = SanitizeOptions::default();
    for f in &report.findings {
        set_option(&mut o, f.category, true);
    }
    o
}

pub fn category_name(c: Category) -> &'static str {
    match c {
        Category::Metadata => T::CMetadata.get(),
        Category::Attachments => T::CAttachments.get(),
        Category::JavaScript => T::CJavaScript.get(),
        Category::Actions => T::CActions.get(),
        Category::RemoteActions => T::CRemoteActions.get(),
        Category::HiddenLayers => T::CHiddenLayers.get(),
        Category::Layers => T::CLayers.get(),
        Category::Annotations => T::CAnnotations.get(),
        Category::FormFields => T::CFormFields.get(),
        Category::HiddenText => T::CHiddenText.get(),
        Category::OutsideCrop => T::COutsideCrop.get(),
        Category::Thumbnails => T::CThumbnails.get(),
        Category::PrivateData => T::CPrivateData.get(),
        Category::SearchIndex => T::CSearchIndex.get(),
        Category::ExternalLinks => T::CExternalLinks.get(),
        Category::Structure => T::CStructure.get(),
        Category::PreviousRevisions => T::CPreviousRevisions.get(),
        Category::UnreferencedObjects => T::CUnreferenced.get(),
        Category::PendingRedactions => T::CPendingRedactions.get(),
        Category::DocumentId => T::CDocumentId.get(),
    }
}

/// A cover warning in words.
pub fn cover_text(c: &CoverWarning) -> String {
    let what = if c.annotation { T::CoverAnnot.get() } else { T::CoverContent.get() };
    T::Cover.fill(&[&(c.page + 1), &what, &c.glyphs, &c.images])
}

/// What sanitizing did, line by line.
pub fn report_lines(o: &SanitizeOutcome) -> Vec<String> {
    let mut out = Vec::new();
    for f in &o.report.findings {
        let t = if f.removed { T::Removed } else { T::Kept };
        out.push(t.fill(&[&category_name(f.category), &f.count]));
    }
    for c in &o.report.covers {
        out.push(cover_text(c));
    }
    if o.outcome.decrypted {
        out.push(crate::redact_ui::T::RDecrypted.get().to_owned());
    }
    if o.outcome.signatures_removed {
        out.push(crate::redact_ui::T::RUnsigned.get().to_owned());
    }
    if out.is_empty() {
        out.push(T::NothingFound.get().to_owned());
    }
    out
}

pub enum Stage {
    Scanning,
    Ready,
    Running,
    Failed(String),
}

/// The "Remove hidden information" dialog.
pub struct SanitizeDialog {
    pub source: PathBuf,
    pub stage: Stage,
    pub report: SanitizeReport,
    pub notices: Notices,
    pub opts: SanitizeOptions,
    /// Findings whose details are shown.
    pub open: Vec<Category>,
    /// Covers marked for redaction.
    pub marked: Vec<usize>,
    pub out: PathBuf,
    pub replace: bool,
    /// An encrypted document: the new file is encrypted again as it is.
    pub keep_password: bool,
    pub progress: Option<Arc<Progress>>,
    pub job: u64,
}

impl SanitizeDialog {
    pub fn new(source: PathBuf, job: u64) -> Self {
        SanitizeDialog {
            out: default_output(&source, "-sanitized"),
            source,
            stage: Stage::Scanning,
            report: SanitizeReport::default(),
            notices: Notices::default(),
            opts: SanitizeOptions::default(),
            open: Vec::new(),
            marked: Vec::new(),
            replace: false,
            keep_password: true,
            progress: None,
            job,
        }
    }

    /// The scan arrived.
    pub fn scanned(&mut self, report: SanitizeReport, notices: Notices) {
        self.opts = options_for(&report);
        self.report = report;
        self.notices = notices;
        self.stage = Stage::Ready;
    }

    pub fn running(&self) -> bool {
        matches!(self.stage, Stage::Running)
    }

    pub fn in_place(&self) -> bool {
        same_file(&self.out, &self.source)
    }

    pub fn can_apply(&self, dirty: bool) -> bool {
        matches!(self.stage, Stage::Ready) && !dirty && (!self.in_place() || self.replace)
    }

    pub fn key(&self) -> (u8, usize, usize, usize) {
        let s = match &self.stage {
            Stage::Scanning => 0,
            Stage::Ready => 1,
            Stage::Running => 2,
            Stage::Failed(_) => 4,
        };
        let (d, t) = self.progress.as_ref().map_or((0, 0), |p| p.pages());
        (s, d, t, self.marked.len())
    }
}

fn dim(ui: &mut egui::Ui, s: &str) {
    ui.add(egui::Label::new(RichText::new(s).color(TEXT_DIM)).wrap());
}

fn buttons(ui: &mut egui::Ui, f: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), f);
}

/// The dialog; `dirty`: the tab has unsaved changes (writing waits).
pub fn show(ctx: &egui::Context, d: &mut SanitizeDialog, dirty: bool, actions: &mut Vec<UiAction>) {
    let mut act = |c: SanitizeCmd| actions.push(UiAction::Edit(EditAction::Sanitize(c)));
    let name = file_label(&d.out);
    let r = modal(ctx, "pdfrust-sanitize-dialog", 480.0, |ui| {
        // The dialog's title (also its name for screen readers).
        let title = |ui: &mut egui::Ui, s: &str| {
            ui.add(egui::Label::new(RichText::new(s).font(crate::theme::semibold(crate::theme::TITLE)).color(TEXT)).wrap());
            crate::a11y::dialog_title(ui, s);
        };
        match &d.stage {
            Stage::Scanning => {
                title(ui, T::Title.get());
                ui.horizontal(|ui| {
                    ui.spinner();
                    dim(ui, T::Scanning.get());
                });
                buttons(ui, |ui| {
                    if ui.button(T::Cancel.get()).clicked() {
                        act(SanitizeCmd::Close);
                    }
                });
            }
            Stage::Ready => {
                title(ui, T::Title.get());
                dim(ui, T::Explain.get());
                for n in notice_lines(&d.notices, d.keep_password) {
                    ui.label(RichText::new(n).color(*WARN));
                }
                crate::redact_ui::keep_password_ui(ui, &d.notices, &mut d.keep_password);
                ui.add_space(4.0);
                // The findings scroll; the output and the buttons under
                // them always stay on screen.
                let max_h = (ui.ctx().content_rect().height() - 280.0).clamp(160.0, 420.0);
                crate::toolkit::scroll(ui, "pdfrust-sanitize-findings", max_h, |ui| {
                    if d.report.findings.is_empty() {
                        dim(ui, T::NothingFound.get());
                    }
                    let findings = d.report.findings.clone();
                    for f in &findings {
                        ui.horizontal(|ui| {
                            let label = format!("{} ({})", category_name(f.category), f.count);
                            match option(&d.opts, f.category) {
                                Some(mut on) => {
                                    if ui.checkbox(&mut on, RichText::new(label).color(TEXT)).changed() {
                                        set_option(&mut d.opts, f.category, on);
                                    }
                                }
                                None if f.category == Category::PendingRedactions => {
                                    ui.label(RichText::new(label).color(*WARN));
                                }
                                None => {
                                    ui.add_enabled(false, egui::Checkbox::new(&mut true, label));
                                }
                            }
                            if !f.details.is_empty() {
                                let open = d.open.contains(&f.category);
                                if crate::ui::disclosure_button(ui, open, T::Details.get()).clicked() {
                                    if open {
                                        d.open.retain(|c| *c != f.category);
                                    } else {
                                        d.open.push(f.category);
                                    }
                                }
                            }
                        });
                        let note = match f.category {
                            Category::PreviousRevisions | Category::UnreferencedObjects | Category::DocumentId => Some(T::Always.get()),
                            Category::PendingRedactions => Some(T::UseRedact.get()),
                            Category::FormFields => Some(T::FieldsFlattened.get()),
                            Category::Annotations => Some(T::CommentsRemoved.get()),
                            _ => None,
                        };
                        if let Some(n) = note {
                            ui.indent(("note", f.category as u8), |ui| ui.label(RichText::new(n).size(crate::theme::CAPTION).color(TEXT_DIM)));
                        }
                        if d.open.contains(&f.category) {
                            ui.indent(("details", f.category as u8), |ui| {
                                for x in &f.details {
                                    ui.label(RichText::new(x).size(crate::theme::CAPTION).color(TEXT_DIM));
                                }
                            });
                        }
                    }
                    if !d.report.covers.is_empty() {
                        ui.add_space(6.0);
                        ui.label(RichText::new(T::CoversTitle.get()).color(*WARN).strong());
                        dim(ui, T::CoversBody.get());
                        for (i, c) in d.report.covers.iter().enumerate() {
                            ui.horizontal(|ui| {
                                ui.add(egui::Label::new(RichText::new(cover_text(c)).color(TEXT)).wrap());
                                let done = d.marked.contains(&i);
                                if ui.add_enabled(!done, egui::Button::new(if done { T::Marked.get() } else { T::MarkCover.get() })).clicked() {
                                    act(SanitizeCmd::MarkCover(i));
                                }
                            });
                        }
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(T::Output.get());
                    ui.add(egui::Label::new(RichText::new(&name).color(TEXT)).truncate());
                    if ui.button(T::Change.get()).clicked() {
                        act(SanitizeCmd::ChooseOutput);
                    }
                });
                if d.in_place() {
                    ui.checkbox(&mut d.replace, RichText::new(crate::redact_ui::T::ReplaceOriginal.get()).color(*DANGER));
                }
                if dirty {
                    ui.label(RichText::new(T::SaveMarks.get()).color(*WARN));
                }
                ui.add_space(6.0);
                buttons(ui, |ui| {
                    if primary(ui, T::Apply.get(), d.can_apply(dirty), false) {
                        act(SanitizeCmd::Apply);
                    }
                    if ui.button(T::Cancel.get()).clicked() {
                        act(SanitizeCmd::Close);
                    }
                });
            }
            Stage::Running => {
                title(ui, T::Title.get());
                ui.horizontal(|ui| {
                    ui.spinner();
                    dim(ui, T::Running.get());
                });
                buttons(ui, |ui| {
                    if ui.button(crate::redact_ui::T::Stop.get()).clicked() {
                        act(SanitizeCmd::Cancel);
                    }
                });
            }
            Stage::Failed(msg) => {
                ui.add(egui::Label::new(RichText::new(T::FailedTitle.get()).font(crate::theme::semibold(crate::theme::TITLE)).color(*DANGER)).wrap());
                crate::a11y::dialog_title(ui, T::FailedTitle.get());
                dim(ui, msg);
                dim(ui, crate::redact_ui::T::OriginalSafe.get());
                buttons(ui, |ui| {
                    if ui.button(T::Close.get()).clicked() {
                        act(SanitizeCmd::Close);
                    }
                });
            }
        }
    });
    if r.should_close() && !d.running() {
        act(SanitizeCmd::Close);
    }
}

pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        Title = "Remove hidden information", "Uklanjanje skrivenih podataka";
        Explain = "A document can carry more than its pages show. Choose what to remove; a new file is written and the original stays as it is.", "Dokument može sadržavati više nego što prikazuju njegove stranice. Odaberite što ukloniti; zapisuje se nova datoteka, a izvornik ostaje kakav jest.";
        Scanning = "Looking through the document…", "Pregledavanje dokumenta…";
        Running = "Writing the new file…", "Zapisivanje nove datoteke…";
        NothingFound = "Nothing hidden was found.", "Nisu pronađeni skriveni podaci.";
        Details = "Details", "Pojedinosti";
        Always = "Always removed: the file is written anew.", "Uvijek se uklanja: datoteka se zapisuje iznova.";
        UseRedact = "Not applied here: use Redact → Apply redactions.", "Ovdje se ne primjenjuje: upotrijebite Redigiranje → Primijeni redigiranje.";
        FieldsFlattened = "The fields are drawn into the pages; their values stay visible.", "Polja se ucrtavaju u stranice; njihove vrijednosti ostaju vidljive.";
        CommentsRemoved = "Comments and their pop-ups are removed.", "Uklanjaju se komentari i njihovi skočni prozori.";
        CoversTitle = "Boxes that only cover content", "Okviri koji samo prekrivaju sadržaj";
        CoversBody = "These boxes hide text or images on screen, but do not remove what is under it: it is still in the file.", "Ovi okviri skrivaju tekst ili slike na zaslonu, ali ne uklanjaju ono što je ispod: to je i dalje u datoteci.";
        // {0}: page, {1}: what kind of box, {2}: characters, {3}: images.
        Cover = "Page {0}: {1} over {2} characters and {3} images", "Stranica {0}: {1} preko {2} znakova i {3} slika";
        CoverAnnot = "an annotation", "bilješka";
        CoverContent = "a filled box", "ispunjeni okvir";
        MarkCover = "Mark for redaction", "Označi za redigiranje";
        Marked = "Marked", "Označeno";
        SaveMarks = "Save your changes first; then apply the redaction marks with Redact → Apply redactions.", "Najprije spremite promjene, a zatim primijenite oznake s Redigiranje → Primijeni redigiranje.";
        Output = "New file", "Nova datoteka";
        Change = "Change…", "Promijeni…";
        Apply = "Remove and save", "Ukloni i spremi";
        Cancel = "Cancel", "Odustani";
        Close = "Close", "Zatvori";
        DoneTitle = "Hidden information removed", "Skriveni podaci uklonjeni";
        FailedTitle = "Nothing was removed", "Ništa nije uklonjeno";
        OutputTitle = "Save the cleaned file as", "Spremi očišćenu datoteku kao";
        // {0}: category, {1}: count.
        Removed = "Removed: {0} ({1})", "Uklonjeno: {0} ({1})";
        Kept = "Kept: {0} ({1})", "Zadržano: {0} ({1})";

        CMetadata = "Document properties and metadata", "Svojstva dokumenta i metapodaci";
        CAttachments = "Attached files", "Priložene datoteke";
        CJavaScript = "Scripts (JavaScript)", "Skripte (JavaScript)";
        CActions = "Actions that run, send or import", "Radnje koje pokreću, šalju ili uvoze";
        CRemoteActions = "Links to other files and web addresses", "Poveznice na druge datoteke i web-adrese";
        CHiddenLayers = "Hidden layers", "Skriveni slojevi";
        CLayers = "Layers", "Slojevi";
        CAnnotations = "Comments", "Komentari";
        CFormFields = "Form fields", "Polja obrasca";
        CHiddenText = "Hidden text", "Skriveni tekst";
        COutsideCrop = "Content outside the visible page", "Sadržaj izvan vidljive stranice";
        CThumbnails = "Page thumbnails", "Sličice stranica";
        CPrivateData = "Private data of other programs", "Privatni podaci drugih programa";
        CSearchIndex = "Embedded search index", "Ugrađeni indeks pretraživanja";
        CExternalLinks = "Links to outside the document", "Poveznice izvan dokumenta";
        CStructure = "Tags (structure)", "Oznake (struktura)";
        CPreviousRevisions = "Earlier versions of the file", "Ranije inačice datoteke";
        CUnreferenced = "Unused objects", "Nekorišteni objekti";
        CPendingRedactions = "Redaction marks not applied", "Neprimijenjene oznake redigiranja";
        CDocumentId = "Document identifier", "Identifikator dokumenta";
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_edit::Finding;
    use std::path::Path;

    const ALL: [Category; 20] = [
        Category::Metadata,
        Category::Attachments,
        Category::JavaScript,
        Category::Actions,
        Category::RemoteActions,
        Category::HiddenLayers,
        Category::Layers,
        Category::Annotations,
        Category::FormFields,
        Category::HiddenText,
        Category::OutsideCrop,
        Category::Thumbnails,
        Category::PrivateData,
        Category::SearchIndex,
        Category::ExternalLinks,
        Category::Structure,
        Category::PreviousRevisions,
        Category::UnreferencedObjects,
        Category::PendingRedactions,
        Category::DocumentId,
    ];

    #[test]
    fn every_category_maps_to_its_option() {
        let mut o = SanitizeOptions::default();
        for c in ALL {
            let has = set_option(&mut o, c, true);
            assert_eq!(option(&o, c), if has { Some(true) } else { None }, "{c:?}");
            assert!(!category_name(c).is_empty());
        }
        // Turned on one by one they are all of `all()`.
        let all = SanitizeOptions::all();
        for c in ALL {
            assert_eq!(option(&o, c), option(&all, c), "{c:?}");
        }
        for c in ALL {
            set_option(&mut o, c, false);
            assert_ne!(option(&o, c), Some(true));
        }
        assert_eq!(o.annotations, AnnotationFilter::Keep);
        assert_eq!(o.form_fields, FieldAction::Keep);
    }

    #[test]
    fn the_scan_chooses_what_it_found() {
        let f = |category, count| Finding { category, count, details: vec![], removed: false };
        let report = SanitizeReport {
            findings: vec![f(Category::Metadata, 2), f(Category::JavaScript, 1), f(Category::PreviousRevisions, 3)],
            covers: vec![CoverWarning { page: 1, rect: [0.0, 0.0, 10.0, 10.0], glyphs: 12, images: 0, annotation: true }],
        };
        let o = options_for(&report);
        assert!(o.metadata && o.javascript && !o.attachments && !o.structure);
        let mut d = SanitizeDialog::new(PathBuf::from("C:/d/a.pdf"), 1);
        assert_eq!(d.out, Path::new("C:/d/a-sanitized.pdf"));
        d.scanned(report, Notices::default());
        assert!(d.can_apply(false) && !d.can_apply(true));
        d.out = d.source.clone();
        assert!(!d.can_apply(false), "over the original only when confirmed");
        assert_eq!(cover_text(&d.report.covers[0]), "Page 2: an annotation over 12 characters and 0 images");
    }
}
