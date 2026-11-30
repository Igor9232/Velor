//! The bookmark editor: a panel beside the outline (Outline tab → Edit, or
//! Page tools → Edit bookmarks) that keeps the view usable, so that
//! bookmarks can be added for, or pointed at, the place in view. The tree
//! is edited in memory (`pdfrust_edit::outline` helpers address items by
//! their path); "Save" writes it with `write_outline` over the open file
//! (shown again afterwards) or "Save as…" into a new one. Unsaved edits
//! keep the window and the document from closing (`PageTools::guard_close`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{Align, Button, CornerRadius, Id, Key, Layout, Modifiers, RichText, Sense, Stroke, Vec2};
use pdfrust_edit::{Bookmark, BookmarkTarget, Doc, Fit, Options, PageGeometry, Progress};

use crate::l10n::Text;
use crate::pagetools::text::T as PT;
use crate::pagetools::DocCtx;
use crate::icons::Icon;
use crate::theme::{ACCENT, ACCENT_SOFT, HOVER, POPUP_BG, TEXT, TEXT_DIM};
use crate::toolkit::{self, Done, Poll, Target, Task, Wake, WriteFlow};
use crate::ui::UiAction;
use text::T;

/// The height of a row of the tree (a bookmark, or the one being renamed).
const ROW_H: f32 = 26.0;
/// The height kept below the tree for the selected bookmark's properties,
/// the hint and Save / Save as (the same with or without a selection, so
/// that selecting a bookmark never makes the list jump, and enough that
/// Save is never cut off in a short window).
const FOOTER_H: f32 = 200.0;

pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        Menu = "Edit bookmarks", "Uredi knjižne oznake";
        Edit = "Edit", "Uredi";
        Title = "Bookmarks", "Knjižne oznake";
        Loading = "Reading the bookmarks…", "Čitam knjižne oznake…";
        Empty = "No bookmarks yet. Add one for the place in view.", "Još nema knjižnih oznaka. Dodajte jednu za mjesto u prikazu.";
        Add = "Add", "Dodaj";
        AddChild = "Add below", "Dodaj ispod";
        TipAdd = "A bookmark for the place in view, after the selected one", "Knjižna oznaka za mjesto u prikazu, iza odabrane";
        TipAddChild = "A bookmark for the place in view, inside the selected one", "Knjižna oznaka za mjesto u prikazu, unutar odabrane";
        Rename = "Rename", "Preimenuj";
        Delete = "Delete", "Izbriši";
        Up = "\u{2191}", "\u{2191}";
        Down = "\u{2193}", "\u{2193}";
        Indent = "\u{2192}", "\u{2192}";
        Outdent = "\u{2190}", "\u{2190}";
        TipUp = "Move up (Ctrl+Up)", "Pomakni gore (Ctrl+gore)";
        TipDown = "Move down (Ctrl+Down)", "Pomakni dolje (Ctrl+dolje)";
        TipIndent = "Into the bookmark above (Tab)", "U oznaku iznad (Tab)";
        TipOutdent = "Out of its parent (Shift+Tab)", "Izvan nadređene (Shift+Tab)";
        SetHere = "Set to the place in view", "Postavi na mjesto u prikazu";
        Bold = "Bold", "Podebljano";
        Italic = "Italic", "Kurziv";
        Color = "Colour", "Boja";
        Expanded = "Shown expanded", "Prikazano otvoreno";
        FromLabels = "Make from page labels", "Izradi iz oznaka stranica";
        TipFromLabels = "One bookmark per page, titled with its label (replaces the list)", "Jedna knjižna oznaka po stranici, s oznakom stranice (zamjenjuje popis)";
        Undo = "Undo", "Poništi";
        // {0}: a page label.
        NewTitle = "Page {0}", "Stranica {0}";
        PageWord = "Page", "Stranica";
        // {0}: a page label.
        Leads = "Page {0}", "Stranica {0}";
        Action = "Link or action (kept)", "Poveznica ili radnja (zadržano)";
        Nowhere = "No destination", "Bez odredišta";
        DiscardTitle = "Discard the bookmark changes?", "Odbaciti promjene knjižnih oznaka?";
        DiscardBody = "The changes are lost unless you save them.", "Promjene će se izgubiti ako ih ne spremite.";
        OtherDoc = "These bookmarks belong to {0}; show it to save them.", "Ove knjižne oznake pripadaju datoteci {0}; prikažite je da ih spremite.";
        DragHint = "Drag a bookmark onto another to put it before that one.", "Povucite oznaku na drugu da je stavite ispred nje.";
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

/// Every item of `tree` with its path and depth, in reading order.
pub fn flatten(tree: &[Bookmark]) -> Vec<(Vec<usize>, usize)> {
    fn walk(tree: &[Bookmark], prefix: &mut Vec<usize>, out: &mut Vec<(Vec<usize>, usize)>) {
        for (i, b) in tree.iter().enumerate() {
            prefix.push(i);
            out.push((prefix.clone(), prefix.len() - 1));
            walk(&b.kids, prefix, out);
            prefix.pop();
        }
    }
    let mut out = Vec::new();
    walk(tree, &mut Vec::new(), &mut out);
    out
}

/// Move the item at `path` one place up (`up`) or down among its siblings.
pub fn step(tree: &mut Vec<Bookmark>, path: &[usize], up: bool) -> Option<Vec<usize>> {
    let (&last, parent) = path.split_last()?;
    let n = if parent.is_empty() { tree.len() } else { pdfrust_edit::bookmark_at(tree, parent)?.kids.len() };
    let to = if up { last.checked_sub(1)? } else if last + 1 < n { last + 2 } else { return None };
    pdfrust_edit::move_bookmark(tree, path, parent, to)
}

/// Put the item at `from` before the item at `before` (as its sibling).
pub fn drop_before(tree: &mut Vec<Bookmark>, from: &[usize], before: &[usize]) -> Option<Vec<usize>> {
    if before.starts_with(from) {
        return None;
    }
    let (&i, parent) = before.split_last()?;
    pdfrust_edit::move_bookmark(tree, from, parent, i)
}

enum Sub {
    Discard,
}

pub struct BookmarkEditor {
    path: PathBuf,
    load: Option<Task<Result<(Doc, Vec<Bookmark>), String>>>,
    doc: Option<Doc>,
    tree: Vec<Bookmark>,
    original: Vec<Bookmark>,
    undo: Vec<Vec<Bookmark>>,
    selected: Option<Vec<usize>>,
    renaming: Option<(Vec<usize>, String)>,
    error: Option<String>,
    flow: WriteFlow,
    done: Option<Done>,
    sub: Option<Sub>,
    goto: Option<usize>,
    close: bool,
}

impl BookmarkEditor {
    pub fn new(doc: &DocCtx, password: Option<&str>, wake: &Wake) -> Self {
        let path = doc.path.clone();
        let p = path.clone();
        let pw = password.map(str::to_owned);
        let load = Task::spawn(wake, "pdfrust-outline-read", move |_| {
            let d = Doc::open_with(&p, pw.as_deref()).map_err(|e| crate::pagetools::text::edit_error(&e))?;
            let tree = pdfrust_edit::read_outline(&d);
            Ok((d, tree))
        });
        Self {
            path,
            load,
            doc: None,
            tree: Vec::new(),
            original: Vec::new(),
            undo: Vec::new(),
            selected: None,
            renaming: None,
            error: None,
            flow: WriteFlow::new(password).offer_web_view(),
            done: None,
            sub: None,
            goto: None,
            close: false,
        }
    }

    /// Unsaved edits.
    pub fn dirty(&self) -> bool {
        self.tree != self.original
    }

    /// While writing, reporting or asking it takes the keyboard.
    pub fn modal(&self) -> bool {
        !self.flow.idle() || self.done.is_some() || self.sub.is_some()
    }

    pub fn take_goto(&mut self) -> Option<usize> {
        self.goto.take()
    }

    fn change(&mut self) {
        self.undo.push(self.tree.clone());
        if self.undo.len() > 100 {
            self.undo.remove(0);
        }
    }

    /// A bookmark for the place in view.
    fn here(&self, doc: &DocCtx) -> Bookmark {
        let (page, x, y) = doc.view.unwrap_or((doc.page, 0.0, 0.0));
        let label = doc.scene.as_ref().map_or_else(|| (page + 1).to_string(), |s| s.page_label(page));
        let mut b = Bookmark::new(T::NewTitle.fill(&[&label]), page);
        if let Some(g) = self.doc.as_ref().and_then(|d| PageGeometry::of(d, page)) {
            let u = g.shown_to_user([x, y, x, y]);
            b.set_destination(page, Fit::Xyz { left: Some(u[0]), top: Some(u[3]), zoom: None });
        }
        b
    }

    /// The panel for this frame; `false` when it closed.
    pub fn show(&mut self, ctx: &egui::Context, doc: Option<&DocCtx>, wake: &Wake, actions: &mut Vec<UiAction>) -> bool {
        if let Some(t) = &mut self.load {
            match t.poll() {
                Poll::Pending => {}
                Poll::Done(Ok((d, tree))) => {
                    self.doc = Some(d);
                    self.original = tree.clone();
                    self.tree = tree;
                    self.load = None;
                }
                Poll::Done(Err(e)) => {
                    self.error = Some(e);
                    self.load = None;
                }
                Poll::Lost => self.load = None,
            }
        }
        if let Some(d) = self.flow.poll(wake) {
            if d.over.is_some() {
                // Saved: the document is shown again (its outline too).
                self.doc = None;
                actions.push(UiAction::Reload);
                return false;
            }
            self.done = Some(d);
        }
        let shown = doc.filter(|d| toolkit::same_file(&d.path, &self.path));
        if shown.is_none() && !self.dirty() && !self.flow.busy() {
            // Another document is shown: an editor without changes goes.
            return false;
        }
        // At first along the right edge of the page view, inside it (not
        // over the side panel), as tall as fits.
        let width = toolkit::dialog_width(ctx, 440.0);
        let height = doc.and_then(|d| d.viewport).map_or(500.0, |v| (v.height() - 24.0).max(240.0)).clamp(440.0, 680.0);
        let pos = doc.and_then(|d| d.viewport).map_or(egui::pos2(8.0, 100.0), |v| {
            // The window's margins (12 each side) and 16 points of air.
            let x = (v.right() - width - 24.0 - 16.0).max(v.left() + 8.0);
            let y = (v.top() + 8.0).min((ctx.content_rect().bottom() - height - 8.0).max(4.0));
            egui::pos2(x, y)
        });
        let mut open = true;
        egui::Window::new(T::Title.get())
            .id(Id::unique("pdfrust-bookmark-editor"))
            .default_pos(pos)
            .constrain(true)
            .default_size(Vec2::new(width, height))
            .min_width(340.0)
            .resizable(true)
            .collapsible(false)
            .open(&mut open)
            .frame(toolkit::dialog_frame(ctx).inner_margin(egui::Margin::same(12)))
            .show(ctx, |ui| self.body(ui, shown, wake));
        if !open {
            self.request_close();
        }
        self.dialogs(ctx, wake, actions);
        !self.close
    }

    fn request_close(&mut self) {
        if self.flow.busy() {
            return;
        }
        if self.dirty() {
            self.sub = Some(Sub::Discard);
        } else {
            self.close = true;
        }
    }

    fn body(&mut self, ui: &mut egui::Ui, doc: Option<&DocCtx>, wake: &Wake) {
        ui.spacing_mut().item_spacing.y = 4.0;
        if self.load.is_some() {
            toolkit::dim(ui, T::Loading.get());
            return;
        }
        if let Some(e) = &self.error {
            toolkit::error(ui, e);
        }
        let Some(doc) = doc else {
            toolkit::warn(ui, &T::OtherDoc.fill(&[&toolkit::file_name(&self.path)]));
            return;
        };
        let idle = self.flow.idle();
        // The toolbar.
        ui.add_enabled_ui(idle, |ui| {
            ui.horizontal_wrapped(|ui| {
                let sel = self.selected.clone().filter(|p| pdfrust_edit::bookmark_at(&self.tree, p).is_some());
                if ui.button(T::Add.get()).on_hover_text(T::TipAdd.get()).clicked() {
                    let b = self.here(doc);
                    self.change();
                    let (parent, at) = match &sel {
                        Some(p) => (p[..p.len() - 1].to_vec(), p[p.len() - 1] + 1),
                        None => (Vec::new(), self.tree.len()),
                    };
                    self.selected = pdfrust_edit::insert_bookmark(&mut self.tree, &parent, at, b);
                    self.renaming = self.selected.clone().map(|p| (p, String::new()));
                }
                if ui.add_enabled(sel.is_some(), Button::new(T::AddChild.get())).on_hover_text(T::TipAddChild.get()).clicked() {
                    if let Some(p) = &sel {
                        let b = self.here(doc);
                        self.change();
                        self.selected = pdfrust_edit::insert_bookmark(&mut self.tree, p, usize::MAX, b);
                        self.renaming = self.selected.clone().map(|p| (p, String::new()));
                    }
                }
                if ui.add_enabled(sel.is_some(), Button::new(T::Delete.get())).clicked() {
                    if let Some(p) = &sel {
                        self.change();
                        pdfrust_edit::remove_bookmark(&mut self.tree, p);
                        self.selected = None;
                    }
                }
                ui.separator();
                // Up, down, out, in: vector arrows, named by their tips for
                // screen readers.
                ui.add_enabled_ui(sel.is_some(), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for (icon, tip, op) in [(Icon::Up, T::TipUp, 0), (Icon::Down, T::TipDown, 1), (Icon::Left, T::TipOutdent, 2), (Icon::Right, T::TipIndent, 3)] {
                        if crate::motion::icon_btn(ui, icon, Vec2::splat(26.0), false, tip.get()).clicked() {
                            self.op(op);
                        }
                    }
                });
            });
            ui.horizontal(|ui| {
                if ui.button(T::FromLabels.get()).on_hover_text(T::TipFromLabels.get()).clicked() {
                    if let Some(d) = &self.doc {
                        let new = pdfrust_edit::bookmarks_from_labels(d, T::PageWord.get());
                        self.change();
                        self.tree = new;
                        self.selected = None;
                    }
                }
                if ui.add_enabled(!self.undo.is_empty(), Button::new(T::Undo.get())).clicked() {
                    if let Some(t) = self.undo.pop() {
                        self.tree = t;
                        self.selected = None;
                        self.renaming = None;
                    }
                }
            });
        });
        ui.separator();
        // The tree.
        let rows = flatten(&self.tree);
        if rows.is_empty() {
            toolkit::dim(ui, T::Empty.get());
        }
        let props_h = FOOTER_H;
        let mut dropped: Option<(Vec<usize>, Vec<usize>)> = None;
        let mut clicked: Option<Vec<usize>> = None;
        // The renamed bookmark's new title (`None`: renaming stopped).
        let mut renamed: Option<(Vec<usize>, Option<String>)> = None;
        egui::ScrollArea::vertical().max_height((ui.available_height() - props_h).max(80.0)).auto_shrink([false, false]).show_rows(ui, ROW_H, rows.len(), |ui, range| {
            // Rows exactly `ROW_H` apart, as `show_rows` counts them.
            ui.spacing_mut().item_spacing.y = 0.0;
            for (path, depth) in &rows[range] {
                let Some(b) = pdfrust_edit::bookmark_at(&self.tree, path) else { continue };
                let selected = self.selected.as_ref() == Some(path);
                if let Some((rp, text)) = &mut self.renaming {
                    if rp == path {
                        // The same height as any other row.
                        let (cell, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::hover());
                        let field = egui::Rect::from_min_max(egui::pos2(cell.left() + 2.0 + *depth as f32 * 14.0, cell.top()), egui::pos2(cell.right() - 4.0, cell.bottom()));
                        ui.scope_builder(egui::UiBuilder::new().max_rect(field).layout(Layout::left_to_right(Align::Center)), |ui| {
                            let r = ui.add(egui::TextEdit::singleline(text).margin(egui::Margin::symmetric(6, 3)).desired_width(ui.available_width()).hint_text(b.title.as_str()));
                            if !r.has_focus() && !r.lost_focus() {
                                r.request_focus();
                            }
                            let esc = ui.input(|i| i.key_pressed(Key::Escape));
                            if esc {
                                renamed = Some((path.clone(), None));
                            } else if r.lost_focus() {
                                renamed = Some((path.clone(), Some(text.trim().to_owned())));
                            }
                        });
                        continue;
                    }
                }
                let title = if b.title.is_empty() { "\u{2014}".to_owned() } else { b.title.clone() };
                // The bookmark's own colour, made readable on the dialog.
                let mut rt = RichText::new(title).color(b.color.map_or(*TEXT, |c| crate::link_actions::readable(c, *POPUP_BG, *TEXT)));
                if b.bold {
                    rt = rt.strong();
                }
                if b.italic {
                    rt = rt.italics();
                }
                let r = ui.dnd_drag_source(Id::unique(("pdfrust-bookmark", path.clone())), path.clone(), |ui| {
                    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::click());
                    let bg = rect.shrink2(Vec2::new(0.0, 1.0));
                    if selected {
                        ui.painter().rect_filled(bg, CornerRadius::same(crate::theme::RADIUS_SM), *ACCENT_SOFT);
                    } else if resp.hovered() {
                        ui.painter().rect_filled(bg, CornerRadius::same(crate::theme::RADIUS_SM), *HOVER);
                    }
                    let x = rect.left() + 8.0 + *depth as f32 * 14.0;
                    let label_rect = egui::Rect::from_min_max(egui::pos2(x, rect.top()), egui::pos2(rect.right() - 6.0, rect.bottom()));
                    ui.scope_builder(egui::UiBuilder::new().max_rect(label_rect).layout(Layout::left_to_right(Align::Center)), |ui| {
                        ui.add(egui::Label::new(rt.clone()).truncate().selectable(false).sense(Sense::hover()));
                    });
                    resp
                });
                let row = r.response;
                if let Some(from) = row.dnd_release_payload::<Vec<usize>>() {
                    dropped = Some(((*from).clone(), path.clone()));
                } else if row.dnd_hover_payload::<Vec<usize>>().is_some() {
                    ui.painter().hline(row.rect.x_range(), row.rect.top(), Stroke::new(2.0, *ACCENT));
                }
                let resp = r.inner;
                if resp.clicked() {
                    clicked = Some(path.clone());
                }
                if resp.double_clicked() {
                    self.renaming = Some((path.clone(), b.title.clone()));
                }
                let tip = match &b.target {
                    BookmarkTarget::Page { page, .. } => T::Leads.fill(&[&doc.scene.as_ref().map_or_else(|| (page + 1).to_string(), |s| s.page_label(*page))]),
                    BookmarkTarget::Action => T::Action.get().to_owned(),
                    BookmarkTarget::None => T::Nowhere.get().to_owned(),
                };
                resp.on_hover_text(tip);
            }
        });
        if let Some((p, title)) = renamed {
            self.renaming = None;
            if let Some(t) = title.filter(|t| !t.is_empty()) {
                if pdfrust_edit::bookmark_at(&self.tree, &p).is_some_and(|b| b.title != t) {
                    self.change();
                    if let Some(b) = pdfrust_edit::bookmark_at_mut(&mut self.tree, &p) {
                        b.title = t;
                    }
                }
            }
        }
        if let Some(p) = clicked {
            if let Some(page) = pdfrust_edit::bookmark_at(&self.tree, &p).and_then(|b| b.page()) {
                self.goto = Some(page);
            }
            self.selected = Some(p);
        }
        if let Some((from, before)) = dropped {
            if from != before {
                let mut t = self.tree.clone();
                if let Some(np) = drop_before(&mut t, &from, &before) {
                    self.change();
                    self.tree = t;
                    self.selected = Some(np);
                }
            }
        }
        if !rows.is_empty() {
            toolkit::dim(ui, T::DragHint.get());
        }
        // The selected bookmark's properties.
        if let Some(p) = self.selected.clone() {
            if pdfrust_edit::bookmark_at(&self.tree, &p).is_some() {
                ui.separator();
                ui.add_enabled_ui(idle, |ui| self.properties(ui, &p, doc));
            }
        }
        self.keys(ui);
        // Writing.
        self.flow.status_ui(ui);
        toolkit::button_row(ui, |ui| {
            if !self.flow.buttons(ui, wake) {
                if let Some(l) = self.flow.pending_label() {
                    if toolkit::primary(ui, l).clicked() {
                        self.flow.proceed(wake);
                    }
                } else if ui.add_enabled_ui(self.dirty(), |ui| toolkit::primary(ui, toolkit::text::T::Save.get())).inner.clicked() {
                    self.save(wake, doc, true);
                }
                if ui.button(toolkit::text::T::SaveAs.get()).clicked() {
                    self.save(wake, doc, false);
                }
            }
        });
    }

    fn properties(&mut self, ui: &mut egui::Ui, p: &[usize], doc: &DocCtx) {
        let Some(b) = pdfrust_edit::bookmark_at(&self.tree, p).cloned() else { return };
        ui.horizontal(|ui| {
            if ui.button(T::Rename.get()).on_hover_text("F2").clicked() {
                self.renaming = Some((p.to_vec(), b.title.clone()));
            }
            if ui.button(T::SetHere.get()).clicked() {
                let here = self.here(doc);
                self.change();
                if let Some(x) = pdfrust_edit::bookmark_at_mut(&mut self.tree, p) {
                    x.target = here.target;
                }
            }
        });
        let mut n = b.clone();
        ui.horizontal(|ui| {
            ui.checkbox(&mut n.bold, T::Bold.get());
            ui.checkbox(&mut n.italic, T::Italic.get());
            let mut has = n.color.is_some();
            ui.checkbox(&mut has, T::Color.get());
            let mut c = n.color.unwrap_or([0.8, 0.1, 0.1]);
            if has {
                ui.color_edit_button_rgb(&mut c);
            }
            n.color = has.then_some(c);
        });
        if !b.kids.is_empty() {
            ui.checkbox(&mut n.open, T::Expanded.get());
        }
        let leads = match &b.target {
            BookmarkTarget::Page { page, .. } => T::Leads.fill(&[&doc.scene.as_ref().map_or_else(|| (page + 1).to_string(), |s| s.page_label(*page))]),
            BookmarkTarget::Action => T::Action.get().to_owned(),
            BookmarkTarget::None => T::Nowhere.get().to_owned(),
        };
        ui.add(egui::Label::new(RichText::new(leads).color(*TEXT_DIM)).selectable(false));
        if n != b {
            self.change();
            if let Some(x) = pdfrust_edit::bookmark_at_mut(&mut self.tree, p) {
                *x = n;
            }
        }
    }

    /// Up, down, out, in.
    fn op(&mut self, op: u8) {
        let Some(p) = self.selected.clone() else { return };
        let mut t = self.tree.clone();
        let np = match op {
            0 => step(&mut t, &p, true),
            1 => step(&mut t, &p, false),
            2 => pdfrust_edit::outdent_bookmark(&mut t, &p),
            _ => pdfrust_edit::indent_bookmark(&mut t, &p),
        };
        if let Some(np) = np {
            self.change();
            self.tree = t;
            self.selected = Some(np);
        }
    }

    fn keys(&mut self, ui: &mut egui::Ui) {
        if self.renaming.is_some() || !ui.ui_contains_pointer() || ui.ctx().egui_wants_keyboard_input() {
            return;
        }
        let (tab, shift_tab, f2, up, down, del) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Tab),
                i.consume_key(Modifiers::SHIFT, Key::Tab),
                i.consume_key(Modifiers::NONE, Key::F2),
                i.consume_key(Modifiers::COMMAND, Key::ArrowUp),
                i.consume_key(Modifiers::COMMAND, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::Delete),
            )
        });
        if tab {
            self.op(3);
        }
        if shift_tab {
            self.op(2);
        }
        if up {
            self.op(0);
        }
        if down {
            self.op(1);
        }
        if f2 {
            if let Some(p) = self.selected.clone() {
                let t = pdfrust_edit::bookmark_at(&self.tree, &p).map(|b| b.title.clone()).unwrap_or_default();
                self.renaming = Some((p, t));
            }
        }
        if del {
            if let Some(p) = self.selected.take() {
                self.change();
                pdfrust_edit::remove_bookmark(&mut self.tree, &p);
            }
        }
    }

    fn save(&mut self, wake: &Wake, doc: &DocCtx, over: bool) {
        // (The editor stays open beside the view: annotations may have been
        // changed meanwhile; they are saved first.)
        if doc.dirty {
            self.flow.error = Some(toolkit::text::T::SaveFirst.get().to_owned());
            return;
        }
        self.flow.error = None;
        let tree = self.tree.clone();
        let path = self.path.clone();
        let job: toolkit::JobOut = Arc::new(move |out: &Path, opts: &Options, output: &pdfrust_edit::Output, p: &Progress| {
            let doc = Doc::open_with(&path, opts.password.as_deref())?;
            pdfrust_edit::write_outline_out(doc, &tree, out, opts, output, p).map(|o| Done::of(&o))
        });
        let target = if over {
            Target::Over(self.path.clone())
        } else {
            Target::AskFile { dir: self.path.parent().map(Path::to_path_buf), name: PT::NameEdited.fill(&[&toolkit::stem(&self.path)]) }
        };
        self.flow.start_out(wake, vec![self.path.clone()], target, job);
    }

    fn dialogs(&mut self, ctx: &egui::Context, _wake: &Wake, actions: &mut Vec<UiAction>) {
        if let Some(d) = self.done.clone() {
            let r = egui::Modal::new(Id::unique("pdfrust-bookmarks-done")).frame(toolkit::dialog_frame(ctx)).show(ctx, |ui| {
                ui.set_width(380.0);
                toolkit::heading(ui, T::Title.get(), "");
                toolkit::done_ui(ui, &d, actions)
            });
            if r.inner || r.should_close() {
                self.done = None;
                self.flow.reset();
            }
        }
        if let Some(Sub::Discard) = self.sub {
            let mut answer = None;
            egui::Modal::new(Id::unique("pdfrust-bookmarks-discard")).frame(toolkit::dialog_frame(ctx)).show(ctx, |ui| {
                ui.set_width(380.0);
                toolkit::heading(ui, T::DiscardTitle.get(), T::DiscardBody.get());
                toolkit::button_row(ui, |ui| {
                    if toolkit::primary(ui, toolkit::text::T::KeepEditing.get()).clicked() {
                        answer = Some(false);
                    }
                    if ui.button(toolkit::text::T::Discard.get()).clicked() {
                        answer = Some(true);
                    }
                });
            });
            match answer {
                Some(true) => {
                    self.sub = None;
                    self.close = true;
                }
                Some(false) => self.sub = None,
                None => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Vec<Bookmark> {
        let mut a = Bookmark::new("A", 0);
        a.kids = vec![Bookmark::new("A1", 1), Bookmark::new("A2", 2)];
        vec![a, Bookmark::new("B", 3), Bookmark::new("C", 4)]
    }

    fn titles(t: &[Bookmark]) -> Vec<String> {
        flatten(t).iter().map(|(p, d)| format!("{}{}", "-".repeat(*d), pdfrust_edit::bookmark_at(t, p).unwrap().title)).collect()
    }

    #[test]
    fn the_tree_is_listed_and_moved() {
        let mut t = tree();
        assert_eq!(titles(&t), ["A", "-A1", "-A2", "B", "C"]);
        assert_eq!(step(&mut t, &[2], true), Some(vec![1]));
        assert_eq!(titles(&t), ["A", "-A1", "-A2", "C", "B"]);
        assert_eq!(step(&mut t, &[0, 0], false), Some(vec![0, 1]));
        assert_eq!(titles(&t), ["A", "-A2", "-A1", "C", "B"]);
        assert_eq!(step(&mut t, &[0, 1], false), None, "the last of its parent");
        assert_eq!(step(&mut t, &[0], true), None);
        // Dropped before another item, also into another level.
        assert_eq!(drop_before(&mut t, &[2], &[0, 0]), Some(vec![0, 0]));
        assert_eq!(titles(&t), ["A", "-B", "-A2", "-A1", "C"]);
        assert_eq!(drop_before(&mut t, &[0], &[0, 1]), None, "not into itself");
        assert!(pdfrust_edit::indent_bookmark(&mut t, &[1]).is_some());
        assert_eq!(titles(&t), ["A", "-B", "-A2", "-A1", "-C"]);
    }

    #[test]
    fn an_edited_outline_is_written() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let out = toolkit::temp_file("outline-test", "pdf");
        let mut t = tree();
        t[1].bold = true;
        t[1].color = Some([1.0, 0.0, 0.0]);
        pdfrust_edit::write_outline(Doc::open(&src).unwrap(), &t, &out, &Options::default(), &Progress::new()).unwrap();
        let back = pdfrust_edit::read_outline(&Doc::open(&out).unwrap());
        assert_eq!(titles(&back), ["A", "-A1", "-A2", "B", "C"]);
        assert!(back[1].bold && back[1].color.is_some());
        let _ = std::fs::remove_file(&out);
    }
}
