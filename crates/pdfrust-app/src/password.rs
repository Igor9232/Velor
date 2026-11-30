//! Asking for the password of an encrypted document.
//!
//! The typed password lives in a [`Secret`] that wipes its bytes when it is
//! dropped. It goes from the dialog to the loader thread, which hands it to
//! hayro (which keeps what it needs to decrypt) and, once the document is
//! open, back to the application: the tab keeps it (in the editor, still a
//! `Secret`) for editing the encrypted document, the page tools and
//! reopening the same file, and drops it with the tab.
//! It is never logged (its `Debug` is redacted), never written to disk, never
//! put into an interface action; the dialog's text field keeps no undo
//! history, and its state is removed when the dialog closes.

use std::path::PathBuf;

use egui::{Id, Key, Margin, RichText, TextEdit, Vec2};

use crate::icons::Icon;
use crate::nav::NavAction;
use crate::theme::DANGER;
use crate::toolkit;

use crate::l10n::{texts, Text};

// Every string of this feature the user sees.
texts! { pub enum T {
    Title = "Password required", "Potrebna je lozinka";
    // `{0}`: the file name.
    Ask = "\u{201C}{0}\u{201D} is protected. Enter its password to open it.", "Dokument \u{201E}{0}\u{201C} zaštićen je lozinkom. Unesite lozinku da biste ga otvorili.";
    Hint = "Password", "Lozinka";
    Wrong = "Wrong password. Try again.", "Pogrešna lozinka. Pokušajte ponovno.";
    Ok = "Open", "Otvori";
    Cancel = "Cancel", "Odustani";
    ShowPassword = "Show password", "Prikaži lozinku";
    HidePassword = "Hide password", "Sakrij lozinku";
    // Shown behind the dialog, and after Cancel.
    Locked = "This document is protected by a password.", "Ovaj je dokument zaštićen lozinkom.";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

/// A password in memory: wiped on drop, redacted in `Debug`.
#[derive(Default)]
pub struct Secret(String);

impl Secret {
    pub fn new() -> Self {
        // Room for a long password, so typing does not reallocate (and
        // leave copies behind).
        Secret(String::with_capacity(256))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The text itself, for a password field and for APIs that wipe what
    /// they are given (`pdfrust_sign::pkcs12::open`). Its room is reserved
    /// by [`Secret::new`], so typing does not reallocate.
    pub fn text_mut(&mut self) -> &mut String {
        &mut self.0
    }

    /// Another `Secret` with the same password (for opening the same file
    /// again: a reload, after a save). Both are wiped when dropped.
    pub fn duplicate(&self) -> Secret {
        let mut s = Secret(String::with_capacity(self.0.len().max(256)));
        s.0.push_str(&self.0);
        s
    }

    fn wipe(&mut self) {
        // SAFETY: zero bytes are valid UTF-8; the string is cleared after.
        unsafe {
            for b in self.0.as_mut_vec().iter_mut() {
                std::ptr::write_volatile(b, 0);
            }
        }
        self.0.clear();
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.wipe();
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

struct Ask {
    path: PathBuf,
    name: String,
    /// The last password given was wrong.
    wrong: bool,
    text: Secret,
    /// Runs left that ask for the keyboard focus (see `Ui::focus_search`).
    focus: u8,
    /// The password is shown as typed (the eye button).
    show: bool,
}

/// The password dialog.
#[derive(Default)]
pub struct PasswordPrompt {
    ask: Option<Ask>,
}

impl PasswordPrompt {
    /// Ask for the password of `path` (`wrong`: the one given did not open it).
    pub fn ask(&mut self, path: PathBuf, name: String, wrong: bool) {
        self.ask = Some(Ask { path, name, wrong, text: Secret::new(), focus: 4, show: false });
    }

    pub fn is_open(&self) -> bool {
        self.ask.is_some()
    }

    /// Close the dialog: the file and the typed password (to open it with).
    pub fn take(&mut self) -> Option<(PathBuf, Secret)> {
        self.ask.take().map(|a| (a.path, a.text))
    }

    pub fn cancel(&mut self) {
        self.ask = None;
    }

    pub fn show(&mut self, ctx: &egui::Context, actions: &mut Vec<crate::ui::UiAction>) {
        let field = Id::unique("pdfrust-password-field");
        let Some(a) = &mut self.ask else {
            // Nothing of a closed dialog's field stays in egui's memory.
            ctx.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(field));
            return;
        };
        let mut choice = None;
        let width = toolkit::dialog_width(ctx, 400.0);
        let r = egui::Modal::new(Id::unique("pdfrust-password-dialog")).frame(toolkit::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 6.0;
            toolkit::heading(ui, T::Title.get(), &T::Ask.fill(&[&a.name]));
            if a.focus > 0 {
                ui.ctx().memory_mut(|m| m.request_focus(field));
            }
            // The field, and beside it the eye that shows what was typed.
            let mut toggled = false;
            let resp = ui
                .horizontal(|ui| {
                    let eye = 28.0;
                    let resp = ui.add(
                        TextEdit::singleline(&mut a.text.0)
                            .id(field)
                            .password(!a.show)
                            .hint_text(T::Hint.get())
                            .desired_width((ui.available_width() - eye - ui.spacing().item_spacing.x).max(120.0))
                            .margin(Margin::symmetric(8, 6)),
                    );
                    let tip = if a.show { T::HidePassword.get() } else { T::ShowPassword.get() };
                    if crate::motion::icon_btn(ui, Icon::Eye, Vec2::splat(eye), a.show, tip).clicked() {
                        a.show = !a.show;
                        toggled = true;
                    }
                    resp
                })
                .inner;
            // (Typing goes on in the field after the eye is clicked.)
            if toggled {
                ui.ctx().memory_mut(|m| m.request_focus(field));
            }
            // No undo history of the password.
            if let Some(mut st) = TextEdit::load_state(ui.ctx(), field) {
                st.clear_undoer();
                st.store(ui.ctx(), field);
            }
            if a.focus > 0 {
                if resp.has_focus() {
                    a.focus = 0;
                } else {
                    a.focus -= 1;
                    ui.ctx().request_repaint();
                }
            }
            if a.wrong {
                ui.add(egui::Label::new(RichText::new(T::Wrong.get()).color(DANGER)).selectable(false));
            }
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            toolkit::button_row(ui, |ui| {
                let can = !a.text.is_empty();
                let ok = ui.add_enabled_ui(can, |ui| toolkit::primary(ui, T::Ok.get())).inner;
                if ok.clicked() || (enter && can) {
                    choice = Some(NavAction::PasswordSubmit);
                }
                if ui.button(T::Cancel.get()).clicked() {
                    choice = Some(NavAction::PasswordCancel);
                }
            });
        });
        if choice.is_none() && r.should_close() {
            choice = Some(NavAction::PasswordCancel);
        }
        if let Some(c) = choice {
            ctx.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(field));
            actions.push(crate::ui::UiAction::Nav(c));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_is_wiped_and_never_printed() {
        let mut s = Secret::new();
        s.0.push_str("hunter2");
        assert_eq!(format!("{s:?}"), "Secret(..)");
        let ptr = s.0.as_ptr();
        let len = s.0.len();
        s.wipe();
        // The bytes that held it are zero (the allocation is still ours).
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        assert!(bytes.iter().all(|&b| b == 0));
        assert!(s.is_empty());

        let mut p = PasswordPrompt::default();
        assert!(!p.is_open());
        p.ask("a.pdf".into(), "a.pdf".into(), false);
        assert!(p.is_open());
        p.ask.as_mut().unwrap().text.0.push_str("pw");
        let (path, secret) = p.take().unwrap();
        assert_eq!((path.to_str(), secret.as_str()), (Some("a.pdf"), "pw"));
        assert!(!p.is_open());
    }
}
