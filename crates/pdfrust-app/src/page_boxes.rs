//! Crop and page boxes: the crop tool on the page in view (a rectangle with
//! handles drawn over the page, margins in millimetres, which box, which
//! pages; "Crop to content" with the content bounds of `pdfrust-scene`
//! worked out on the writing thread; "Remove crop"), and the dialogs for
//! resizing pages, splitting spreads, n-up sheets and blank pages. They
//! write with `pdfrust-edit` through [`WriteFlow`]: "Apply" writes over the
//! open file (shown again afterwards), "Save as…" a new one.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{Align2, Color32, ComboBox, CornerRadius, Id, Order, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use pdfrust_core::PageSource as _;
use pdfrust_edit::{paper, BlankSize, BoxSpec, Doc, NUp, NUpOrder, Options, Output, PageBox, Progress, SpreadCut};

use crate::l10n::Text;
use crate::pagetools::text::T as PT;
use crate::pagetools::DocCtx;
use crate::theme::{ACCENT, TEXT_DIM};
use crate::toolkit::{self, Done, JobOut, Poll, Target, Task, Wake, WriteFlow};
use crate::ui::UiAction;
use text::T;

pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        MenuCrop = "Crop pages…", "Obreži stranice…";
        MenuResize = "Resize pages…", "Promijeni veličinu stranica…";
        MenuSpreads = "Split spreads…", "Podijeli dvostrane prikaze…";
        MenuNUp = "Pages per sheet (n-up)…", "Više stranica po listu…";
        MenuBlank = "Insert blank pages…", "Umetni prazne stranice…";
        CropTitle = "Crop", "Obrezivanje";
        CropIntro = "Drag on the page, or enter the margins.", "Povucite po stranici ili upišite margine.";
        Box = "Box", "Okvir";
        BoxCrop = "Crop box (what is shown)", "Okvir obrezivanja (prikazano)";
        BoxTrim = "Trim box", "Okvir rezanja";
        BoxBleed = "Bleed box", "Okvir za napust";
        BoxArt = "Art box", "Okvir sadržaja";
        BoxMedia = "Media box", "Okvir medija";
        Top = "Top", "Gore";
        Bottom = "Bottom", "Dolje";
        Left = "Left", "Lijevo";
        Right = "Right", "Desno";
        Mm = "mm", "mm";
        ApplyTo = "Apply to", "Primijeni na";
        ThisPage = "This page", "Ova stranica";
        AllPages = "All pages", "Sve stranice";
        Range = "Pages", "Stranice";
        Odd = "Odd pages", "Neparne stranice";
        Even = "Even pages", "Parne stranice";
        ToContent = "Crop to content", "Obreži na sadržaj";
        Margin = "with a margin of", "s marginom od";
        RemoveCrop = "Remove the box", "Ukloni okvir";
        Apply = "Apply", "Primijeni";
        Reset = "Whole page", "Cijela stranica";
        // {0}: a page number.
        OnPage = "Shown on page {0}.", "Prikazano na stranici {0}.";
        TipApply = "Write the change into the open file", "Zapiši promjenu u otvorenu datoteku";
        ResizeTitle = "Resize pages", "Promjena veličine stranica";
        ResizeIntro = "The pages get the new size; their content is centred on it.", "Stranice dobivaju novu veličinu; sadržaj se na njoj centrira.";
        Content = "Content", "Sadržaj";
        FitScale = "Scaled to fit", "Skaliran da stane";
        FitCentre = "At its size", "U svojoj veličini";
        Paper = "Paper", "Papir";
        Custom = "Custom", "Prilagođeno";
        Width = "Width", "Širina";
        Height = "Height", "Visina";
        Landscape = "Landscape", "Položeno";
        SpreadsTitle = "Split spreads", "Dijeljenje dvostranih prikaza";
        SpreadsIntro = "Each page is cut in two halves, each a page of its own.", "Svaka se stranica reže na dvije polovice, svaka postaje zasebna stranica.";
        Vertical = "Left and right halves", "Lijeva i desna polovica";
        Horizontal = "Top and bottom halves", "Gornja i donja polovica";
        Gutter = "Gutter", "Međuprostor";
        NUpTitle = "Pages per sheet", "Više stranica po listu";
        NUpIntro = "The pages are placed onto new sheets, scaled to fit; a new file is written.", "Stranice se postavljaju na nove listove, skalirane da stanu; zapisuje se nova datoteka.";
        PerSheet = "Per sheet", "Po listu";
        Order = "Order", "Redoslijed";
        Across = "Across, then down", "Vodoravno, pa dolje";
        Down = "Down, then across", "Okomito, pa udesno";
        AcrossRtl = "Right to left", "S desna na lijevo";
        Frame = "A thin frame around each page", "Tanki okvir oko svake stranice";
        SheetMargin = "Margin", "Margina";
        BlankTitle = "Insert blank pages", "Umetanje praznih stranica";
        BlankIntro = "Blank pages are put before the pages given (the page count plus one puts them at the end).", "Prazne stranice umeću se ispred zadanih stranica (broj stranica plus jedan stavlja ih na kraj).";
        Count = "How many", "Koliko";
        Before = "Before pages", "Ispred stranica";
        Size = "Size", "Veličina";
        LikeNeighbour = "As the page before", "Kao prethodna stranica";
        BadNumber = "Enter a number greater than zero.", "Upišite broj veći od nule.";
        BadBefore = "Enter page numbers (up to the page count plus one).", "Upišite brojeve stranica (najviše broj stranica plus jedan).";
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

pub const MM: f64 = 72.0 / 25.4;

/// The dialogs of [`BoxDialog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Resize,
    Spreads,
    NUp,
    Blank,
}

impl Kind {
    pub fn menu(self) -> &'static str {
        match self {
            Kind::Resize => T::MenuResize.get(),
            Kind::Spreads => T::MenuSpreads.get(),
            Kind::NUp => T::MenuNUp.get(),
            Kind::Blank => T::MenuBlank.get(),
        }
    }
}

/// Paper sizes of the dialogs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paper {
    A3,
    A4,
    A5,
    Letter,
    Legal,
    Tabloid,
    Custom,
}

impl Paper {
    pub const ALL: [Paper; 7] = [Paper::A3, Paper::A4, Paper::A5, Paper::Letter, Paper::Legal, Paper::Tabloid, Paper::Custom];

    pub fn size(self) -> Option<(f64, f64)> {
        Some(match self {
            Paper::A3 => paper::A3,
            Paper::A4 => paper::A4,
            Paper::A5 => paper::A5,
            Paper::Letter => paper::LETTER,
            Paper::Legal => paper::LEGAL,
            Paper::Tabloid => paper::TABLOID,
            Paper::Custom => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Paper::A3 => "A3",
            Paper::A4 => "A4",
            Paper::A5 => "A5",
            Paper::Letter => "Letter",
            Paper::Legal => "Legal",
            Paper::Tabloid => "Tabloid",
            Paper::Custom => T::Custom.get(),
        }
    }
}

/// A paper choice with its custom size and orientation.
#[derive(Debug, Clone)]
pub struct PaperPick {
    pub paper: Paper,
    pub w_mm: f64,
    pub h_mm: f64,
    pub landscape: bool,
    w_text: String,
    h_text: String,
}

impl Default for PaperPick {
    fn default() -> Self {
        Self { paper: Paper::A4, w_mm: 210.0, h_mm: 297.0, landscape: false, w_text: String::new(), h_text: String::new() }
    }
}

impl PaperPick {
    /// Width and height in points.
    pub fn points(&self) -> Option<(f64, f64)> {
        let (w, h) = match self.paper.size() {
            Some(s) => s,
            None if self.w_mm > 0.0 && self.h_mm > 0.0 => (self.w_mm * MM, self.h_mm * MM),
            None => return None,
        };
        Some(if self.landscape { (w.max(h), w.min(h)) } else { (w.min(h), w.max(h)) })
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, id: &str) {
        self.ui_w(ui, id, BOX_LABEL_W);
    }

    /// [`Self::ui`] with the labels `w` points wide (to line up with the
    /// dialog's other fields).
    pub fn ui_w(&mut self, ui: &mut egui::Ui, id: &str, w: f32) {
        ui.horizontal(|ui| {
            toolkit::label(ui, T::Paper.get(), w);
            ComboBox::from_id_salt(id).selected_text(self.paper.name()).show_ui(ui, |ui| {
                for p in Paper::ALL {
                    ui.selectable_value(&mut self.paper, p, p.name());
                }
            });
            ui.checkbox(&mut self.landscape, T::Landscape.get());
        });
        if self.paper == Paper::Custom {
            ui.horizontal(|ui| {
                toolkit::label(ui, T::Width.get(), w);
                toolkit::num_field(ui, &mut self.w_mm, &mut self.w_text, 60.0);
                toolkit::label(ui, T::Height.get(), 50.0);
                toolkit::num_field(ui, &mut self.h_mm, &mut self.h_text, 60.0);
                ui.label(T::Mm.get());
            });
        }
    }
}

/// Which pages a change is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    This,
    All,
    Range,
    Odd,
    Even,
}

/// The pages of `scope` (0-based) in a document of `count` pages, `current`
/// in view, `range` typed.
pub fn scope_pages(scope: Scope, current: usize, range: &str, count: usize) -> Result<Vec<usize>, String> {
    Ok(match scope {
        Scope::This => vec![current.min(count.saturating_sub(1))],
        Scope::All => (0..count).collect(),
        Scope::Range => toolkit::pages(range, count)?,
        Scope::Odd => pdfrust_edit::odd_even_pages(count, true),
        Scope::Even => pdfrust_edit::odd_even_pages(count, false),
    })
}

/// The label column of the box dialogs and of the crop panel.
const BOX_LABEL_W: f32 = 104.0;
const CROP_LABEL_W: f32 = 88.0;

fn scope_ui(ui: &mut egui::Ui, scope: &mut Scope, range: &mut String, with_this: bool, w: f32) {
    ui.horizontal_wrapped(|ui| {
        toolkit::label(ui, T::ApplyTo.get(), w);
        if with_this {
            ui.radio_value(scope, Scope::This, T::ThisPage.get());
        }
        ui.radio_value(scope, Scope::All, T::AllPages.get());
        ui.radio_value(scope, Scope::Odd, T::Odd.get());
        ui.radio_value(scope, Scope::Even, T::Even.get());
    });
    ui.horizontal(|ui| {
        toolkit::label(ui, "", w);
        ui.radio_value(scope, Scope::Range, T::Range.get());
        if toolkit::text_field(ui, range, PT::PagesHint.get(), 160.0).changed() {
            *scope = Scope::Range;
        }
    });
}

// ------------------------------------------------------------ geometry

/// A point of the page as shown (0..1 each way, y down) where the view,
/// turned by `rot` degrees clockwise, shows it (0..1 of the page's rectangle
/// on screen).
pub fn page_to_view(u: f32, v: f32, rot: u32) -> (f32, f32) {
    match rot % 360 {
        90 => (1.0 - v, u),
        180 => (1.0 - u, 1.0 - v),
        270 => (v, 1.0 - u),
        _ => (u, v),
    }
}

/// [`page_to_view`] backwards.
pub fn view_to_page(x: f32, y: f32, rot: u32) -> (f32, f32) {
    match rot % 360 {
        90 => (y, 1.0 - x),
        180 => (1.0 - x, 1.0 - y),
        270 => (1.0 - y, x),
        _ => (x, y),
    }
}

/// Margins (points: top, right, bottom, left of the page as shown) of the
/// rectangle `r` (0..1 of the page: x0, y0, x1, y1) on a page of `size`.
pub fn margins_of(r: [f32; 4], size: (f64, f64)) -> [f64; 4] {
    let (w, h) = size;
    [f64::from(r[1]) * h, (1.0 - f64::from(r[2])) * w, (1.0 - f64::from(r[3])) * h, f64::from(r[0]) * w]
}

/// [`margins_of`] backwards (clamped to the page, at least 1% left).
pub fn rect_of(m: [f64; 4], size: (f64, f64)) -> [f32; 4] {
    let (w, h) = (size.0.max(1e-6), size.1.max(1e-6));
    let x0 = (m[3] / w).clamp(0.0, 0.99);
    let y0 = (m[0] / h).clamp(0.0, 0.99);
    let x1 = (1.0 - m[1] / w).clamp(x0 + 0.01, 1.0);
    let y1 = (1.0 - m[2] / h).clamp(y0 + 0.01, 1.0);
    [x0 as f32, y0 as f32, x1 as f32, y1 as f32]
}

/// Which edges of the rectangle a handle moves: left, top, right, bottom.
pub type Edges = [bool; 4];

const HANDLES: [(f32, f32, Edges); 8] = [
    (0.0, 0.0, [true, true, false, false]),
    (0.5, 0.0, [false, true, false, false]),
    (1.0, 0.0, [false, true, true, false]),
    (1.0, 0.5, [false, false, true, false]),
    (1.0, 1.0, [false, false, true, true]),
    (0.5, 1.0, [false, false, false, true]),
    (0.0, 1.0, [true, false, false, true]),
    (0.0, 0.5, [true, false, false, false]),
];

/// `r` with the `edges` moved to page point (u, v), kept in order.
pub fn drag_edges(r: [f32; 4], edges: Edges, u: f32, v: f32) -> [f32; 4] {
    let (u, v) = (u.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
    let mut n = r;
    if edges[0] {
        n[0] = u.min(r[2] - 0.01);
    }
    if edges[1] {
        n[1] = v.min(r[3] - 0.01);
    }
    if edges[2] {
        n[2] = u.max(r[0] + 0.01);
    }
    if edges[3] {
        n[3] = v.max(r[1] + 0.01);
    }
    n
}

// ------------------------------------------------------------ crop tool

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CropDrag {
    Handle(Edges),
    /// A new rectangle from this page point.
    New(f32, f32),
    /// The rectangle moved by the pointer from this page point.
    Move(f32, f32, [f32; 4]),
}

/// A rectangle dragged on a page: a handle, a new one, or all of it.
pub type RectDrag = CropDrag;

/// The rectangle-drag interaction of the crop tool, for any tool that
/// places a rectangle on the page in view (`page`: the page on screen,
/// egui points; `rot`: the view's turn): a drag outside makes a new
/// rectangle, inside moves it, on one of the eight handles resizes it.
/// `rect` is 0..1 of the page as shown (y down); `shade_outside` dims the
/// page around it. Returns whether the rectangle changed.
#[allow(clippy::too_many_arguments)]
pub fn rect_overlay(
    ctx: &egui::Context,
    id: &str,
    page: Rect,
    viewport: Option<Rect>,
    rot: u32,
    rect: &mut [f32; 4],
    drag: &mut Option<RectDrag>,
    lines: &[([f32; 4], Color32)],
    shade_outside: bool,
) -> bool {
    let mut changed = false;
    let clip = viewport.map_or(page, |v| v.intersect(page));
    if clip.width() <= 1.0 || clip.height() <= 1.0 {
        return false;
    }
    let to_screen = |u: f32, v: f32| {
        let (x, y) = page_to_view(u, v, rot);
        Pos2::new(page.left() + x * page.width(), page.top() + y * page.height())
    };
    let to_page = |p: Pos2| view_to_page((p.x - page.left()) / page.width().max(1.0), (p.y - page.top()) / page.height().max(1.0), rot);
    egui::Area::new(Id::unique(id)).order(Order::Middle).fixed_pos(clip.min).show(ctx, |ui| {
        ui.set_clip_rect(clip);
        let (_, resp) = ui.allocate_exact_size(clip.size(), Sense::click_and_drag());
        let r = *rect;
        let screen = Rect::from_two_pos(to_screen(r[0], r[1]), to_screen(r[2], r[3]));
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let handle_at = |p: Pos2| {
            HANDLES.iter().find(|h| to_screen(r[0] + h.0 * (r[2] - r[0]), r[1] + h.1 * (r[3] - r[1])).distance(p) < 9.0).map(|h| h.2)
        };
        if resp.drag_started() {
            if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
                let (u, v) = to_page(p);
                *drag = Some(match handle_at(p) {
                    Some(e) => CropDrag::Handle(e),
                    None if screen.contains(p) => CropDrag::Move(u, v, r),
                    None => CropDrag::New(u, v),
                });
            }
        }
        if let (Some(d), Some(p), true) = (*drag, pointer, resp.dragged()) {
            let (u, v) = to_page(p);
            *rect = match d {
                CropDrag::Handle(e) => drag_edges(r, e, u, v),
                CropDrag::New(a, b) => {
                    let n = [a.min(u), b.min(v), a.max(u), b.max(v)];
                    [n[0].clamp(0.0, 0.99), n[1].clamp(0.0, 0.99), n[2].clamp(n[0] + 0.01, 1.0), n[3].clamp(n[1] + 0.01, 1.0)]
                }
                CropDrag::Move(a, b, o) => {
                    let (w, h) = (o[2] - o[0], o[3] - o[1]);
                    let x0 = (o[0] + u - a).clamp(0.0, 1.0 - w);
                    let y0 = (o[1] + v - b).clamp(0.0, 1.0 - h);
                    [x0, y0, x0 + w, y0 + h]
                }
            };
            changed = true;
        }
        if resp.drag_stopped() {
            *drag = None;
        }
        // The cursor over the handles and the rectangle.
        if let Some(p) = pointer.filter(|p| clip.contains(*p)) {
            let icon = match handle_at(p) {
                Some(_) => egui::CursorIcon::Crosshair,
                None if screen.contains(p) => egui::CursorIcon::Move,
                None => egui::CursorIcon::Crosshair,
            };
            ui.ctx().set_cursor_icon(icon);
        }
        let p = ui.painter();
        let shade = Color32::from_black_alpha(110);
        let around = [
            Rect::from_min_max(page.min, Pos2::new(page.right(), screen.top())),
            Rect::from_min_max(Pos2::new(page.left(), screen.bottom()), page.max),
            Rect::from_min_max(Pos2::new(page.left(), screen.top()), Pos2::new(screen.left(), screen.bottom())),
            Rect::from_min_max(Pos2::new(screen.right(), screen.top()), Pos2::new(page.right(), screen.bottom())),
        ];
        for s in around.into_iter().filter(|_| shade_outside) {
            p.rect_filled(s, CornerRadius::ZERO, shade);
        }
        // The page's boxes, faint (the one being set is the rectangle).
        for (b, color) in lines {
            let s = Rect::from_two_pos(to_screen(b[0], b[1]), to_screen(b[2], b[3]));
            p.rect_stroke(s, CornerRadius::ZERO, Stroke::new(1.0, *color), StrokeKind::Middle);
        }
        p.rect_stroke(screen, CornerRadius::ZERO, Stroke::new(1.5, *ACCENT), StrokeKind::Middle);
        for h in HANDLES {
            let c = to_screen(r[0] + h.0 * (r[2] - r[0]), r[1] + h.1 * (r[3] - r[1]));
            let hr = Rect::from_center_size(c, Vec2::splat(9.0));
            p.rect_filled(hr, CornerRadius::same(1), Color32::WHITE);
            p.rect_stroke(hr, CornerRadius::same(1), Stroke::new(1.0, *ACCENT), StrokeKind::Inside);
        }
    });
    changed
}


#[derive(Clone, Copy, PartialEq, Eq)]
enum CropAction {
    Set,
    Content,
    Clear,
}

pub struct CropTool {
    path: PathBuf,
    scene: Option<Arc<pdfrust_scene::Document>>,
    page: usize,
    which: PageBox,
    /// The rectangle, 0..1 of the page as shown.
    rect: [f32; 4],
    /// Margins in millimetres (top, right, bottom, left) and their fields.
    mm: [f64; 4],
    mm_text: [String; 4],
    scope: Scope,
    range: String,
    content_margin: f64,
    content_text: String,
    drag: Option<CropDrag>,
    flow: WriteFlow,
    action: CropAction,
    done: Option<Done>,
    close: bool,
    /// The boxes of the page in view as the file has them (read on a
    /// thread), and the reading.
    geom: Option<(usize, PageGeometry, PageBoxes)>,
    geom_task: Option<(usize, Task<Option<(PageGeometry, PageBoxes)>>)>,
    /// The rectangle starts from the existing box: done for this page and
    /// box (until the user changes the rectangle).
    seeded: Option<(usize, PageBox)>,
    touched: bool,
}

/// A page's own geometry and boxes (`pdfrust_edit::page_boxes`).
type PageGeometry = pdfrust_edit::PageGeometry;
type PageBoxes = pdfrust_edit::PageBoxes;

/// Box `which` of a page as the crop tool's rectangle: 0..1 of the page as
/// shown (its crop box, y down), clamped to it.
pub fn box_rect(g: &PageGeometry, b: &PageBoxes, which: PageBox) -> [f32; 4] {
    let s = g.user_to_shown(b.effective(which));
    let (w, h) = g.size();
    let (w, h) = (w.max(1e-6), h.max(1e-6));
    let c = |v: f64| v.clamp(0.0, 1.0) as f32;
    let r = [c(s[0] / w), c(s[1] / h), c(s[2] / w), c(s[3] / h)];
    if r[2] - r[0] < 0.01 || r[3] - r[1] < 0.01 { [0.0, 0.0, 1.0, 1.0] } else { r }
}

/// The faint outlines of a page's boxes while cropping: each box the page
/// has, as [`box_rect`], with its colour.
fn outlines(g: &PageGeometry, b: &PageBoxes) -> Vec<([f32; 4], Color32)> {
    let mut v = Vec::new();
    let list = [
        (PageBox::Media, Some(b.media), Color32::from_rgba_unmultiplied(150, 150, 150, 150)),
        (PageBox::Crop, b.crop, Color32::from_rgba_unmultiplied(120, 160, 255, 150)),
        (PageBox::Trim, b.trim, Color32::from_rgba_unmultiplied(60, 200, 120, 170)),
        (PageBox::Bleed, b.bleed, Color32::from_rgba_unmultiplied(230, 90, 90, 160)),
        (PageBox::Art, b.art, Color32::from_rgba_unmultiplied(220, 170, 40, 160)),
    ];
    for (which, has, color) in list {
        if has.is_some() {
            v.push((box_rect(g, b, which), color));
        }
    }
    v
}

impl CropTool {
    pub fn new(doc: &DocCtx, password: Option<&str>) -> Self {
        Self {
            path: doc.path.clone(),
            scene: doc.scene.clone(),
            page: doc.page,
            which: PageBox::Crop,
            rect: [0.0, 0.0, 1.0, 1.0],
            mm: [0.0; 4],
            mm_text: Default::default(),
            scope: Scope::This,
            range: String::new(),
            content_margin: 3.0,
            content_text: String::new(),
            drag: None,
            flow: WriteFlow::new(password).offer_web_view(),
            action: CropAction::Set,
            done: None,
            close: false,
            geom: None,
            geom_task: None,
            seeded: None,
            touched: false,
        }
    }

    /// Read the boxes of the page in view (once per page), and start the
    /// rectangle from the chosen box when the user has not changed it.
    fn poll_geometry(&mut self, wake: &Wake) {
        if let Some((page, t)) = &mut self.geom_task {
            match t.poll() {
                Poll::Pending => {}
                Poll::Done(r) => {
                    self.geom = r.map(|(g, b)| (*page, g, b));
                    self.geom_task = None;
                }
                Poll::Lost => self.geom_task = None,
            }
        }
        let page = self.page;
        if self.geom.as_ref().is_none_or(|g| g.0 != page) && self.geom_task.as_ref().is_none_or(|t| t.0 != page) {
            let path = self.path.clone();
            let pw = self.flow.password.get();
            if let Some(t) = Task::spawn(wake, "pdfrust-crop-boxes", move |_| {
                let (d, _) = crate::security_ui::open_doc(&path, pw.as_deref()).ok()?;
                Some((pdfrust_edit::PageGeometry::of(&d, page)?, pdfrust_edit::page_boxes(&d, page)?))
            }) {
                self.geom_task = Some((page, t));
            }
        }
        if let Some((p, g, b)) = &self.geom {
            if *p == page && self.drag.is_none() && !self.touched && self.seeded != Some((page, self.which)) {
                self.rect = box_rect(g, b, self.which);
                self.seeded = Some((page, self.which));
                self.sync_mm();
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Let go of the shown document (the open file is being written over).
    pub fn release_documents(&mut self) {
        self.scene = None;
    }

    pub fn page(&self) -> usize {
        self.page
    }

    pub fn busy(&self) -> bool {
        self.flow.busy()
    }

    /// While writing (or reporting) it takes the keyboard.
    pub fn modal(&self) -> bool {
        !self.flow.idle() || self.done.is_some()
    }

    fn size(&self) -> (f64, f64) {
        match &self.scene {
            Some(d) if self.page < d.page_count() => {
                let s = d.page_size(self.page);
                (s.width, s.height)
            }
            _ => paper::A4,
        }
    }

    fn sync_mm(&mut self) {
        let m = margins_of(self.rect, self.size());
        for k in 0..4 {
            self.mm[k] = m[k] / MM;
            self.mm_text[k] = toolkit::show_num((self.mm[k] * 10.0).round() / 10.0);
        }
    }

    /// The tool for this frame; `false` when it closed.
    pub fn show(&mut self, ctx: &egui::Context, doc: &DocCtx, wake: &Wake, actions: &mut Vec<UiAction>) -> bool {
        if self.drag.is_none() && doc.page != self.page {
            self.page = doc.page;
        }
        self.scene = doc.scene.clone().or(self.scene.take());
        if let Some(d) = self.flow.poll(wake) {
            if d.over.is_some() {
                actions.push(UiAction::Reload);
                return false;
            }
            self.done = Some(d);
        }
        self.poll_geometry(wake);
        if self.flow.idle() && self.done.is_none() {
            if let Some(r) = doc.page_rect {
                let lines = match &self.geom {
                    Some((p, g, b)) if *p == self.page => outlines(g, b),
                    _ => Vec::new(),
                };
                self.overlay(ctx, r, doc.viewport, doc.rotation, &lines);
            }
        }
        self.panel(ctx, doc, wake, actions);
        !self.close
    }

    fn overlay(&mut self, ctx: &egui::Context, page: Rect, viewport: Option<Rect>, rot: u32, lines: &[([f32; 4], Color32)]) {
        if rect_overlay(ctx, "pdfrust-crop-overlay", page, viewport, rot, &mut self.rect, &mut self.drag, lines, true) {
            self.touched = true;
            self.sync_mm();
        }
    }

    fn panel(&mut self, ctx: &egui::Context, doc: &DocCtx, wake: &Wake, actions: &mut Vec<UiAction>) {
        let anchor = doc.viewport.map_or(Pos2::new(ctx.content_rect().right() - 16.0, 60.0), |v| Pos2::new(v.right() - 16.0, v.top() + 12.0));
        let modal = self.modal();
        let width = toolkit::dialog_width(ctx, 400.0);
        // The fields scroll in a short window, so the buttons stay on screen.
        let body_h = (ctx.content_rect().height() - 220.0).clamp(160.0, 500.0);
        let mut show = |ui: &mut egui::Ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 6.0;
            toolkit::heading(ui, T::CropTitle.get(), T::CropIntro.get());
            if let Some(d) = self.done.clone() {
                if toolkit::done_ui(ui, &d, actions) {
                    self.done = None;
                    self.flow.reset();
                    self.close = d.over.is_some();
                }
                return;
            }
            toolkit::scroll(ui, "pdfrust-crop-body", body_h, |ui| ui.add_enabled_ui(self.flow.idle(), |ui| {
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Box.get(), CROP_LABEL_W);
                    let name = |b: PageBox| match b {
                        PageBox::Crop => T::BoxCrop.get(),
                        PageBox::Trim => T::BoxTrim.get(),
                        PageBox::Bleed => T::BoxBleed.get(),
                        PageBox::Art => T::BoxArt.get(),
                        PageBox::Media => T::BoxMedia.get(),
                    };
                    let before = self.which;
                    ComboBox::from_id_salt("pdfrust-crop-box").selected_text(name(self.which)).show_ui(ui, |ui| {
                        for b in [PageBox::Crop, PageBox::Trim, PageBox::Bleed, PageBox::Art, PageBox::Media] {
                            ui.selectable_value(&mut self.which, b, name(b));
                        }
                    });
                    // Another box: its rectangle starts from what the page has.
                    if self.which != before {
                        self.touched = false;
                    }
                });
                let mut changed = false;
                egui::Grid::new("pdfrust-crop-margins").num_columns(4).spacing([8.0, 6.0]).show(ui, |ui| {
                    for (row, (a, b)) in [((0, T::Top), (2, T::Bottom)), ((3, T::Left), (1, T::Right))].into_iter().enumerate() {
                        for (k, l) in [a, b] {
                            ui.label(egui::RichText::new(l.get()).color(*TEXT_DIM));
                            ui.horizontal(|ui| {
                                changed |= toolkit::num_field(ui, &mut self.mm[k], &mut self.mm_text[k], 56.0);
                                ui.label(T::Mm.get());
                            });
                        }
                        let _ = row;
                        ui.end_row();
                    }
                });
                if changed {
                    let m = self.mm.map(|v| v.max(0.0) * MM);
                    self.rect = rect_of(m, self.size());
                    self.touched = true;
                }
                ui.horizontal(|ui| {
                    if ui.button(T::Reset.get()).clicked() {
                        self.rect = [0.0, 0.0, 1.0, 1.0];
                        self.touched = true;
                        self.sync_mm();
                    }
                    ui.add(egui::Label::new(egui::RichText::new(T::OnPage.fill(&[&(self.page + 1)])).color(*TEXT_DIM)).selectable(false));
                });
                scope_ui(ui, &mut self.scope, &mut self.range, true, CROP_LABEL_W);
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button(T::ToContent.get()).clicked() {
                        self.start(wake, doc, CropAction::Content, true);
                    }
                    ui.label(T::Margin.get());
                    toolkit::num_field(ui, &mut self.content_margin, &mut self.content_text, 44.0);
                    ui.label(T::Mm.get());
                });
                if ui.add_enabled(self.which != PageBox::Media, egui::Button::new(T::RemoveCrop.get())).clicked() {
                    self.start(wake, doc, CropAction::Clear, true);
                }
            }));
            self.flow.status_ui(ui);
            toolkit::button_row(ui, |ui| {
                if !self.flow.buttons(ui, wake) {
                    if let Some(l) = self.flow.pending_label() {
                        if toolkit::primary(ui, l).clicked() {
                            self.flow.proceed(wake);
                        }
                    } else if toolkit::primary(ui, T::Apply.get()).on_hover_text(T::TipApply.get()).clicked() {
                        self.start(wake, doc, CropAction::Set, true);
                    }
                    if ui.button(toolkit::text::T::SaveAs.get()).clicked() {
                        self.start(wake, doc, self.action, false);
                    }
                    if ui.button(PT::Close.get()).clicked() {
                        self.close = true;
                    }
                }
            });
        };
        if modal {
            egui::Modal::new(Id::unique("pdfrust-crop-panel")).frame(toolkit::dialog_frame(ctx)).show(ctx, |ui| show(ui));
        } else {
            egui::Area::new(Id::unique("pdfrust-crop-panel"))
                .order(Order::Foreground)
                .pivot(Align2::RIGHT_TOP)
                .fixed_pos(anchor)
                .show(ctx, |ui| toolkit::floating_frame(ctx).inner_margin(egui::Margin::same(16)).show(ui, |ui| show(ui)));
        }
    }

    fn start(&mut self, wake: &Wake, doc: &DocCtx, action: CropAction, over: bool) {
        // (The tool stays open beside the view: annotations may have been
        // changed meanwhile.)
        if doc.dirty {
            self.flow.error = Some(toolkit::text::T::SaveFirst.get().to_owned());
            return;
        }
        let pages = match scope_pages(self.scope, self.page, &self.range, doc.count) {
            Ok(p) => p,
            Err(e) => {
                self.flow.error = Some(e);
                return;
            }
        };
        self.action = action;
        let path = self.path.clone();
        let which = self.which;
        let m = self.mm.map(|v| v.max(0.0) * MM);
        let spec = BoxSpec::Margins { top: m[0], right: m[1], bottom: m[2], left: m[3] };
        let margin = self.content_margin.max(0.0) * MM;
        let scene = self.scene.clone();
        let job: JobOut = Arc::new(move |out: &Path, opts: &Options, output: &Output, p: &Progress| {
            let doc = Doc::open_with(&path, opts.password.as_deref())?;
            let o = match action {
                CropAction::Set => pdfrust_edit::set_boxes_out(doc, &pages, &[(which, spec)], out, opts, output, p)?,
                CropAction::Clear => pdfrust_edit::set_boxes_out(doc, &pages, &[(which, BoxSpec::Clear)], out, opts, output, p)?,
                CropAction::Content => {
                    let bounds = |i: usize| -> Option<[f64; 4]> {
                        let r = scene.as_ref()?.page_visible_bounds(i).ok()??;
                        Some([r.x0, r.y0, r.x1, r.y1])
                    };
                    pdfrust_edit::auto_crop_out(doc, &pages, bounds, margin, out, opts, output, p)?
                }
            };
            Ok(Done::of(&o))
        });
        let target = if over {
            Target::Over(self.path.clone())
        } else {
            Target::AskFile { dir: self.path.parent().map(Path::to_path_buf), name: PT::NameEdited.fill(&[&toolkit::stem(&self.path)]) }
        };
        self.flow.start_out(wake, vec![self.path.clone()], target, job);
    }
}

// ----------------------------------------------------------- box dialogs

pub struct BoxDialog {
    kind: Kind,
    path: PathBuf,
    count: usize,
    page: usize,
    scope: Scope,
    range: String,
    paper: PaperPick,
    cut: SpreadCut,
    gutter: f64,
    gutter_text: String,
    per: usize,
    order: NUpOrder,
    frame: bool,
    margin: f64,
    margin_text: String,
    blank_count: String,
    before: String,
    like: bool,
    /// Resize: scale the content, or keep its size (centred).
    fit: pdfrust_edit::ResizeFit,
    flow: WriteFlow,
    done: Option<Done>,
}

impl BoxDialog {
    pub fn new(kind: Kind, doc: &DocCtx, password: Option<&str>) -> Self {
        Self {
            kind,
            path: doc.path.clone(),
            count: doc.count,
            page: doc.page,
            scope: Scope::All,
            range: (doc.page + 1).to_string(),
            paper: PaperPick::default(),
            cut: SpreadCut::Vertical,
            gutter: 0.0,
            gutter_text: String::new(),
            per: 4,
            order: NUpOrder::Across,
            frame: false,
            margin: 6.0,
            margin_text: String::new(),
            blank_count: "1".to_owned(),
            before: (doc.page + 2).min(doc.count + 1).to_string(),
            like: true,
            fit: pdfrust_edit::ResizeFit::Scale,
            flow: WriteFlow::new(password).offer_web_view(),
            done: None,
        }
    }

    /// The dialog for this frame; `false` when it closed.
    pub fn show(&mut self, ctx: &egui::Context, doc: &DocCtx, wake: &Wake, actions: &mut Vec<UiAction>) -> bool {
        let _ = doc;
        if let Some(d) = self.flow.poll(wake) {
            if d.over.is_some() {
                actions.push(UiAction::Reload);
                return false;
            }
            self.done = Some(d);
        }
        let mut close = false;
        let width = toolkit::dialog_width(ctx, 500.0);
        let r = egui::Modal::new(Id::unique("pdfrust-box-dialog")).frame(toolkit::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 6.0;
            let (title, intro) = match self.kind {
                Kind::Resize => (T::ResizeTitle, T::ResizeIntro),
                Kind::Spreads => (T::SpreadsTitle, T::SpreadsIntro),
                Kind::NUp => (T::NUpTitle, T::NUpIntro),
                Kind::Blank => (T::BlankTitle, T::BlankIntro),
            };
            toolkit::heading(ui, title.get(), intro.get());
            if let Some(d) = self.done.clone() {
                close = toolkit::done_ui(ui, &d, actions);
                return;
            }
            let max_h = toolkit::form_height(ui).min(550.0);
            toolkit::scroll(ui, "pdfrust-box-fields", max_h, |ui| {
                ui.add_enabled_ui(self.flow.idle(), |ui| self.fields(ui));
                self.flow.status_ui(ui);
            });
            toolkit::button_row(ui, |ui| {
                if !self.flow.buttons(ui, wake) {
                    if let Some(l) = self.flow.pending_label() {
                        if toolkit::primary(ui, l).clicked() {
                            self.flow.proceed(wake);
                        }
                    } else if self.kind == Kind::NUp {
                        if toolkit::primary(ui, toolkit::text::T::SaveAs.get()).clicked() {
                            self.start(wake, false);
                        }
                    } else {
                        if toolkit::primary(ui, T::Apply.get()).on_hover_text(T::TipApply.get()).clicked() {
                            self.start(wake, true);
                        }
                        if ui.button(toolkit::text::T::SaveAs.get()).clicked() {
                            self.start(wake, false);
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

    fn fields(&mut self, ui: &mut egui::Ui) {
        match self.kind {
            Kind::Resize => {
                self.paper.ui(ui, "pdfrust-resize-paper");
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Content.get(), BOX_LABEL_W);
                    ui.radio_value(&mut self.fit, pdfrust_edit::ResizeFit::Scale, T::FitScale.get());
                    ui.radio_value(&mut self.fit, pdfrust_edit::ResizeFit::Centre, T::FitCentre.get());
                });
                scope_ui(ui, &mut self.scope, &mut self.range, false, BOX_LABEL_W);
            }
            Kind::Spreads => {
                ui.radio_value(&mut self.cut, SpreadCut::Vertical, T::Vertical.get());
                ui.radio_value(&mut self.cut, SpreadCut::Horizontal, T::Horizontal.get());
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Gutter.get(), BOX_LABEL_W);
                    toolkit::num_field(ui, &mut self.gutter, &mut self.gutter_text, 56.0);
                    ui.label(T::Mm.get());
                });
                scope_ui(ui, &mut self.scope, &mut self.range, false, BOX_LABEL_W);
            }
            Kind::NUp => {
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::PerSheet.get(), BOX_LABEL_W);
                    for n in [2, 4, 6, 9, 16] {
                        ui.radio_value(&mut self.per, n, n.to_string());
                    }
                });
                self.paper.ui(ui, "pdfrust-nup-paper");
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Order.get(), BOX_LABEL_W);
                    let name = |o: NUpOrder| match o {
                        NUpOrder::Across => T::Across.get(),
                        NUpOrder::Down => T::Down.get(),
                        NUpOrder::AcrossRtl => T::AcrossRtl.get(),
                    };
                    ComboBox::from_id_salt("pdfrust-nup-order").selected_text(name(self.order)).show_ui(ui, |ui| {
                        for o in [NUpOrder::Across, NUpOrder::Down, NUpOrder::AcrossRtl] {
                            ui.selectable_value(&mut self.order, o, name(o));
                        }
                    });
                });
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::SheetMargin.get(), BOX_LABEL_W);
                    toolkit::num_field(ui, &mut self.margin, &mut self.margin_text, 56.0);
                    ui.label(T::Mm.get());
                });
                ui.checkbox(&mut self.frame, T::Frame.get());
                scope_ui(ui, &mut self.scope, &mut self.range, false, BOX_LABEL_W);
            }
            Kind::Blank => {
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Count.get(), BOX_LABEL_W);
                    toolkit::text_field(ui, &mut self.blank_count, "", 56.0);
                });
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Before.get(), BOX_LABEL_W);
                    toolkit::text_field(ui, &mut self.before, PT::AtHint.get(), 160.0);
                });
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Size.get(), BOX_LABEL_W);
                    ui.radio_value(&mut self.like, true, T::LikeNeighbour.get());
                    ui.radio_value(&mut self.like, false, T::Paper.get());
                });
                if !self.like {
                    self.paper.ui(ui, "pdfrust-blank-paper");
                }
            }
        }
    }

    fn start(&mut self, wake: &Wake, over: bool) {
        self.flow.error = None;
        let pages = match scope_pages(self.scope, self.page, &self.range, self.count) {
            Ok(p) => p,
            Err(e) => {
                self.flow.error = Some(e);
                return;
            }
        };
        let path = self.path.clone();
        let size = self.paper.points();
        let job: JobOut = match self.kind {
            Kind::Resize => {
                let Some(size) = size else {
                    self.flow.error = Some(T::BadNumber.get().to_owned());
                    return;
                };
                let fit = self.fit;
                Arc::new(move |out: &Path, opts: &Options, output: &Output, p: &Progress| {
                    let doc = Doc::open_with(&path, opts.password.as_deref())?;
                    pdfrust_edit::resize_pages_out(doc, &pages, size, fit, out, opts, output, p).map(|o| Done::of(&o))
                })
            }
            Kind::Spreads => {
                let (cut, gutter) = (self.cut, self.gutter.max(0.0) * MM);
                Arc::new(move |out: &Path, opts: &Options, output: &Output, p: &Progress| {
                    let doc = Doc::open_with(&path, opts.password.as_deref())?;
                    pdfrust_edit::split_spreads_out(doc, &pages, cut, gutter, out, opts, output, p).map(|o| Done::of(&o))
                })
            }
            Kind::NUp => {
                let Some(sheet) = size else {
                    self.flow.error = Some(T::BadNumber.get().to_owned());
                    return;
                };
                let mut layout = NUp::preset(self.per, (sheet.0.min(sheet.1), sheet.0.max(sheet.1)));
                // The preset turns 2-up sheets; "Landscape" turns the others.
                if self.paper.landscape && self.per != 2 {
                    layout.sheet = (layout.sheet.1, layout.sheet.0);
                    std::mem::swap(&mut layout.cols, &mut layout.rows);
                }
                layout.order = self.order;
                layout.frame = self.frame;
                layout.margin = self.margin.max(0.0) * MM;
                Arc::new(move |out: &Path, opts: &Options, output: &Output, p: &Progress| {
                    let doc = Doc::open_with(&path, opts.password.as_deref())?;
                    pdfrust_edit::n_up_out(doc, &pages, &layout, out, opts, output, p).map(|o| Done::of(&o))
                })
            }
            Kind::Blank => {
                let Some(count) = self.blank_count.trim().parse::<usize>().ok().filter(|&n| n > 0) else {
                    self.flow.error = Some(T::BadNumber.get().to_owned());
                    return;
                };
                let before = match blank_positions(&self.before, self.count) {
                    Some(b) => b,
                    None => {
                        self.flow.error = Some(T::BadBefore.get().to_owned());
                        return;
                    }
                };
                let bsize = if self.like {
                    BlankSize::LikeNeighbour
                } else {
                    match size {
                        Some((w, h)) => BlankSize::Custom(w, h),
                        None => {
                            self.flow.error = Some(T::BadNumber.get().to_owned());
                            return;
                        }
                    }
                };
                Arc::new(move |out: &Path, opts: &Options, output: &Output, p: &Progress| {
                    let doc = Doc::open_with(&path, opts.password.as_deref())?;
                    pdfrust_edit::insert_blank_pages_out(doc, &before, count, bsize, out, opts, output, p).map(|o| Done::of(&o))
                })
            }
        };
        let target = if over {
            Target::Over(self.path.clone())
        } else {
            Target::AskFile { dir: self.path.parent().map(Path::to_path_buf), name: PT::NameEdited.fill(&[&toolkit::stem(&self.path)]) }
        };
        self.flow.start_out(wake, vec![self.path.clone()], target, job);
    }
}

/// "Before pages" of the blank pages: 1-based numbers up to `count + 1`,
/// as 0-based indexes (`count`: at the end).
pub fn blank_positions(s: &str, count: usize) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    for part in s.split([',', ';', ' ']).map(str::trim).filter(|p| !p.is_empty()) {
        let n: usize = part.parse().ok()?;
        if n == 0 || n > count + 1 {
            return None;
        }
        out.push(n - 1);
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_view_turn_maps_both_ways() {
        for rot in [0, 90, 180, 270] {
            for (u, v) in [(0.1, 0.2), (0.9, 0.05), (0.5, 0.5)] {
                let (x, y) = page_to_view(u, v, rot);
                let (a, b) = view_to_page(x, y, rot);
                assert!((a - u).abs() < 1e-6 && (b - v).abs() < 1e-6, "{rot}");
            }
        }
        // Turned clockwise: the page's top left is at the view's top right.
        assert_eq!(page_to_view(0.0, 0.0, 90), (1.0, 0.0));
        assert_eq!(page_to_view(0.0, 0.0, 270), (0.0, 1.0));
    }

    /// The crop tool starts from the page's own box, as shown.
    #[test]
    fn existing_boxes_become_the_rectangle() {
        let g = pdfrust_edit::PageGeometry { media: [0.0, 0.0, 200.0, 100.0], crop: [0.0, 0.0, 200.0, 100.0], rotate: 0, user_unit: 1.0 };
        let b = pdfrust_edit::PageBoxes { media: g.media, crop: None, trim: Some([20.0, 10.0, 180.0, 90.0]), bleed: None, art: None };
        assert_eq!(box_rect(&g, &b, PageBox::Crop), [0.0, 0.0, 1.0, 1.0]);
        let t = box_rect(&g, &b, PageBox::Trim);
        let want = [0.1, 0.1, 0.9, 0.9];
        assert!(t.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-5), "{t:?}");
        // A box missing is the crop box (ISO 32000 14.11.2).
        assert_eq!(box_rect(&g, &b, PageBox::Bleed), [0.0, 0.0, 1.0, 1.0]);
        // Turned a quarter: the trim box as shown (y down).
        let turned = pdfrust_edit::PageGeometry { rotate: 90, ..g };
        let t = box_rect(&turned, &b, PageBox::Trim);
        assert!(t.iter().zip([0.1f32, 0.1, 0.9, 0.9]).all(|(a, b)| (a - b).abs() < 1e-5), "{t:?}");
        assert_eq!(outlines(&g, &b).len(), 2, "media and trim");
    }

    #[test]
    fn margins_and_rectangles() {
        let size = (200.0, 100.0);
        let r = [0.1, 0.2, 0.75, 0.9];
        let m = margins_of(r, size);
        for (a, b) in m.iter().zip([20.0, 50.0, 10.0, 20.0]) {
            assert!((a - b).abs() < 1e-4, "{m:?}");
        }
        let back = rect_of(m, size);
        assert!(back.iter().zip(r).all(|(a, b)| (a - b).abs() < 1e-5));
        // Margins larger than the page stay a small rectangle.
        let r = rect_of([500.0, 500.0, 500.0, 500.0], size);
        assert!(r[2] > r[0] && r[3] > r[1]);
        let d = drag_edges([0.1, 0.1, 0.9, 0.9], [true, true, false, false], 0.95, -1.0);
        assert!(d[0] < d[2] && d[1] == 0.0);
        let d = drag_edges([0.1, 0.1, 0.9, 0.9], [false, false, true, false], 0.5, 0.5);
        assert_eq!(d, [0.1, 0.1, 0.5, 0.9]);
    }

    #[test]
    fn pages_of_a_scope() {
        assert_eq!(scope_pages(Scope::This, 3, "", 5).unwrap(), [3]);
        assert_eq!(scope_pages(Scope::Even, 0, "", 5).unwrap(), [1, 3]);
        assert_eq!(scope_pages(Scope::Range, 0, "2-3", 5).unwrap(), [1, 2]);
        assert!(scope_pages(Scope::Range, 0, "9", 5).is_err());
        assert_eq!(blank_positions("1, 6", 5), Some(vec![0, 5]));
        assert_eq!(blank_positions("7", 5), None);
        assert_eq!(blank_positions("", 5), None);
        let mut p = PaperPick::default();
        assert_eq!(p.points(), Some(paper::A4));
        p.landscape = true;
        assert_eq!(p.points(), Some((paper::A4.1, paper::A4.0)));
        p.paper = Paper::Custom;
        p.w_mm = 100.0;
        p.h_mm = 50.0;
        let (w, h) = p.points().unwrap();
        assert!((w - 100.0 * MM).abs() < 1e-9 && (h - 50.0 * MM).abs() < 1e-9);
    }
}
