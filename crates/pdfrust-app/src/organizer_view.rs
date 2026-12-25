//! The page organizer: a full-window grid of page thumbnails (View →
//! Organize pages, Page tools → Organize pages). The pages are arranged in
//! memory (`organizer.rs`); nothing is written until "Save" (over the open
//! file, then shown again with its page and zoom) or "Save as…". Only the
//! thumbnails of the rows in view are asked for, so documents of thousands
//! of pages stay responsive; pages of other files (inserted or pasted) get a
//! thumbnail renderer of their own once their file is opened, and a
//! placeholder with the file name and page number until then.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{
    Align, Align2, Button, Color32, CornerRadius, FontId, Frame, Id, Key, Layout, Modifiers, Pos2, Rect, RichText, Sense,
    Stroke, StrokeKind, Vec2,
};
use pdfrust_core::PageSource as _;
use pdfrust_edit::{EditError, Options, Progress};
use pdfrust_scene::Document;

use crate::icons::Icon;
use crate::l10n::{Plural, Text};
use crate::organizer::{edge_scroll, ClipPage, Grid, Item, Made, Model, Refused};
use crate::pagetools::text::T as PT;
use crate::pagetools::DocCtx;
use crate::theme::{ACCENT, ACCENT_SOFT, CANVAS_BG, CHROME_BG, CHROME_EDGE, HOVER, PAGE_EDGE, PLACEHOLDER, TEXT, TEXT_DIM};
use crate::thumbs::Thumbs;
use crate::toolkit::{self, Done, Poll, Target, Task, Wake, WriteFlow};
use crate::ui::UiAction;
use text::{N, T};

pub mod text {
    use crate::l10n::{plurals, texts};

    texts! { pub enum T {
        Menu = "Organize pages", "Organiziraj stranice";
        MenuDots = "Organize pages…", "Organiziraj stranice…";
        // {0}: the file name.
        Title = "Organize pages \u{2014} {0}", "Organizacija stranica \u{2014} {0}";
        RotateLeft = "Rotate left", "Zakreni ulijevo";
        RotateRight = "Rotate right", "Zakreni udesno";
        Delete = "Delete", "Izbriši";
        Duplicate = "Duplicate", "Udvostruči";
        Reverse = "Reverse order", "Obrnuti redoslijed";
        ToStart = "Move to start", "Na početak";
        ToEnd = "Move to end", "Na kraj";
        Insert = "Insert", "Umetni";
        InsertBlank = "Blank page", "Praznu stranicu";
        InsertFile = "Pages from a file…", "Stranice iz datoteke…";
        InsertImages = "Pages from images…", "Stranice iz slika…";
        Replace = "Replace pages…", "Zamijeni stranice…";
        Extract = "Extract…", "Izdvoji…";
        SplitHere = "Split here…", "Podijeli ovdje…";
        Undo = "Undo", "Poništi";
        Redo = "Redo", "Ponovi";
        Copy = "Copy", "Kopiraj";
        Cut = "Cut", "Izreži";
        Paste = "Paste", "Zalijepi";
        Size = "Size", "Veličina";
        Open = "Open in the view", "Otvori u prikazu";
        TipRotateLeft = "Rotate the selected pages 90° counter-clockwise", "Zakreni odabrane stranice za 90° ulijevo";
        TipRotateRight = "Rotate the selected pages 90° clockwise", "Zakreni odabrane stranice za 90° udesno";
        TipDelete = "Delete the selected pages (Delete)", "Izbriši odabrane stranice (Delete)";
        TipExtract = "Save the selected pages as a new file", "Spremi odabrane stranice kao novu datoteku";
        TipSplit = "Save the pages before and from the focused one as two files", "Spremi stranice prije i od označene kao dvije datoteke";
        TipSave = "Write the pages into the open file (Ctrl+S)", "Zapiši stranice u otvorenu datoteku (Ctrl+S)";
        AllPages = "A document needs at least one page.", "Dokument mora imati barem jednu stranicu.";
        NothingSelected = "Select pages first.", "Najprije odaberite stranice.";
        DiscardTitle = "Discard the changes?", "Odbaciti promjene?";
        DiscardBody = "The pages were changed. The changes are lost unless you save them.", "Stranice su promijenjene. Promjene će se izgubiti ako ih ne spremite.";
        // {0}: a file name, {1}: its page count.
        InsertTitle = "Insert pages from {0}", "Umetanje stranica iz datoteke {0}";
        ReplaceTitle = "Replace the selected pages with pages from {0}", "Zamjena odabranih stranica stranicama iz datoteke {0}";
        InsertHere = "They go after the focused page.", "Umeću se iza označene stranice.";
        ImagesWorking = "Making pages from the images…", "Izrađujem stranice od slika…";
        Placeholder = "{0}\npage {1}", "{0}\nstranica {1}";
        Loading = "Loading…", "Učitavam…";
        // {0}: the stem of the file; {1}, {2}: page numbers.
        PartName = "{0} (pages {1}-{2}).pdf", "{0} (stranice {1}-{2}).pdf";
        SplitFirst = "Focus the page that starts the second part (not the first page).", "Označite stranicu kojom počinje drugi dio (ne prvu stranicu).";
    } }

    plurals! { pub enum N {
        // {0}: pages, {1}: selected.
        Status = ["{0} page, {1} selected", "{0} pages, {1} selected"],
            ["{0} stranica, odabrano {1}", "{0} stranice, odabrano {1}", "{0} stranica, odabrano {1}"];
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
        crate::l10n::tests::check_plurals::<N>();
    }
}

/// The internal clipboard of pages (shared by the organizers of every tab).
#[derive(Default)]
pub struct Clipboard {
    pub pages: Vec<ClipPage>,
    /// Text put on the system clipboard with them: Ctrl+V pastes the pages
    /// while it is still there.
    pub marker: String,
}

/// What the window does after a frame.
pub enum Exit {
    Stay,
    Close,
    /// Close and show this page (of the document as it is).
    Goto(usize),
    /// The open file was written: show it again.
    Reload,
}

/// The thumbnails of one source document.
enum SrcView {
    Loading(Task<Option<Arc<Document>>>),
    Ready(Arc<Document>, Box<Thumbs>),
    Failed,
}

enum Gesture {
    None,
    /// The button went down on item `i` (`was`: it was selected then).
    Press { i: usize, was: bool },
    /// Dragging the selection; drops before `drop`.
    Drag { drop: usize },
    /// The rubber band from `start` (content space).
    Band { start: Pos2, base: Vec<bool> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Save,
    SaveAs,
    Extract,
    Split,
}

enum Sub {
    Discard { then: Option<usize> },
    /// Insert (or replace with) pages of a file.
    Pages { path: PathBuf, count: usize, pages: String, error: Option<String>, replace: bool },
}

enum Picked {
    File(Option<(PathBuf, Result<usize, String>)>, bool),
    /// The temporary PDF of the images (thumbnails), its pages, the images.
    Images(Option<Result<(PathBuf, usize, Vec<PathBuf>), String>>),
}

/// Thumbnail width last used (kept while the program runs).
static SIZE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(140);

pub struct Organizer {
    pub model: Model,
    views: Vec<SrcView>,
    size: f32,
    gesture: Gesture,
    flow: WriteFlow,
    purpose: Purpose,
    sub: Option<Sub>,
    pick: Option<Task<Picked>>,
    message: Option<String>,
    done: Option<Done>,
    /// Scroll the focused item into view.
    follow: bool,
    grid: Option<Grid>,
    blanks: Vec<((i64, i64), PathBuf)>,
}

impl Organizer {
    pub fn new(doc: &DocCtx, password: Option<&str>) -> Self {
        let mut o = Self {
            model: Model::new(&doc.path, doc.count),
            views: Vec::new(),
            size: SIZE.load(std::sync::atomic::Ordering::Relaxed) as f32,
            gesture: Gesture::None,
            flow: WriteFlow::new(password).offer_web_view(),
            purpose: Purpose::Save,
            sub: None,
            pick: None,
            message: None,
            done: None,
            follow: true,
            grid: None,
            blanks: Vec::new(),
        };
        o.model.focus = doc.page.min(doc.count.saturating_sub(1));
        if let Some(s) = o.model.sel.get_mut(o.model.focus) {
            *s = true;
        }
        o.views.push(match &doc.scene {
            Some(d) => {
                let mut t = Thumbs::new();
                t.set_document(Some(d.clone()), 0);
                SrcView::Ready(d.clone(), Box::new(t))
            }
            None => SrcView::Failed,
        });
        o
    }

    /// Changes not saved.
    /// Let go of the source documents (their thumbnails are read again
    /// when shown): the open file is being written over.
    pub fn release_documents(&mut self) {
        self.views.clear();
    }

    pub fn unsaved(&self) -> bool {
        self.model.changed()
    }

    fn src_view(&mut self, wake: &Wake, src: usize) {
        while self.views.len() <= src {
            let i = self.views.len();
            let path = self.model.sources[i].path.clone();
            let pw = self.flow.password.get();
            let t = Task::spawn(wake, "pdfrust-organizer-open", move |_| {
                let r = match &pw {
                    Some(pw) => Document::open_with_password(&path, pw),
                    None => Document::open(&path),
                };
                r.ok()
            });
            self.views.push(t.map_or(SrcView::Failed, SrcView::Loading));
        }
    }

    fn poll_views(&mut self, ctx: &egui::Context) {
        for v in &mut self.views {
            if let SrcView::Loading(t) = v {
                match t.poll() {
                    Poll::Pending => {}
                    Poll::Done(Some(d)) => {
                        let mut th = Thumbs::new();
                        th.set_document(Some(d.clone()), 0);
                        *v = SrcView::Ready(d, Box::new(th));
                    }
                    _ => *v = SrcView::Failed,
                }
            }
            if let SrcView::Ready(_, t) = v {
                t.poll(ctx);
            }
        }
    }

    /// The page's size as shown (points) and its label.
    fn page_info(&self, it: &Item) -> (Vec2, String) {
        match self.views.get(it.src) {
            Some(SrcView::Ready(d, _)) if it.page < d.page_count() => {
                let s = d.page_size(it.page);
                let label = if it.src == 0 { d.page_label(it.page) } else { String::new() };
                (Vec2::new(s.width as f32, s.height as f32), label)
            }
            _ => (Vec2::new(595.0, 842.0), String::new()),
        }
    }

    fn info(&mut self, r: Result<(), Refused>) {
        self.message = match r {
            Ok(()) => None,
            Err(Refused::AllPages) => Some(T::AllPages.get().to_owned()),
            Err(Refused::Nothing) => Some(T::NothingSelected.get().to_owned()),
        };
        self.follow = true;
    }

    // ------------------------------------------------------------ the frame

    pub fn show(&mut self, ctx: &egui::Context, doc: &DocCtx, wake: &Wake, clip: &mut Clipboard, actions: &mut Vec<UiAction>) -> Exit {
        // (Not while writing: a write over the open file may have let go
        // of the sources, `release_documents`.)
        if !self.flow.busy() {
            for s in 0..self.model.sources.len() {
                self.src_view(wake, s);
            }
        }
        self.poll_views(ctx);
        self.poll_pick(wake);
        if let Some(d) = self.flow.poll(wake) {
            if d.over.as_deref().is_some_and(|p| toolkit::same_file(p, &doc.path)) {
                return Exit::Reload;
            }
            self.done = Some(d);
        }
        let screen = ctx.content_rect();
        let area = egui::Modal::default_area(Id::unique("pdfrust-organizer")).anchor(Align2::LEFT_TOP, Vec2::ZERO);
        let mut exit = Exit::Stay;
        egui::Modal::new(Id::unique("pdfrust-organizer"))
            .area(area)
            .frame(Frame::new().fill(*CANVAS_BG))
            .backdrop_color(Color32::TRANSPARENT)
            .show(ctx, |ui| {
                ui.set_min_size(screen.size());
                ui.set_max_size(screen.size());
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                let top = self.toolbar(ui, screen, doc, wake, clip, &mut exit);
                let status_h = 28.0;
                let grid_rect = Rect::from_min_max(Pos2::new(screen.left(), top), Pos2::new(screen.right(), screen.bottom() - status_h));
                ui.scope_builder(egui::UiBuilder::new().max_rect(grid_rect), |ui| self.grid_ui(ui, wake, &mut exit));
                let status = Rect::from_min_max(Pos2::new(screen.left(), screen.bottom() - status_h), screen.max);
                ui.painter().rect_filled(status, CornerRadius::ZERO, *CHROME_BG);
                ui.painter().line_segment([status.left_top(), status.right_top()], Stroke::new(1.0, *CHROME_EDGE));
                let n = N::Status.count(self.model.len() as u64, &[&self.model.selection_count()]);
                let text = match &self.message {
                    Some(m) => format!("{n}  \u{b7}  {m}"),
                    None => n,
                };
                ui.painter().text(status.left_center() + Vec2::new(14.0, 0.0), Align2::LEFT_CENTER, text, FontId::proportional(crate::theme::LABEL), *TEXT_DIM);
            });
        if self.sub.is_none() && self.done.is_none() && self.flow.idle() && self.flow.error.is_none() {
            self.keys(ctx, wake, clip, &mut exit);
        }
        // Leaving with changes asks first.
        if let Exit::Close | Exit::Goto(_) = exit {
            if self.model.changed() {
                let then = if let Exit::Goto(p) = exit { Some(p) } else { None };
                self.sub = Some(Sub::Discard { then });
                exit = Exit::Stay;
            }
        }
        if !matches!(exit, Exit::Stay) {
            return exit;
        }
        self.sub_dialog(ctx, wake, &mut exit);
        self.flow_dialog(ctx, wake, actions);
        exit
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, screen: Rect, doc: &DocCtx, wake: &Wake, clip: &mut Clipboard, exit: &mut Exit) -> f32 {
        // The bar's background goes under what it holds (its height is that
        // of the rows of buttons, which wrap in a narrow window).
        let bg = ui.painter().add(egui::Shape::Noop);
        let edge = ui.painter().add(egui::Shape::Noop);
        let inner = Rect::from_min_size(screen.min + Vec2::new(14.0, 8.0), Vec2::new(screen.width() - 28.0, 200.0));
        let r = ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
            // The actions from the right first, then the title in what is
            // left (cut short with an ellipsis), so that a long file name
            // never pushes Save, Save as, Cancel or the slider out.
            ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), |ui| {
                {
                    let busy = self.flow.busy();
                    if ui
                        .add_enabled_ui(!busy && self.model.changed(), |ui| toolkit::primary(ui, toolkit::text::T::Save.get()))
                        .inner
                        .on_hover_text(T::TipSave.get())
                        .clicked()
                    {
                        self.write(wake, Purpose::Save);
                    }
                    if ui.add_enabled(!busy, Button::new(toolkit::text::T::SaveAs.get())).clicked() {
                        self.write(wake, Purpose::SaveAs);
                    }
                    if ui.add_enabled(!busy, Button::new(PT::Cancel.get())).clicked() {
                        *exit = Exit::Close;
                    }
                    ui.add_space(12.0);
                    let mut size = self.size;
                    ui.add(egui::Slider::new(&mut size, 80.0..=260.0).show_value(false));
                    ui.add(egui::Label::new(RichText::new(T::Size.get()).color(*TEXT_DIM)).selectable(false));
                    if size != self.size {
                        self.size = size;
                        SIZE.store(size as u32, std::sync::atomic::Ordering::Relaxed);
                        self.follow = true;
                    }
                }
                ui.add_space(12.0);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(T::Title.fill(&[&toolkit::file_name(&doc.path)])).size(crate::theme::SUBTITLE).color(*TEXT)).selectable(false).truncate());
                });
            });
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                let m = &self.model;
                let some = !m.is_empty();
                let (undo, redo) = (m.can_undo(), m.can_redo());
                let (left, right) = ui
                    .add_enabled_ui(some, |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        let l = crate::motion::icon_btn(ui, Icon::RotateCcw, Vec2::new(30.0, 26.0), false, T::TipRotateLeft.get()).clicked();
                        let r = crate::motion::icon_btn(ui, Icon::Rotate, Vec2::new(30.0, 26.0), false, T::TipRotateRight.get()).clicked();
                        (l, r)
                    })
                    .inner;
                if left {
                    let r = self.model.rotate(270);
                    self.info(r);
                }
                if right {
                    let r = self.model.rotate(90);
                    self.info(r);
                }
                if ui.add_enabled(some, Button::new(T::Delete.get())).on_hover_text(T::TipDelete.get()).clicked() {
                    let r = self.model.delete();
                    self.info(r);
                }
                if ui.add_enabled(some, Button::new(T::Duplicate.get())).clicked() {
                    let r = self.model.duplicate();
                    self.info(r);
                }
                if ui.add_enabled(some, Button::new(T::Reverse.get())).clicked() {
                    self.model.reverse();
                    self.info(Ok(()));
                }
                if ui.add_enabled(some, Button::new(T::ToStart.get())).clicked() {
                    self.model.move_to_start();
                    self.info(Ok(()));
                }
                if ui.add_enabled(some, Button::new(T::ToEnd.get())).clicked() {
                    self.model.move_to_end();
                    self.info(Ok(()));
                }
                ui.separator();
                ui.menu_button(T::Insert.get(), |ui| {
                    if crate::ui::menu_item(ui, T::InsertBlank.get(), "", false) {
                        self.insert_blank();
                    }
                    if crate::ui::menu_item(ui, T::InsertFile.get(), "", false) {
                        self.pick_file(wake, false);
                    }
                    if crate::ui::menu_item(ui, T::InsertImages.get(), "", false) {
                        self.pick_images(wake);
                    }
                });
                if ui.add_enabled(some, Button::new(T::Replace.get())).clicked() {
                    self.pick_file(wake, true);
                }
                ui.separator();
                if ui.add_enabled(some && !self.flow.busy(), Button::new(T::Extract.get())).on_hover_text(T::TipExtract.get()).clicked() {
                    self.write(wake, Purpose::Extract);
                }
                if ui.add_enabled(some && !self.flow.busy(), Button::new(T::SplitHere.get())).on_hover_text(T::TipSplit.get()).clicked() {
                    self.write(wake, Purpose::Split);
                }
                ui.separator();
                if ui.add_enabled(some, Button::new(T::Copy.get())).on_hover_text("Ctrl+C").clicked() {
                    self.copy(ui.ctx(), clip, false);
                }
                if ui.add_enabled(some, Button::new(T::Cut.get())).on_hover_text("Ctrl+X").clicked() {
                    self.copy(ui.ctx(), clip, true);
                }
                if ui.add_enabled(!clip.pages.is_empty(), Button::new(T::Paste.get())).on_hover_text("Ctrl+V").clicked() {
                    self.model.paste(&clip.pages);
                    self.info(Ok(()));
                }
                ui.separator();
                if ui.add_enabled(undo, Button::new(T::Undo.get())).on_hover_text("Ctrl+Z").clicked() {
                    self.model.undo();
                    self.info(Ok(()));
                }
                if ui.add_enabled(redo, Button::new(T::Redo.get())).on_hover_text("Ctrl+Y").clicked() {
                    self.model.redo();
                    self.info(Ok(()));
                }
            });
        });
        let bar = Rect::from_min_max(screen.min, Pos2::new(screen.right(), r.response.rect.bottom() + 8.0));
        ui.painter().set(bg, egui::Shape::rect_filled(bar, CornerRadius::ZERO, *CHROME_BG));
        ui.painter().set(edge, egui::Shape::line_segment([bar.left_bottom(), bar.right_bottom()], Stroke::new(1.0, *CHROME_EDGE)));
        bar.bottom()
    }

    fn copy(&mut self, ctx: &egui::Context, clip: &mut Clipboard, cut: bool) {
        let pages = if cut {
            match self.model.cut() {
                Ok(p) => p,
                Err(e) => return self.info(Err(e)),
            }
        } else {
            self.model.copy()
        };
        if pages.is_empty() {
            return;
        }
        clip.marker = format!("Velor: {} page(s) of {}", pages.len(), toolkit::file_name(&pages[0].path));
        ctx.copy_text(clip.marker.clone());
        clip.pages = pages;
        self.info(Ok(()));
    }

    fn keys(&mut self, ctx: &egui::Context, wake: &Wake, clip: &mut Clipboard, exit: &mut Exit) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let n = self.model.len();
        let (mods, events) = ctx.input(|i| (i.modifiers, i.events.clone()));
        let pressed = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, k) || i.consume_key(Modifiers::SHIFT, k));
        let f = self.model.focus.min(n.saturating_sub(1));
        let mut to = None;
        if pressed(Key::ArrowLeft) {
            to = Some(f.saturating_sub(1));
        }
        if pressed(Key::ArrowRight) {
            to = Some((f + 1).min(n.saturating_sub(1)));
        }
        if pressed(Key::ArrowUp) {
            to = self.grid.map(|g| g.vertical(f, -1, n));
        }
        if pressed(Key::ArrowDown) {
            to = self.grid.map(|g| g.vertical(f, 1, n));
        }
        if pressed(Key::PageUp) {
            to = self.grid.map(|g| g.vertical(f, -4, n));
        }
        if pressed(Key::PageDown) {
            to = self.grid.map(|g| g.vertical(f, 4, n));
        }
        if pressed(Key::Home) {
            to = Some(0);
        }
        if pressed(Key::End) {
            to = Some(n.saturating_sub(1));
        }
        if let Some(t) = to {
            self.model.move_focus(t, mods.shift);
            self.follow = true;
        }
        let cmd = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, k));
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete)) {
            let r = self.model.delete();
            self.info(r);
        }
        if cmd(Key::A) {
            self.model.select_all();
        }
        if cmd(Key::Z) {
            self.model.undo();
            self.follow = true;
        }
        if cmd(Key::Y) || ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z)) {
            self.model.redo();
            self.follow = true;
        }
        if cmd(Key::S) {
            self.write(wake, Purpose::Save);
        }
        for e in events {
            match e {
                egui::Event::Copy => self.copy(ctx, clip, false),
                egui::Event::Cut => self.copy(ctx, clip, true),
                egui::Event::Paste(t) if !clip.pages.is_empty() && t.trim() == clip.marker.trim() => {
                    self.model.paste(&clip.pages);
                    self.info(Ok(()));
                }
                _ => {}
            }
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
            if let Some(it) = self.model.items.get(self.model.focus) {
                if it.src == 0 {
                    *exit = Exit::Goto(it.page);
                }
            }
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            *exit = Exit::Close;
        }
    }

    // ------------------------------------------------------------- the grid

    fn grid_ui(&mut self, ui: &mut egui::Ui, wake: &Wake, exit: &mut Exit) {
        let width = ui.available_width();
        // At most about 150 thumbnails in view: the renderer keeps 160 (on
        // a very large screen the smallest size is a little larger).
        let mut size = self.size;
        let grid = loop {
            let cell = Vec2::new(size, size * 1.32 + 30.0);
            let g = Grid::fit(width - 12.0, cell, 18.0);
            let rows = (ui.available_height() / g.row_h()).ceil() as usize + 1;
            if g.cols * rows <= 150 || size >= 260.0 {
                break g;
            }
            size += 10.0;
        };
        self.grid = Some(grid);
        let n = self.model.len();
        let mut pending = false;
        egui::ScrollArea::vertical().id_salt("pdfrust-organizer-grid").auto_shrink([false, false]).show_viewport(ui, |ui, view| {
            let total = Vec2::new(width - 12.0, grid.height(n).max(view.height()));
            let (rect, resp) = ui.allocate_exact_size(total, Sense::click_and_drag());
            let origin = rect.min;
            if std::mem::take(&mut self.follow) && self.model.focus < n {
                ui.scroll_to_rect(grid.cell_rect(self.model.focus).translate(origin.to_vec2()).expand(8.0), None);
            }
            let (mods, pointer, pressed, dt) =
                ui.input(|i| (i.modifiers, i.pointer.interact_pos(), i.pointer.primary_pressed(), i.stable_dt.min(0.05)));
            let to_content = |p: Pos2| (p - origin).to_pos2();
            // Input.
            if pressed && resp.hovered() {
                if let Some(p) = pointer {
                    let c = to_content(p);
                    self.gesture = match grid.index_at(c, n) {
                        Some(i) => {
                            let was = self.model.sel[i];
                            self.model.press(i, mods.command, mods.shift);
                            Gesture::Press { i, was }
                        }
                        None => {
                            let base = self.model.sel.clone();
                            if !mods.command {
                                self.model.select_none();
                            }
                            Gesture::Band { start: c, base }
                        }
                    };
                    self.message = None;
                }
            }
            if resp.drag_started() {
                if let Gesture::Press { .. } = self.gesture {
                    self.gesture = Gesture::Drag { drop: self.model.focus };
                }
            }
            if resp.dragged() {
                if let Some(p) = pointer {
                    let c = to_content(p);
                    let speed = edge_scroll(p.y, ui.clip_rect().top(), ui.clip_rect().bottom());
                    if speed != 0.0 {
                        ui.scroll_with_delta(Vec2::new(0.0, -speed * dt));
                        ui.ctx().request_repaint();
                    }
                    match &mut self.gesture {
                        Gesture::Drag { drop } => *drop = grid.drop_at(c, n),
                        Gesture::Band { start, base } => {
                            let band = Rect::from_two_pos(*start, c);
                            let hits = grid.hits(band, n);
                            let base = base.clone();
                            self.model.marquee(&base, &hits, mods.command);
                        }
                        _ => {}
                    }
                }
            }
            if resp.drag_stopped() {
                if let Gesture::Drag { drop } = self.gesture {
                    if self.model.move_to(drop) {
                        self.message = None;
                    }
                }
                self.gesture = Gesture::None;
            }
            if resp.clicked() {
                if let Gesture::Press { i, was: true } = self.gesture {
                    self.model.click(i, mods.command, mods.shift);
                }
                self.gesture = Gesture::None;
            }
            if resp.double_clicked() {
                if let Some(i) = pointer.and_then(|p| grid.index_at(to_content(p), n)) {
                    if self.model.items[i].src == 0 {
                        *exit = Exit::Goto(self.model.items[i].page);
                    }
                }
            }
            let menu_target = pointer.and_then(|p| grid.index_at(to_content(p), n));
            resp.context_menu(|ui| {
                if let Some(i) = menu_target {
                    if !self.model.sel[i] {
                        self.model.click(i, false, false);
                    }
                }
                for (label, deg) in [(T::RotateLeft, 270), (T::RotateRight, 90)] {
                    if crate::ui::menu_item(ui, label.get(), "", false) {
                        let r = self.model.rotate(deg);
                        self.info(r);
                    }
                }
                if crate::ui::menu_item(ui, T::Duplicate.get(), "", false) {
                    let r = self.model.duplicate();
                    self.info(r);
                }
                if crate::ui::menu_item(ui, T::Delete.get(), "", false) {
                    let r = self.model.delete();
                    self.info(r);
                }
                ui.separator();
                if crate::ui::menu_item(ui, T::Extract.get(), "", false) {
                    self.write(wake, Purpose::Extract);
                }
                if let Some(i) = menu_target.filter(|&i| self.model.items[i].src == 0) {
                    if crate::ui::menu_item(ui, T::Open.get(), "", false) {
                        *exit = Exit::Goto(self.model.items[i].page);
                    }
                }
            });
            // Drawing: only the rows in view.
            let p = ui.painter();
            let range = grid.visible(view.top(), view.height(), n);
            for i in range {
                let it = self.model.items[i];
                let cell = grid.cell_rect(i).translate(origin.to_vec2());
                let (size, label) = self.page_info(&it);
                let size = if it.rotate % 180 != 0 { Vec2::new(size.y, size.x) } else { size };
                let boxr = Rect::from_min_size(cell.min, Vec2::new(cell.width(), cell.height() - 30.0));
                let s = (boxr.width() / size.x.max(1.0)).min(boxr.height() / size.y.max(1.0));
                let img = Rect::from_center_size(boxr.center(), size * s);
                let selected = self.model.sel[i];
                let focused = i == self.model.focus;
                if selected {
                    p.rect_filled(img.expand(6.0), CornerRadius::same(5), *ACCENT_SOFT);
                } else if resp.hovered() && pointer.is_some_and(|q| cell.contains(q)) {
                    p.rect_filled(img.expand(6.0), CornerRadius::same(5), *HOVER);
                }
                let tex = match self.views.get(it.src) {
                    Some(SrcView::Ready(_, t)) => {
                        t.want(it.page as u32);
                        t.get(it.page as u32).map(|t| t.id())
                    }
                    _ => None,
                };
                match tex {
                    Some(id) => paint_texture(p, img, id, it.rotate),
                    None => {
                        pending = true;
                        p.rect_filled(img, CornerRadius::ZERO, *PLACEHOLDER);
                        if it.src != 0 && !self.model.sources[it.src].temp {
                            let name = toolkit::file_name(&self.model.sources[it.src].path);
                            p.text(img.center(), Align2::CENTER_CENTER, T::Placeholder.fill(&[&name, &(it.page + 1)]), FontId::proportional(crate::theme::CAPTION), *TEXT_DIM);
                        }
                    }
                }
                let edge = if selected { Stroke::new(1.5, *ACCENT) } else { Stroke::new(1.0, *PAGE_EDGE) };
                p.rect_stroke(img, CornerRadius::ZERO, edge, StrokeKind::Outside);
                if focused {
                    p.rect_stroke(img.expand(6.0), CornerRadius::same(5), Stroke::new(1.0, *ACCENT), StrokeKind::Inside);
                }
                if it.rotate != 0 {
                    let badge = Rect::from_min_size(img.right_top() + Vec2::new(-30.0, 4.0), Vec2::new(26.0, 15.0));
                    p.rect_filled(badge, CornerRadius::same(3), *ACCENT);
                    p.text(badge.center(), Align2::CENTER_CENTER, format!("{}°", it.rotate), FontId::proportional(crate::theme::CAPTION), *crate::theme::ON_ACCENT);
                }
                let num_y = boxr.bottom() + 6.0;
                p.text(Pos2::new(cell.center().x, num_y), Align2::CENTER_TOP, i + 1, FontId::proportional(crate::theme::LABEL), if selected { *TEXT } else { *TEXT_DIM });
                let from = if it.src == 0 {
                    let l = if label.is_empty() { (it.page + 1).to_string() } else { label };
                    (l != (i + 1).to_string()).then_some(l)
                } else if self.model.sources[it.src].temp {
                    // (Blank pages and pages from images: no file of their own.)
                    None
                } else {
                    Some(format!("{} \u{b7} {}", toolkit::stem(&self.model.sources[it.src].path), it.page + 1))
                };
                if let Some(f) = from {
                    p.text(Pos2::new(cell.center().x, num_y + 15.0), Align2::CENTER_TOP, f, FontId::proportional(crate::theme::CAPTION), *TEXT_DIM);
                }
            }
            // The insertion mark and the rubber band.
            match &self.gesture {
                Gesture::Drag { drop } => {
                    let (a, b) = grid.drop_line(*drop, n);
                    p.line_segment([a + origin.to_vec2(), b + origin.to_vec2()], Stroke::new(3.0, *ACCENT));
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                }
                Gesture::Band { start, .. } => {
                    if let Some(q) = pointer {
                        let r = Rect::from_two_pos(*start + origin.to_vec2(), q);
                        p.rect_filled(r, CornerRadius::ZERO, ACCENT.gamma_multiply(0.12));
                        p.rect_stroke(r, CornerRadius::ZERO, Stroke::new(1.0, *ACCENT), StrokeKind::Inside);
                    }
                }
                _ => {}
            }
        });
        if pending {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(60));
        }
    }

    // --------------------------------------------------------------- inserts

    fn insert_blank(&mut self) {
        let at = self.model.insert_point();
        let near = self.model.items.get(at.saturating_sub(1)).copied();
        let size = near.map_or(Vec2::new(595.28, 841.89), |it| {
            let (s, _) = self.page_info(&it);
            if it.rotate % 180 != 0 { Vec2::new(s.y, s.x) } else { s }
        });
        let key = ((size.x * 10.0).round() as i64, (size.y * 10.0).round() as i64);
        let path = match self.blanks.iter().find(|b| b.0 == key) {
            Some(b) => b.1.clone(),
            None => {
                let path = toolkit::temp_file("blank", "pdf");
                if let Err(e) = pdfrust_edit::create_blank(1, (f64::from(size.x), f64::from(size.y)), &path, &Progress::new()) {
                    self.message = Some(crate::pagetools::text::edit_error(&e));
                    return;
                }
                self.blanks.push((key, path.clone()));
                path
            }
        };
        // Written as a new blank page (the temporary PDF shows its thumbnail).
        let src = self.model.add_made_source(&path, 1, Made::Blank((f64::from(size.x), f64::from(size.y))));
        self.model.insert(at, &Model::items_of(src, &[0]));
        self.info(Ok(()));
    }

    fn pick_file(&mut self, wake: &Wake, replace: bool) {
        if self.pick.is_some() {
            return;
        }
        let dir = self.model.sources[0].path.parent().map(Path::to_path_buf);
        let pw = self.flow.password.get();
        self.pick = Task::spawn(wake, "pdfrust-tool-dialog", move |_| {
            let picked = toolkit::open_dialog(PT::FromTitle.get(), PT::Filter.get(), toolkit::PDF, dir).map(|p| {
                let n = pdfrust_edit::Doc::open_with(&p, pw.as_deref()).map(|d| d.page_count()).map_err(|e| crate::pagetools::text::edit_error(&e));
                (p, n)
            });
            Picked::File(picked, replace)
        });
    }

    fn pick_images(&mut self, wake: &Wake) {
        if self.pick.is_some() {
            return;
        }
        let dir = self.model.sources[0].path.parent().map(Path::to_path_buf);
        self.pick = Task::spawn(wake, "pdfrust-tool-dialog", move |p| {
            let Some(files) = toolkit::open_many_dialog(PT::AddTitle.get(), toolkit::text::T::ImagesFilter.get(), toolkit::IMAGES, dir) else {
                return Picked::Images(None);
            };
            let out = toolkit::temp_file("images", "pdf");
            Picked::Images(Some(
                pdfrust_edit::create_from_images(&files, pdfrust_edit::ImageFit::default(), &out, p)
                    .map(|o| (out, o.pages, files))
                    .map_err(|e| crate::pagetools::text::edit_error(&e)),
            ))
        });
    }

    fn poll_pick(&mut self, _wake: &Wake) {
        let Some(t) = &mut self.pick else { return };
        let r = match t.poll() {
            Poll::Pending => return,
            Poll::Done(r) => Some(r),
            Poll::Lost => None,
        };
        self.pick = None;
        match r {
            Some(Picked::File(Some((path, Ok(count))), replace)) => {
                self.sub = Some(Sub::Pages { path, count, pages: PT::All.get().to_owned(), error: None, replace });
            }
            Some(Picked::File(Some((_, Err(e))), _)) | Some(Picked::Images(Some(Err(e)))) => self.message = Some(e),
            Some(Picked::Images(Some(Ok((path, count, files))))) => {
                // Written from the images themselves (one page each, as the
                // temporary PDF shows them), when every image made a page.
                let src = if files.len() == count {
                    self.model.add_made_source(&path, count, Made::Images(files, pdfrust_edit::ImageFit::default()))
                } else {
                    self.model.add_source(&path, count, true)
                };
                let at = self.model.insert_point();
                self.model.insert(at, &Model::items_of(src, &(0..count).collect::<Vec<_>>()));
                self.info(Ok(()));
            }
            _ => {}
        }
    }

    fn sub_dialog(&mut self, ctx: &egui::Context, _wake: &Wake, exit: &mut Exit) {
        let Some(sub) = &mut self.sub else {
            if let Some(t) = &self.pick {
                if matches!(t.progress.pages(), (_, total) if total > 0) {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                }
            }
            return;
        };
        let mut close = false;
        let mut apply: Option<(PathBuf, usize, Vec<usize>, bool)> = None;
        let r = egui::Modal::new(Id::unique("pdfrust-organizer-sub")).frame(toolkit::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(toolkit::dialog_width(ctx, 420.0));
            match sub {
                Sub::Discard { then } => {
                    toolkit::heading(ui, T::DiscardTitle.get(), T::DiscardBody.get());
                    toolkit::button_row(ui, |ui| {
                        if toolkit::primary(ui, toolkit::text::T::KeepEditing.get()).clicked() {
                            close = true;
                        }
                        if ui.button(toolkit::text::T::Discard.get()).clicked() {
                            *exit = match then {
                                Some(p) => Exit::Goto(*p),
                                None => Exit::Close,
                            };
                            close = true;
                        }
                    });
                }
                Sub::Pages { path, count, pages, error, replace } => {
                    let name = format!("{} ({})", toolkit::file_name(path), page_count_text(*count));
                    let title = if *replace { T::ReplaceTitle.fill(&[&name]) } else { T::InsertTitle.fill(&[&name]) };
                    toolkit::heading(ui, &title, if *replace { "" } else { T::InsertHere.get() });
                    ui.horizontal(|ui| {
                        toolkit::label(ui, PT::Pages.get(), 96.0);
                        toolkit::text_field(ui, pages, PT::PagesHint.get(), 220.0);
                    });
                    if let Some(e) = error {
                        toolkit::error(ui, e);
                    }
                    toolkit::button_row(ui, |ui| {
                        let label = if *replace { T::Replace.get().trim_end_matches('…') } else { T::Insert.get() };
                        if toolkit::primary(ui, label).clicked() {
                            match toolkit::pages(pages, *count) {
                                Ok(list) => apply = Some((path.clone(), *count, list, *replace)),
                                Err(e) => *error = Some(e),
                            }
                        }
                        if ui.button(PT::Cancel.get()).clicked() {
                            close = true;
                        }
                    });
                }
            }
        });
        if let Some((path, count, list, replace)) = apply {
            let src = self.model.add_source(&path, count, false);
            let new = Model::items_of(src, &list);
            if replace {
                let r = self.model.replace(&new);
                self.info(r);
            } else {
                let at = self.model.insert_point();
                self.model.insert(at, &new);
                self.info(Ok(()));
            }
            close = true;
        }
        if close || r.should_close() {
            self.sub = None;
        }
    }

    // ---------------------------------------------------------------- writing

    fn write(&mut self, wake: &Wake, purpose: Purpose) {
        if self.flow.busy() {
            return;
        }
        let base = self.model.sources[0].path.clone();
        let dir = base.parent().map(Path::to_path_buf);
        let stem = toolkit::stem(&base);
        let (items, target): (Vec<Item>, Target) = match purpose {
            Purpose::Save => (self.model.items.clone(), Target::Over(base.clone())),
            Purpose::SaveAs => (self.model.items.clone(), Target::AskFile { dir, name: PT::NameEdited.fill(&[&stem]) }),
            Purpose::Extract => {
                let t = self.model.target_items();
                let name = PT::NameExtract.fill(&[&stem, &pdfrust_edit::describe_pages(&self.model.targets())]);
                (t, Target::AskFile { dir, name })
            }
            Purpose::Split => {
                if self.model.focus == 0 || self.model.focus >= self.model.len() {
                    self.message = Some(T::SplitFirst.get().to_owned());
                    return;
                }
                (self.model.items.clone(), Target::AskFolder { dir })
            }
        };
        if items.is_empty() {
            self.message = Some(T::NothingSelected.get().to_owned());
            return;
        }
        let (paths, refs) = self.model.plan(&items);
        let at = self.model.focus;
        let job: toolkit::JobOut = match purpose {
            Purpose::Split => {
                let paths = paths.clone();
                Arc::new(move |dir: &Path, opts: &Options, output: &pdfrust_edit::Output, p: &Progress| {
                    let n = refs.len();
                    let parts = [(0, at), (at, n)];
                    let targets: Vec<PathBuf> = parts.iter().map(|&(a, b)| dir.join(T::PartName.fill(&[&stem, &(a + 1), &b]))).collect();
                    if !opts.replace {
                        let existing: Vec<PathBuf> = targets.iter().filter(|t| t.exists()).cloned().collect();
                        if !existing.is_empty() {
                            return Err(EditError::Exists(existing).into());
                        }
                    }
                    let mut done = Done::default();
                    for (&(a, b), out) in parts.iter().zip(&targets) {
                        let o = pdfrust_edit::organize_files_out(&paths, &refs[a..b], out, opts, output, p)?;
                        done.files.push(out.clone());
                        done.decrypted |= o.decrypted;
                        done.signatures_removed |= o.signatures_removed;
                    }
                    Ok(done)
                })
            }
            _ => {
                let paths = paths.clone();
                Arc::new(move |out: &Path, opts: &Options, output: &pdfrust_edit::Output, p: &Progress| {
                    pdfrust_edit::organize_files_out(&paths, &refs, out, opts, output, p).map(|o| Done::of(&o))
                })
            }
        };
        self.purpose = purpose;
        self.done = None;
        self.flow.start_out(wake, paths, target, job);
    }

    /// The write's notices, progress and report, over the grid.
    fn flow_dialog(&mut self, ctx: &egui::Context, wake: &Wake, actions: &mut Vec<UiAction>) {
        let show = !self.flow.idle() || self.flow.error.is_some() || self.done.is_some();
        if !show {
            return;
        }
        let mut close = false;
        egui::Modal::new(Id::unique("pdfrust-organizer-write")).frame(toolkit::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(toolkit::dialog_width(ctx, 420.0));
            let title = match self.purpose {
                Purpose::Save | Purpose::SaveAs => T::Menu.get(),
                Purpose::Extract => PT::TitleExtract.get(),
                Purpose::Split => PT::TitleSplit.get(),
            };
            toolkit::heading(ui, title, "");
            if let Some(d) = &self.done {
                let d = d.clone();
                if toolkit::done_ui(ui, &d, actions) {
                    close = true;
                }
                return;
            }
            self.flow.status_ui(ui);
            toolkit::button_row(ui, |ui| {
                if !self.flow.buttons(ui, wake) {
                    if let Some(l) = self.flow.pending_label() {
                        if toolkit::primary(ui, l).clicked() {
                            self.flow.proceed(wake);
                        }
                    }
                    if ui.button(PT::Close.get()).clicked() {
                        close = true;
                    }
                }
            });
        });
        if close {
            let saved_as = self.done.is_some() && self.purpose == Purpose::SaveAs;
            self.done = None;
            self.flow.reset();
            if saved_as {
                // The list is in the new file now: the organizer starts again
                // from the open document's pages.
                let src = self.model.sources[0].clone();
                self.model = Model::new(&src.path, src.count);
            }
        }
    }
}

fn page_count_text(n: usize) -> String {
    crate::pagetools::text::N::FilePages.count(n as u64, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arranged_list_is_written() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let orig = pdfrust_edit::Doc::open(&src).unwrap();
        let n = orig.page_count();
        let last_rot = orig.page_rotation(n - 1).unwrap();
        drop(orig);
        let mut m = Model::new(&src, n);
        m.reverse();
        m.click(0, false, false);
        m.rotate(90).unwrap();
        // A blank page from the tools' folder, as "Insert blank page" makes.
        let blank = toolkit::temp_file("blank-test", "pdf");
        pdfrust_edit::create_blank(1, (200.0, 300.0), &blank, &Progress::new()).unwrap();
        let s = m.add_source(&blank, 1, true);
        m.insert(1, &Model::items_of(s, &[0]));
        let (paths, refs) = m.plan(&m.items);
        let out = toolkit::temp_file("organize-test", "pdf");
        pdfrust_edit::organize_files(&paths, &refs, &out, &Options::default(), &Progress::new()).unwrap();
        let d = pdfrust_edit::Doc::open(&out).unwrap();
        assert_eq!(d.page_count(), n + 1);
        assert_eq!(d.page_rotation(0), Some((last_rot + 90) % 360));
        assert_eq!(d.page_size(1).map(|s| (s.0.round(), s.1.round())), Some((200.0, 300.0)));
        drop(d);
        let _ = std::fs::remove_file(&out);
        let _ = std::fs::remove_file(&blank);
    }
}

/// `tex` drawn into `rect` turned by `rot` degrees clockwise.
pub fn paint_texture(p: &egui::Painter, rect: Rect, tex: egui::TextureId, rot: i32) {
    let mut mesh = egui::Mesh::with_texture(tex);
    let uv = [Pos2::new(0.0, 0.0), Pos2::new(1.0, 0.0), Pos2::new(1.0, 1.0), Pos2::new(0.0, 1.0)];
    let corners = [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom()];
    let k = (rot / 90).rem_euclid(4) as usize;
    for (j, c) in corners.iter().enumerate() {
        mesh.vertices.push(egui::epaint::Vertex { pos: *c, uv: uv[(j + 4 - k) % 4], color: Color32::WHITE });
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.add(egui::Shape::mesh(mesh));
}
