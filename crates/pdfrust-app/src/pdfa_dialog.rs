//! PDF standards: Document → Check PDF standard… (also Properties →
//! Advanced → "Check…") and Document → Convert to PDF/A….
//!
//! Check: what the document claims (`pdfrust_edit::detect_standards`) and,
//! on a thread, `check_standard` for the claimed standard (or one chosen),
//! listing each issue with its rule and whether the conversion fixes it.
//! Passing means passing the checks Velor makes, not a full validation,
//! and the dialog says so.
//!
//! Convert: `convert_to_pdfa` (PDF/A-2b by default; PDF/A-3b is offered when
//! the document has attachments) to a new file through the tools'
//! [`WriteFlow`]. The output intent needs an sRGB ICC profile: the system's
//! (`%SystemRoot%\System32\spool\drivers\color\sRGB Color Space Profile.icm`,
//! read when the conversion runs), a profile file the user picks, or, when
//! the system has none, the library's built-in sRGB profile (`icc_profile:
//! None`), so a conversion is never blocked on a missing file. The result
//! is called PDF/A only when the library wrote the
//! identification (`identified`, every check passed); otherwise the report
//! says it is not conformant and lists what remains.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use egui::{Id, RichText};
use pdfrust_edit::{Claims, Conformance, Options, PdfaOptions, PdfaReport, Progress, SpaceCategory, Standard};

use crate::l10n::Text;
use crate::pagetools::text::T as PT;
use crate::pagetools::DocCtx;
use crate::theme::{TEXT, TEXT_DIM};
use crate::toolkit::{self, Done, Job, Poll, Target, Task, Wake, WriteFlow};
use crate::ui::UiAction;
use text::T;

pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        MenuCheck = "Check PDF standard…", "Provjeri PDF normu…";
        MenuConvert = "Convert to PDF/A…", "Pretvori u PDF/A…";
        CheckButton = "Check the standard…", "Provjeri normu…";
        CheckTip = "Check the document against PDF/A or PDF/X (the claimed one, or one you choose)", "Provjerite dokument prema PDF/A ili PDF/X (onoj koju tvrdi ili onoj koju odaberete)";
        TitleCheck = "Check a PDF standard", "Provjera PDF norme";
        TitleConvert = "Convert to PDF/A", "Pretvorba u PDF/A";
        IntroCheck = "The document is checked against the standard's rules that Velor knows; this is not a full validation.", "Dokument se provjerava prema pravilima norme koja Velor poznaje; to nije potpuna validacija.";
        IntroConvert = "A PDF/A copy for long-term archiving is saved as a new file; the open file stays as it is.", "PDF/A kopija za dugotrajno arhiviranje sprema se kao nova datoteka; otvorena datoteka ostaje kakva jest.";
        Reading = "Reading the document…", "Čitam dokument…";
        Claims = "Claims", "Tvrdi";
        ClaimsNone = "No standard claimed.", "Ne tvrdi da slijedi neku normu.";
        Standard = "Standard", "Norma";
        DoCheck = "Check", "Provjeri";
        Checking = "Checking…", "Provjeravam…";
        // {0}: a standard.
        Passes = "Passes the checks for {0} that Velor makes.", "Prolazi provjere za {0} koje Velor radi.";
        // {0}: a standard, {1}: a count.
        Fails = "Does not conform to {0}: {1} issues.", "Nije u skladu s {0}: problema {1}.";
        Fixable = "fixed by the conversion", "pretvorba to ispravlja";
        NotFixable = "not fixed automatically", "ne ispravlja se automatski";
        Level = "Level", "Razina";
        A2b = "PDF/A-2b (recommended)", "PDF/A-2b (preporučeno)";
        A3b = "PDF/A-3b (keeps the attachments)", "PDF/A-3b (zadržava privitke)";
        Profile = "Colour profile", "Profil boja";
        SystemProfile = "sRGB of Windows", "sRGB iz Windowsa";
        BuiltinProfile = "Built-in sRGB", "Ugrađeni sRGB";
        BuiltinTip = "No sRGB profile was found on this system; Velor's own sRGB IEC61966-2.1 profile is used. You can also choose an ICC profile file.", "Na ovom sustavu nije pronađen sRGB profil; koristi se Velorov vlastiti sRGB IEC61966-2.1 profil. Možete odabrati i datoteku ICC profila.";
        ChooseProfile = "Choose…", "Odaberi…";
        ProfileTitle = "Choose an sRGB ICC profile", "Odabir sRGB ICC profila";
        ProfileFilter = "ICC profiles", "ICC profili";
        ProfileUnreadable = "The colour profile could not be read: {0}", "Profil boja nije moguće pročitati: {0}";
        DoConvert = "Convert…", "Pretvori…";
        // {0}: a standard.
        Identified = "Written as {0}: every check passed.", "Zapisano kao {0}: sve provjere su prošle.";
        NotConformant = "Not conformant: the new file was written without a PDF/A identification. What remains:", "Nije u skladu: nova je datoteka zapisana bez PDF/A oznake. Preostaje:";
        Fixes = "Changes made", "Učinjene promjene";
        // {0}: the file's stem.
        NamePdfa = "{0} (PDF-A).pdf", "{0} (PDF-A).pdf";
        Failed = "The document could not be read: {0}", "Dokument nije moguće pročitati: {0}";
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Check,
    Convert,
}

/// Marks a probe that failed for want of a password (never shown).
const PASSWORD_MARK: &str = "\u{1}pw\u{1}";

pub const STANDARDS: [Standard; 6] = [Standard::PdfA1b, Standard::PdfA2b, Standard::PdfA3b, Standard::PdfX1a, Standard::PdfX3, Standard::PdfX4];

/// The standard a document's claims name (PDF/A first), if this crate
/// checks it.
pub fn claimed(c: &Claims) -> Option<Standard> {
    if let Some((part, _)) = &c.pdfa {
        return match part {
            1 => Some(Standard::PdfA1b),
            2 => Some(Standard::PdfA2b),
            3 => Some(Standard::PdfA3b),
            _ => None,
        };
    }
    let x = c.pdfx.as_deref()?.to_ascii_uppercase();
    if x.contains("X-1A") {
        Some(Standard::PdfX1a)
    } else if x.contains("X-3") {
        Some(Standard::PdfX3)
    } else if x.contains("X-4") {
        Some(Standard::PdfX4)
    } else {
        None
    }
}

/// The claims in words ("PDF/A-2B, PDF/UA-1").
pub fn claims_text(c: &Claims) -> Option<String> {
    let mut v = Vec::new();
    if let Some((p, conf)) = &c.pdfa {
        v.push(format!("PDF/A-{p}{}", conf.to_ascii_uppercase()));
    }
    if let Some(x) = &c.pdfx {
        v.push(x.clone());
    }
    if let Some(u) = c.pdfua {
        v.push(format!("PDF/UA-{u}"));
    }
    (!v.is_empty()).then(|| v.join(", "))
}

/// The system's sRGB profile, if this system has one.
pub fn system_profile() -> Option<PathBuf> {
    let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let p = root.join(r"System32\spool\drivers\color\sRGB Color Space Profile.icm");
    p.is_file().then_some(p)
}

/// What reading the document found.
struct Probe {
    claims: Claims,
    attachments: bool,
}

pub struct PdfaDialog {
    mode: Mode,
    path: PathBuf,
    probe: Option<Result<Probe, String>>,
    probing: Option<Task<Result<Probe, String>>>,
    standard: Option<Standard>,
    check: Option<Result<Conformance, String>>,
    checking: Option<Task<Result<Conformance, String>>>,
    level: Standard,
    /// The ICC profile file; `None`: the built-in sRGB profile.
    profile: Option<PathBuf>,
    picking: Option<Task<Option<PathBuf>>>,
    flow: WriteFlow,
    report: Arc<Mutex<Option<PdfaReport>>>,
    done: Option<(Done, Option<PdfaReport>)>,
    error: Option<String>,
}

impl PdfaDialog {
    pub fn new(mode: Mode, doc: &DocCtx, password: Option<&str>) -> Self {
        Self {
            mode,
            path: doc.path.clone(),
            probe: None,
            probing: None,
            standard: None,
            check: None,
            checking: None,
            level: Standard::PdfA2b,
            profile: system_profile(),
            picking: None,
            flow: WriteFlow::new(password),
            report: Arc::new(Mutex::new(None)),
            done: None,
            error: None,
        }
    }

    fn poll(&mut self, wake: &Wake) {
        if let Some(t) = &mut self.probing {
            match t.poll() {
                Poll::Pending => {}
                Poll::Done(r) => {
                    if let Ok(p) = &r {
                        self.standard = self.standard.or(claimed(&p.claims));
                    }
                    self.probe = Some(r);
                    self.probing = None;
                }
                Poll::Lost => {
                    self.probe = Some(Err(String::new()));
                    self.probing = None;
                }
            }
        } else if self.probe.is_none() {
            let path = self.path.clone();
            let pw = self.flow.password.get();
            self.probing = Task::spawn(wake, "pdfrust-standards-probe", move |_| {
                let (d, _) = crate::security_ui::open_doc(&path, pw.as_deref()).map_err(|e| {
                    let s = crate::pagetools::text::edit_error(&e);
                    if matches!(e, pdfrust_edit::EditError::Password(_)) { format!("{PASSWORD_MARK}{s}") } else { s }
                })?;
                Ok(Probe { claims: pdfrust_edit::detect_standards(&d), attachments: pdfrust_edit::audit(&d).bytes(SpaceCategory::Attachments) > 0 })
            });
        }
        if let Some(t) = &mut self.checking {
            match t.poll() {
                Poll::Pending => {}
                Poll::Done(r) => {
                    self.check = Some(r);
                    self.checking = None;
                }
                Poll::Lost => {
                    self.check = Some(Err(String::new()));
                    self.checking = None;
                }
            }
        }
        if let Some(t) = &mut self.picking {
            match t.poll() {
                Poll::Pending => {}
                Poll::Done(p) => {
                    if p.is_some() {
                        self.profile = p;
                    }
                    self.picking = None;
                }
                Poll::Lost => self.picking = None,
            }
        }
        if let Some(d) = self.flow.poll(wake) {
            let r = self.report.lock().ok().and_then(|mut r| r.take());
            self.done = Some((d, r));
        }
    }

    /// The dialog for this frame; `false` when it closed.
    pub fn show(&mut self, ctx: &egui::Context, doc: &DocCtx, wake: &Wake, actions: &mut Vec<UiAction>) -> bool {
        let _ = doc;
        self.poll(wake);
        let mut close = false;
        let width = toolkit::dialog_width(ctx, 580.0);
        let r = egui::Modal::new(Id::unique("pdfrust-pdfa-dialog")).frame(toolkit::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 6.0;
            let (title, intro) = match self.mode {
                Mode::Check => (T::TitleCheck, T::IntroCheck),
                Mode::Convert => (T::TitleConvert, T::IntroConvert),
            };
            toolkit::heading(ui, title.get(), intro.get());
            if let Some((d, rep)) = self.done.clone() {
                close = self.report_ui(ui, &d, rep.as_ref(), actions);
                return;
            }
            match &self.probe {
                None => toolkit::dim(ui, T::Reading.get()),
                Some(Err(e)) if e.starts_with(PASSWORD_MARK) => {
                    // Opened from the properties: the password is asked here.
                    toolkit::error(ui, &e[PASSWORD_MARK.len()..]);
                    let mut retry = false;
                    ui.horizontal(|ui| {
                        toolkit::label(ui, PT::Password.get(), 110.0);
                        let r = ui.add(
                            egui::TextEdit::singleline(&mut self.flow.password.0)
                                .password(true)
                                .desired_width(200.0)
                                .margin(egui::Margin::symmetric(6, 5))
                                .hint_text(PT::PasswordHint.get()),
                        );
                        retry = ui.button(toolkit::text::T::TryAgain.get()).clicked()
                            || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                    });
                    if retry {
                        self.probe = None;
                    }
                }
                Some(Err(e)) => toolkit::error(ui, &T::Failed.fill(&[e])),
                Some(Ok(p)) => {
                    let c = claims_text(&p.claims).map_or_else(|| T::ClaimsNone.get().to_owned(), |c| format!("{}: {c}", T::Claims.get()));
                    toolkit::dim(ui, &c);
                }
            }
            let max_h = (ui.ctx().content_rect().height() - 250.0).clamp(180.0, 480.0);
            match self.mode {
                Mode::Check => self.check_ui(ui, wake, max_h),
                Mode::Convert => self.convert_ui(ui, wake),
            }
            if let Some(e) = &self.error {
                toolkit::error(ui, e);
            }
            self.flow.status_ui(ui);
            toolkit::button_row(ui, |ui| {
                if !self.flow.buttons(ui, wake) {
                    if let Some(l) = self.flow.pending_label() {
                        if toolkit::primary(ui, l).clicked() {
                            self.flow.proceed(wake);
                        }
                    } else if self.mode == Mode::Convert {
                        let ready = matches!(self.probe, Some(Ok(_))) && self.picking.is_none();
                        if ui.add_enabled_ui(ready, |ui| toolkit::primary(ui, T::DoConvert.get())).inner.clicked() {
                            self.start(wake);
                        }
                    }
                    if ui.button(PT::Close.get()).clicked() {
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

    fn check_ui(&mut self, ui: &mut egui::Ui, wake: &Wake, max_h: f32) {
        ui.horizontal(|ui| {
            toolkit::label(ui, T::Standard.get(), 110.0);
            let sel = self.standard.unwrap_or(Standard::PdfA2b);
            let mut pick = sel;
            egui::ComboBox::from_id_salt("pdfrust-standard").selected_text(pick.name()).show_ui(ui, |ui| {
                for s in STANDARDS {
                    ui.selectable_value(&mut pick, s, s.name());
                }
            });
            if pick != sel || self.standard.is_none() {
                if pick != sel {
                    self.check = None;
                }
                self.standard = Some(pick);
            }
            let ready = matches!(self.probe, Some(Ok(_))) && self.checking.is_none();
            if ui.add_enabled(ready, egui::Button::new(T::DoCheck.get())).clicked() {
                let path = self.path.clone();
                let pw = self.flow.password.get();
                let std = pick;
                self.check = None;
                self.checking = Task::spawn(wake, "pdfrust-standards-check", move |_| {
                    let (d, _) = crate::security_ui::open_doc(&path, pw.as_deref()).map_err(|e| crate::pagetools::text::edit_error(&e))?;
                    Ok(pdfrust_edit::check_standard(&d, std))
                });
            }
        });
        if self.checking.is_some() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new());
                toolkit::dim(ui, T::Checking.get());
            });
        }
        match &self.check {
            None => {}
            Some(Err(e)) => toolkit::error(ui, &T::Failed.fill(&[e])),
            Some(Ok(c)) if c.passes => {
                ui.add(egui::Label::new(RichText::new(T::Passes.fill(&[&c.standard.name()])).color(TEXT)).wrap());
            }
            Some(Ok(c)) => {
                toolkit::warn(ui, &T::Fails.fill(&[&c.standard.name(), &c.issues.len()]));
                issues_ui(ui, c, max_h);
            }
        }
    }

    fn convert_ui(&mut self, ui: &mut egui::Ui, wake: &Wake) {
        let attachments = matches!(&self.probe, Some(Ok(p)) if p.attachments);
        ui.add_enabled_ui(self.flow.idle(), |ui| {
            ui.horizontal(|ui| {
                toolkit::label(ui, T::Level.get(), 110.0);
                ui.radio_value(&mut self.level, Standard::PdfA2b, T::A2b.get());
                if attachments {
                    ui.radio_value(&mut self.level, Standard::PdfA3b, T::A3b.get());
                }
            });
            if !attachments && self.level == Standard::PdfA3b {
                self.level = Standard::PdfA2b;
            }
            ui.horizontal(|ui| {
                toolkit::label(ui, T::Profile.get(), 110.0);
                let name = match &self.profile {
                    Some(p) if system_profile().as_deref() == Some(p.as_path()) => T::SystemProfile.get().to_owned(),
                    Some(p) => toolkit::file_name(p),
                    None => T::BuiltinProfile.get().to_owned(),
                };
                let label = ui.label(RichText::new(name).color(TEXT));
                if self.profile.is_none() {
                    label.on_hover_text(T::BuiltinTip.get());
                }
                if ui.add_enabled(self.picking.is_none(), egui::Button::new(T::ChooseProfile.get())).clicked() {
                    let dir = self.profile.as_ref().and_then(|p| p.parent().map(Path::to_path_buf));
                    self.picking = Task::spawn(wake, "pdfrust-icc-dialog", move |_| {
                        toolkit::open_dialog(T::ProfileTitle.get(), T::ProfileFilter.get(), &["icc", "icm"], dir)
                    });
                }
            });
        });
    }

    fn start(&mut self, wake: &Wake) {
        self.error = None;
        let profile = self.profile.clone();
        let path = self.path.clone();
        let standard = self.level;
        let sink = self.report.clone();
        let stem = toolkit::stem(&path);
        let dir = path.parent().map(Path::to_path_buf);
        let job: Job = Arc::new(move |out: &Path, opts: &Options, p: &Progress| {
            // The profile is read when it is used (a file the user picked
            // may have changed meanwhile); without one the library embeds
            // its built-in sRGB profile.
            let icc = match &profile {
                Some(f) => Some(std::fs::read(f).map_err(|e| pdfrust_edit::EditError::Open { path: f.clone(), reason: T::ProfileUnreadable.fill(&[&e]) })?),
                None => None,
            };
            let o = PdfaOptions { standard, icc_profile: icc, output_condition: "sRGB IEC61966-2.1".into() };
            let doc = pdfrust_edit::Doc::open_with(&path, opts.password.as_deref())?;
            let r = pdfrust_edit::convert_to_pdfa(doc, out, opts, &o, p).map_err(|e| pdfrust_edit::EditError::Open {
                path: path.clone(),
                reason: crate::security_ui::process_error(&e),
            })?;
            let d = Done::of(&r.outcome);
            if let Ok(mut s) = sink.lock() {
                *s = Some(r);
            }
            Ok(d)
        });
        self.flow.start(wake, vec![self.path.clone()], Target::AskFile { dir, name: T::NamePdfa.fill(&[&stem]) }, job);
    }

    fn report_ui(&mut self, ui: &mut egui::Ui, d: &Done, r: Option<&PdfaReport>, actions: &mut Vec<UiAction>) -> bool {
        if let Some(r) = r {
            // The issues and the fixes scroll together, so opening the
            // fixes never pushes the result and its buttons off screen.
            let level = self.level;
            let max_h = (ui.ctx().content_rect().height() - 250.0).clamp(180.0, 480.0);
            toolkit::scroll(ui, "pdfrust-pdfa-report", max_h, |ui| {
                if r.identified {
                    ui.add(egui::Label::new(RichText::new(T::Identified.fill(&[&level.name()])).color(TEXT)).wrap());
                } else {
                    toolkit::warn(ui, T::NotConformant.get());
                    issues_list(ui, &r.result);
                }
                if !r.fixes.is_empty() {
                    egui::CollapsingHeader::new(T::Fixes.get()).id_salt("pdfrust-pdfa-fixes").show(ui, |ui| {
                        for f in &r.fixes {
                            toolkit::dim(ui, &format!("• {f}"));
                        }
                    });
                }
            });
            ui.add_space(4.0);
        }
        toolkit::done_ui(ui, d, actions)
    }
}

/// The issues of a check: rule, message, whether the conversion fixes it.
fn issues_ui(ui: &mut egui::Ui, c: &Conformance, max_h: f32) {
    toolkit::scroll(ui, "pdfrust-standard-issues", max_h, |ui| issues_list(ui, c));
}

/// The issue lines themselves (inside a scroll area the caller owns).
fn issues_list(ui: &mut egui::Ui, c: &Conformance) {
    for i in &c.issues {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(i.rule).monospace().size(crate::theme::CAPTION).color(TEXT_DIM));
            ui.add(egui::Label::new(RichText::new(&i.message).color(TEXT)).wrap());
            ui.label(RichText::new(if i.fixable { T::Fixable.get() } else { T::NotFixable.get() }).size(crate::theme::CAPTION).color(TEXT_DIM));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_name_the_standard_to_check() {
        text::check_texts();
        let a = Claims { pdfa: Some((2, "b".into())), ..Claims::default() };
        assert_eq!(claimed(&a), Some(Standard::PdfA2b));
        assert_eq!(claims_text(&a).as_deref(), Some("PDF/A-2B"));
        let x = Claims { pdfx: Some("PDF/X-4".into()), pdfua: Some(1), ..Claims::default() };
        assert_eq!(claimed(&x), Some(Standard::PdfX4));
        assert_eq!(claims_text(&x).as_deref(), Some("PDF/X-4, PDF/UA-1"));
        assert_eq!(claimed(&Claims::default()), None);
        assert!(claims_text(&Claims::default()).is_none());
    }

    /// The conversion with the system's profile (when this system has one):
    /// the report never calls a file PDF/A unless the library identified it.
    #[test]
    fn a_conversion_reports_honestly() {
        let Some(profile) = system_profile() else { return };
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let out = toolkit::temp_file("pdfa-test", "pdf");
        let icc = std::fs::read(&profile).unwrap();
        let o = PdfaOptions { standard: Standard::PdfA2b, icc_profile: Some(icc), output_condition: "sRGB IEC61966-2.1".into() };
        let r = pdfrust_edit::convert_to_pdfa(pdfrust_edit::Doc::open(&src).unwrap(), &out, &Options::default(), &o, &Progress::new()).unwrap();
        let d = pdfrust_edit::Doc::open(&out).unwrap();
        let claims = pdfrust_edit::detect_standards(&d);
        assert_eq!(r.identified, claims.pdfa.is_some(), "identified iff the claim was written");
        assert_eq!(r.identified, r.result.passes);
        drop(d);
        let _ = std::fs::remove_file(&out);
    }

    /// Without a profile file (a system without the Windows sRGB profile)
    /// the conversion uses the built-in sRGB profile and is not blocked.
    #[test]
    fn a_conversion_without_a_profile_file_uses_the_builtin_srgb() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        if !src.exists() {
            return;
        }
        let out = toolkit::temp_file("pdfa-builtin-test", "pdf");
        let o = PdfaOptions { standard: Standard::PdfA2b, icc_profile: None, output_condition: "sRGB IEC61966-2.1".into() };
        let r = pdfrust_edit::convert_to_pdfa(pdfrust_edit::Doc::open(&src).unwrap(), &out, &Options::default(), &o, &Progress::new()).unwrap();
        assert!(r.fixes.iter().any(|f| f.contains("built-in profile")), "{:?}", r.fixes);
        assert!(!r.result.issues.iter().any(|i| i.rule == "output-intent" || i.rule == "device-colour"), "{:?}", r.result.issues);
        let d = pdfrust_edit::Doc::open(&out).unwrap();
        assert_eq!(r.identified, pdfrust_edit::detect_standards(&d).pdfa.is_some());
        drop(d);
        let _ = std::fs::remove_file(&out);
    }
}
