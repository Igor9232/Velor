//! Document → Reduce file size… and Save for fast web view…
//!
//! Reduce file size: where the bytes of the file go (`pdfrust_edit::audit`,
//! read on a thread: images, fonts, content, forms, metadata, structure,
//! attachments, other, overhead, adding up to the file size; the fonts with
//! embedded / subset), the presets "Lossless" and "Screen (150 ppi)" and
//! custom settings (target resolution per image class, average or bicubic
//! resampling, removing thumbnails, private application data, unused named
//! destinations, JavaScript; JPEG recompression at a chosen quality, CCITT
//! Group 4 for one-bit images, TrueType font subsets), written to a new file with
//! `pdfrust_edit::optimize` through the tools' [`WriteFlow`] (which keeps an
//! encrypted input's protection when the user leaves it on). The report
//! shows before and after per category, the bytes saved, the images that
//! could not be resampled and what was removed; a result that is not
//! smaller can be discarded at once.
//!
//! Save for fast web view: `pdfrust_edit::linearize` to a new file; when
//! the library refuses, its reason is shown as it gives it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use egui::{Id, RichText};
use pdfrust_edit::{Downsample, OptimizeOptions, OptimizeReport, Options, Output, Progress, Resample, SpaceAudit, SpaceCategory};

use crate::l10n::Text;
use crate::pagetools::text::T as PT;
use crate::pagetools::DocCtx;
use crate::theme::{TEXT, TEXT_DIM};
use crate::toolkit::{self, Done, JobOut, Poll, Target, Task, Wake, WriteFlow};
use crate::ui::UiAction;
use text::T;

pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        MenuReduce = "Reduce file size…", "Smanji veličinu datoteke…";
        MenuWebView = "Save for fast web view…", "Spremi za brzi prikaz na webu…";
        TitleReduce = "Reduce the file size", "Smanjenje veličine datoteke";
        TitleWebView = "Save for fast web view", "Spremanje za brzi prikaz na webu";
        IntroReduce = "A smaller copy is saved as a new file; the open file stays as it is.", "Manja kopija sprema se kao nova datoteka; otvorena datoteka ostaje kakva jest.";
        IntroWebView = "A linearized copy is saved: a browser shows its first pages while the rest is still loading.", "Sprema se linearizirana kopija: preglednik prikazuje prve stranice dok se ostatak još učitava.";
        Auditing = "Looking at where the bytes go…", "Gledam na što otpadaju bajtovi…";
        // {0}: file size.
        FileSize = "File size: {0}", "Veličina datoteke: {0}";
        Category = "Part", "Dio";
        Bytes = "Size", "Veličina";
        Share = "Share", "Udio";
        Before = "Before", "Prije";
        After = "After", "Poslije";
        CatImages = "Images", "Slike";
        CatFonts = "Fonts", "Fontovi";
        CatContent = "Page content", "Sadržaj stranica";
        CatForms = "Annotations and forms", "Bilješke i obrasci";
        CatMetadata = "Metadata", "Metapodaci";
        CatStructure = "Structure, bookmarks, tags", "Struktura, knjižne oznake, oznake";
        CatAttachments = "Attachments", "Privici";
        CatOther = "Other", "Ostalo";
        CatOverhead = "Cross-references and unused objects", "Unakrsne reference i nekorišteni objekti";
        Fonts = "Fonts", "Fontovi";
        FontEmbeddedSubset = "embedded subset", "ugrađen podskup";
        FontEmbedded = "embedded in full", "ugrađen u cijelosti";
        FontNotEmbedded = "not embedded", "nije ugrađen";
        NoFontSubsetting = "Subsets are made only of fully embedded TrueType fonts used through Identity-H; other fonts are kept as they are.", "Podskupovi se izrađuju samo od potpuno ugrađenih TrueType fontova korištenih kroz Identity-H; ostali fontovi ostaju kakvi jesu.";
        Preset = "Settings", "Postavke";
        Lossless = "Lossless", "Bez gubitaka";
        LosslessTip = "Recompress, merge duplicates, drop what nothing uses; images keep their resolution.", "Ponovno sažimanje, spajanje duplikata, uklanjanje nekorištenog; slike zadržavaju razlučivost.";
        Screen = "Screen (150 ppi)", "Zaslon (150 ppi)";
        ScreenTip = "As lossless, and images above 225 ppi brought down to 150 ppi (one-bit images to 300); colour and gray images as JPEG (quality 75) and one-bit images as CCITT Group 4 where that is smaller.", "Kao bez gubitaka, a slike iznad 225 ppi smanjuju se na 150 ppi (jednobitne na 300); slike u boji i sive kao JPEG (kvaliteta 75), a jednobitne kao CCITT Group 4 gdje je to manje.";
        Custom = "Custom", "Prilagođeno";
        ColorImages = "Colour images", "Slike u boji";
        GrayImages = "Gray images", "Sive slike";
        MonoImages = "One-bit images", "Jednobitne slike";
        Ppi = "ppi", "ppi";
        KeepHint = "keep", "zadrži";
        Method = "Resampling", "Preuzorkovanje";
        Average = "Average", "Prosjek";
        Bicubic = "Bicubic", "Bikubično";
        RemoveThumbnails = "Remove page thumbnails", "Ukloni sličice stranica";
        RemovePrivate = "Remove private data of other applications", "Ukloni privatne podatke drugih aplikacija";
        RemoveDests = "Remove unused named destinations", "Ukloni nekorištena imenovana odredišta";
        RemoveDestsTip = "Links from other files to them stop working.", "Poveznice iz drugih datoteka na njih prestaju raditi.";
        RemoveJs = "Remove JavaScript", "Ukloni JavaScript";
        Jpeg = "Re-encode colour and gray images as JPEG, quality", "Ponovno kodiraj slike u boji i sive kao JPEG, kvaliteta";
        JpegTip = "Only where the image gets smaller; JPEG images are never given a higher quality than they have, soft masks stay lossless.", "Samo gdje slika postaje manja; JPEG slike nikad ne dobivaju veću kvalitetu nego što imaju, meke maske ostaju bez gubitaka.";
        JpegQuality = "JPEG quality (1 to 100)", "Kvaliteta JPEG-a (1 do 100)";
        Ccitt = "One-bit images as CCITT Group 4 (lossless)", "Jednobitne slike kao CCITT Group 4 (bez gubitaka)";
        SubsetFonts = "Subset embedded TrueType fonts", "Izradi podskupove ugrađenih TrueType fontova";
        SubsetFontsTip = "Only the glyphs the pages show are kept; fonts of form fields and fonts whose use cannot be told completely stay whole.", "Zadržavaju se samo glifovi koje stranice prikazuju; fontovi polja obrazaca i fontovi čija se uporaba ne može potpuno utvrditi ostaju cijeli.";
        Changed = "Images re-encoded", "Ponovno kodirane slike";
        // {0}, {1}: width x height and size before and after, {2}: how ("JPEG q75").
        ImageLine = "{0} → {1} ({2})", "{0} → {1} ({2})";
        Subset = "Fonts reduced to subsets", "Fontovi svedeni na podskupove";
        // {0}: font name, {1}, {2}: glyphs kept and in all, {3}, {4}: sizes.
        FontLine = "{0}: {1} of {2} glyphs, {3} → {4}", "{0}: {1} od {2} glifova, {3} → {4}";
        NotSubset = "Fonts kept whole", "Fontovi zadržani cijeli";
        DoReduce = "Reduce…", "Smanji…";
        DoWebView = "Save…", "Spremi…";
        // {0}, {1}: sizes, {2}: percent.
        Saved = "{0} → {1}: {2} smaller.", "{0} → {1}: manje za {2}.";
        NotSmaller = "The new file is not smaller ({0} → {1}).", "Nova datoteka nije manja ({0} → {1}).";
        DiscardIt = "Discard it", "Odbaci je";
        Discarded = "The new file was deleted.", "Nova datoteka je izbrisana.";
        Skipped = "Images that could not be resampled", "Slike koje nije bilo moguće preuzorkovati";
        Removed = "Removed", "Uklonjeno";
        Linearized = "The new file is linearized for fast web view.", "Nova datoteka linearizirana je za brzi prikaz na webu.";
        // {0}: the file's stem.
        NameReduced = "{0} (reduced).pdf", "{0} (smanjeno).pdf";
        NameWeb = "{0} (web).pdf", "{0} (web).pdf";
        AuditFailed = "The document could not be read: {0}", "Dokument nije moguće pročitati: {0}";
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Reduce,
    WebView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Lossless,
    Screen,
    Custom,
}

/// The name of a category in the interface language.
pub fn category_name(c: SpaceCategory) -> &'static str {
    match c {
        SpaceCategory::Images => T::CatImages.get(),
        SpaceCategory::Fonts => T::CatFonts.get(),
        SpaceCategory::Content => T::CatContent.get(),
        SpaceCategory::Forms => T::CatForms.get(),
        SpaceCategory::Metadata => T::CatMetadata.get(),
        SpaceCategory::Structure => T::CatStructure.get(),
        SpaceCategory::Attachments => T::CatAttachments.get(),
        SpaceCategory::Other => T::CatOther.get(),
        SpaceCategory::Overhead => T::CatOverhead.get(),
    }
}

/// The custom settings as typed.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomForm {
    /// Target resolution per class (colour, gray, one-bit) as typed; empty:
    /// kept.
    pub ppi: [String; 3],
    pub method: Resample,
    pub remove_thumbnails: bool,
    pub remove_private: bool,
    pub remove_dests: bool,
    pub remove_js: bool,
    /// JPEG recompression, and its quality as typed.
    pub jpeg: bool,
    pub jpeg_quality: String,
    pub ccitt: bool,
    pub subset_fonts: bool,
}

impl Default for CustomForm {
    fn default() -> Self {
        Self {
            ppi: ["150".into(), "150".into(), "300".into()],
            method: Resample::Average,
            remove_thumbnails: true,
            remove_private: true,
            remove_dests: false,
            remove_js: false,
            jpeg: false,
            jpeg_quality: "75".into(),
            ccitt: true,
            subset_fonts: false,
        }
    }
}

impl CustomForm {
    /// The library's settings; `Err` names the class whose resolution does
    /// not read as a number of at least 9 ppi.
    pub fn options(&self) -> Result<OptimizeOptions, &'static str> {
        let mut o = OptimizeOptions::lossless();
        let names = [T::ColorImages, T::GrayImages, T::MonoImages];
        let mut d = [None; 3];
        for (k, s) in self.ppi.iter().enumerate() {
            if s.trim().is_empty() {
                continue;
            }
            match toolkit::parse_num(s).filter(|v| *v >= 9.0) {
                Some(v) => d[k] = Some(Downsample { method: self.method, ..Downsample::to(v as f32) }),
                None => return Err(names[k].get()),
            }
        }
        o.images.color = d[0];
        o.images.gray = d[1];
        o.images.mono = d[2];
        o.remove_thumbnails = self.remove_thumbnails;
        o.remove_piece_info = self.remove_private;
        o.remove_unused_destinations = self.remove_dests;
        o.remove_javascript = self.remove_js;
        if self.jpeg {
            match toolkit::parse_num(&self.jpeg_quality).filter(|v| (1.0..=100.0).contains(v)) {
                Some(q) => o.images.jpeg_quality = Some(q.round() as u8),
                None => return Err(T::JpegQuality.get()),
            }
        }
        o.images.mono_ccitt = self.ccitt;
        o.subset_fonts = self.subset_fonts;
        Ok(o)
    }
}

/// The settings of a preset (custom: as typed).
pub fn preset_options(p: Preset, custom: &CustomForm) -> Result<OptimizeOptions, &'static str> {
    match p {
        Preset::Lossless => Ok(OptimizeOptions::lossless()),
        Preset::Screen => Ok(OptimizeOptions::screen()),
        Preset::Custom => custom.options(),
    }
}

/// How much smaller `after` is than `before`, as a fraction (negative:
/// larger).
pub fn saving(before: u64, after: u64) -> f64 {
    if before == 0 {
        return 0.0;
    }
    (before as f64 - after as f64) / before as f64
}

pub struct OptimizeDialog {
    kind: Kind,
    path: PathBuf,
    audit: Option<Result<SpaceAudit, String>>,
    audit_task: Option<Task<Result<SpaceAudit, String>>>,
    preset: Preset,
    custom: CustomForm,
    flow: WriteFlow,
    report: Arc<Mutex<Option<OptimizeReport>>>,
    done: Option<(Done, Option<OptimizeReport>)>,
    discarded: bool,
    error: Option<String>,
}

impl OptimizeDialog {
    pub fn new(kind: Kind, doc: &DocCtx, password: Option<&str>) -> Self {
        let flow = WriteFlow::new(password);
        Self {
            kind,
            path: doc.path.clone(),
            audit: None,
            audit_task: None,
            preset: Preset::Lossless,
            custom: CustomForm::default(),
            flow: if kind == Kind::Reduce { flow.offer_web_view() } else { flow },
            report: Arc::new(Mutex::new(None)),
            done: None,
            discarded: false,
            error: None,
        }
    }

    fn poll_audit(&mut self, wake: &Wake) {
        if self.kind != Kind::Reduce {
            return;
        }
        if let Some(t) = &mut self.audit_task {
            match t.poll() {
                Poll::Pending => return,
                Poll::Done(r) => self.audit = Some(r),
                Poll::Lost => self.audit = Some(Err(String::new())),
            }
            self.audit_task = None;
        }
        if self.audit.is_none() {
            let path = self.path.clone();
            let pw = self.flow.password.get();
            self.audit_task = Task::spawn(wake, "pdfrust-audit", move |_| {
                let (d, _) = crate::security_ui::open_doc(&path, pw.as_deref()).map_err(|e| crate::pagetools::text::edit_error(&e))?;
                Ok(pdfrust_edit::audit(&d))
            });
        }
    }

    /// The dialog for this frame; `false` when it closed.
    pub fn show(&mut self, ctx: &egui::Context, doc: &DocCtx, wake: &Wake, actions: &mut Vec<UiAction>) -> bool {
        let _ = doc;
        self.poll_audit(wake);
        if let Some(d) = self.flow.poll(wake) {
            let r = self.report.lock().ok().and_then(|mut r| r.take());
            self.done = Some((d, r));
        }
        let mut close = false;
        let width = toolkit::dialog_width(ctx, 580.0);
        let r = egui::Modal::new(Id::unique("pdfrust-optimize-dialog")).frame(toolkit::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 6.0;
            let (title, intro) = match self.kind {
                Kind::Reduce => (T::TitleReduce, T::IntroReduce),
                Kind::WebView => (T::TitleWebView, T::IntroWebView),
            };
            toolkit::heading(ui, title.get(), intro.get());
            if let Some((d, report)) = self.done.clone() {
                close = self.report_ui(ui, &d, report.as_ref(), actions);
                return;
            }
            let max_h = toolkit::form_height(ui).min(630.0);
            toolkit::scroll(ui, "pdfrust-optimize-settings", max_h, |ui| {
                if self.kind == Kind::Reduce {
                    self.audit_ui(ui);
                    ui.separator();
                    ui.add_enabled_ui(self.flow.idle(), |ui| self.settings_ui(ui));
                }
                if let Some(e) = &self.error {
                    toolkit::error(ui, e);
                }
                self.flow.status_ui(ui);
            });
            toolkit::button_row(ui, |ui| {
                if !self.flow.buttons(ui, wake) {
                    if let Some(l) = self.flow.pending_label() {
                        if toolkit::primary(ui, l).clicked() {
                            self.flow.proceed(wake);
                        }
                    } else {
                        let label = if self.kind == Kind::Reduce { T::DoReduce.get() } else { T::DoWebView.get() };
                        if toolkit::primary(ui, label).clicked() {
                            self.start(wake);
                        }
                    }
                    if ui.button(PT::Cancel.get()).clicked() {
                        close = true;
                    }
                }
            });
        });
        if r.should_close() && !self.flow.busy() {
            close = true;
        }
        !close
    }

    fn audit_ui(&self, ui: &mut egui::Ui) {
        match &self.audit {
            None => toolkit::dim(ui, T::Auditing.get()),
            Some(Err(e)) => toolkit::error(ui, &T::AuditFailed.fill(&[e])),
            Some(Ok(a)) => {
                ui.add(egui::Label::new(RichText::new(T::FileSize.fill(&[&crate::l10n::bytes(a.file_bytes)])).color(TEXT)).selectable(false));
                egui::Grid::new("pdfrust-audit").num_columns(3).spacing([18.0, 4.0]).striped(true).show(ui, |ui| {
                    for h in [T::Category.get(), T::Bytes.get(), T::Share.get()] {
                        ui.label(RichText::new(h).size(crate::theme::CAPTION).color(TEXT_DIM));
                    }
                    ui.end_row();
                    for r in a.rows.iter().filter(|r| r.bytes > 0) {
                        ui.label(category_name(r.category));
                        ui.label(crate::l10n::bytes(r.bytes));
                        let share = if a.file_bytes > 0 { r.bytes as f64 * 100.0 / a.file_bytes as f64 } else { 0.0 };
                        ui.label(crate::l10n::percent(share));
                        ui.end_row();
                    }
                });
                if !a.fonts.is_empty() {
                    ui.add_space(4.0);
                    egui::CollapsingHeader::new(format!("{} ({})", T::Fonts.get(), a.fonts.len())).id_salt("pdfrust-audit-fonts").show(ui, |ui| {
                        egui::Grid::new("pdfrust-audit-font-grid").num_columns(4).spacing([14.0, 3.0]).show(ui, |ui| {
                            for f in a.fonts.iter().take(500) {
                                ui.add(egui::Label::new(RichText::new(&f.name).color(TEXT)).truncate());
                                ui.label(RichText::new(&f.kind).color(TEXT_DIM));
                                let e = match (f.embedded, f.subset) {
                                    (true, true) => T::FontEmbeddedSubset.get(),
                                    (true, false) => T::FontEmbedded.get(),
                                    (false, _) => T::FontNotEmbedded.get(),
                                };
                                ui.label(RichText::new(e).color(TEXT_DIM));
                                ui.label(RichText::new(if f.embedded { crate::l10n::bytes(f.program_bytes) } else { String::new() }).color(TEXT_DIM));
                                ui.end_row();
                            }
                        });
                    });
                }
                toolkit::dim(ui, T::NoFontSubsetting.get());
            }
        }
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            toolkit::label(ui, T::Preset.get(), 124.0);
            ui.radio_value(&mut self.preset, Preset::Lossless, T::Lossless.get()).on_hover_text(T::LosslessTip.get());
            ui.radio_value(&mut self.preset, Preset::Screen, T::Screen.get()).on_hover_text(T::ScreenTip.get());
            ui.radio_value(&mut self.preset, Preset::Custom, T::Custom.get());
        });
        match self.preset {
            Preset::Lossless => toolkit::dim(ui, T::LosslessTip.get()),
            Preset::Screen => toolkit::dim(ui, T::ScreenTip.get()),
            Preset::Custom => {
                let c = &mut self.custom;
                for (k, l) in [T::ColorImages, T::GrayImages, T::MonoImages].into_iter().enumerate() {
                    ui.horizontal(|ui| {
                        toolkit::label(ui, l.get(), 124.0);
                        toolkit::text_field(ui, &mut c.ppi[k], T::KeepHint.get(), 60.0);
                        ui.label(T::Ppi.get());
                    });
                }
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Method.get(), 124.0);
                    ui.radio_value(&mut c.method, Resample::Average, T::Average.get());
                    ui.radio_value(&mut c.method, Resample::Bicubic, T::Bicubic.get());
                });
                ui.checkbox(&mut c.remove_thumbnails, T::RemoveThumbnails.get());
                ui.checkbox(&mut c.remove_private, T::RemovePrivate.get());
                ui.checkbox(&mut c.remove_dests, T::RemoveDests.get()).on_hover_text(T::RemoveDestsTip.get());
                if c.remove_dests {
                    toolkit::warn(ui, T::RemoveDestsTip.get());
                }
                ui.checkbox(&mut c.remove_js, T::RemoveJs.get());
                ui.horizontal(|ui| {
                    ui.checkbox(&mut c.jpeg, T::Jpeg.get()).on_hover_text(T::JpegTip.get());
                    ui.add_enabled_ui(c.jpeg, |ui| toolkit::text_field(ui, &mut c.jpeg_quality, "75", 40.0));
                });
                ui.checkbox(&mut c.ccitt, T::Ccitt.get());
                ui.checkbox(&mut c.subset_fonts, T::SubsetFonts.get()).on_hover_text(T::SubsetFontsTip.get());
            }
        }
    }

    fn start(&mut self, wake: &Wake) {
        self.error = None;
        let path = self.path.clone();
        let stem = toolkit::stem(&path);
        let dir = path.parent().map(Path::to_path_buf);
        let (job, name): (JobOut, String) = match self.kind {
            Kind::Reduce => {
                let settings = match preset_options(self.preset, &self.custom) {
                    Ok(s) => s,
                    Err(class) => {
                        self.error = Some(format!("{class}: {}", crate::page_boxes::text::T::BadNumber.get()));
                        return;
                    }
                };
                let sink = self.report.clone();
                let job: JobOut = Arc::new(move |out: &Path, opts: &Options, output: &Output, p: &Progress| {
                    let doc = pdfrust_edit::Doc::open_with(&path, opts.password.as_deref())?;
                    let (o, r) = pdfrust_edit::optimize(doc, out, opts, &settings, output, p)?;
                    if let Ok(mut s) = sink.lock() {
                        *s = Some(r);
                    }
                    Ok(Done::of(&o))
                });
                (job, T::NameReduced.fill(&[&stem]))
            }
            Kind::WebView => {
                let job: JobOut = Arc::new(move |out: &Path, opts: &Options, output: &Output, p: &Progress| {
                    let doc = pdfrust_edit::Doc::open_with(&path, opts.password.as_deref())?;
                    pdfrust_edit::linearize(doc, out, opts, output, p).map(|o| Done::of(&o))
                });
                (job, T::NameWeb.fill(&[&stem]))
            }
        };
        self.discarded = false;
        self.flow.start_out(wake, vec![self.path.clone()], Target::AskFile { dir, name }, job);
    }

    /// The report; returns whether the dialog is to close.
    fn report_ui(&mut self, ui: &mut egui::Ui, d: &Done, r: Option<&OptimizeReport>, actions: &mut Vec<UiAction>) -> bool {
        if self.kind == Kind::WebView {
            toolkit::dim(ui, T::Linearized.get());
            return self.finish(ui, d, actions);
        }
        let Some(r) = r else { return self.finish(ui, d, actions) };
        let (before, after) = (r.before.file_bytes, r.after.file_bytes);
        // The report scrolls so the buttons under it always stay on screen.
        let max_h = (ui.ctx().content_rect().height() - 260.0).clamp(160.0, 480.0);
        toolkit::scroll(ui, "pdfrust-optimize-report", max_h, |ui| {
            if after < before {
                let pct = crate::l10n::percent(saving(before, after) * 100.0);
                ui.add(egui::Label::new(RichText::new(T::Saved.fill(&[&crate::l10n::bytes(before), &crate::l10n::bytes(after), &pct])).color(TEXT)).wrap());
            } else {
                toolkit::warn(ui, &T::NotSmaller.fill(&[&crate::l10n::bytes(before), &crate::l10n::bytes(after)]));
            }
            egui::Grid::new("pdfrust-optimize-result").num_columns(3).spacing([18.0, 4.0]).striped(true).show(ui, |ui| {
                for h in [T::Category.get(), T::Before.get(), T::After.get()] {
                    ui.label(RichText::new(h).size(crate::theme::CAPTION).color(TEXT_DIM));
                }
                ui.end_row();
                for c in SpaceCategory::ALL {
                    let (b, a) = (r.before.bytes(c), r.after.bytes(c));
                    if b == 0 && a == 0 {
                        continue;
                    }
                    ui.label(category_name(c));
                    ui.label(crate::l10n::bytes(b));
                    ui.label(crate::l10n::bytes(a));
                    ui.end_row();
                }
            });
            let size = |(w, h, b): (u32, u32, u64)| format!("{w}×{h}, {}", crate::l10n::bytes(b));
            let changed: Vec<String> = r.image_changes.iter().map(|c| T::ImageLine.fill(&[&size(c.old), &size(c.new), &c.how])).collect();
            let subset: Vec<String> = r
                .fonts_subset
                .iter()
                .map(|f| T::FontLine.fill(&[&f.name, &f.glyphs_kept, &f.glyphs_total, &crate::l10n::bytes(f.old_bytes), &crate::l10n::bytes(f.new_bytes)]))
                .collect();
            for (title, list) in [(T::Changed, &changed), (T::Subset, &subset), (T::NotSubset, &r.fonts_not_subset), (T::Skipped, &r.images_skipped), (T::Removed, &r.removed)] {
                if !list.is_empty() {
                    ui.add_space(4.0);
                    ui.label(RichText::new(title.get()).color(TEXT));
                    for s in list.iter().take(50) {
                        toolkit::dim(ui, &format!("• {s}"));
                    }
                }
            }
        });
        if self.discarded {
            toolkit::dim(ui, T::Discarded.get());
            return toolkit::button_row(ui, |ui| ui.button(PT::Close.get()).clicked());
        }
        if after >= before {
            let mut close = false;
            toolkit::button_row(ui, |ui| {
                if toolkit::primary(ui, T::DiscardIt.get()).clicked() {
                    // The file this dialog has just written, nothing else.
                    for f in &d.files {
                        let _ = std::fs::remove_file(f);
                    }
                    self.discarded = true;
                }
                if ui.button(PT::Close.get()).clicked() {
                    close = true;
                }
            });
            return close;
        }
        self.finish(ui, d, actions)
    }

    fn finish(&mut self, ui: &mut egui::Ui, d: &Done, actions: &mut Vec<UiAction>) -> bool {
        toolkit::done_ui(ui, d, actions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_and_custom_settings() {
        text::check_texts();
        let c = CustomForm::default();
        assert_eq!(preset_options(Preset::Screen, &c).unwrap(), OptimizeOptions::screen());
        assert_eq!(preset_options(Preset::Lossless, &c).unwrap(), OptimizeOptions::lossless());
        let o = c.options().unwrap();
        assert_eq!(o.images.color.map(|d| d.target_ppi), Some(150.0));
        assert_eq!(o.images.mono.map(|d| d.target_ppi), Some(300.0));
        let mut k = CustomForm { method: Resample::Bicubic, remove_js: true, ..CustomForm::default() };
        k.ppi[1] = String::new();
        let o = k.options().unwrap();
        assert!(o.images.gray.is_none() && o.remove_javascript);
        assert_eq!(o.images.color.unwrap().method, Resample::Bicubic);
        k.ppi[0] = "x".into();
        assert_eq!(k.options().unwrap_err(), T::ColorImages.get());
        // Lossy recompression, CCITT, font subsets.
        let mut k = CustomForm { jpeg: true, jpeg_quality: "60".into(), subset_fonts: true, ..CustomForm::default() };
        let o = k.options().unwrap();
        assert_eq!(o.images.jpeg_quality, Some(60));
        assert!(o.images.mono_ccitt && o.subset_fonts);
        k.jpeg_quality = "0".into();
        assert_eq!(k.options().unwrap_err(), T::JpegQuality.get());
        k.jpeg = false;
        assert_eq!(k.options().unwrap().images.jpeg_quality, None);
        let s = OptimizeOptions::screen();
        assert!(s.images.jpeg_quality == Some(75) && s.images.mono_ccitt);
        assert!((saving(200, 150) - 0.25).abs() < 1e-9);
        assert!(saving(100, 120) < 0.0);
        assert_eq!(saving(0, 10), 0.0);
        for c in SpaceCategory::ALL {
            assert!(!category_name(c).is_empty());
        }
    }

    #[test]
    fn the_file_is_reduced_and_linearized() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let wake: Wake = Arc::new(|| {});
        for kind in [Kind::Reduce, Kind::WebView] {
            let doc = DocCtx { path: src.clone(), count: 3, ..Default::default() };
            let mut d = OptimizeDialog::new(kind, &doc, None);
            let out = toolkit::temp_file("optimize-test", "pdf");
            let path = src.clone();
            let sink = d.report.clone();
            let job: JobOut = Arc::new(move |out: &Path, opts: &Options, output: &Output, p: &Progress| {
                let doc = pdfrust_edit::Doc::open_with(&path, opts.password.as_deref())?;
                if kind == Kind::WebView {
                    return pdfrust_edit::linearize(doc, out, opts, output, p).map(|o| Done::of(&o));
                }
                let (o, r) = pdfrust_edit::optimize(doc, out, opts, &OptimizeOptions::lossless(), output, p)?;
                *sink.lock().unwrap() = Some(r);
                Ok(Done::of(&o))
            });
            d.flow.start_out(&wake, vec![src.clone()], Target::Given(out.clone()), job);
            let mut done = None;
            for _ in 0..800 {
                if let Some(x) = d.flow.poll(&wake) {
                    done = Some(x);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(done.is_some(), "{kind:?}: {:?}", d.flow.error);
            let data = std::fs::read(&out).unwrap();
            if kind == Kind::WebView {
                assert!(pdfrust_edit::check_linearization(&data, "").is_ok());
            } else {
                let r = d.report.lock().unwrap().take().unwrap();
                assert!(r.after.file_bytes > 0 && !data.is_empty());
                assert_eq!(r.before.rows.iter().map(|x| x.bytes).sum::<u64>(), r.before.file_bytes);
            }
            let _ = std::fs::remove_file(&out);
        }
    }
}
