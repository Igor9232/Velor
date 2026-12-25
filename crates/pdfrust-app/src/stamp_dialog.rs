//! Watermarks, backgrounds, headers and footers, page numbers and Bates
//! numbers: one dialog with a kind selector and a preview of the page in
//! view. The preview is the real thing: the page is copied into a one-page
//! file in the tools' temporary folder, stamped with the settings as they
//! are, and rendered by the CPU thumbnail renderer, on a worker thread,
//! again whenever the settings change. Also: removing the stamps Velor
//! added (`find_stamps`). Text uses the standard fonts, other scripts a
//! system font embedded by the library; characters no font has are written
//! as "?" and the report says so (`StampOutcome::missing_glyphs`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{ComboBox, CornerRadius, Id, Pos2, Rect, RichText, Stroke, StrokeKind, Vec2};
use pdfrust_edit::{
    Anchor, Bates, Doc, FontFamily, HeaderFooter, Options, PageSelect, Parity, Progress, StampDate, StampFont, StampKind, StampOptions, StampSource,
    TextStyle, Watermark,
};

use crate::l10n::{Plural, Text};
use crate::pagetools::text::T as PT;
use crate::pagetools::DocCtx;
use crate::theme::{ACCENT, PAGE_EDGE, PLACEHOLDER, POPUP_EDGE, TEXT_DIM};
use crate::thumbs::Thumbs;
use crate::toolkit::{self, Done, Poll, Target, Task, Wake, WriteFlow};
use crate::ui::UiAction;
use text::T;

pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        Menu = "Watermark, header and footer…", "Vodeni žig, zaglavlje i podnožje…";
        Title = "Stamp pages", "Označavanje stranica";
        Kind = "Kind", "Vrsta";
        Watermark = "Watermark", "Vodeni žig";
        Background = "Background", "Pozadina";
        HeaderFooter = "Header and footer", "Zaglavlje i podnožje";
        PageNumbers = "Page numbers", "Brojevi stranica";
        Bates = "Bates numbers", "Batesovi brojevi";
        Remove = "Remove stamps", "Uklanjanje oznaka";
        Source = "Source", "Izvor";
        SrcText = "Text", "Tekst";
        SrcImage = "Image", "Slika";
        SrcPage = "PDF page", "Stranica PDF-a";
        SrcColor = "Colour", "Boja";
        Text = "Text", "Tekst";
        Font = "Font", "Font";
        Bold = "Bold", "Podebljano";
        Italic = "Italic", "Kurziv";
        FontSize = "Size", "Veličina";
        Color = "Colour", "Boja";
        Opacity = "Opacity", "Neprozirnost";
        Rotation = "Rotation", "Zakret";
        Scale = "Scale", "Mjerilo";
        ScaleHint = "% of the page width (image, page) or of the size (text)", "% širine stranice (slika, stranica) ili veličine (tekst)";
        Position = "Position", "Položaj";
        AnchorTopLeft = "Top left", "Gore lijevo";
        AnchorTop = "Top", "Gore";
        AnchorTopRight = "Top right", "Gore desno";
        AnchorLeft = "Left", "Lijevo";
        AnchorCenter = "Centre", "Sredina";
        AnchorRight = "Right", "Desno";
        AnchorBottomLeft = "Bottom left", "Dolje lijevo";
        AnchorBottom = "Bottom", "Dolje";
        AnchorBottomRight = "Bottom right", "Dolje desno";
        Offset = "Offset", "Pomak";
        Tile = "Repeat over the page, spaced", "Ponavljaj po stranici, razmak";
        AsLayer = "Add as a layer (viewers can hide it)", "Dodaj kao sloj (preglednici ga mogu sakriti)";
        Over = "Over the content", "Iznad sadržaja";
        Under = "Under the content", "Ispod sadržaja";
        Pages = "Pages", "Stranice";
        All = "All", "Sve";
        Odd = "Odd", "Neparne";
        Even = "Even", "Parne";
        Choose = "Choose…", "Odaberi…";
        NoFile = "No file chosen", "Datoteka nije odabrana";
        PageNo = "Page", "Stranica";
        Header = "Header", "Zaglavlje";
        Footer = "Footer", "Podnožje";
        LeftSlot = "Left", "Lijevo";
        CentreSlot = "Centre", "Sredina";
        RightSlot = "Right", "Desno";
        Insert = "Insert", "Umetni";
        TokPage = "Page", "Stranica";
        TokPages = "Pages", "Ukupno";
        TokLabel = "Label", "Oznaka";
        TokDate = "Date", "Datum";
        TokFile = "File name", "Naziv datoteke";
        TokBates = "Bates", "Bates";
        DateFormat = "Date format", "Oblik datuma";
        DateHint = "%d.%m.%Y: day, month, year", "%d.%m.%Y: dan, mjesec, godina";
        Margins = "Margins", "Margine";
        Start = "Start at", "Počni od";
        Format = "Format", "Oblik";
        Prefix = "Prefix", "Prefiks";
        Suffix = "Suffix", "Sufiks";
        Digits = "Digits", "Znamenke";
        Files = "Files, in order", "Datoteke, redom";
        AddFiles = "Add files…", "Dodaj datoteke…";
        RemoveFile = "Remove", "Ukloni";
        BatesIntro = "The numbers go on from file to file; the stamped files are written into a folder you choose.", "Brojevi se nastavljaju iz datoteke u datoteku; označene datoteke zapisuju se u mapu koju odaberete.";
        SameFolder = "Choose another folder than the one the files are in.", "Odaberite drugu mapu, ne onu u kojoj su datoteke.";
        Found = "Stamps added by Velor in this document:", "Oznake koje je Velor dodao ovom dokumentu:";
        Searching = "Looking for stamps…", "Tražim oznake…";
        NoneFound = "This document has no stamps added by Velor.", "Ovaj dokument nema oznaka koje je dodao Velor.";
        // {0}: a kind of stamp, {1}: pages.
        FoundLine = "{0}: on {1}", "{0}: na {1}";
        Preview = "Preview of page {0}", "Pregled stranice {0}";
        PreviewWorking = "Making the preview…", "Izrađujem pregled…";
        PreviewFailed = "No preview.", "Nema pregleda.";
        Apply = "Apply", "Primijeni";
        RemoveSelected = "Remove", "Ukloni";
        NextBates = "The next Bates number is {0}.", "Sljedeći Batesov broj je {0}.";
        BadNumber = "Enter a number.", "Upišite broj.";
        NeedSource = "Choose the file of the stamp.", "Odaberite datoteku oznake.";
        Filter = "PDF documents", "PDF dokumenti";
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Watermark,
    Background,
    HeaderFooter,
    PageNumbers,
    Bates,
    Remove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Src {
    Text,
    Image,
    Page,
    Color,
}

const ANCHORS: [[Anchor; 3]; 3] = [
    [Anchor::TopLeft, Anchor::Top, Anchor::TopRight],
    [Anchor::Left, Anchor::Center, Anchor::Right],
    [Anchor::BottomLeft, Anchor::Bottom, Anchor::BottomRight],
];

/// The names of [`ANCHORS`], cell by cell (for screen readers and tooltips).
const ANCHOR_NAMES: [[T; 3]; 3] = [
    [T::AnchorTopLeft, T::AnchorTop, T::AnchorTopRight],
    [T::AnchorLeft, T::AnchorCenter, T::AnchorRight],
    [T::AnchorBottomLeft, T::AnchorBottom, T::AnchorBottomRight],
];

/// Where a watermark sits: a small page with nine dots, the chosen one
/// filled. Every dot is its own radio button for screen readers.
fn anchor_picker(ui: &mut egui::Ui, anchor: &mut Anchor) {
    use crate::theme::{FIELD_BG, FIELD_EDGE, HOVER, RADIUS_SM, TEXT};
    const CELL: f32 = 20.0;
    let (outer, _) = ui.allocate_exact_size(Vec2::splat(CELL * 3.0 + 4.0), egui::Sense::hover());
    if ui.is_rect_visible(outer) {
        ui.painter().rect(outer, CornerRadius::same(RADIUS_SM), *FIELD_BG, Stroke::new(1.0, *FIELD_EDGE), StrokeKind::Inside);
    }
    let enabled = ui.is_enabled();
    for (r, row) in ANCHORS.iter().enumerate() {
        for (c, &a) in row.iter().enumerate() {
            let cell = Rect::from_min_size(outer.min + Vec2::new(2.0 + c as f32 * CELL, 2.0 + r as f32 * CELL), Vec2::splat(CELL));
            let resp = ui.interact(cell, Id::unique(("pdfrust-stamp-anchor", r, c)), egui::Sense::click());
            if resp.clicked() {
                *anchor = a;
            }
            let on = *anchor == a;
            let hot = enabled && (resp.hovered() || resp.has_focus());
            let hov = crate::motion::hover_t(ui, resp.id, hot);
            if ui.is_rect_visible(cell) {
                let p = ui.painter();
                if hov > 0.0 {
                    p.rect_filled(cell.shrink(1.0), CornerRadius::same(4), HOVER.gamma_multiply(hov));
                }
                if on {
                    p.circle_filled(cell.center(), 5.0, if enabled { *ACCENT } else { *TEXT_DIM });
                } else {
                    p.circle_stroke(cell.center(), 3.5, Stroke::new(1.2, crate::motion::mix(TEXT_DIM, TEXT, hov)));
                }
            }
            let name = ANCHOR_NAMES[r][c].get();
            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, enabled, on, name));
            resp.on_hover_text(name);
        }
    }
}

/// Every setting of the dialog.
#[derive(Debug, Clone, PartialEq)]
struct Form {
    kind: Kind,
    src: Src,
    text: String,
    family: FontFamily,
    bold: bool,
    italic: bool,
    size: f64,
    color: [f32; 3],
    opacity: f32,
    rotation: f64,
    /// Percent.
    scale: f64,
    anchor: Anchor,
    /// Millimetres.
    margin: f64,
    offset: (f64, f64),
    tile: bool,
    tile_gap: f64,
    over: bool,
    /// A watermark in a layer of its own (an optional content group).
    layer: bool,
    file: Option<PathBuf>,
    file_page: usize,
    parity: Parity,
    range: String,
    slots: [String; 6],
    date_format: String,
    /// Millimetres: top, right, bottom, left.
    margins: [f64; 4],
    start: u64,
    template: String,
    slot: usize,
    prefix: String,
    suffix: String,
    digits: usize,
    bates_start: u64,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            kind: Kind::Watermark,
            src: Src::Text,
            text: "CONFIDENTIAL".into(),
            family: FontFamily::Helvetica,
            bold: true,
            italic: false,
            size: 60.0,
            color: [0.5, 0.5, 0.5],
            opacity: 0.3,
            rotation: 45.0,
            scale: 100.0,
            anchor: Anchor::Center,
            margin: 12.0,
            offset: (0.0, 0.0),
            tile: false,
            tile_gap: 30.0,
            over: true,
            layer: false,
            file: None,
            file_page: 1,
            parity: Parity::All,
            range: String::new(),
            slots: Default::default(),
            date_format: "%d.%m.%Y".into(),
            margins: [8.5, 12.7, 8.5, 12.7],
            start: 1,
            template: "{page} / {pages}".into(),
            slot: 4,
            prefix: String::new(),
            suffix: String::new(),
            digits: 6,
            bates_start: 1,
        }
    }
}

const MM: f64 = crate::page_boxes::MM;

/// The local date and time (the date token).
fn local_now() -> StampDate {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct SystemTime {
            year: u16,
            month: u16,
            dow: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            ms: u16,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetLocalTime(t: *mut SystemTime);
        }
        let mut t = SystemTime::default();
        // SAFETY: a plain out-parameter struct of the documented layout.
        unsafe { GetLocalTime(&mut t) };
        StampDate {
            year: i64::from(t.year),
            month: i64::from(t.month),
            day: i64::from(t.day),
            hour: i64::from(t.hour),
            minute: i64::from(t.minute),
            second: i64::from(t.second),
        }
    }
    #[cfg(not(windows))]
    StampDate::now_utc()
}

impl Form {
    /// The library's further settings: a watermark's layer (named
    /// "Watermark" in the interface language) when asked for.
    fn options(&self) -> StampOptions {
        StampOptions { total_pages: None, layer: (self.kind == Kind::Watermark && self.layer).then(|| T::Watermark.get().to_owned()) }
    }

    fn style(&self) -> TextStyle {
        TextStyle { font: StampFont { family: self.family, bold: self.bold, italic: self.italic }, size: self.size.max(1.0), color: self.color }
    }

    /// The pages to stamp (`None` in `pages`: every page).
    fn select(&self, count: usize) -> Result<PageSelect, String> {
        let pages = if self.range.trim().is_empty() { None } else { Some(toolkit::pages(&self.range, count)?) };
        Ok(PageSelect { pages, parity: self.parity })
    }

    fn source(&self) -> Result<StampSource, String> {
        Ok(match self.src {
            Src::Text => StampSource::Text { text: self.text.replace("\\n", "\n"), style: self.style() },
            Src::Image => StampSource::Image(self.file.clone().ok_or_else(|| T::NeedSource.get().to_owned())?),
            Src::Page => StampSource::Page { file: self.file.clone().ok_or_else(|| T::NeedSource.get().to_owned())?, page: self.file_page.saturating_sub(1) },
            Src::Color => StampSource::Color(self.color),
        })
    }

    fn watermark(&self, pages: PageSelect) -> Result<Watermark, String> {
        let source = match self.src {
            Src::Color => StampSource::Text { text: self.text.clone(), style: self.style() },
            _ => self.source()?,
        };
        let text = matches!(source, StampSource::Text { .. });
        Ok(Watermark {
            source,
            over: self.over,
            opacity: self.opacity,
            rotation: self.rotation,
            // Text: times its size; a picture: part of the page's width.
            scale: if text { self.scale / 100.0 } else { (self.scale / 100.0).clamp(0.01, 10.0) },
            anchor: self.anchor,
            margin: self.margin * MM,
            offset: (self.offset.0 * MM, self.offset.1 * MM),
            tile: self.tile.then_some((self.tile_gap * MM, self.tile_gap * MM)),
            pages,
        })
    }

    fn header_footer(&self, pages: PageSelect, file: &Path) -> HeaderFooter {
        let slot = |s: &String| (!s.trim().is_empty()).then(|| s.clone());
        let mut hf = HeaderFooter {
            header: [slot(&self.slots[0]), slot(&self.slots[1]), slot(&self.slots[2])],
            footer: [slot(&self.slots[3]), slot(&self.slots[4]), slot(&self.slots[5])],
            style: TextStyle { size: self.size.clamp(4.0, 72.0), ..self.style() },
            margins: (self.margins[0] * MM, self.margins[1] * MM, self.margins[2] * MM, self.margins[3] * MM),
            pages,
            start: self.start,
            date: Some(local_now()),
            date_format: self.date_format.clone(),
            file_name: Some(toolkit::file_name(file)),
            bates: None,
        };
        match self.kind {
            Kind::PageNumbers => {
                hf.header = [None, None, None];
                hf.footer = [None, None, None];
                let t = Some(self.template.clone());
                if self.slot < 3 {
                    hf.header[self.slot] = t;
                } else {
                    hf.footer[self.slot - 3] = t;
                }
            }
            Kind::Bates => {
                hf.bates = Some(Bates { prefix: self.prefix.clone(), suffix: self.suffix.clone(), digits: self.digits.clamp(1, 12), start: self.bates_start });
                hf.header = [None, None, None];
                hf.footer = [None, None, None];
                if self.slot < 3 {
                    hf.header[self.slot] = Some("{bates}".into());
                } else {
                    hf.footer[self.slot - 3] = Some("{bates}".into());
                }
            }
            _ => {}
        }
        hf
    }
}

/// The numbers page `page` gets when the whole `count`-page document is
/// stamped as `form` says, for its preview (stamped alone, as a copy).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PreviewNumbers {
    /// The selection (range, odd / even) includes the page.
    stamped: bool,
    /// Its `{page}`: numbered from `start` at the first stamped page.
    page: u64,
    /// Its Bates number: `bates_start` counted up over the stamped pages.
    bates: u64,
    /// `{pages}`: the number of the document's last page, counted the
    /// same way (as `pdfrust_edit::add_header_footer_ex` counts it).
    total: u64,
}

/// The pages `sel` stamps in a document of `count` pages, ascending (as
/// `pdfrust_edit` picks them).
fn stamped_pages(sel: &PageSelect, count: usize) -> Vec<usize> {
    let mut v: Vec<usize> = match &sel.pages {
        Some(p) => p.iter().copied().filter(|&p| p < count).collect(),
        None => (0..count).collect(),
    };
    v.sort_unstable();
    v.dedup();
    v.retain(|p| match sel.parity {
        Parity::All => true,
        Parity::Odd => p % 2 == 0,
        Parity::Even => p % 2 == 1,
    });
    v
}

fn preview_numbers(form: &Form, sel: &PageSelect, count: usize, page: usize) -> PreviewNumbers {
    let pages = stamped_pages(sel, count);
    let first = pages.first().copied().unwrap_or(0);
    let at = pages.iter().position(|&p| p == page);
    PreviewNumbers {
        stamped: at.is_some(),
        page: form.start + page.saturating_sub(first) as u64,
        bates: form.bates_start + at.unwrap_or(0) as u64,
        total: form.start + count.saturating_sub(1 + first) as u64,
    }
}

/// Write `form`'s stamp on `doc` into `out` (`more`: the layer, a
/// preview's page count).
#[allow(clippy::too_many_arguments)]
fn stamp(
    form: &Form,
    doc: Doc,
    pages: PageSelect,
    more: &StampOptions,
    out: &Path,
    opts: &Options,
    output: &pdfrust_edit::Output,
    p: &Progress,
) -> Result<Done, pdfrust_edit::ProcessError> {
    let err = |e: String| pdfrust_edit::EditError::Open { path: doc.path().to_path_buf(), reason: e };
    let file = doc.path().to_path_buf();
    let o = match form.kind {
        Kind::Watermark => {
            let wm = form.watermark(pages).map_err(err)?;
            pdfrust_edit::add_watermark_ex(doc, &wm, more, out, opts, output, p)?
        }
        Kind::Background => {
            let src = form.source().map_err(err)?;
            pdfrust_edit::add_background_ex(doc, &src, form.opacity, &pages, more, out, opts, output, p)?
        }
        Kind::HeaderFooter | Kind::PageNumbers | Kind::Bates => {
            let hf = form.header_footer(pages, &file);
            pdfrust_edit::add_header_footer_ex(doc, &hf, more, out, opts, output, p)?
        }
        Kind::Remove => unreachable!("removing is not a stamp"),
    };
    let mut d = Done::of(&o.outcome).note(o.missing_glyphs, toolkit::text::T::MissingGlyphs.get());
    if let Some(n) = o.next_bates.filter(|_| form.kind == Kind::Bates) {
        d.notes.push(T::NextBates.fill(&[&n]));
    }
    Ok(d)
}

enum Preview {
    None,
    Working(u64, Task<Result<Arc<pdfrust_scene::Document>, String>>),
    Ready(u64, Box<Thumbs>),
    Failed(u64),
}

enum Pick {
    Source(Task<Option<PathBuf>>),
    Files(Task<Option<Vec<PathBuf>>>),
}

pub struct StampDialog {
    path: PathBuf,
    count: usize,
    page: usize,
    form: Form,
    texts: Vec<String>,
    focused_slot: usize,
    bates_files: Vec<PathBuf>,
    preview: Preview,
    preview_only: bool,
    /// When the settings last changed (the preview waits a moment).
    changed_at: f64,
    last_key: u64,
    pick: Option<Pick>,
    found: Option<Task<Vec<(StampKind, Vec<usize>)>>>,
    stamps: Option<Vec<(StampKind, Vec<usize>, bool)>>,
    flow: WriteFlow,
    done: Option<Done>,
    password: Option<String>,
    /// Warnings of a write over the open file (shown once it is shown again).
    notes: Vec<String>,
}

impl StampDialog {
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    pub fn new(doc: &DocCtx, password: Option<&str>) -> Self {
        Self {
            path: doc.path.clone(),
            count: doc.count,
            page: doc.page,
            form: Form::default(),
            texts: vec![String::new(); 16],
            focused_slot: 4,
            bates_files: vec![doc.path.clone()],
            preview: Preview::None,
            preview_only: false,
            changed_at: 0.0,
            last_key: 0,
            pick: None,
            found: None,
            stamps: None,
            flow: WriteFlow::new(password).offer_web_view(),
            done: None,
            password: password.map(str::to_owned),
            notes: Vec::new(),
        }
    }

    fn key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        format!("{:?}{}", self.form, self.page).hash(&mut h);
        h.finish()
    }

    /// The dialog for this frame; `false` when it closed.
    pub fn show(&mut self, ctx: &egui::Context, doc: &DocCtx, wake: &Wake, actions: &mut Vec<UiAction>) -> bool {
        self.page = doc.page.min(self.count.saturating_sub(1));
        if let Some(d) = self.flow.poll(wake) {
            if d.over.is_some() {
                // Shown again as saved; what there is to say comes after.
                actions.push(UiAction::Reload);
                self.notes = d.notes;
                return false;
            }
            self.done = Some(d);
        }
        self.poll(ctx, wake);
        let mut close = false;
        let r = egui::Modal::new(Id::unique("pdfrust-stamp-dialog")).frame(toolkit::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(toolkit::dialog_width(ctx, if self.done.is_some() { 420.0 } else { 764.0 }));
            ui.spacing_mut().item_spacing.y = 6.0;
            toolkit::heading(ui, T::Title.get(), "");
            if let Some(d) = self.done.clone() {
                close = toolkit::done_ui(ui, &d, actions);
                return;
            }
            let reviewing = !self.flow.idle() || self.flow.pending_label().is_some();
            if self.form.kind == Kind::Remove || reviewing {
                self.preview_only = false;
                toolkit::scroll(ui, "stamp-review", toolkit::form_height(ui).min(540.0), |ui| {
                    if !reviewing {
                        self.fields(ui, wake);
                    }
                    self.flow.status_ui(ui);
                });
            } else {
                self.preview_only = toolkit::preview_form(ui, "stamp", 480.0, 540.0, self.preview_only, |ui, pane| match pane {
                    toolkit::PreviewPane::Options => {
                        self.fields(ui, wake);
                        self.flow.status_ui(ui);
                    }
                    toolkit::PreviewPane::Preview(size) => self.preview_ui(ui, size),
                });
            }
            toolkit::button_row(ui, |ui| {
                if !self.flow.buttons(ui, wake) {
                    if let Some(l) = self.flow.pending_label() {
                        if toolkit::primary(ui, l).clicked() {
                            self.flow.proceed(wake);
                        }
                    } else {
                        match self.form.kind {
                            Kind::Bates => {
                                if toolkit::primary(ui, toolkit::text::T::SaveAs.get().trim_end_matches('…')).clicked() {
                                    self.start(wake, false);
                                }
                            }
                            Kind::Remove => {
                                let any = self.stamps.as_ref().is_some_and(|s| s.iter().any(|x| x.2));
                                if ui.add_enabled_ui(any, |ui| toolkit::primary(ui, T::RemoveSelected.get())).inner.clicked() {
                                    self.start(wake, true);
                                }
                                if ui.add_enabled(any, egui::Button::new(toolkit::text::T::SaveAs.get())).clicked() {
                                    self.start(wake, false);
                                }
                            }
                            _ => {
                                if toolkit::primary(ui, T::Apply.get()).clicked() {
                                    self.start(wake, true);
                                }
                                if ui.button(toolkit::text::T::SaveAs.get()).clicked() {
                                    self.start(wake, false);
                                }
                            }
                        }
                    }
                    if ui.button(PT::Cancel.get()).clicked() {
                        close = true;
                    }
                }
            });
        });
        if r.should_close() && !self.flow.busy() && self.pick.is_none() {
            close = true;
        }
        !close
    }

    fn poll(&mut self, ctx: &egui::Context, wake: &Wake) {
        let now = ctx.input(|i| i.time);
        let key = self.key();
        if key != self.last_key {
            self.last_key = key;
            self.changed_at = now;
        }
        match &mut self.preview {
            Preview::Working(k, t) => match t.poll() {
                Poll::Pending => {}
                Poll::Done(Ok(d)) => {
                    let mut th = Thumbs::new();
                    th.set_document(Some(d), 0);
                    self.preview = Preview::Ready(*k, Box::new(th));
                }
                Poll::Done(Err(_)) | Poll::Lost => self.preview = Preview::Failed(*k),
            },
            Preview::Ready(_, t) => {
                // Narrow windows can show the form without painting the
                // preview. The thumbnail must still be requested and settled.
                t.want(0);
                t.poll(ctx);
            }
            _ => {}
        }
        let shown = match &self.preview {
            Preview::Working(k, _) | Preview::Ready(k, _) | Preview::Failed(k) => Some(*k),
            Preview::None => None,
        };
        let working = matches!(self.preview, Preview::Working(..));
        if self.form.kind != Kind::Remove && shown != Some(key) && !working {
            if shown.is_none() || now - self.changed_at > 0.35 {
                self.start_preview(wake, key);
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(120));
            }
        }
        let waiting = match &self.preview {
            Preview::Ready(_, t) => t.get(0).is_none(),
            _ => working,
        };
        if waiting {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
        // File dialogs.
        match &mut self.pick {
            Some(Pick::Source(t)) => {
                if let Poll::Done(r) = t.poll() {
                    if let Some(p) = r {
                        self.form.file = Some(p);
                    }
                    self.pick = None;
                }
            }
            Some(Pick::Files(t)) => {
                if let Poll::Done(r) = t.poll() {
                    self.bates_files.extend(r.unwrap_or_default());
                    self.pick = None;
                }
            }
            None => {}
        }
        // The stamps of the document, for "Remove".
        if self.form.kind == Kind::Remove && self.stamps.is_none() && self.found.is_none() {
            let path = self.path.clone();
            let pw = self.password.clone();
            self.found = Task::spawn(wake, "pdfrust-find-stamps", move |_| {
                let Ok(doc) = Doc::open_with(&path, pw.as_deref()) else { return Vec::new() };
                let mut by: Vec<(StampKind, Vec<usize>)> = Vec::new();
                for f in pdfrust_edit::find_stamps(&doc) {
                    match by.iter_mut().find(|b| b.0 == f.kind) {
                        Some(b) => {
                            if b.1.last() != Some(&f.page) {
                                b.1.push(f.page);
                            }
                        }
                        None => by.push((f.kind, vec![f.page])),
                    }
                }
                by
            });
        }
        if let Some(t) = &mut self.found {
            match t.poll() {
                Poll::Pending => {}
                Poll::Done(v) => {
                    self.stamps = Some(v.into_iter().map(|(k, p)| (k, p, true)).collect());
                    self.found = None;
                }
                Poll::Lost => {
                    self.stamps = Some(Vec::new());
                    self.found = None;
                }
            }
        }
    }

    /// The page in view, copied and stamped, into a temporary file.
    fn start_preview(&mut self, wake: &Wake, key: u64) {
        let (path, page, pw) = (self.path.clone(), self.page, self.password.clone());
        let pages = match self.form.select(self.count) {
            Ok(s) => s,
            Err(_) => PageSelect::all(),
        };
        // The one-page copy is numbered as the page is in the whole
        // document: its `{page}`, Bates number and `{pages}`.
        let n = preview_numbers(&self.form, &pages, self.count, page);
        let stamped = n.stamped;
        let more = StampOptions { total_pages: Some(n.total), ..self.form.options() };
        let mut form = self.form.clone();
        form.start = n.page;
        form.bates_start = n.bates;
        let t = Task::spawn(wake, "pdfrust-stamp-preview", move |p| {
            let opts = Options { password: pw, ..Options::default() };
            let one = toolkit::temp_file("stamp-page", "pdf");
            let out = toolkit::temp_file("stamp-preview", "pdf");
            let doc = Doc::open_with(&path, opts.password.as_deref()).map_err(|e| e.to_string())?;
            pdfrust_edit::extract_doc(doc, &[page], &one, &opts, p).map_err(|e| e.to_string())?;
            let shown = if stamped {
                let doc = Doc::open(&one).map_err(|e| e.to_string())?;
                // (The copy keeps the file name for the file name token.)
                let mut f = form.clone();
                f.slots = f.slots.map(|s| s.replace("{file}", &toolkit::file_name(&path)));
                stamp(&f, doc, PageSelect::all(), &more, &out, &Options::default(), &pdfrust_edit::Output::default(), p).map_err(|e| e.to_string())?;
                let _ = std::fs::remove_file(&one);
                out
            } else {
                one
            };
            // Read into memory: the temporary file goes right away.
            let bytes = std::fs::read(&shown).map_err(|e| e.to_string())?;
            let _ = std::fs::remove_file(&shown);
            pdfrust_scene::Document::from_bytes(Arc::new(bytes)).map_err(|e| e.to_string())
        });
        if let Some(t) = t {
            self.preview = Preview::Working(key, t);
        }
    }

    fn preview_ui(&mut self, ui: &mut egui::Ui, size: Vec2) {
        ui.add(egui::Label::new(RichText::new(T::Preview.fill(&[&(self.page + 1)])).color(*TEXT_DIM)).selectable(false));
        let (rect, _) = ui.allocate_exact_size(Vec2::new(size.x, (size.y - 30.0).clamp(40.0, 340.0)), egui::Sense::hover());
        let p = ui.painter();
        match &self.preview {
            Preview::Ready(_, t) => match t.get(0) {
                Some(tex) => {
                    let [w, h] = tex.size();
                    let s = (rect.width() / w as f32).min(rect.height() / h as f32);
                    let r = Rect::from_center_size(rect.center(), Vec2::new(w as f32, h as f32) * s);
                    p.image(tex.id(), r, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), egui::Color32::WHITE);
                    p.rect_stroke(r, CornerRadius::ZERO, Stroke::new(1.0, *PAGE_EDGE), StrokeKind::Outside);
                }
                None => {
                    p.rect_filled(rect.shrink(20.0), CornerRadius::ZERO, *PLACEHOLDER);
                }
            },
            Preview::Failed(_) => {
                p.text(rect.center(), egui::Align2::CENTER_CENTER, T::PreviewFailed.get(), egui::FontId::proportional(crate::theme::LABEL), *TEXT_DIM);
            }
            _ => {
                p.rect_filled(rect.shrink(20.0), CornerRadius::ZERO, *PLACEHOLDER);
                p.text(rect.center(), egui::Align2::CENTER_CENTER, T::PreviewWorking.get(), egui::FontId::proportional(crate::theme::LABEL), *TEXT_DIM);
            }
        }
    }

    fn fields(&mut self, ui: &mut egui::Ui, wake: &Wake) {
        let w = 110.0;
        let f = &mut self.form;
        ui.horizontal(|ui| {
            toolkit::label(ui, T::Kind.get(), w);
            let name = |k: Kind| match k {
                Kind::Watermark => T::Watermark.get(),
                Kind::Background => T::Background.get(),
                Kind::HeaderFooter => T::HeaderFooter.get(),
                Kind::PageNumbers => T::PageNumbers.get(),
                Kind::Bates => T::Bates.get(),
                Kind::Remove => T::Remove.get(),
            };
            ComboBox::from_id_salt("pdfrust-stamp-kind").width(220.0).selected_text(name(f.kind)).show_ui(ui, |ui| {
                for k in [Kind::Watermark, Kind::Background, Kind::HeaderFooter, Kind::PageNumbers, Kind::Bates, Kind::Remove] {
                    ui.selectable_value(&mut f.kind, k, name(k));
                }
            });
        });
        ui.separator();
        match f.kind {
            Kind::Watermark | Kind::Background => {
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Source.get(), w);
                    // Colour is only a background source. Keep a valid selection
                    // and show the text controls when returning to Watermark.
                    if f.kind == Kind::Watermark {
                        if f.src == Src::Color {
                            f.src = Src::Text;
                        }
                        ui.radio_value(&mut f.src, Src::Text, T::SrcText.get());
                    } else {
                        if f.src == Src::Text {
                            f.src = Src::Color;
                        }
                        ui.radio_value(&mut f.src, Src::Color, T::SrcColor.get());
                    }
                    ui.radio_value(&mut f.src, Src::Image, T::SrcImage.get());
                    ui.radio_value(&mut f.src, Src::Page, T::SrcPage.get());
                });
                match f.src {
                    Src::Text => {
                        ui.horizontal(|ui| {
                            toolkit::label(ui, T::Text.get(), w);
                            toolkit::text_field(ui, &mut f.text, "", 260.0);
                        });
                        font_ui(ui, f, w, &mut self.texts);
                    }
                    Src::Image | Src::Page => {
                        ui.horizontal(|ui| {
                            toolkit::label(ui, "", w);
                            if ui.button(T::Choose.get()).clicked() && self.pick.is_none() {
                                let image = f.src == Src::Image;
                                let dir = self.path.parent().map(Path::to_path_buf);
                                self.pick = Task::spawn(wake, "pdfrust-tool-dialog", move |_| {
                                    if image {
                                        toolkit::open_dialog(T::Choose.get(), toolkit::text::T::ImagesFilter.get(), toolkit::IMAGES, dir)
                                    } else {
                                        toolkit::open_dialog(T::Choose.get(), T::Filter.get(), toolkit::PDF, dir)
                                    }
                                })
                                .map(Pick::Source);
                            }
                            let name = f.file.as_deref().map_or_else(|| T::NoFile.get().to_owned(), toolkit::file_name);
                            ui.add(egui::Label::new(name).truncate());
                        });
                        if f.src == Src::Page {
                            ui.horizontal(|ui| {
                                toolkit::label(ui, T::PageNo.get(), w);
                                ui.add(egui::DragValue::new(&mut f.file_page).range(1..=100_000));
                            });
                        }
                    }
                    Src::Color => {
                        ui.horizontal(|ui| {
                            toolkit::label(ui, T::Color.get(), w);
                            ui.color_edit_button_rgb(&mut f.color);
                        });
                    }
                }
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Opacity.get(), w);
                    ui.add(egui::Slider::new(&mut f.opacity, 0.05..=1.0).custom_formatter(|v, _| crate::l10n::percent(v * 100.0)));
                });
                if f.kind == Kind::Watermark {
                    ui.horizontal(|ui| {
                        toolkit::label(ui, T::Rotation.get(), w);
                        ui.add(egui::Slider::new(&mut f.rotation, -180.0..=180.0).suffix("°"));
                    });
                    ui.horizontal(|ui| {
                        toolkit::label(ui, T::Scale.get(), w);
                        ui.add(egui::DragValue::new(&mut f.scale).range(1.0..=1000.0).suffix(" %")).on_hover_text(T::ScaleHint.get());
                    });
                    ui.horizontal(|ui| {
                        toolkit::label(ui, T::Position.get(), w);
                        anchor_picker(ui, &mut f.anchor);
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(T::Offset.get());
                                ui.add(egui::DragValue::new(&mut f.offset.0).speed(0.5).suffix(" mm"));
                                ui.add(egui::DragValue::new(&mut f.offset.1).speed(0.5).suffix(" mm"));
                            });
                            ui.horizontal(|ui| {
                                ui.label(T::Margins.get());
                                ui.add(egui::DragValue::new(&mut f.margin).range(0.0..=200.0).speed(0.5).suffix(" mm"));
                            });
                        });
                    });
                    ui.horizontal(|ui| {
                        toolkit::label(ui, "", w);
                        ui.checkbox(&mut f.tile, T::Tile.get());
                        ui.add_enabled(f.tile, egui::DragValue::new(&mut f.tile_gap).range(0.0..=500.0).suffix(" mm"));
                    });
                    if f.kind == Kind::Watermark {
                        ui.horizontal(|ui| {
                            toolkit::label(ui, "", w);
                            ui.checkbox(&mut f.layer, T::AsLayer.get());
                        });
                    }
                    ui.horizontal(|ui| {
                        toolkit::label(ui, "", w);
                        ui.radio_value(&mut f.over, true, T::Over.get());
                        ui.radio_value(&mut f.over, false, T::Under.get());
                    });
                }
                pages_ui(ui, f, w);
            }
            Kind::HeaderFooter => {
                egui::Grid::new("pdfrust-stamp-slots").num_columns(4).spacing([6.0, 6.0]).show(ui, |ui| {
                    ui.label("");
                    for l in [T::LeftSlot, T::CentreSlot, T::RightSlot] {
                        ui.label(RichText::new(l.get()).color(*TEXT_DIM));
                    }
                    ui.end_row();
                    for (row, label) in [(0, T::Header), (1, T::Footer)] {
                        ui.label(RichText::new(label.get()).color(*TEXT_DIM));
                        for c in 0..3 {
                            let k = row * 3 + c;
                            let r = toolkit::text_field(ui, &mut f.slots[k], "", 120.0);
                            if r.has_focus() || r.gained_focus() {
                                self.focused_slot = k;
                            }
                        }
                        ui.end_row();
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    toolkit::label(ui, T::Insert.get(), w);
                    for (t, tok) in [
                        (T::TokPage, "{page}"),
                        (T::TokPages, "{pages}"),
                        (T::TokLabel, "{label}"),
                        (T::TokDate, "{date}"),
                        (T::TokFile, "{file}"),
                    ] {
                        if ui.small_button(t.get()).on_hover_text(tok).clicked() {
                            f.slots[self.focused_slot.min(5)].push_str(tok);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::DateFormat.get(), w);
                    toolkit::text_field(ui, &mut f.date_format, "", 100.0).on_hover_text(T::DateHint.get());
                    ui.add(egui::Label::new(RichText::new(local_now().format(&f.date_format)).color(*TEXT_DIM)).selectable(false));
                });
                font_ui(ui, f, w, &mut self.texts);
                margins_ui(ui, f, w);
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Start.get(), w);
                    ui.add(egui::DragValue::new(&mut f.start).range(0..=1_000_000));
                });
                pages_ui(ui, f, w);
            }
            Kind::PageNumbers => {
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Format.get(), w);
                    toolkit::text_field(ui, &mut f.template, "", 160.0);
                });
                slot_ui(ui, f, w);
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Start.get(), w);
                    ui.add(egui::DragValue::new(&mut f.start).range(0..=1_000_000));
                });
                font_ui(ui, f, w, &mut self.texts);
                margins_ui(ui, f, w);
                pages_ui(ui, f, w);
            }
            Kind::Bates => {
                toolkit::dim(ui, T::BatesIntro.get());
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Prefix.get(), w);
                    toolkit::text_field(ui, &mut f.prefix, "", 90.0);
                    ui.label(T::Suffix.get());
                    toolkit::text_field(ui, &mut f.suffix, "", 70.0);
                });
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Digits.get(), w);
                    ui.add(egui::DragValue::new(&mut f.digits).range(1..=12));
                    ui.label(T::Start.get());
                    ui.add(egui::DragValue::new(&mut f.bates_start).range(0..=u64::MAX / 2));
                });
                slot_ui(ui, f, w);
                font_ui(ui, f, w, &mut self.texts);
                margins_ui(ui, f, w);
                ui.add(egui::Label::new(RichText::new(T::Files.get()).color(*TEXT_DIM)).selectable(false));
                let mut remove = None;
                egui::Frame::new().stroke(Stroke::new(1.0, *POPUP_EDGE)).corner_radius(CornerRadius::same(6)).inner_margin(egui::Margin::same(4)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for (i, p) in self.bates_files.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.add(egui::Label::new(format!("{}.  {}", i + 1, toolkit::file_name(p))).truncate());
                            if ui.small_button(T::RemoveFile.get()).clicked() {
                                remove = Some(i);
                            }
                        });
                    }
                });
                if let Some(i) = remove {
                    self.bates_files.remove(i);
                }
                if ui.button(T::AddFiles.get()).clicked() && self.pick.is_none() {
                    let dir = self.path.parent().map(Path::to_path_buf);
                    self.pick = Task::spawn(wake, "pdfrust-tool-dialog", move |_| toolkit::open_many_dialog(T::AddFiles.get(), T::Filter.get(), toolkit::PDF, dir)).map(Pick::Files);
                }
            }
            Kind::Remove => match &mut self.stamps {
                None => toolkit::dim(ui, T::Searching.get()),
                Some(s) if s.is_empty() => toolkit::dim(ui, T::NoneFound.get()),
                Some(s) => {
                    toolkit::dim(ui, T::Found.get());
                    for (k, pages, on) in s.iter_mut() {
                        let name = match k {
                            StampKind::Watermark => T::Watermark.get(),
                            StampKind::Background => T::Background.get(),
                            StampKind::HeaderFooter => T::HeaderFooter.get(),
                            StampKind::Bates => T::Bates.get(),
                        };
                        let shown = crate::pagetools::text::N::FilePages.count(pages.len() as u64, &[]);
                        ui.checkbox(on, T::FoundLine.fill(&[&name, &shown])).on_hover_text(pdfrust_edit::describe_pages(pages));
                    }
                }
            },
        }
    }

    fn start(&mut self, wake: &Wake, over: bool) {
        self.preview_only = false;
        self.flow.error = None;
        let form = self.form.clone();
        let path = self.path.clone();
        let select = match form.select(self.count) {
            Ok(s) => s,
            Err(e) => {
                self.flow.error = Some(e);
                return;
            }
        };
        if matches!(form.kind, Kind::Watermark | Kind::Background) {
            if let Err(e) = form.source() {
                self.flow.error = Some(e);
                return;
            }
        }
        let dir = self.path.parent().map(Path::to_path_buf);
        match form.kind {
            Kind::Bates => {
                let files = self.bates_files.clone();
                if files.is_empty() {
                    return;
                }
                let job: toolkit::JobOut = Arc::new(move |out_dir: &Path, opts: &Options, output: &pdfrust_edit::Output, p: &Progress| {
                    let pairs: Vec<(PathBuf, PathBuf)> = files.iter().map(|f| (f.clone(), out_dir.join(f.file_name().unwrap_or_default()))).collect();
                    if pairs.iter().any(|(a, b)| toolkit::same_file(a, b) || a.parent().is_some_and(|d| toolkit::same_file(d, out_dir))) {
                        return Err(pdfrust_edit::EditError::Open { path: out_dir.to_path_buf(), reason: T::SameFolder.get().to_owned() }.into());
                    }
                    let hf = form.header_footer(select.clone(), &files[0]);
                    let outs = pdfrust_edit::bates_number_out(&pairs, &hf, opts, output, p)?;
                    let mut d = Done { files: pairs.iter().map(|x| x.1.clone()).collect(), ..Done::default() };
                    for o in &outs {
                        d.decrypted |= o.outcome.decrypted;
                        d.signatures_removed |= o.outcome.signatures_removed;
                    }
                    let d = d.note(outs.iter().any(|o| o.missing_glyphs), toolkit::text::T::MissingGlyphs.get());
                    let mut d = d;
                    if let Some(n) = outs.last().and_then(|o| o.next_bates) {
                        d.notes.push(T::NextBates.fill(&[&n]));
                    }
                    Ok(d)
                });
                self.flow.start_out(wake, self.bates_files.clone(), Target::AskFolder { dir }, job);
            }
            Kind::Remove => {
                let kinds: Vec<StampKind> = self.stamps.iter().flatten().filter(|s| s.2).map(|s| s.0).collect();
                let job: toolkit::JobOut = Arc::new(move |out: &Path, opts: &Options, output: &pdfrust_edit::Output, p: &Progress| {
                    let doc = Doc::open_with(&path, opts.password.as_deref())?;
                    pdfrust_edit::remove_stamps_out(doc, &kinds, out, opts, output, p).map(|o| Done::of(&o.outcome))
                });
                self.start_target(wake, over, job);
            }
            _ => {
                let job: toolkit::JobOut = Arc::new(move |out: &Path, opts: &Options, output: &pdfrust_edit::Output, p: &Progress| {
                    let doc = Doc::open_with(&path, opts.password.as_deref())?;
                    stamp(&form, doc, select.clone(), &form.options(), out, opts, output, p)
                });
                self.start_target(wake, over, job);
            }
        }
    }

    fn start_target(&mut self, wake: &Wake, over: bool, job: toolkit::JobOut) {
        let target = if over {
            Target::Over(self.path.clone())
        } else {
            Target::AskFile { dir: self.path.parent().map(Path::to_path_buf), name: PT::NameEdited.fill(&[&toolkit::stem(&self.path)]) }
        };
        self.flow.start_out(wake, vec![self.path.clone()], target, job);
    }
}

fn font_ui(ui: &mut egui::Ui, f: &mut Form, w: f32, _texts: &mut [String]) {
    ui.horizontal(|ui| {
        toolkit::label(ui, T::Font.get(), w);
        let name = |x: FontFamily| match x {
            FontFamily::Helvetica => "Helvetica",
            FontFamily::Times => "Times",
            FontFamily::Courier => "Courier",
        };
        ComboBox::from_id_salt("pdfrust-stamp-font").selected_text(name(f.family)).show_ui(ui, |ui| {
            for x in [FontFamily::Helvetica, FontFamily::Times, FontFamily::Courier] {
                ui.selectable_value(&mut f.family, x, name(x));
            }
        });
        ui.checkbox(&mut f.bold, T::Bold.get());
        ui.checkbox(&mut f.italic, T::Italic.get());
    });
    ui.horizontal(|ui| {
        toolkit::label(ui, T::FontSize.get(), w);
        ui.add(egui::DragValue::new(&mut f.size).range(4.0..=400.0).suffix(" pt"));
        ui.label(T::Color.get());
        ui.color_edit_button_rgb(&mut f.color);
    });
}

fn margins_ui(ui: &mut egui::Ui, f: &mut Form, w: f32) {
    ui.horizontal(|ui| {
        toolkit::label(ui, T::Margins.get(), w);
        for (k, l) in [(0, "\u{2191}"), (2, "\u{2193}"), (3, "\u{2190}"), (1, "\u{2192}")] {
            ui.label(l);
            ui.add(egui::DragValue::new(&mut f.margins[k]).range(0.0..=200.0).speed(0.5).suffix(" mm"));
        }
    });
}

fn slot_ui(ui: &mut egui::Ui, f: &mut Form, w: f32) {
    ui.horizontal(|ui| {
        toolkit::label(ui, T::Position.get(), w);
        let name = |s: usize| {
            let (a, b) = if s < 3 { (T::Header, s) } else { (T::Footer, s - 3) };
            format!("{} \u{b7} {}", a.get(), [T::LeftSlot, T::CentreSlot, T::RightSlot][b].get())
        };
        ComboBox::from_id_salt("pdfrust-stamp-slot").width(200.0).selected_text(name(f.slot)).show_ui(ui, |ui| {
            for s in 0..6 {
                ui.selectable_value(&mut f.slot, s, name(s));
            }
        });
    });
}

fn pages_ui(ui: &mut egui::Ui, f: &mut Form, w: f32) {
    ui.horizontal(|ui| {
        toolkit::label(ui, T::Pages.get(), w);
        toolkit::text_field(ui, &mut f.range, T::All.get(), 120.0);
        ui.radio_value(&mut f.parity, Parity::All, T::All.get());
        ui.radio_value(&mut f.parity, Parity::Odd, T::Odd.get());
        ui.radio_value(&mut f.parity, Parity::Even, T::Even.get());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Click the painted labels instead of guessing coordinates. This also
    /// catches a button drawn beyond the window or under a scroll clip.
    fn label_center(output: &egui::FullOutput, label: &str) -> Pos2 {
        output.shapes.iter().find_map(|s| {
            let egui::Shape::Text(t) = &s.shape else { return None };
            let rect = t.visual_bounding_rect();
            (t.galley.text() == label && s.clip_rect.contains_rect(rect)).then(|| rect.center())
        }).unwrap_or_else(|| panic!("missing visible label {label:?}"))
    }

    #[test]
    fn watermark_preview_resize_and_apply() {
        use egui::{Event, PointerButton, RawInput};
        let path = toolkit::temp_file("watermark-ui", "pdf");
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf"), &path).unwrap();
        let doc = DocCtx { path: path.clone(), count: 3, ..Default::default() };
        let ctx = egui::Context::default();
        crate::ui::setup_style(&ctx);
        let wake: Wake = Arc::new(|| {});
        let mut dialog = StampDialog::new(&doc, None);
        let mut actions = Vec::new();
        let mut frame = |size, events| {
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            let raw = RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                dialog.show(ui.ctx(), &doc, &wake, &mut actions);
            });
            out.textures_delta.clear();
            let ready = matches!(&dialog.preview, Preview::Ready(_, thumbs) if thumbs.get(0).is_some());
            (out, ready, actions.contains(&UiAction::Reload))
        };
        let desktop = Vec2::new(2560.0, 1370.0);
        let compact = Vec2::new(560.0, 360.0);
        let click = |pos| [true, false].map(|pressed| {
            let button = Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() };
            vec![Event::PointerMoved(pos), button]
        });
        for i in 0..80 {
            let (out, _, _) = frame(desktop, vec![]);
            if i > 5 {
                label_center(&out, T::Title.get());
                label_center(&out, T::Apply.get());
                label_center(&out, toolkit::text::T::SaveAs.get());
                label_center(&out, PT::Cancel.get());
            }
        }
        for _ in 0..5 {
            frame(compact, vec![]);
        }
        for label in [toolkit::text::T::Preview, toolkit::text::T::Options] {
            let (out, _, _) = frame(compact, vec![]);
            let pos = label_center(&out, label.get());
            for events in click(pos) {
                frame(compact, events);
            }
            if matches!(label, toolkit::text::T::Preview) {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
                loop {
                    let (out, ready, _) = frame(compact, vec![]);
                    label_center(&out, &T::Preview.fill(&[&1]));
                    if ready { break; }
                    assert!(std::time::Instant::now() < deadline, "preview did not render");
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
        let (out, _, _) = frame(compact, vec![]);
        label_center(&out, T::Watermark.get());
        let pos = label_center(&out, T::Apply.get());
        for events in click(pos) {
            frame(compact, events);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while !frame(compact, vec![]).2 {
            assert!(std::time::Instant::now() < deadline, "Apply did not finish");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let stamps = pdfrust_edit::find_stamps(&Doc::open(&path).unwrap());
        assert!(stamps.iter().any(|s| s.kind == StampKind::Watermark));
        crate::file_undo::forget(&path);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn the_form_makes_the_stamps() {
        let mut f = Form::default();
        let wm = f.watermark(PageSelect::all()).unwrap();
        assert!(matches!(wm.source, StampSource::Text { .. }) && wm.over && (wm.scale - 1.0).abs() < 1e-9);
        f.src = Src::Image;
        assert!(f.watermark(PageSelect::all()).is_err(), "no image chosen");
        f.kind = Kind::PageNumbers;
        f.slot = 1;
        let hf = f.header_footer(PageSelect::all(), Path::new("C:/a/b.pdf"));
        assert_eq!(hf.header[1].as_deref(), Some("{page} / {pages}"));
        assert!(hf.footer.iter().all(Option::is_none));
        assert_eq!(hf.file_name.as_deref(), Some("b.pdf"));
        f.kind = Kind::Bates;
        f.slot = 5;
        let hf = f.header_footer(PageSelect::all(), Path::new("b.pdf"));
        assert_eq!(hf.footer[2].as_deref(), Some("{bates}"));
        assert_eq!(hf.bates.as_ref().map(|b| b.digits), Some(6));
        f.range = "2-3".into();
        assert_eq!(f.select(5).unwrap().pages, Some(vec![1, 2]));
        f.range = "9".into();
        assert!(f.select(5).is_err());
        let d = local_now();
        assert!(d.year >= 2024 && (1..=12).contains(&d.month));
    }

    #[test]
    fn a_stamp_is_written_and_found_again() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let out = toolkit::temp_file("stamp-test", "pdf");
        let mut f = Form { text: "Probni žig č".into(), ..Form::default() };
        let d = stamp(&f, Doc::open(&src).unwrap(), PageSelect::all(), &f.options(), &out, &Options::default(), &pdfrust_edit::Output::default(), &Progress::new()).unwrap();
        assert!(d.notes.is_empty(), "č is in the standard fonts: {:?}", d.notes);
        let doc = Doc::open(&out).unwrap();
        assert!(pdfrust_edit::find_stamps(&doc).iter().any(|s| s.kind == StampKind::Watermark));
        drop(doc);
        // Other scripts get a system font (pdfrust-annot's font service);
        // only characters no font has are "?", and the report says so.
        f.text = "日本 \u{10fffd}".into();
        let d = stamp(&f, Doc::open(&src).unwrap(), PageSelect::all(), &f.options(), &out, &Options::default(), &pdfrust_edit::Output::default(), &Progress::new()).unwrap();
        assert!(d.notes.iter().all(|n| n == toolkit::text::T::MissingGlyphs.get()), "{:?}", d.notes);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn a_watermark_layer_and_the_previews_page_count() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let out = toolkit::temp_file("stamp-layer-test", "pdf");
        let mut f = Form::default();
        // Off by default; only a watermark gets a layer.
        assert_eq!(f.options().layer, None);
        f.layer = true;
        assert_eq!(f.options().layer.as_deref(), Some(T::Watermark.get()));
        stamp(&f, Doc::open(&src).unwrap(), PageSelect::all(), &f.options(), &out, &Options::default(), &pdfrust_edit::Output::default(), &Progress::new()).unwrap();
        let doc = pdfrust_scene::Document::from_bytes(Arc::new(std::fs::read(&out).unwrap())).unwrap();
        assert!(doc.layers().layers.iter().any(|l| l.name == T::Watermark.get()), "the watermark is a layer");
        drop(doc);
        f.kind = Kind::Background;
        assert_eq!(f.options().layer, None);
        // `{pages}` in a preview is the document's count, not the copy's.
        f.kind = Kind::PageNumbers;
        f.layer = false;
        f.template = "p {page} of {pages}".into();
        f.start = 3;
        let more = StampOptions { total_pages: Some(42), ..f.options() };
        stamp(&f, Doc::open(&src).unwrap(), PageSelect::all(), &more, &out, &Options::default(), &pdfrust_edit::Output::default(), &Progress::new()).unwrap();
        let doc = pdfrust_scene::Document::from_bytes(Arc::new(std::fs::read(&out).unwrap())).unwrap();
        let text = doc.page_text(0).unwrap().text();
        assert!(text.contains("p 3 of 42"), "{text}");
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn the_preview_numbers_a_page_as_the_whole_document_does() {
        // Page numbers from 5 on pages 2-3 of 4 (text.pdf), and Bates numbers.
        let mut f = Form { kind: Kind::PageNumbers, template: "p {page} of {pages}".into(), start: 5, range: "2-3".into(), ..Form::default() };
        let sel = || f.select(4).unwrap();
        assert_eq!(preview_numbers(&f, &sel(), 4, 2), PreviewNumbers { stamped: true, page: 6, bates: f.bates_start + 1, total: 7 });
        assert!(!preview_numbers(&f, &sel(), 4, 0).stamped, "outside the range: not stamped");
        // Odd pages of 5: the third odd page is Bates start + 2.
        let odd = PageSelect { pages: None, parity: Parity::Odd };
        assert_eq!(preview_numbers(&f, &odd, 5, 4), PreviewNumbers { stamped: true, page: 9, bates: f.bates_start + 2, total: 9 });
        assert!(!preview_numbers(&f, &odd, 5, 1).stamped);
        // What the preview shows is what the whole document gets.
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let whole = toolkit::temp_file("stamp-whole-test", "pdf");
        stamp(&f, Doc::open(&src).unwrap(), sel(), &f.options(), &whole, &Options::default(), &pdfrust_edit::Output::default(), &Progress::new()).unwrap();
        let doc = pdfrust_scene::Document::from_bytes(Arc::new(std::fs::read(&whole).unwrap())).unwrap();
        let expected = doc.page_text(2).unwrap().text();
        assert!(expected.contains("p 6 of 7"), "{expected}");
        drop(doc);
        let one = toolkit::temp_file("stamp-one-test", "pdf");
        pdfrust_edit::extract_doc(Doc::open(&src).unwrap(), &[2], &one, &Options::default(), &Progress::new()).unwrap();
        let n = preview_numbers(&f, &sel(), 4, 2);
        let more = StampOptions { total_pages: Some(n.total), ..f.options() };
        let form = { f.start = n.page; f.bates_start = n.bates; f.clone() };
        let shown = toolkit::temp_file("stamp-shown-test", "pdf");
        stamp(&form, Doc::open(&one).unwrap(), PageSelect::all(), &more, &shown, &Options::default(), &pdfrust_edit::Output::default(), &Progress::new()).unwrap();
        let doc = pdfrust_scene::Document::from_bytes(Arc::new(std::fs::read(&shown).unwrap())).unwrap();
        let text = doc.page_text(0).unwrap().text();
        assert!(text.contains("p 6 of 7"), "{text}");
        drop(doc);
        for p in [whole, one, shown] {
            let _ = std::fs::remove_file(p);
        }
    }
}
