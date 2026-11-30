//! Document → Protect… / Change protection… / Remove protection…: password
//! protection with `pdfrust_edit::protect` and `unprotect`, written through
//! the tools' [`WriteFlow`] (a new file by default; the open file only when
//! the user chooses it and confirms).
//!
//! Protect: an open password and a permissions password, each typed twice
//! (a "Show" box shows them while typing; nothing is logged, kept in the
//! settings or shown elsewhere, the fields keep no undo history and are
//! wiped when the dialog goes), the permissions of `pdfrust_edit::Permissions`
//! (printing none / low / high resolution, changing, copying, commenting,
//! filling in forms, assembling, text for accessibility, on by default),
//! the cipher (AES-256 by default; AES-128 and RC4 for older readers,
//! marked weaker), "Encrypt metadata", and the library's own check
//! (`Encryption::check`) shown as the user types. Weak or short passwords
//! and a permissions password without an open password get a warning that
//! does not block.
//!
//! Afterwards the new file (or the open one, written over) opens with the
//! new password without asking (`PageTools::take_open_password`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{Id, Margin, RichText, TextEdit};
use pdfrust_edit::{Algorithm, Encryption, LegacyPasswordEncoding, Options, Permissions, Progress, SecurityInfo};

use crate::l10n::Text;
use crate::pagetools::text::T as PT;
use crate::pagetools::DocCtx;
use crate::theme::{TEXT, TEXT_DIM, WARN};
use crate::toolkit::{self, Done, JobOut, Poll, Secret, Target, Task, Wake, WriteFlow};
use crate::ui::UiAction;
use text::T;

pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        MenuProtect = "Protect…", "Zaštiti…";
        MenuChange = "Change protection…", "Promijeni zaštitu…";
        MenuRemove = "Remove protection…", "Ukloni zaštitu…";
        TitleProtect = "Protect the document", "Zaštita dokumenta";
        TitleChange = "Change the protection", "Promjena zaštite";
        TitleRemove = "Remove the protection", "Uklanjanje zaštite";
        Intro = "A protected copy is saved; the open file stays as it is unless you choose to replace it.", "Sprema se zaštićena kopija; otvorena datoteka ostaje kakva jest osim ako je odlučite zamijeniti.";
        IntroRemove = "A copy without password protection is saved.", "Sprema se kopija bez zaštite lozinkom.";
        Reading = "Reading the document's protection…", "Čitam zaštitu dokumenta…";
        Current = "Now: {0}.", "Sada: {0}.";
        // {0}: cipher.
        CurrentProtected = "protected with {0}", "zaštićeno s {0}";
        CurrentNone = "not protected", "nije zaštićeno";
        OpenPassword = "Open password", "Lozinka za otvaranje";
        OpenHint = "needed to open the file", "potrebna za otvaranje datoteke";
        PermsPassword = "Permissions password", "Lozinka za dozvole";
        PermsHint = "lifts the restrictions below", "ukida ograničenja ispod";
        Again = "Again", "Ponovno";
        AgainHint = "type it again", "upišite je ponovno";
        Show = "Show the passwords", "Prikaži lozinke";
        Permissions = "What readers allow without the permissions password", "Što čitači dopuštaju bez lozinke za dozvole";
        Printing = "Printing", "Ispis";
        PrintNone = "Not allowed", "Nije dopušten";
        PrintLow = "Low resolution", "Niska razlučivost";
        PrintHigh = "High resolution", "Visoka razlučivost";
        Modify = "Changing the document", "Mijenjanje dokumenta";
        Copy = "Copying text and images", "Kopiranje teksta i slika";
        Annotate = "Commenting", "Komentiranje";
        Fill = "Filling in form fields", "Ispunjavanje obrazaca";
        Assemble = "Inserting, deleting and rotating pages", "Umetanje, brisanje i zakretanje stranica";
        Accessibility = "Text access for screen readers", "Pristup tekstu za čitače zaslona";
        AccessibilityTip = "Keep this on: people who use screen readers need it to read the document.", "Ostavite uključeno: osobe koje koriste čitače zaslona trebaju to za čitanje dokumenta.";
        PermsNeedPassword = "Set a permissions password to restrict these.", "Postavite lozinku za dozvole da biste ih ograničili.";
        Encryption = "Encryption", "Šifriranje";
        Aes256 = "AES-256 (recommended)", "AES-256 (preporučeno)";
        Aes128 = "AES-128 — compatibility (weaker)", "AES-128 — kompatibilnost (slabije)";
        Rc4 = "RC4 128-bit — compatibility (weaker)", "RC4 128-bitni — kompatibilnost (slabije)";
        Metadata = "Encrypt the metadata too", "Šifriraj i metapodatke";
        MetadataTip = "Off: search engines and catalogues can read the title, author and keywords without the password.", "Isključeno: tražilice i katalozi mogu čitati naslov, autora i ključne riječi bez lozinke.";
        MetadataRc4 = "RC4 always encrypts the metadata.", "RC4 uvijek šifrira metapodatke.";
        LegacyChars = "Characters such as č, ć, đ, š, ž in the passwords", "Znakovi poput č, ć, đ, š, ž u lozinkama";
        LegacyRefuse = "Not allowed (use AES-256 for them)", "Nisu dopušteni (za njih koristite AES-256)";
        LegacyPdfDoc = "As the standard says (Acrobat; č and ć cannot be used)", "Prema normi (Acrobat; č i ć nisu mogući)";
        LegacyUtf8 = "As typed (UTF-8: some readers only)", "Kako su upisani (UTF-8: samo neki čitači)";
        LegacyExplain = "AES-128 and RC4 readers expect passwords in an old encoding that lacks some letters, so such passwords may not open the file everywhere.", "Čitači za AES-128 i RC4 očekuju lozinke u starom kodiranju bez nekih slova, pa se datoteka s takvim lozinkama možda neće svugdje otvoriti.";
        NeedOne = "Enter an open password, a permissions password, or both.", "Upišite lozinku za otvaranje, lozinku za dozvole ili obje.";
        OpenDiffer = "The two open passwords are not the same.", "Dvije lozinke za otvaranje nisu iste.";
        PermsDiffer = "The two permissions passwords are not the same.", "Dvije lozinke za dozvole nisu iste.";
        Weak = "This password is short or simple; a longer one with letters, digits and signs is much harder to guess.", "Ova je lozinka kratka ili jednostavna; dulju lozinku sa slovima, znamenkama i znakovima puno je teže pogoditi.";
        OwnerOnly = "Without an open password anyone can open and read the file. The permissions only bind readers that honour them; they do not stop other software from copying or printing.", "Bez lozinke za otvaranje svatko može otvoriti i čitati datoteku. Dozvole obvezuju samo čitače koji ih poštuju; ne sprječavaju drugi softver da kopira ili ispisuje.";
        RemoveNeeds = "Removing the protection needs the document's permissions password (or its open password, when the permissions allow changes).", "Za uklanjanje zaštite potrebna je lozinka za dozvole dokumenta (ili lozinka za otvaranje, ako dozvole dopuštaju promjene).";
        RemoveMissing = "The password this document was opened with is not enough: enter its permissions password.", "Lozinka kojom je dokument otvoren nije dovoljna: upišite lozinku za dozvole.";
        ChangeNeeds = "Changing the protection needs the document's permissions password.", "Za promjenu zaštite potrebna je lozinka za dozvole dokumenta.";
        CurrentPassword = "Its password", "Njegova lozinka";
        CurrentHint = "permissions password", "lozinka za dozvole";
        NotProtected = "This document is not password-protected.", "Ovaj dokument nije zaštićen lozinkom.";
        ReplaceOpen = "Replace the open file", "Zamijeni otvorenu datoteku";
        ConfirmReplace = "The open file is replaced by the new one. This cannot be undone.", "Otvorena datoteka bit će zamijenjena novom. To se ne može poništiti.";
        DoProtect = "Protect…", "Zaštiti…";
        DoRemove = "Remove…", "Ukloni…";
        DoReplace = "Replace", "Zamijeni";
        Back = "Back", "Natrag";
        // {0}: the file's stem.
        NameProtected = "{0} (protected).pdf", "{0} (zaštićeno).pdf";
        NameUnprotected = "{0} (unprotected).pdf", "{0} (nezaštićeno).pdf";
        Protected = "The new file is password-protected; it opens here with the new password.", "Nova je datoteka zaštićena lozinkom; ovdje se otvara novom lozinkom.";
        Unprotected = "The new file has no password protection.", "Nova datoteka nema zaštitu lozinkom.";
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

/// What the dialog does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Protect, or change the protection of an encrypted document.
    Protect,
    Remove,
}

/// How much printing readers allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintLevel {
    None,
    Low,
    High,
}

/// The fields of the form (passwords apart).
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub print: PrintLevel,
    pub modify: bool,
    pub copy: bool,
    pub annotate: bool,
    pub fill_forms: bool,
    pub assemble: bool,
    pub accessibility: bool,
    pub algorithm: Algorithm,
    pub encrypt_metadata: bool,
    pub legacy: Option<LegacyPasswordEncoding>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            print: PrintLevel::High,
            modify: true,
            copy: true,
            annotate: true,
            fill_forms: true,
            assemble: true,
            accessibility: true,
            algorithm: Algorithm::Aes256,
            encrypt_metadata: true,
            legacy: None,
        }
    }
}

impl Settings {
    /// The settings of a protected document (its permissions, cipher and
    /// metadata), for "Change protection".
    pub fn of(info: &SecurityInfo) -> Self {
        let p = info.permissions;
        Self {
            print: match (p.print, p.print_high_quality) {
                (false, _) => PrintLevel::None,
                (true, false) => PrintLevel::Low,
                (true, true) => PrintLevel::High,
            },
            modify: p.modify,
            copy: p.copy,
            annotate: p.annotate,
            fill_forms: p.fill_forms,
            assemble: p.assemble,
            accessibility: p.accessibility,
            algorithm: match info.cipher.as_str() {
                "AES-128" => Algorithm::Aes128,
                c if c.starts_with("RC4") => Algorithm::Rc4_128,
                _ => Algorithm::Aes256,
            },
            encrypt_metadata: info.encrypt_metadata,
            legacy: None,
        }
    }

    pub fn permissions(&self) -> Permissions {
        Permissions {
            print: self.print != PrintLevel::None,
            print_high_quality: self.print == PrintLevel::High,
            modify: self.modify,
            copy: self.copy,
            annotate: self.annotate,
            fill_forms: self.fill_forms,
            accessibility: self.accessibility,
            assemble: self.assemble,
        }
    }

    /// The encryption for these passwords: what the library checks
    /// (`Encryption::check`), plus both typings the same and at least one
    /// password. Without a permissions password every permission is granted.
    pub fn encryption(&self, open: (&str, &str), perms: (&str, &str)) -> Result<Encryption, String> {
        if open.0.is_empty() && perms.0.is_empty() {
            return Err(T::NeedOne.get().to_owned());
        }
        if open.0 != open.1 {
            return Err(T::OpenDiffer.get().to_owned());
        }
        if perms.0 != perms.1 {
            return Err(T::PermsDiffer.get().to_owned());
        }
        let mut e = Encryption::new(self.algorithm, open.0, perms.0);
        if !perms.0.is_empty() {
            e.permissions = self.permissions();
        }
        e.encrypt_metadata = self.encrypt_metadata || self.algorithm == Algorithm::Rc4_128;
        e.legacy_encoding = self.legacy;
        e.check().map_err(|err| crate::security_ui::encrypt_error(&err))?;
        Ok(e)
    }
}

/// A password that is easy to guess: shorter than 8 characters, or of one
/// kind of character only (digits, or letters of one case).
pub fn weak(pw: &str) -> bool {
    if pw.is_empty() {
        return false;
    }
    let n = pw.chars().count();
    let kinds = [
        pw.chars().any(|c| c.is_lowercase()),
        pw.chars().any(|c| c.is_uppercase()),
        pw.chars().any(|c| c.is_numeric()),
        pw.chars().any(|c| !c.is_alphanumeric()),
    ]
    .iter()
    .filter(|k| **k)
    .count();
    n < 8 || (kinds < 2 && n < 16)
}

/// The password the written file opens with here: the permissions password
/// (it grants everything) or the open password, as an AES-256 handler
/// takes it (`prepare_password`).
pub fn reopen_password(e: &Encryption) -> Option<String> {
    let pw = if e.owner_password.is_empty() { &e.user_password } else { &e.owner_password };
    if pw.is_empty() {
        return None;
    }
    if e.algorithm == Algorithm::Aes256 {
        if let Some(p) = crate::security_ui::prepared_variant(pw) {
            return Some(p);
        }
    }
    Some(pw.clone())
}

/// What reading the document's protection found.
struct Probe {
    info: Option<SecurityInfo>,
    /// Opened (with the known password, if any).
    opened: bool,
}

pub struct ProtectDialog {
    mode: Mode,
    path: PathBuf,
    probe: Option<Probe>,
    probing: Option<Task<Probe>>,
    open: [Secret; 2],
    perms: [Secret; 2],
    show: bool,
    settings: Settings,
    /// The settings were filled from the document's protection.
    filled: bool,
    replace_open: bool,
    confirm: bool,
    flow: WriteFlow,
    done: Option<Done>,
    /// The new file and the password to open it with (taken by the page
    /// tools, then by the app when it opens the file).
    reopen: Option<(PathBuf, Secret)>,
    pending_reopen: Option<String>,
}

const FIELD_IDS: [&str; 4] = ["pdfrust-protect-open", "pdfrust-protect-open2", "pdfrust-protect-perms", "pdfrust-protect-perms2"];

impl ProtectDialog {
    pub fn new(mode: Mode, doc: &DocCtx, password: Option<&str>) -> Self {
        Self {
            mode,
            path: doc.path.clone(),
            probe: None,
            probing: None,
            open: Default::default(),
            perms: Default::default(),
            show: false,
            settings: Settings::default(),
            filled: false,
            replace_open: false,
            confirm: false,
            flow: WriteFlow::new(password).own_security(),
            done: None,
            reopen: None,
            pending_reopen: None,
        }
    }

    /// The written file and the password it opens with, once.
    pub fn take_reopen(&mut self) -> Option<(PathBuf, Secret)> {
        self.reopen.take()
    }

    fn probe(&mut self, wake: &Wake) {
        if let Some(t) = &mut self.probing {
            match t.poll() {
                Poll::Pending => return,
                Poll::Done(p) => self.probe = Some(p),
                Poll::Lost => self.probe = Some(Probe { info: None, opened: false }),
            }
            self.probing = None;
        }
        if self.probe.is_none() {
            let path = self.path.clone();
            let pw = self.flow.password.get();
            self.probing = Task::spawn(wake, "pdfrust-protect-probe", move |_| match crate::security_ui::open_doc(&path, pw.as_deref()) {
                Ok((d, _)) => Probe { info: pdfrust_edit::security_info(&d), opened: true },
                Err(_) => Probe { info: None, opened: false },
            });
        }
        if let (false, Some(Probe { info: Some(i), .. })) = (self.filled, &self.probe) {
            self.settings = Settings::of(i);
            self.filled = true;
        }
    }

    fn encrypted(&self) -> bool {
        self.probe.as_ref().is_some_and(|p| p.info.is_some() || !p.opened)
    }

    fn title(&self) -> &'static str {
        match self.mode {
            Mode::Remove => T::TitleRemove.get(),
            Mode::Protect if self.encrypted() => T::TitleChange.get(),
            Mode::Protect => T::TitleProtect.get(),
        }
    }

    /// The dialog for this frame; `false` when it closed.
    pub fn show(&mut self, ctx: &egui::Context, doc: &DocCtx, wake: &Wake, actions: &mut Vec<UiAction>) -> bool {
        self.probe(wake);
        if let Some(d) = self.flow.poll(wake) {
            if let (Some(f), Some(pw)) = (d.files.first(), self.pending_reopen.take()) {
                self.reopen = Some((f.clone(), Secret(pw)));
            }
            if d.over.is_some() {
                actions.push(UiAction::Reload);
                self.forget(ctx);
                return false;
            }
            self.done = Some(d);
        }
        let _ = doc;
        let mut close = false;
        let width = toolkit::dialog_width(ctx, 540.0);
        let r = egui::Modal::new(Id::unique("pdfrust-protect-dialog")).frame(toolkit::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 6.0;
            let intro = if self.mode == Mode::Remove { T::IntroRemove.get() } else { T::Intro.get() };
            toolkit::heading(ui, self.title(), intro);
            if let Some(d) = self.done.clone() {
                if self.mode == Mode::Protect {
                    toolkit::dim(ui, T::Protected.get());
                } else {
                    toolkit::dim(ui, T::Unprotected.get());
                }
                close = toolkit::done_ui(ui, &d, actions);
                return;
            }
            let max_h = (ui.ctx().content_rect().height() - 260.0).clamp(160.0, 460.0);
            toolkit::scroll(ui, "pdfrust-protect-fields", max_h, |ui| {
                ui.add_enabled_ui(self.flow.idle() && !self.confirm, |ui| match self.mode {
                    Mode::Protect => self.protect_fields(ui),
                    Mode::Remove => self.remove_fields(ui),
                });
            });
            ui.add_enabled_ui(self.flow.idle() && !self.confirm, |ui| {
                ui.checkbox(&mut self.replace_open, T::ReplaceOpen.get());
            });
            if self.confirm {
                toolkit::warn(ui, T::ConfirmReplace.get());
            }
            self.flow.status_ui(ui);
            toolkit::button_row(ui, |ui| {
                if self.flow.buttons(ui, wake) {
                    return;
                }
                if let Some(l) = self.flow.pending_label() {
                    if toolkit::primary(ui, l).clicked() {
                        self.flow.proceed(wake);
                    }
                } else if self.confirm {
                    if toolkit::primary(ui, T::DoReplace.get()).clicked() {
                        self.confirm = false;
                        self.start(wake, true);
                    }
                    if ui.button(T::Back.get()).clicked() {
                        self.confirm = false;
                    }
                    return;
                } else {
                    let label = if self.mode == Mode::Remove { T::DoRemove.get() } else { T::DoProtect.get() };
                    let ready = self.probe.is_some() && (self.mode == Mode::Protect || self.encrypted());
                    if ui.add_enabled_ui(ready, |ui| toolkit::primary(ui, label)).inner.clicked() {
                        if self.replace_open {
                            self.confirm = true;
                        } else {
                            self.start(wake, false);
                        }
                    }
                }
                if ui.button(PT::Cancel.get()).clicked() {
                    close = true;
                }
            });
        });
        if r.should_close() && !self.flow.busy() {
            close = true;
        }
        if close {
            self.forget(ctx);
        }
        !close
    }

    /// Nothing of the password fields stays in egui's memory.
    fn forget(&mut self, ctx: &egui::Context) {
        for id in FIELD_IDS {
            ctx.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(Id::unique(id)));
        }
        for s in self.open.iter_mut().chain(self.perms.iter_mut()) {
            *s = Secret::default();
        }
    }

    fn current_line(&self, ui: &mut egui::Ui) {
        match &self.probe {
            None => toolkit::dim(ui, T::Reading.get()),
            Some(Probe { info: Some(i), .. }) => toolkit::dim(ui, &T::Current.fill(&[&T::CurrentProtected.fill(&[&i.cipher])])),
            Some(Probe { opened: true, .. }) => toolkit::dim(ui, &T::Current.fill(&[&T::CurrentNone.get()])),
            Some(_) => {}
        }
    }

    fn protect_fields(&mut self, ui: &mut egui::Ui) {
        self.current_line(ui);
        if self.encrypted() {
            toolkit::dim(ui, T::ChangeNeeds.get());
            ui.horizontal(|ui| {
                toolkit::label(ui, T::CurrentPassword.get(), 150.0);
                secret_field(ui, "pdfrust-protect-current", &mut self.flow.password, T::CurrentHint.get(), false);
            });
        }
        let w = 150.0;
        let show = self.show;
        for (i, (label, hint, ids)) in [
            (T::OpenPassword, T::OpenHint, (FIELD_IDS[0], FIELD_IDS[1])),
            (T::PermsPassword, T::PermsHint, (FIELD_IDS[2], FIELD_IDS[3])),
        ]
        .into_iter()
        .enumerate()
        {
            let pair = if i == 0 { &mut self.open } else { &mut self.perms };
            ui.horizontal(|ui| {
                toolkit::label(ui, label.get(), w);
                secret_field(ui, ids.0, &mut pair[0], hint.get(), show);
            });
            ui.horizontal(|ui| {
                toolkit::label(ui, T::Again.get(), w);
                secret_field(ui, ids.1, &mut pair[1], T::AgainHint.get(), show);
            });
        }
        ui.checkbox(&mut self.show, T::Show.get());
        // Warnings that do not block.
        if weak(&self.open[0].0) || weak(&self.perms[0].0) {
            toolkit::warn(ui, T::Weak.get());
        }
        if self.open[0].0.is_empty() && !self.perms[0].0.is_empty() {
            toolkit::warn(ui, T::OwnerOnly.get());
        }
        ui.add_space(4.0);
        let restricted = !self.perms[0].0.is_empty();
        ui.add(egui::Label::new(RichText::new(T::Permissions.get()).color(TEXT)).selectable(false));
        if !restricted {
            toolkit::dim(ui, T::PermsNeedPassword.get());
        }
        let s = &mut self.settings;
        ui.add_enabled_ui(restricted, |ui| {
            ui.horizontal(|ui| {
                toolkit::label(ui, T::Printing.get(), w);
                ui.radio_value(&mut s.print, PrintLevel::None, T::PrintNone.get());
                ui.radio_value(&mut s.print, PrintLevel::Low, T::PrintLow.get());
                ui.radio_value(&mut s.print, PrintLevel::High, T::PrintHigh.get());
            });
            ui.checkbox(&mut s.modify, T::Modify.get());
            ui.checkbox(&mut s.copy, T::Copy.get());
            ui.checkbox(&mut s.annotate, T::Annotate.get());
            ui.checkbox(&mut s.fill_forms, T::Fill.get());
            ui.checkbox(&mut s.assemble, T::Assemble.get());
            ui.checkbox(&mut s.accessibility, T::Accessibility.get()).on_hover_text(T::AccessibilityTip.get());
            if !s.accessibility {
                toolkit::warn(ui, T::AccessibilityTip.get());
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            toolkit::label(ui, T::Encryption.get(), w);
            let name = |a: Algorithm| match a {
                Algorithm::Aes256 => T::Aes256.get(),
                Algorithm::Aes128 => T::Aes128.get(),
                Algorithm::Rc4_128 => T::Rc4.get(),
            };
            egui::ComboBox::from_id_salt("pdfrust-protect-alg").selected_text(name(s.algorithm)).width(250.0).show_ui(ui, |ui| {
                for a in [Algorithm::Aes256, Algorithm::Aes128, Algorithm::Rc4_128] {
                    ui.selectable_value(&mut s.algorithm, a, name(a));
                }
            });
        });
        if s.algorithm == Algorithm::Rc4_128 {
            toolkit::dim(ui, T::MetadataRc4.get());
        } else {
            ui.checkbox(&mut s.encrypt_metadata, T::Metadata.get()).on_hover_text(T::MetadataTip.get());
        }
        let non_ascii = !self.open[0].0.is_ascii() || !self.perms[0].0.is_ascii();
        if s.algorithm != Algorithm::Aes256 && non_ascii {
            toolkit::dim(ui, T::LegacyExplain.get());
            ui.label(RichText::new(T::LegacyChars.get()).color(TEXT_DIM));
            ui.radio_value(&mut s.legacy, None, T::LegacyRefuse.get());
            ui.radio_value(&mut s.legacy, Some(LegacyPasswordEncoding::PdfDoc), T::LegacyPdfDoc.get());
            ui.radio_value(&mut s.legacy, Some(LegacyPasswordEncoding::Utf8), T::LegacyUtf8.get());
        }
        // The library's own check, as the user types.
        if let Err(e) = self.encryption() {
            if !(self.open[0].0.is_empty() && self.perms[0].0.is_empty()) {
                ui.add(egui::Label::new(RichText::new(e).color(WARN)).wrap());
            }
        }
    }

    fn remove_fields(&mut self, ui: &mut egui::Ui) {
        self.current_line(ui);
        match &self.probe {
            Some(Probe { info: None, opened: true }) => {
                toolkit::dim(ui, T::NotProtected.get());
                return;
            }
            None => return,
            _ => {}
        }
        toolkit::dim(ui, T::RemoveNeeds.get());
        let modify = self.probe.as_ref().and_then(|p| p.info.as_ref()).is_some_and(|i| i.permissions.modify);
        if !modify && self.flow.password.0.is_empty() {
            toolkit::warn(ui, T::RemoveMissing.get());
        }
        ui.horizontal(|ui| {
            toolkit::label(ui, T::CurrentPassword.get(), 150.0);
            secret_field(ui, "pdfrust-protect-current", &mut self.flow.password, T::CurrentHint.get(), false);
        });
    }

    fn encryption(&self) -> Result<Encryption, String> {
        self.settings.encryption((&self.open[0].0, &self.open[1].0), (&self.perms[0].0, &self.perms[1].0))
    }

    fn start(&mut self, wake: &Wake, over: bool) {
        self.flow.error = None;
        let path = self.path.clone();
        let stem = toolkit::stem(&path);
        let dir = path.parent().map(Path::to_path_buf);
        let job: JobOut = match self.mode {
            Mode::Protect => {
                let enc = match self.encryption() {
                    Ok(e) => e,
                    Err(e) => {
                        self.flow.error = Some(e);
                        return;
                    }
                };
                self.pending_reopen = reopen_password(&enc);
                Arc::new(move |out: &Path, opts: &Options, _: &pdfrust_edit::Output, p: &Progress| {
                    let doc = pdfrust_edit::Doc::open_with(&path, opts.password.as_deref())?;
                    pdfrust_edit::protect(doc, out, &enc, opts, p).map(|o| Done::of(&o))
                })
            }
            Mode::Remove => {
                self.pending_reopen = None;
                Arc::new(move |out: &Path, opts: &Options, _: &pdfrust_edit::Output, p: &Progress| {
                    let doc = pdfrust_edit::Doc::open_with(&path, opts.password.as_deref())?;
                    pdfrust_edit::unprotect(doc, out, opts, p).map(|o| Done { decrypted: false, ..Done::of(&o) })
                })
            }
        };
        let name = if self.mode == Mode::Remove { T::NameUnprotected.fill(&[&stem]) } else { T::NameProtected.fill(&[&stem]) };
        let target = if over { Target::Over(self.path.clone()) } else { Target::AskFile { dir, name } };
        self.flow.start_out(wake, vec![self.path.clone()], target, job);
    }
}

/// A password field: no undo history, hidden unless `show`.
fn secret_field(ui: &mut egui::Ui, id: &str, s: &mut Secret, hint: &str, show: bool) {
    let id = Id::unique(id);
    ui.add(TextEdit::singleline(&mut s.0).id(id).password(!show).desired_width(230.0).margin(Margin::symmetric(6, 5)).hint_text(hint));
    if let Some(mut st) = TextEdit::load_state(ui.ctx(), id) {
        st.clear_undoer();
        st.store(ui.ctx(), id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_makes_the_encryption_the_library_checks() {
        text::check_texts();
        let s = Settings::default();
        assert_eq!(s.encryption(("", ""), ("", "")).unwrap_err(), T::NeedOne.get());
        assert_eq!(s.encryption(("a", "b"), ("", "")).unwrap_err(), T::OpenDiffer.get());
        assert_eq!(s.encryption(("", ""), ("x", "y")).unwrap_err(), T::PermsDiffer.get());
        // An open password alone: every permission (nothing to lift).
        let e = s.encryption(("Tajna-lozinka1", "Tajna-lozinka1"), ("", "")).unwrap();
        assert!(e.permissions.is_all() && e.algorithm == Algorithm::Aes256 && e.encrypt_metadata);
        // Restrictions with a permissions password.
        let mut r = Settings { print: PrintLevel::Low, copy: false, ..Settings::default() };
        let e = r.encryption(("", ""), ("vlasnik", "vlasnik")).unwrap();
        assert!(e.permissions.print && !e.permissions.print_high_quality && !e.permissions.copy && e.permissions.accessibility);
        // The same password for both: the library refuses it.
        assert!(r.encryption(("isto", "isto"), ("isto", "isto")).is_err());
        // Non-ASCII on AES-128 is refused unless an encoding is chosen; č
        // does not exist in PDFDocEncoding.
        r.algorithm = Algorithm::Aes128;
        assert!(r.encryption(("čarobno", "čarobno"), ("", "")).unwrap_err().contains("AES-256"));
        r.legacy = Some(LegacyPasswordEncoding::PdfDoc);
        assert!(r.encryption(("čarobno", "čarobno"), ("", "")).unwrap_err().contains('č'));
        r.legacy = Some(LegacyPasswordEncoding::Utf8);
        assert!(r.encryption(("čarobno", "čarobno"), ("", "")).is_ok());
        // RC4 always encrypts the metadata.
        let rc4 = Settings { algorithm: Algorithm::Rc4_128, encrypt_metadata: false, ..Settings::default() };
        assert!(rc4.encryption(("abc", "abc"), ("", "")).unwrap().encrypt_metadata);
    }

    #[test]
    fn weak_passwords_and_the_reopen_password() {
        assert!(weak("1234") && weak("password") && weak("abcdefgh"));
        assert!(!weak("Zelena-Šuma7") && !weak(""));
        let mut e = Encryption::new(Algorithm::Aes256, "open", "");
        assert_eq!(reopen_password(&e).as_deref(), Some("open"));
        e.owner_password = "A\u{30a}".into();
        assert_eq!(reopen_password(&e).as_deref(), Some("\u{c5}"), "prepared for AES-256");
        assert_eq!(reopen_password(&Encryption::new(Algorithm::Aes256, "", "")), None);
    }

    #[test]
    fn settings_come_from_the_document() {
        let info = SecurityInfo {
            handler: "Standard".into(),
            version: 4,
            revision: 4,
            cipher: "AES-128".into(),
            key_bits: 128,
            permissions: Permissions { print_high_quality: false, modify: false, ..Permissions::ALL },
            p: 0,
            encrypt_metadata: false,
            can_keep: true,
        };
        let s = Settings::of(&info);
        assert_eq!((s.print, s.modify, s.algorithm, s.encrypt_metadata), (PrintLevel::Low, false, Algorithm::Aes128, false));
        assert_eq!(s.permissions(), info.permissions);
    }

    /// Protect, then remove the protection, through the dialog's flow.
    #[test]
    fn a_document_is_protected_and_unprotected() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let wake: Wake = Arc::new(|| {});
        let doc = DocCtx { path: src.clone(), count: 3, ..Default::default() };
        let mut d = ProtectDialog::new(Mode::Protect, &doc, None);
        d.open = [Secret("Otvori-me1".into()), Secret("Otvori-me1".into())];
        d.perms = [Secret("Vlasnik-22".into()), Secret("Vlasnik-22".into())];
        d.settings.copy = false;
        let out = toolkit::temp_file("protect-test", "pdf");
        d.pending_reopen = d.encryption().ok().as_ref().and_then(reopen_password);
        let enc = d.encryption().unwrap();
        let job: JobOut = {
            let path = src.clone();
            Arc::new(move |out: &Path, opts: &Options, _: &pdfrust_edit::Output, p: &Progress| {
                let doc = pdfrust_edit::Doc::open_with(&path, opts.password.as_deref())?;
                pdfrust_edit::protect(doc, out, &enc, opts, p).map(|o| Done::of(&o))
            })
        };
        d.flow.start_out(&wake, vec![src.clone()], Target::Given(out.clone()), job);
        let mut done = None;
        for _ in 0..500 {
            if let Some(x) = d.flow.poll(&wake) {
                done = Some(x);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(done.is_some(), "{:?}", d.flow.error);
        assert!(pdfrust_edit::Doc::open(&out).is_err());
        let p = pdfrust_edit::Doc::open_with(&out, Some("Otvori-me1")).unwrap();
        let info = pdfrust_edit::security_info(&p).unwrap();
        assert!(!info.permissions.copy && info.cipher == "AES-256");
        drop(p);
        // Removing needs the permissions password: the open one is not
        // enough (copying is not allowed, changing is).
        let plain = toolkit::temp_file("unprotect-test", "pdf");
        let opts = |pw: &str| Options { password: Some(pw.into()), ..Options::default() };
        let doc = pdfrust_edit::Doc::open_with(&out, Some("Vlasnik-22")).unwrap();
        pdfrust_edit::unprotect(doc, &plain, &opts("Vlasnik-22"), &Progress::new()).unwrap();
        assert!(!pdfrust_edit::Doc::open(&plain).unwrap().is_encrypted());
        let _ = std::fs::remove_file(&out);
        let _ = std::fs::remove_file(&plain);
    }
}
