//! The page's right-click menu: what it offers over a text selection, an
//! annotation, a link or an empty spot of a page ([`items`], unit tested),
//! and the menu itself (an egui area at the pointer).

use egui::Vec2;
use pdfrust_annot::Id;
use pdfrust_core::kurbo::Point;

use crate::annot_text::T;
use crate::edit::{EditAction, Tool};
use crate::l10n::Text;

/// What was clicked.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// The text selection.
    Text,
    /// An annotation (it is selected).
    Annot { page: usize, id: Id, locked: bool, markup: bool },
    /// A link: its address, if it is one.
    Link { uri: Option<String> },
    /// An empty spot.
    Page,
}

/// The menu, open.
#[derive(Debug, Clone, PartialEq)]
pub struct Menu {
    /// Where it opens, egui points.
    pub pos: egui::Pos2,
    pub target: Target,
    /// The page point clicked.
    pub page: usize,
    pub at: Point,
    /// Something to paste, may annotate, the hand tool is on.
    pub can_paste: bool,
    pub can_annotate: bool,
    pub hand: bool,
    /// Text recognition (OCR) is offered here.
    pub can_ocr: bool,
    /// Runs left in which a press outside does not close it (the press
    /// that opened it).
    pub fresh: u8,
}

/// A command of the menu.
#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    CopyText,
    /// Mark the selection with a text tool (highlight ... redaction).
    Mark(Tool),
    /// A note after the selection.
    NoteOnSelection,
    Properties,
    Reply,
    State(&'static str),
    Copy,
    Cut,
    Duplicate,
    Front,
    Back,
    Lock(bool),
    Delete,
    OpenLink,
    CopyLink,
    Paste,
    NoteHere,
    SelectTool,
    HandTool,
    RotateView,
    Print,
    /// OCR of the clicked page.
    RecognizePage,
    /// The clicked page's text in reading order, to the clipboard.
    CopyReadingOrder,
}

/// An entry of the menu.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Cmd(Cmd),
    /// Review states, in a submenu.
    States,
    Separator,
}

/// What the menu offers.
pub fn items(m: &Menu) -> Vec<Item> {
    use Cmd::*;
    let c = |x: Cmd| Item::Cmd(x);
    let mut v = Vec::new();
    match &m.target {
        Target::Text => {
            v.push(c(CopyText));
            if m.can_annotate {
                v.push(Item::Separator);
                for t in [Tool::Highlight, Tool::Underline, Tool::StrikeOut, Tool::Squiggly] {
                    v.push(c(Mark(t)));
                }
                v.push(c(NoteOnSelection));
                v.push(Item::Separator);
                v.push(c(Mark(Tool::Redact)));
            }
        }
        Target::Annot { locked, markup, .. } => {
            v.push(c(Properties));
            if *markup && m.can_annotate {
                v.push(c(Reply));
                v.push(Item::States);
            }
            v.push(Item::Separator);
            v.push(c(Copy));
            if m.can_annotate {
                if !locked {
                    v.push(c(Cut));
                }
                v.push(c(Duplicate));
                v.push(Item::Separator);
                if !locked {
                    v.push(c(Front));
                    v.push(c(Back));
                }
                v.push(c(Lock(!locked)));
                if !locked {
                    v.push(Item::Separator);
                    v.push(c(Delete));
                }
            }
        }
        Target::Link { uri } => {
            v.push(c(OpenLink));
            if uri.is_some() {
                v.push(c(CopyLink));
            }
        }
        Target::Page => {
            if m.can_annotate {
                if m.can_paste {
                    v.push(c(Paste));
                }
                v.push(c(NoteHere));
                v.push(Item::Separator);
            }
            v.push(c(if m.hand { SelectTool } else { HandTool }));
            v.push(c(RotateView));
            v.push(Item::Separator);
            v.push(c(CopyReadingOrder));
            if m.can_ocr {
                v.push(c(RecognizePage));
            }
            v.push(Item::Separator);
            v.push(c(Print));
        }
    }
    v
}

fn label(c: &Cmd) -> (&'static str, &'static str) {
    use Cmd::*;
    match c {
        CopyText => (T::CmCopy.get(), "Ctrl+C"),
        Mark(Tool::Highlight) => (T::CmHighlight.get(), ""),
        Mark(Tool::Underline) => (T::CmUnderline.get(), ""),
        Mark(Tool::StrikeOut) => (T::CmStrikeOut.get(), ""),
        Mark(Tool::Squiggly) => (T::CmSquiggly.get(), ""),
        Mark(_) => (T::CmRedact.get(), ""),
        NoteOnSelection => (T::CmAddNote.get(), ""),
        Properties => (T::CmProperties.get(), ""),
        Reply => (T::CmReply.get(), ""),
        State(_) => (T::CmSetState.get(), ""),
        Copy => (T::CmCopy.get(), "Ctrl+C"),
        Cut => (T::CmCut.get(), "Ctrl+X"),
        Duplicate => (T::CmDuplicate.get(), "Ctrl+D"),
        Front => (T::CmFront.get(), ""),
        Back => (T::CmBack.get(), ""),
        Lock(true) => (T::CmLock.get(), ""),
        Lock(false) => (T::CmUnlock.get(), ""),
        Delete => (T::CmDelete.get(), "Delete"),
        OpenLink => (T::CmOpenLink.get(), ""),
        CopyLink => (T::CmCopyLink.get(), ""),
        Paste => (T::CmPaste.get(), "Ctrl+V"),
        NoteHere => (T::CmNoteHere.get(), ""),
        SelectTool => (T::CmSelectTool.get(), "V"),
        HandTool => (T::CmHandTool.get(), "H"),
        RotateView => (T::CmRotate.get(), "Ctrl+R"),
        Print => (T::CmPrint.get(), "Ctrl+P"),
        RecognizePage => (T::CmRecognizePage.get(), ""),
        CopyReadingOrder => (T::CmCopyReadingOrder.get(), ""),
    }
}

/// The label of a review state.
pub fn state_label(s: &str) -> &'static str {
    match s {
        "Accepted" => T::StateAccepted.get(),
        "Rejected" => T::StateRejected.get(),
        "Cancelled" => T::StateCancelled.get(),
        "Completed" => T::StateCompleted.get(),
        _ => T::StateNone.get(),
    }
}

pub const REVIEW_STATES: [&str; 5] = ["Accepted", "Rejected", "Cancelled", "Completed", "None"];

fn row(ui: &mut egui::Ui, label: &str, shortcut: &str) -> bool {
    crate::ui::menu_item(ui, label, shortcut, false)
}

/// Show the menu. Returns the rectangle it covers (egui points).
pub fn show(ctx: &egui::Context, m: &mut Menu, frame: egui::Frame, clip: egui::Rect, act: &mut dyn FnMut(EditAction)) -> egui::Rect {
    let mut chosen = None;
    let r = egui::Area::new(egui::Id::unique("pdfrust-page-context-menu"))
        .order(egui::Order::Foreground)
        .fixed_pos(m.pos)
        .constrain_to(clip)
        .show(ctx, |ui| {
            crate::ui::menu_style(ui.style_mut());
            let fade = crate::motion::fade_in(ui, egui::Id::unique("pdfrust-page-context-fade"));
            if fade < 1.0 {
                ui.multiply_opacity(fade);
            }
            frame.inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                ui.set_min_width(228.0);
                ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 2.0);
                    for it in items(m) {
                        match it {
                            Item::Separator => {
                                ui.separator();
                            }
                            Item::States => {
                                crate::ui::submenu(ui, T::CmSetState.get(), |ui| {
                                    ui.set_min_width(176.0);
                                    for s in REVIEW_STATES {
                                        if crate::ui::menu_item(ui, state_label(s), "", false) {
                                            chosen = Some(Cmd::State(s));
                                        }
                                    }
                                });
                            }
                            Item::Cmd(c) => {
                                let (l, s) = label(&c);
                                if row(ui, l, s) {
                                    chosen = Some(c);
                                }
                            }
                        }
                    }
                });
            });
        });
    let rect = r.response.rect;
    if let Some(c) = chosen {
        act(EditAction::Context(c));
    } else if m.fresh > 0 {
        m.fresh -= 1;
        ctx.request_repaint();
    } else {
        // A press elsewhere, or Escape, closes it.
        let (pressed, at, esc) = ctx.input(|i| (i.pointer.any_pressed(), i.pointer.interact_pos(), i.key_pressed(egui::Key::Escape)));
        // (Inside its submenu, or any other popup, is not elsewhere.)
        let inside = at.is_some_and(|p| rect.contains(p) || ctx.layer_id_at(p).is_some_and(|l| l.order != egui::Order::Background));
        if esc || (pressed && !inside) {
            act(EditAction::CloseContext);
        }
    }
    rect
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu(target: Target) -> Menu {
        Menu { pos: egui::Pos2::ZERO, target, page: 0, at: Point::ZERO, can_paste: false, can_annotate: true, hand: false, can_ocr: false, fresh: 0 }
    }

    #[test]
    fn the_menu_offers_what_the_target_allows() {
        let text = items(&menu(Target::Text));
        assert_eq!(text[0], Item::Cmd(Cmd::CopyText));
        assert!(text.contains(&Item::Cmd(Cmd::Mark(Tool::Squiggly))) && text.contains(&Item::Cmd(Cmd::Mark(Tool::Redact))));
        let mut m = menu(Target::Text);
        m.can_annotate = false;
        assert_eq!(items(&m), vec![Item::Cmd(Cmd::CopyText)], "a document that forbids comments: copy only");

        let a = items(&menu(Target::Annot { page: 0, id: (5, 0), locked: false, markup: true }));
        for c in [Cmd::Properties, Cmd::Reply, Cmd::Copy, Cmd::Duplicate, Cmd::Front, Cmd::Back, Cmd::Lock(true), Cmd::Delete] {
            assert!(a.contains(&Item::Cmd(c.clone())), "{c:?}");
        }
        assert!(a.contains(&Item::States));
        let l = items(&menu(Target::Annot { page: 0, id: (5, 0), locked: true, markup: false }));
        assert!(l.contains(&Item::Cmd(Cmd::Lock(false))));
        assert!(!l.contains(&Item::Cmd(Cmd::Delete)) && !l.contains(&Item::Cmd(Cmd::Front)) && !l.contains(&Item::States));

        assert_eq!(items(&menu(Target::Link { uri: None })), vec![Item::Cmd(Cmd::OpenLink)]);
        assert_eq!(items(&menu(Target::Link { uri: Some("https://x".into()) })).len(), 2);

        let p = items(&menu(Target::Page));
        assert!(!p.contains(&Item::Cmd(Cmd::Paste)), "nothing to paste");
        assert!(p.contains(&Item::Cmd(Cmd::HandTool)) && p.contains(&Item::Cmd(Cmd::Print)));
        assert!(p.contains(&Item::Cmd(Cmd::CopyReadingOrder)));
        assert!(!p.contains(&Item::Cmd(Cmd::RecognizePage)), "no OCR here");
        let mut m = menu(Target::Page);
        m.can_ocr = true;
        assert!(items(&m).contains(&Item::Cmd(Cmd::RecognizePage)));
        let mut m = menu(Target::Page);
        m.can_paste = true;
        m.hand = true;
        let p = items(&m);
        assert_eq!(p[0], Item::Cmd(Cmd::Paste));
        assert!(p.contains(&Item::Cmd(Cmd::SelectTool)));
        for s in REVIEW_STATES {
            assert!(!state_label(s).is_empty());
        }
    }
}
