//! Viewer workflow commands: presentation, the view tools, tabs in a new
//! window, reopening closed tabs, the search scopes (menu entries here; the
//! app side is `app/workflow.rs`).

use crate::l10n::{texts, Text};
use crate::present::T as P;
use crate::ui::UiAction;

texts! { pub enum T {
    SaveFirstTitle = "Save the document first", "Najprije spremite dokument";
    SaveFirstBody = "A document with unsaved changes cannot be moved to another window. Save the changes (or undo them) first.", "Dokument s nespremljenim promjenama ne može se premjestiti u drugi prozor. Najprije spremite promjene (ili ih poništite).";
    NewWindowFailed = "The document could not be opened in a new window; it stays here.", "Dokument nije moguće otvoriti u novom prozoru; ostaje ovdje.";
    SnapshotTitle = "Snapshot", "Snimka područja";
    Close = "Close", "Zatvori";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

/// The command line that opens `t` in a window of its own, shown as it is
/// here (`--new-window` never hands it back to this window).
pub fn new_window_args(t: &crate::session::TabState) -> Vec<String> {
    use crate::session::FitKind;
    let mut a = vec!["--new-window".to_owned(), t.path.to_string_lossy().into_owned(), "--page".to_owned(), (t.page + 1).to_string()];
    match t.fit {
        FitKind::Width => a.extend(["--fit".to_owned(), "width".to_owned()]),
        FitKind::Page => a.extend(["--fit".to_owned(), "page".to_owned()]),
        FitKind::Height | FitKind::Zoom => a.extend(["--zoom".to_owned(), format!("{:.1}", t.zoom * 100.0)]),
    }
    if t.rotation % 360 != 0 {
        a.extend(["--rotate".to_owned(), (t.rotation % 360).to_string()]);
    }
    a.extend(["--layout".to_owned(), t.layout.name().to_owned()]);
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_window_gets_the_tab_as_it_is() {
        let t = crate::session::TabState {
            path: std::path::PathBuf::from(r"C:\a b\x.pdf"),
            page: 4,
            fit: crate::session::FitKind::Zoom,
            zoom: 1.5,
            centre: (0.0, 0.0),
            rotation: 90,
            layout: crate::ui::PageMode::Two,
            side_tab: crate::nav::SideTab::Pages,
        };
        let a = new_window_args(&t);
        assert_eq!(a.join(" "), r"--new-window C:\a b\x.pdf --page 5 --zoom 150.0 --rotate 90 --layout two");
        // What the new window reads back.
        let parsed = crate::args::Args::parse(a).unwrap();
        assert!(parsed.new_window && parsed.page == Some(5) && parsed.zoom == Some(crate::args::InitialZoom::Percent(150.0)));
        assert_eq!((parsed.rotate, parsed.page_mode), (pdfrust_core::Rotation::from_degrees(90), Some(crate::ui::PageMode::Two)));
        let w = new_window_args(&crate::session::TabState { fit: crate::session::FitKind::Page, rotation: 0, ..t });
        assert!(w.windows(2).any(|p| p == ["--fit", "page"]) && !w.contains(&"--rotate".to_owned()));
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Presentation mode on or off (Ctrl+L).
    Present,
    /// Marquee zoom (Z): the next drag zooms to its rectangle.
    Marquee,
    /// The loupe on or off (M).
    Loupe,
    /// Snapshot (S): the next drag copies its rectangle as an image.
    Snapshot,
    /// Move the shown tab to a window of its own.
    NewWindow,
    /// Reopen the tab closed last (Ctrl+Shift+T).
    ReopenClosed,
    /// Search another scope than this document.
    ScopeSearch { scope: crate::search_scope::Scope, text: String, opts: pdfrust_scene::SearchOptions },
    /// Pick a folder and search the PDF files in it.
    SearchFolder { text: String, opts: pdfrust_scene::SearchOptions, recursive: bool },
}

fn item(ui: &mut egui::Ui, label: &str, shortcut: &str) -> bool {
    crate::ui::menu_item(ui, label, shortcut, false)
}

/// Entries of the View menu (`ui.rs`).
pub fn view_menu_items(ui: &mut egui::Ui, has_doc: bool, tabs: usize, actions: &mut Vec<UiAction>) {
    ui.add_enabled_ui(has_doc, |ui| {
        if item(ui, P::MenuPresent.get(), crate::present::SHORTCUT_PRESENT) {
            actions.push(UiAction::Workflow(Action::Present));
        }
        if item(ui, P::MenuMarquee.get(), crate::present::SHORTCUT_MARQUEE) {
            actions.push(UiAction::Workflow(Action::Marquee));
        }
        if item(ui, P::MenuLoupe.get(), crate::present::SHORTCUT_LOUPE) {
            actions.push(UiAction::Workflow(Action::Loupe));
        }
        if item(ui, P::MenuSnapshot.get(), crate::present::SHORTCUT_SNAPSHOT) {
            actions.push(UiAction::Workflow(Action::Snapshot));
        }
        ui.separator();
        if item(ui, P::MenuNewWindow.get(), "") {
            actions.push(UiAction::Workflow(Action::NewWindow));
        }
    });
    let _ = tabs;
    if item(ui, crate::session::T::ReopenClosed.get(), crate::session::SHORTCUT_REOPEN) {
        actions.push(UiAction::Workflow(Action::ReopenClosed));
    }
}

/// The zoom menu's entry (`ui.rs`).
pub fn zoom_menu_item(ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
    if item(ui, P::MenuMarquee.get(), crate::present::SHORTCUT_MARQUEE) {
        actions.push(UiAction::Workflow(Action::Marquee));
    }
}
