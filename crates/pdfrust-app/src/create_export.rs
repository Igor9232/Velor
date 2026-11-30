//! New documents (from images, blank, from a text file, from the image on
//! the clipboard) and export: the text of pages (plain, Markdown, HTML,
//! Word), tables as CSV, the bookmarks as text or JSON, the embedded
//! images of pages, pages as PNG, JPEG or TIFF images at a chosen
//! resolution (rendered on the CPU as `pdfrust-cli export-pages` does;
//! TIFF also as one multi-page file, black and white by a threshold, with
//! CCITT Group 4), pages as SVG. Everything runs on a worker thread
//! through [`WriteFlow`]; files are written through temporary files.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{Button, CornerRadius, Id, Margin, Stroke};
use pdfrust_edit::{
    Delimiter, Doc, EditError, ImageFit, OutlineFormat, Options, PageExport, PageRaster, Progress, RasterColor, StampFont, TableSource, TextFormat,
    TextLayout, TiffCompression,
};

use crate::l10n::{Plural, Text};
use crate::page_boxes::{scope_pages, PaperPick, Scope, MM};
use crate::pagetools::text::T as PT;
use crate::pagetools::DocCtx;
use crate::theme::{ACCENT, POPUP_EDGE};
use crate::toolkit::{self, Done, Job, Poll, Target, Task, Wake, WriteFlow};
use crate::ui::UiAction;
use text::{N, T};

pub mod text {
    use crate::l10n::{plurals, texts};

    texts! { pub enum T {
        MenuNew = "New document", "Novi dokument";
        MenuExport = "Export", "Izvoz";
        NewImages = "From images…", "Iz slika…";
        NewBlank = "Blank…", "Prazan…";
        NewText = "From a text file…", "Iz tekstne datoteke…";
        NewClipboard = "From the image on the clipboard…", "Iz slike u međuspremniku…";
        ExportText = "Text of pages…", "Tekst stranica…";
        ExportMarkdown = "Text as Markdown…", "Tekst kao Markdown…";
        ExportHtml = "Text as HTML…", "Tekst kao HTML…";
        ExportDocx = "Text as a Word document (DOCX)…", "Tekst kao Word dokument (DOCX)…";
        ExportCsv = "Tables as CSV…", "Tablice kao CSV…";
        ExportOutline = "Bookmarks…", "Knjižne oznake…";
        ExportImages = "Images in pages…", "Slike sa stranica…";
        ExportPages = "Pages as images (PNG, JPEG, TIFF)…", "Stranice kao slike (PNG, JPEG, TIFF)…";
        ExportSvg = "Pages as SVG…", "Stranice kao SVG…";
        TitleImages = "New document from images", "Novi dokument iz slika";
        IntroImages = "One page per image (PNG or JPEG), in this order.", "Jedna stranica po slici (PNG ili JPEG), ovim redoslijedom.";
        TitleBlank = "New blank document", "Novi prazan dokument";
        TitleText = "New document from a text file", "Novi dokument iz tekstne datoteke";
        IntroText = "The text is set in a standard font; characters it does not have are written as \u{201c}?\u{201d}.", "Tekst se slaže standardnim fontom; znakovi kojih nema zapisuju se kao „?“.";
        TitleClipboard = "New document from the clipboard", "Novi dokument iz međuspremnika";
        IntroClipboard = "One page showing the image copied to the clipboard.", "Jedna stranica sa slikom kopiranom u međuspremnik.";
        // {0}, {1}: width and height in pixels.
        ClipboardImage = "Image on the clipboard: {0} × {1} pixels", "Slika u međuspremniku: {0} × {1} piksela";
        NoClipboardImage = "There is no image on the clipboard.", "U međuspremniku nema slike.";
        LookAgain = "Look again", "Provjeri ponovno";
        TitleExportText = "Export the text", "Izvoz teksta";
        IntroExportText = "The text of the pages into a UTF-8 text file (pages separated by a form feed).", "Tekst stranica u UTF-8 tekstnu datoteku (stranice odvojene znakom za novu stranicu).";
        TitleExportMarkdown = "Export the text as Markdown", "Izvoz teksta kao Markdown";
        TitleExportHtml = "Export the text as HTML", "Izvoz teksta kao HTML";
        TitleExportDocx = "Export the text as a Word document", "Izvoz teksta kao Word dokument";
        IntroStructure = "Headings, paragraphs, lists, tables and figure descriptions: from the document's tags when it has them, otherwise reconstructed from the text of the pages. A text and structure export: the layout, fonts and images of the pages are not kept.", "Naslovi, odlomci, popisi, tablice i opisi slika: iz oznaka dokumenta kad ih ima, inače rekonstruirani iz teksta stranica. Izvoz teksta i strukture: raspored, fontovi i slike stranica ne zadržavaju se.";
        FromTags = "The document's tags were used.", "Korištene su oznake dokumenta.";
        FromText = "The document has no tags: headings, paragraphs and lists were reconstructed from the text.", "Dokument nema oznaka: naslovi, odlomci i popisi rekonstruirani su iz teksta.";
        TitleExportCsv = "Export tables as CSV", "Izvoz tablica kao CSV";
        IntroExportCsv = "The tables of a tagged document, or the text of an area of the shown page split into columns where a gap runs through every line.", "Tablice dokumenta s oznakama ili tekst područja prikazane stranice podijeljen u stupce gdje razmak prolazi kroz svaki redak.";
        CsvTagged = "Tables of the document's tags", "Tablice iz oznaka dokumenta";
        CsvArea = "An area of the shown page", "Područje prikazane stranice";
        AreaLeft = "Left", "Lijevo";
        AreaTop = "Top", "Gore";
        AreaWidth = "Width", "Širina";
        AreaHeight = "Height", "Visina";
        AreaHint = "Measured in millimetres from the top left corner of the page; empty: the whole page.", "Mjeri se u milimetrima od gornjeg lijevog kuta stranice; prazno: cijela stranica.";
        Separator = "Separator", "Razdjelnik";
        Comma = "Comma", "Zarez";
        Semicolon = "Semicolon", "Točka-zarez";
        Tab = "Tab", "Tabulator";
        NoTables = "no table was found (the document has no tagged tables, or the area holds no text)", "nije pronađena nijedna tablica (dokument nema označenih tablica ili područje ne sadrži tekst)";
        TitleExportOutline = "Export the bookmarks", "Izvoz knjižnih oznaka";
        TitleExportImages = "Export the images", "Izvoz slika";
        IntroExportImages = "The images of the pages as they are embedded (JPEG as it is, the others as PNG), into a folder.", "Slike stranica kako su ugrađene (JPEG kakav jest, ostale kao PNG), u mapu.";
        TitleExportPages = "Export pages as images", "Izvoz stranica kao slika";
        IntroExportPages = "Each page is rendered into an image file in a folder (as TIFF also all pages into one file).", "Svaka se stranica iscrtava u slikovnu datoteku u mapi (kao TIFF i sve stranice u jednu datoteku).";
        TitleExportSvg = "Export pages as SVG", "Izvoz stranica kao SVG";
        IntroExportSvg = "Each page as an SVG file: paths, text as outlines, images embedded; what SVG cannot show exactly (soft masks, some shadings and patterns) as embedded images.", "Svaka stranica kao SVG datoteka: putanje, tekst kao obrisi, ugrađene slike; ono što SVG ne može točno prikazati (meke maske, neka sjenčanja i uzorci) kao ugrađene slike.";
        RasterRes = "Embedded parts at", "Ugrađeni dijelovi pri";
        Quality = "Quality", "Kvaliteta";
        Colors = "Colours", "Boje";
        ColorFull = "Colour", "U boji";
        ColorGray = "Gray", "Sive";
        ColorMono = "Black and white", "Crno-bijele";
        Threshold = "Threshold", "Prag";
        ThresholdTip = "Pixels darker than this (0 to 255) become black.", "Pikseli tamniji od ovoga (0 do 255) postaju crni.";
        MonoAsGray = "PNG and JPEG are written in gray for black and white.", "PNG i JPEG za crno-bijele se zapisuju u sivim tonovima.";
        Compression = "Compression", "Sažimanje";
        CompNone = "None", "Bez";
        CompG4 = "CCITT Group 4", "CCITT Group 4";
        CompG4Tip = "For black and white pages; the others are compressed with Deflate.", "Za crno-bijele stranice; ostale se sažimaju Deflateom.";
        MultiPage = "All pages into one multi-page TIFF file", "Sve stranice u jednu višestraničnu TIFF datoteku";
        AddImages = "Add images…", "Dodaj slike…";
        Remove = "Remove", "Ukloni";
        NoImages = "No images yet.", "Još nema slika.";
        Fit = "Page", "Stranica";
        FitPaper = "Fit onto paper", "Prilagodi papiru";
        FitDpi = "As large as the image at", "Veličine slike pri";
        Dpi = "dpi", "dpi";
        Margin = "Margin", "Margina";
        Orient = "Turn the page for wide images", "Zakreni stranicu za široke slike";
        Count = "Pages", "Stranica";
        File = "File", "Datoteka";
        Choose = "Choose…", "Odaberi…";
        NoFile = "No file chosen", "Datoteka nije odabrana";
        Font = "Font", "Font";
        FontSize = "Size", "Veličina";
        Format = "Format", "Oblik";
        FormatText = "Indented text", "Uvučeni tekst";
        FormatJson = "JSON", "JSON";
        Resolution = "Resolution", "Razlučivost";
        Create = "Create…", "Izradi…";
        Export = "Export…", "Izvezi…";
        NeedImages = "Add at least one image.", "Dodajte barem jednu sliku.";
        NeedFile = "Choose the text file.", "Odaberite tekstnu datoteku.";
        NeedClipboard = "Copy an image to the clipboard first.", "Najprije kopirajte sliku u međuspremnik.";
        BadNumber = "Enter a number greater than zero.", "Upišite broj veći od nule.";
        BadQuality = "Enter a quality from 1 to 100.", "Upišite kvalitetu od 1 do 100.";
        BadThreshold = "Enter a threshold from 0 to 255.", "Upišite prag od 0 do 255.";
        NoText = "The document has no text layer.", "Dokument nema tekstni sloj.";
        // {0}: a file stem, {1}: a page number, {2}: an extension.
        PageFile = "{0} - page {1}.{2}", "{0} - stranica {1}.{2}";
        TextName = "{0}.txt", "{0}.txt";
        MarkdownName = "{0}.md", "{0}.md";
        HtmlName = "{0}.html", "{0}.html";
        DocxName = "{0}.docx", "{0}.docx";
        CsvName = "{0}.csv", "{0}.csv";
        TiffName = "{0}.tif", "{0}.tif";
        OutlineName = "{0} - bookmarks", "{0} - knjižne oznake";
        ImagesName = "Images.pdf", "Slike.pdf";
        BlankName = "Blank.pdf", "Prazno.pdf";
        ClipboardName = "Clipboard.pdf", "Međuspremnik.pdf";
        MarkdownFilter = "Markdown files", "Markdown datoteke";
        HtmlFilter = "HTML files", "HTML datoteke";
        DocxFilter = "Word documents", "Word dokumenti";
        CsvFilter = "CSV files", "CSV datoteke";
        TiffFilter = "TIFF images", "TIFF slike";
    } }

    plurals! { pub enum N {
        Skipped = ["{0} image could not be written (an image kind that is not decoded).", "{0} images could not be written (image kinds that are not decoded)."],
            ["{0} slika nije zapisana (vrsta slike koja se ne dekodira).", "{0} slike nisu zapisane (vrste slika koje se ne dekodiraju).", "{0} slika nije zapisano (vrste slika koje se ne dekodiraju)."];
        Rasterized = ["{0} part that SVG cannot show exactly was embedded as an image.", "{0} parts that SVG cannot show exactly were embedded as images."],
            ["{0} dio koji SVG ne može točno prikazati ugrađen je kao slika.", "{0} dijela koja SVG ne može točno prikazati ugrađena su kao slike.", "{0} dijelova koje SVG ne može točno prikazati ugrađeno je kao slike."];
        Rows = ["{0} row written.", "{0} rows written."], ["{0} redak zapisan.", "{0} retka zapisana.", "{0} redaka zapisano."];
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
        crate::l10n::tests::check_plurals::<N>();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Create {
    Images,
    Blank,
    Text,
    Clipboard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Export {
    Text,
    Markdown,
    Html,
    Docx,
    Csv,
    Outline,
    Images,
    Pages,
    Svg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    Create(Create),
    Export(Export),
}

/// The image format of "Pages as images".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Png,
    Jpeg,
    Tiff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColorPick {
    Color,
    Gray,
    Mono,
}

/// "New document" and "Export" submenus.
pub fn menus(ui: &mut egui::Ui, has_doc: bool, actions: &mut Vec<UiAction>) {
    use crate::pagetools::Tool;
    crate::ui::submenu(ui, T::MenuNew.get(), |ui| {
        ui.set_min_width(200.0);
        for (k, l) in [(Create::Images, T::NewImages), (Create::Blank, T::NewBlank), (Create::Text, T::NewText), (Create::Clipboard, T::NewClipboard)] {
            // (A chosen row closes the menu itself.)
            if crate::ui::menu_item(ui, l.get(), "", false) {
                actions.push(UiAction::PageTool(Tool::Create(k)));
            }
        }
    });
    ui.add_enabled_ui(has_doc, |ui| {
        crate::ui::submenu(ui, T::MenuExport.get(), |ui| {
            ui.set_min_width(240.0);
            let groups: [&[(Export, T)]; 3] = [
                &[(Export::Text, T::ExportText), (Export::Markdown, T::ExportMarkdown), (Export::Html, T::ExportHtml), (Export::Docx, T::ExportDocx), (Export::Csv, T::ExportCsv)],
                &[(Export::Pages, T::ExportPages), (Export::Svg, T::ExportSvg), (Export::Images, T::ExportImages)],
                &[(Export::Outline, T::ExportOutline)],
            ];
            for (g, items) in groups.iter().enumerate() {
                if g > 0 {
                    ui.separator();
                }
                for &(k, l) in *items {
                    if crate::ui::menu_item(ui, l.get(), "", false) {
                        actions.push(UiAction::PageTool(Tool::Export(k)));
                    }
                }
            }
        });
    });
}

pub struct CreateDialog {
    what: What,
    /// The shown document (export).
    path: Option<PathBuf>,
    scene: Option<Arc<pdfrust_scene::Document>>,
    count: usize,
    page: usize,
    images: Vec<PathBuf>,
    selected: Option<usize>,
    by_paper: bool,
    paper: PaperPick,
    margin: f64,
    margin_text: String,
    orient: bool,
    dpi: f64,
    dpi_text: String,
    blank_count: String,
    text_file: Option<PathBuf>,
    font: StampFont,
    size: f64,
    scope: Scope,
    range: String,
    json: bool,
    // Pages as images.
    format: Format,
    quality: f64,
    quality_text: String,
    colors: ColorPick,
    threshold: f64,
    threshold_text: String,
    tiff: TiffCompression,
    multipage: bool,
    // CSV.
    csv_area: bool,
    area: [String; 4],
    delimiter: Delimiter,
    /// The clipboard image (PNG or JPEG data) and its size.
    clip: Option<(Vec<u8>, u32, u32)>,
    pick: Option<Task<Option<Vec<PathBuf>>>>,
    flow: WriteFlow,
    done: Option<Done>,
}

impl CreateDialog {
    fn new(what: What, doc: Option<&DocCtx>, password: Option<&str>) -> Self {
        let mut d = Self {
            what,
            path: doc.map(|d| d.path.clone()),
            scene: doc.and_then(|d| d.scene.clone()),
            count: doc.map_or(0, |d| d.count),
            page: doc.map_or(0, |d| d.page),
            images: Vec::new(),
            selected: None,
            by_paper: true,
            paper: PaperPick::default(),
            margin: 0.0,
            margin_text: String::new(),
            orient: true,
            dpi: if matches!(what, What::Export(_)) { 150.0 } else { 96.0 },
            dpi_text: String::new(),
            blank_count: "1".to_owned(),
            text_file: None,
            font: StampFont::default(),
            size: 11.0,
            scope: if what == What::Export(Export::Csv) { Scope::This } else { Scope::All },
            range: doc.map_or_else(String::new, |d| (d.page + 1).to_string()),
            json: false,
            format: Format::Png,
            quality: 85.0,
            quality_text: String::new(),
            colors: ColorPick::Color,
            threshold: 128.0,
            threshold_text: String::new(),
            tiff: TiffCompression::Deflate,
            multipage: false,
            csv_area: false,
            area: Default::default(),
            delimiter: Delimiter::Comma,
            clip: None,
            pick: None,
            flow: WriteFlow::new(password),
            done: None,
        };
        if what == What::Create(Create::Clipboard) {
            d.read_clipboard();
        }
        d
    }

    pub fn new_create(k: Create, doc: Option<&DocCtx>) -> Self {
        Self::new(What::Create(k), doc, None)
    }

    pub fn new_export(k: Export, doc: &DocCtx, password: Option<&str>) -> Self {
        Self::new(What::Export(k), Some(doc), password)
    }

    fn dir(&self) -> Option<PathBuf> {
        self.path.as_ref().and_then(|p| p.parent().map(Path::to_path_buf)).or_else(|| self.images.first().and_then(|p| p.parent().map(Path::to_path_buf)))
    }

    fn read_clipboard(&mut self) {
        self.clip = clipboard::image().and_then(|data| {
            let (w, h) = image_size(&data)?;
            Some((data, w, h))
        });
    }

    /// The dialog for this frame; `false` when it closed.
    pub fn show(&mut self, ctx: &egui::Context, _doc: Option<&DocCtx>, wake: &Wake, actions: &mut Vec<UiAction>) -> bool {
        if let Some(d) = self.flow.poll(wake) {
            self.done = Some(d);
        }
        if let Some(t) = &mut self.pick {
            match t.poll() {
                Poll::Pending => {}
                Poll::Done(r) => {
                    if let Some(files) = r {
                        match self.what {
                            What::Create(Create::Text) => self.text_file = files.into_iter().next(),
                            _ => {
                                self.images.extend(files);
                                self.selected = self.images.len().checked_sub(1);
                            }
                        }
                    }
                    self.pick = None;
                }
                Poll::Lost => self.pick = None,
            }
        }
        let mut close = false;
        let width = toolkit::dialog_width(ctx, 520.0);
        let r = egui::Modal::new(Id::unique("pdfrust-create-export")).frame(toolkit::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 6.0;
            let (title, intro) = match self.what {
                What::Create(Create::Images) => (T::TitleImages, Some(T::IntroImages)),
                What::Create(Create::Blank) => (T::TitleBlank, None),
                What::Create(Create::Text) => (T::TitleText, Some(T::IntroText)),
                What::Create(Create::Clipboard) => (T::TitleClipboard, Some(T::IntroClipboard)),
                What::Export(Export::Text) => (T::TitleExportText, Some(T::IntroExportText)),
                What::Export(Export::Markdown) => (T::TitleExportMarkdown, Some(T::IntroStructure)),
                What::Export(Export::Html) => (T::TitleExportHtml, Some(T::IntroStructure)),
                What::Export(Export::Docx) => (T::TitleExportDocx, Some(T::IntroStructure)),
                What::Export(Export::Csv) => (T::TitleExportCsv, Some(T::IntroExportCsv)),
                What::Export(Export::Outline) => (T::TitleExportOutline, None),
                What::Export(Export::Images) => (T::TitleExportImages, Some(T::IntroExportImages)),
                What::Export(Export::Pages) => (T::TitleExportPages, Some(T::IntroExportPages)),
                What::Export(Export::Svg) => (T::TitleExportSvg, Some(T::IntroExportSvg)),
            };
            toolkit::heading(ui, title.get(), intro.map_or("", |t| t.get()));
            if let Some(d) = self.done.clone() {
                close = toolkit::done_ui(ui, &d, actions);
                return;
            }
            // The fields scroll in a short window, so the notices and the
            // buttons under them always stay on screen.
            let max_h = (ui.ctx().content_rect().height() - 260.0).clamp(180.0, 620.0);
            let idle = self.flow.idle() && self.pick.is_none();
            toolkit::scroll(ui, "pdfrust-create-export-fields", max_h, |ui| ui.add_enabled_ui(idle, |ui| self.fields(ui, wake)));
            self.flow.status_ui(ui);
            toolkit::button_row(ui, |ui| {
                if !self.flow.buttons(ui, wake) {
                    if let Some(l) = self.flow.pending_label() {
                        if toolkit::primary(ui, l).clicked() {
                            self.flow.proceed(wake);
                        }
                    } else {
                        let label = if matches!(self.what, What::Create(_)) { T::Create.get() } else { T::Export.get() };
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
        if r.should_close() && !self.flow.busy() && self.pick.is_none() {
            close = true;
        }
        !close
    }

    /// How an image becomes a page (images, clipboard).
    fn fit_ui(&mut self, ui: &mut egui::Ui, w: f32) {
        ui.radio_value(&mut self.by_paper, true, T::FitPaper.get());
        if self.by_paper {
            self.paper.ui_w(ui, "pdfrust-images-paper", w);
            ui.horizontal(|ui| {
                toolkit::label(ui, T::Margin.get(), w);
                toolkit::num_field(ui, &mut self.margin, &mut self.margin_text, 56.0);
                ui.label("mm");
            });
            ui.checkbox(&mut self.orient, T::Orient.get());
        }
        ui.horizontal(|ui| {
            ui.radio_value(&mut self.by_paper, false, T::FitDpi.get());
            toolkit::num_field(ui, &mut self.dpi, &mut self.dpi_text, 56.0);
            ui.label(T::Dpi.get());
        });
    }

    fn scope_ui(&mut self, ui: &mut egui::Ui, w: f32) {
        ui.horizontal_wrapped(|ui| {
            toolkit::label(ui, crate::page_boxes::text::T::ApplyTo.get(), w);
            ui.radio_value(&mut self.scope, Scope::All, crate::page_boxes::text::T::AllPages.get());
            ui.radio_value(&mut self.scope, Scope::This, crate::page_boxes::text::T::ThisPage.get());
            ui.radio_value(&mut self.scope, Scope::Range, crate::page_boxes::text::T::Range.get());
            if toolkit::text_field(ui, &mut self.range, PT::PagesHint.get(), 120.0).changed() {
                self.scope = Scope::Range;
            }
        });
    }

    fn fields(&mut self, ui: &mut egui::Ui, wake: &Wake) {
        // One label column per dialog (the SVG export's label is longer).
        let w = if matches!(self.what, What::Export(Export::Svg)) { 130.0 } else { 104.0 };
        match self.what {
            What::Create(Create::Images) => {
                let mut moved = None;
                egui::Frame::new().stroke(Stroke::new(1.0, *POPUP_EDGE)).corner_radius(CornerRadius::same(6)).inner_margin(Margin::same(4)).show(ui, |ui| {
                    ui.set_min_height(120.0);
                    ui.set_width(ui.available_width());
                    let h = toolkit::list_height(ui.ctx(), 0.38, 240.0, 400.0);
                    toolkit::scroll(ui, "pdfrust-create-images", h, |ui| {
                        if self.images.is_empty() {
                            toolkit::dim(ui, T::NoImages.get());
                        }
                        for (i, p) in self.images.iter().enumerate() {
                            let sel = self.selected == Some(i);
                            let r = ui.dnd_drag_source(Id::unique(("pdfrust-image-file", i)), i, |ui| {
                                ui.add(Button::selectable(sel, format!("{}.  {}", i + 1, toolkit::file_name(p))).truncate())
                            });
                            if let Some(from) = r.response.dnd_release_payload::<usize>() {
                                moved = Some((*from, i));
                            } else if r.response.dnd_hover_payload::<usize>().is_some() {
                                ui.painter().hline(r.response.rect.x_range(), r.response.rect.top(), Stroke::new(2.0, *ACCENT));
                            }
                            if r.inner.clicked() {
                                self.selected = Some(i);
                            }
                        }
                    });
                });
                if let Some((from, to)) = moved.filter(|m| m.0 != m.1) {
                    let to = if to > from { to + 1 } else { to };
                    self.selected = Some(pdfrust_edit::move_items(&mut self.images, &[from], to));
                }
                ui.horizontal(|ui| {
                    if ui.button(T::AddImages.get()).clicked() {
                        let dir = self.dir();
                        self.pick = Task::spawn(wake, "pdfrust-tool-dialog", move |_| {
                            toolkit::open_many_dialog(T::AddImages.get(), toolkit::text::T::ImagesFilter.get(), toolkit::IMAGES, dir)
                        });
                    }
                    if ui.add_enabled(self.selected.is_some(), Button::new(T::Remove.get())).clicked() {
                        if let Some(i) = self.selected.filter(|&i| i < self.images.len()) {
                            self.images.remove(i);
                            self.selected = if self.images.is_empty() { None } else { Some(i.min(self.images.len() - 1)) };
                        }
                    }
                });
                self.fit_ui(ui, w);
            }
            What::Create(Create::Clipboard) => {
                ui.horizontal(|ui| {
                    match &self.clip {
                        Some((_, iw, ih)) => toolkit::dim(ui, &T::ClipboardImage.fill(&[iw, ih])),
                        None => toolkit::warn(ui, T::NoClipboardImage.get()),
                    }
                    if ui.button(T::LookAgain.get()).clicked() {
                        self.read_clipboard();
                    }
                });
                self.fit_ui(ui, w);
            }
            What::Create(Create::Blank) => {
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Count.get(), w);
                    toolkit::text_field(ui, &mut self.blank_count, "", 60.0);
                });
                self.paper.ui_w(ui, "pdfrust-blank-new-paper", w);
            }
            What::Create(Create::Text) => {
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::File.get(), w);
                    if ui.button(T::Choose.get()).clicked() {
                        let dir = self.dir();
                        self.pick = Task::spawn(wake, "pdfrust-tool-dialog", move |_| {
                            toolkit::open_dialog(T::Choose.get(), toolkit::text::T::TextFilter.get(), &["txt", "text", "log", "md", "csv"], dir).map(|p| vec![p])
                        });
                    }
                    let name = self.text_file.as_deref().map_or_else(|| T::NoFile.get().to_owned(), toolkit::file_name);
                    ui.add(egui::Label::new(name).truncate());
                });
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Font.get(), w);
                    use pdfrust_edit::FontFamily;
                    for (f, n) in [(FontFamily::Helvetica, "Helvetica"), (FontFamily::Times, "Times"), (FontFamily::Courier, "Courier")] {
                        ui.radio_value(&mut self.font.family, f, n);
                    }
                });
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::FontSize.get(), w);
                    ui.add(egui::DragValue::new(&mut self.size).range(4.0..=72.0).suffix(" pt"));
                });
                self.paper.ui_w(ui, "pdfrust-text-paper", w);
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Margin.get(), w);
                    if self.margin == 0.0 && self.margin_text.is_empty() {
                        self.margin = 20.0;
                    }
                    toolkit::num_field(ui, &mut self.margin, &mut self.margin_text, 56.0);
                    ui.label("mm");
                });
            }
            What::Export(Export::Outline) => {
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Format.get(), w);
                    ui.radio_value(&mut self.json, false, T::FormatText.get());
                    ui.radio_value(&mut self.json, true, T::FormatJson.get());
                });
            }
            What::Export(Export::Pages) => {
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Format.get(), w);
                    ui.radio_value(&mut self.format, Format::Png, "PNG");
                    ui.radio_value(&mut self.format, Format::Jpeg, "JPEG");
                    ui.radio_value(&mut self.format, Format::Tiff, "TIFF");
                });
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Resolution.get(), w);
                    toolkit::num_field(ui, &mut self.dpi, &mut self.dpi_text, 56.0);
                    ui.label(T::Dpi.get());
                });
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Colors.get(), w);
                    ui.radio_value(&mut self.colors, ColorPick::Color, T::ColorFull.get());
                    ui.radio_value(&mut self.colors, ColorPick::Gray, T::ColorGray.get());
                    ui.radio_value(&mut self.colors, ColorPick::Mono, T::ColorMono.get());
                });
                if self.colors == ColorPick::Mono {
                    ui.horizontal(|ui| {
                        toolkit::label(ui, T::Threshold.get(), w);
                        toolkit::num_field(ui, &mut self.threshold, &mut self.threshold_text, 56.0);
                    })
                    .response
                    .on_hover_text(T::ThresholdTip.get());
                    if self.format != Format::Tiff {
                        toolkit::dim(ui, T::MonoAsGray.get());
                    }
                }
                match self.format {
                    Format::Jpeg => {
                        ui.horizontal(|ui| {
                            toolkit::label(ui, T::Quality.get(), w);
                            toolkit::num_field(ui, &mut self.quality, &mut self.quality_text, 56.0);
                        });
                    }
                    Format::Tiff => {
                        ui.horizontal_wrapped(|ui| {
                            toolkit::label(ui, T::Compression.get(), w);
                            ui.radio_value(&mut self.tiff, TiffCompression::None, T::CompNone.get());
                            ui.radio_value(&mut self.tiff, TiffCompression::PackBits, "PackBits");
                            ui.radio_value(&mut self.tiff, TiffCompression::Deflate, "Deflate");
                            ui.radio_value(&mut self.tiff, TiffCompression::Group4, T::CompG4.get()).on_hover_text(T::CompG4Tip.get());
                        });
                        ui.checkbox(&mut self.multipage, T::MultiPage.get());
                    }
                    Format::Png => {}
                }
                self.scope_ui(ui, w);
            }
            What::Export(Export::Svg) => {
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::RasterRes.get(), w);
                    toolkit::num_field(ui, &mut self.dpi, &mut self.dpi_text, 56.0);
                    ui.label(T::Dpi.get());
                });
                self.scope_ui(ui, w);
            }
            What::Export(Export::Csv) => {
                ui.radio_value(&mut self.csv_area, false, T::CsvTagged.get());
                ui.radio_value(&mut self.csv_area, true, T::CsvArea.get());
                if self.csv_area {
                    ui.horizontal(|ui| {
                        for (k, l) in [T::AreaLeft, T::AreaTop, T::AreaWidth, T::AreaHeight].into_iter().enumerate() {
                            ui.label(l.get());
                            toolkit::text_field(ui, &mut self.area[k], "", 44.0);
                        }
                        ui.label("mm");
                    });
                    toolkit::dim(ui, T::AreaHint.get());
                } else {
                    self.scope_ui(ui, w);
                }
                ui.horizontal(|ui| {
                    toolkit::label(ui, T::Separator.get(), w);
                    ui.radio_value(&mut self.delimiter, Delimiter::Comma, T::Comma.get());
                    ui.radio_value(&mut self.delimiter, Delimiter::Semicolon, T::Semicolon.get());
                    ui.radio_value(&mut self.delimiter, Delimiter::Tab, T::Tab.get());
                });
            }
            What::Export(_) => self.scope_ui(ui, w),
        }
    }

    fn fit(&mut self) -> Result<ImageFit, T> {
        if self.by_paper {
            let size = self.paper.points().ok_or(T::BadNumber)?;
            Ok(ImageFit::Page { size, margin: self.margin.max(0.0) * MM, orient: self.orient })
        } else if self.dpi > 0.0 {
            Ok(ImageFit::Dpi(self.dpi))
        } else {
            Err(T::BadNumber)
        }
    }

    /// The page export settings as typed.
    fn page_export(&self) -> Result<PageExport, T> {
        if !(self.dpi > 0.0 && self.dpi <= 1200.0) {
            return Err(T::BadNumber);
        }
        let color = match self.colors {
            ColorPick::Color => RasterColor::Color,
            ColorPick::Gray => RasterColor::Gray,
            ColorPick::Mono => {
                if !(0.0..=255.0).contains(&self.threshold) {
                    return Err(T::BadThreshold);
                }
                RasterColor::Bilevel { threshold: self.threshold.round() as u8 }
            }
        };
        let format = match self.format {
            Format::Png => PageRaster::Png,
            Format::Jpeg => {
                if !(1.0..=100.0).contains(&self.quality) {
                    return Err(T::BadQuality);
                }
                PageRaster::Jpeg { quality: self.quality.round() as u8 }
            }
            Format::Tiff => PageRaster::Tiff { compression: self.tiff },
        };
        Ok(PageExport { dpi: self.dpi as f32, format, color })
    }

    /// The CSV area in page space (points from the top left), `None` for
    /// the whole page.
    fn csv_rect(&self) -> Result<[f64; 4], T> {
        if self.area.iter().all(|a| a.trim().is_empty()) {
            return Ok([0.0, 0.0, 1e6, 1e6]);
        }
        let mut v = [0.0; 4];
        for (k, a) in self.area.iter().enumerate() {
            v[k] = toolkit::parse_num(a).filter(|x| *x >= 0.0).ok_or(T::BadNumber)? * MM;
        }
        if v[2] <= 0.0 || v[3] <= 0.0 {
            return Err(T::BadNumber);
        }
        Ok([v[0], v[1], v[0] + v[2], v[1] + v[3]])
    }

    fn start(&mut self, wake: &Wake) {
        self.flow.error = None;
        let fail = |s: &mut Self, t: T| s.flow.error = Some(t.get().to_owned());
        let dir = self.dir();
        let stem = self.path.as_deref().map_or_else(|| "document".to_owned(), toolkit::stem);
        match self.what {
            What::Create(Create::Images) => {
                if self.images.is_empty() {
                    return fail(self, T::NeedImages);
                }
                let fit = match self.fit() {
                    Ok(f) => f,
                    Err(t) => return fail(self, t),
                };
                let images = self.images.clone();
                let job: Job = Arc::new(move |out: &Path, _: &Options, p: &Progress| pdfrust_edit::create_from_images(&images, fit, out, p).map(|o| Done::of(&o)));
                self.flow.start(wake, Vec::new(), Target::AskFile { dir, name: T::ImagesName.get().to_owned() }, job);
            }
            What::Create(Create::Clipboard) => {
                let Some((data, _, _)) = self.clip.clone() else { return fail(self, T::NeedClipboard) };
                let fit = match self.fit() {
                    Ok(f) => f,
                    Err(t) => return fail(self, t),
                };
                let job: Job = Arc::new(move |out: &Path, _: &Options, p: &Progress| {
                    pdfrust_edit::create_from_image_data(std::slice::from_ref(&data), fit, out, p).map(|o| Done::of(&o))
                });
                self.flow.start(wake, Vec::new(), Target::AskFile { dir, name: T::ClipboardName.get().to_owned() }, job);
            }
            What::Create(Create::Blank) => {
                let Some(n) = self.blank_count.trim().parse::<usize>().ok().filter(|&n| n > 0 && n <= 100_000) else { return fail(self, T::BadNumber) };
                let Some(size) = self.paper.points() else { return fail(self, T::BadNumber) };
                let job: Job = Arc::new(move |out: &Path, _: &Options, p: &Progress| pdfrust_edit::create_blank(n, size, out, p).map(|o| Done::of(&o)));
                self.flow.start(wake, Vec::new(), Target::AskFile { dir, name: T::BlankName.get().to_owned() }, job);
            }
            What::Create(Create::Text) => {
                let Some(file) = self.text_file.clone() else { return fail(self, T::NeedFile) };
                let Some(page) = self.paper.points() else { return fail(self, T::BadNumber) };
                let layout = TextLayout { page, margin: self.margin.max(0.0) * MM, font: self.font, size: self.size.max(4.0), ..TextLayout::default() };
                let name = format!("{}.pdf", toolkit::stem(&file));
                let dir = file.parent().map(Path::to_path_buf);
                let job: Job = Arc::new(move |out: &Path, _: &Options, p: &Progress| {
                    let bytes = std::fs::read(&file).map_err(|e| EditError::Open { path: file.clone(), reason: e.to_string() })?;
                    let text = String::from_utf8_lossy(&bytes);
                    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
                    pdfrust_edit::create_from_text(text, &layout, out, p).map(|o| Done::of(&o))
                });
                self.flow.start(wake, Vec::new(), Target::AskFile { dir, name }, job);
            }
            What::Export(k) => {
                let Some(path) = self.path.clone() else { return };
                let pages = match scope_pages(self.scope, self.page, &self.range, self.count) {
                    Ok(p) => p,
                    Err(e) => {
                        self.flow.error = Some(e);
                        return;
                    }
                };
                let scene = self.scene.clone();
                let (job, target): (Job, Target) = match k {
                    Export::Text => (
                        Arc::new(move |out: &Path, _: &Options, p: &Progress| {
                            let scene = scene.clone().ok_or(EditError::NoPages)?;
                            let text = |i: usize| if p.is_cancelled() { None } else { scene.page_text(i).ok().map(|t| t.text()) };
                            pdfrust_edit::export_text(&pages, text, out)?;
                            if p.is_cancelled() {
                                return Err(EditError::Cancelled);
                            }
                            Ok(Done { files: vec![out.to_path_buf()], ..Done::default() })
                        }),
                        Target::AskOther { dir, name: T::TextName.fill(&[&stem]), filter: toolkit::text::T::TextFilter.get(), ext: &["txt"] },
                    ),
                    Export::Markdown | Export::Html | Export::Docx => {
                        let (format, name, filter, ext): (TextFormat, T, T, &'static [&'static str]) = match k {
                            Export::Markdown => (TextFormat::Markdown, T::MarkdownName, T::MarkdownFilter, &["md"]),
                            Export::Html => (TextFormat::Html, T::HtmlName, T::HtmlFilter, &["html", "htm"]),
                            _ => (TextFormat::Docx, T::DocxName, T::DocxFilter, &["docx"]),
                        };
                        (
                            Arc::new(move |out: &Path, _: &Options, p: &Progress| {
                                let scene = scene.clone().ok_or(EditError::NoPages)?;
                                let (_, tagged) = pdfrust_edit::export_text_as(&scene, &pages, format, out, p)?;
                                let note = if tagged { T::FromTags } else { T::FromText };
                                Ok(Done { files: vec![out.to_path_buf()], notes: vec![note.get().to_owned()], ..Done::default() })
                            }),
                            Target::AskOther { dir, name: name.fill(&[&stem]), filter: filter.get(), ext },
                        )
                    }
                    Export::Csv => {
                        let source = if self.csv_area {
                            match self.csv_rect() {
                                Ok(rect) => TableSource::Area { page: self.page, rect },
                                Err(t) => return fail(self, t),
                            }
                        } else {
                            TableSource::Tagged
                        };
                        let delimiter = self.delimiter;
                        (
                            Arc::new(move |out: &Path, _: &Options, p: &Progress| {
                                let scene = scene.clone().ok_or(EditError::NoPages)?;
                                match pdfrust_edit::export_csv(&scene, &pages, source, delimiter, out, p) {
                                    Ok(rows) => Ok(Done { files: vec![out.to_path_buf()], notes: vec![N::Rows.count(rows as u64, &[])], ..Done::default() }),
                                    Err(EditError::NoPages) => Err(EditError::Open { path: path.clone(), reason: T::NoTables.get().to_owned() }),
                                    Err(e) => Err(e),
                                }
                            }),
                            Target::AskOther { dir, name: T::CsvName.fill(&[&stem]), filter: T::CsvFilter.get(), ext: &["csv"] },
                        )
                    }
                    Export::Outline => {
                        let json = self.json;
                        let name = T::OutlineName.fill(&[&stem]);
                        let target = if json {
                            Target::AskOther { dir, name, filter: toolkit::text::T::JsonFilter.get(), ext: &["json"] }
                        } else {
                            Target::AskOther { dir, name, filter: toolkit::text::T::TextFilter.get(), ext: &["txt"] }
                        };
                        (
                            Arc::new(move |out: &Path, opts: &Options, _: &Progress| {
                                let doc = Doc::open_with(&path, opts.password.as_deref())?;
                                pdfrust_edit::export_outline(&doc, if json { OutlineFormat::Json } else { OutlineFormat::Text }, out)?;
                                Ok(Done { files: vec![out.to_path_buf()], ..Done::default() })
                            }),
                            target,
                        )
                    }
                    Export::Images => (
                        Arc::new(move |out: &Path, opts: &Options, _: &Progress| {
                            let doc = Doc::open_with(&path, opts.password.as_deref())?;
                            let (files, skipped) = pdfrust_edit::extract_images(&doc, &pages, out, &toolkit::stem(&path))?;
                            let mut d = Done { files, ..Done::default() };
                            if skipped > 0 {
                                d.notes.push(N::Skipped.count(skipped as u64, &[]));
                            }
                            Ok(d)
                        }),
                        Target::AskFolder { dir },
                    ),
                    Export::Pages => {
                        let opts = match self.page_export() {
                            Ok(o) => o,
                            Err(t) => return fail(self, t),
                        };
                        if self.format == Format::Tiff && self.multipage {
                            (
                                Arc::new(move |out: &Path, _: &Options, p: &Progress| {
                                    let scene = scene.clone().ok_or(EditError::NoPages)?;
                                    let PageRaster::Tiff { compression } = opts.format else { return Err(EditError::NoPages) };
                                    pdfrust_edit::export_pages_tiff(scene.raw_pdf(), &pages, opts.dpi, opts.color, compression, out, p)?;
                                    Ok(Done { files: vec![out.to_path_buf()], ..Done::default() })
                                }),
                                Target::AskOther { dir, name: T::TiffName.fill(&[&stem]), filter: T::TiffFilter.get(), ext: &["tif", "tiff"] },
                            )
                        } else {
                            (
                                Arc::new(move |out: &Path, o: &Options, p: &Progress| {
                                    let scene = scene.clone().ok_or(EditError::NoPages)?;
                                    let targets = page_targets(out, &toolkit::stem(&path), &pages, opts.extension(), o.replace)?;
                                    pdfrust_edit::export_page_images(scene.raw_pdf(), &pages, &opts, &targets, p)?;
                                    Ok(Done { files: targets, ..Done::default() })
                                }),
                                Target::AskFolder { dir },
                            )
                        }
                    }
                    Export::Svg => {
                        if !(self.dpi > 0.0 && self.dpi <= 1200.0) {
                            return fail(self, T::BadNumber);
                        }
                        let dpi = self.dpi as f32;
                        (
                            Arc::new(move |out: &Path, o: &Options, p: &Progress| {
                                let scene = scene.clone().ok_or(EditError::NoPages)?;
                                let targets = page_targets(out, &toolkit::stem(&path), &pages, "svg", o.replace)?;
                                let (_, rasterized) = pdfrust_edit::export_svg(&scene, &pages, dpi, &targets, p)?;
                                let mut d = Done { files: targets, ..Done::default() };
                                if rasterized > 0 {
                                    d.notes.push(N::Rasterized.count(rasterized as u64, &[]));
                                }
                                Ok(d)
                            }),
                            Target::AskFolder { dir },
                        )
                    }
                };
                self.flow.start(wake, Vec::new(), target, job);
            }
        }
    }
}

/// The files of `pages` in folder `dir` ("{stem} - page {n}.{ext}");
/// existing ones are refused unless `replace`.
fn page_targets(dir: &Path, stem: &str, pages: &[usize], ext: &str, replace: bool) -> Result<Vec<PathBuf>, EditError> {
    let targets: Vec<PathBuf> = pages.iter().map(|&i| dir.join(T::PageFile.fill(&[&stem, &(i + 1), &ext]))).collect();
    if !replace {
        let existing: Vec<PathBuf> = targets.iter().filter(|t| t.exists()).cloned().collect();
        if !existing.is_empty() {
            return Err(EditError::Exists(existing));
        }
    }
    Ok(targets)
}

/// Width and height of PNG or JPEG data.
fn image_size(data: &[u8]) -> Option<(u32, u32)> {
    if data.starts_with(b"\x89PNG") {
        let w = u32::from_be_bytes(data.get(16..20)?.try_into().ok()?);
        let h = u32::from_be_bytes(data.get(20..24)?.try_into().ok()?);
        return Some((w, h));
    }
    let mut i = 2;
    while i + 9 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = data[i + 1];
        if (0xC0..=0xCF).contains(&m) && !matches!(m, 0xC4 | 0xC8 | 0xCC) {
            let h = u32::from(u16::from_be_bytes([data[i + 5], data[i + 6]]));
            let w = u32::from(u16::from_be_bytes([data[i + 7], data[i + 8]]));
            return Some((w, h));
        }
        if m == 0xD8 || m == 0x01 || (0xD0..=0xD7).contains(&m) || m == 0xFF {
            i += if m == 0xFF { 1 } else { 2 };
            continue;
        }
        i += 2 + usize::from(u16::from_be_bytes([data[i + 2], data[i + 3]]));
    }
    None
}

/// The image on the Windows clipboard: its "PNG" format as it is (with
/// transparency, as browsers and image editors put it there), else the
/// bitmap (`CF_DIB`, which Windows also makes of a `CF_BITMAP`) as PNG.
mod clipboard {
    #[cfg(windows)]
    pub fn image() -> Option<Vec<u8>> {
        use std::ffi::c_void;
        #[link(name = "user32")]
        extern "system" {
            fn OpenClipboard(owner: isize) -> i32;
            fn CloseClipboard() -> i32;
            fn IsClipboardFormatAvailable(format: u32) -> i32;
            fn GetClipboardData(format: u32) -> isize;
            fn RegisterClipboardFormatW(name: *const u16) -> u32;
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GlobalLock(mem: isize) -> *mut c_void;
            fn GlobalUnlock(mem: isize) -> i32;
            fn GlobalSize(mem: isize) -> usize;
        }
        const CF_DIB: u32 = 8;
        let png_name: Vec<u16> = "PNG".encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: a NUL-terminated UTF-16 name.
        let png_format = unsafe { RegisterClipboardFormatW(png_name.as_ptr()) };
        // Another program may hold the clipboard for a moment.
        let mut open = false;
        for _ in 0..10 {
            // SAFETY: no owner window; closed below.
            if unsafe { OpenClipboard(0) } != 0 {
                open = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !open {
            return None;
        }
        let read = |format: u32| -> Option<Vec<u8>> {
            // SAFETY: the clipboard is open; the handle belongs to it and is
            // only read between GlobalLock and GlobalUnlock, for its size.
            unsafe {
                if format == 0 || IsClipboardFormatAvailable(format) == 0 {
                    return None;
                }
                let h = GetClipboardData(format);
                if h == 0 {
                    return None;
                }
                let size = GlobalSize(h);
                let p = GlobalLock(h) as *const u8;
                if p.is_null() {
                    return None;
                }
                let data = std::slice::from_raw_parts(p, size).to_vec();
                GlobalUnlock(h);
                Some(data)
            }
        };
        let png = read(png_format).filter(|d| d.starts_with(b"\x89PNG"));
        let dib = if png.is_none() { read(CF_DIB) } else { None };
        // SAFETY: opened above.
        unsafe { CloseClipboard() };
        png.or_else(|| pdfrust_edit::dib_to_png(&dib?).ok())
    }

    #[cfg(not(windows))]
    pub fn image() -> Option<Vec<u8>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene() -> Arc<pdfrust_scene::Document> {
        let bytes = pdfrust_scene::testpdf::simple(3, &[], |_| Vec::new()).finish(1);
        pdfrust_scene::Document::from_bytes(Arc::new(bytes)).unwrap()
    }

    #[test]
    fn pages_are_exported_as_png() {
        text::check_texts();
        let doc = scene();
        let dir = toolkit::temp_dir().join(format!("export-test-{}", std::process::id()));
        let targets = page_targets(&dir, "x", &[0, 2], "png", false).unwrap();
        assert!(targets[1].ends_with(T::PageFile.fill(&[&"x", &3, &"png"])));
        let opts = PageExport { dpi: 36.0, format: PageRaster::Png, color: RasterColor::Color };
        pdfrust_edit::export_page_images(doc.raw_pdf(), &[0, 2], &opts, &targets, &Progress::new()).unwrap();
        for t in &targets {
            let d = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(t).unwrap()));
            let r = d.read_info().unwrap();
            assert!(r.info().width > 0 && r.info().height > 0);
        }
        assert!(matches!(page_targets(&dir, "x", &[0], "png", false), Err(EditError::Exists(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn page_export_settings() {
        let doc = DocCtx { path: PathBuf::from("a.pdf"), count: 3, scene: Some(scene()), ..Default::default() };
        let mut d = CreateDialog::new_export(Export::Pages, &doc, None);
        assert_eq!(d.page_export().unwrap().format, PageRaster::Png);
        d.format = Format::Jpeg;
        d.quality = 0.0;
        assert_eq!(d.page_export().unwrap_err(), T::BadQuality);
        d.quality = 70.0;
        assert_eq!(d.page_export().unwrap().format, PageRaster::Jpeg { quality: 70 });
        d.format = Format::Tiff;
        d.colors = ColorPick::Mono;
        d.threshold = 300.0;
        assert_eq!(d.page_export().unwrap_err(), T::BadThreshold);
        d.threshold = 100.0;
        d.tiff = TiffCompression::Group4;
        let o = d.page_export().unwrap();
        assert_eq!((o.format, o.color), (PageRaster::Tiff { compression: TiffCompression::Group4 }, RasterColor::Bilevel { threshold: 100 }));
        assert_eq!(o.extension(), "tif");
        // The CSV area: millimetres from the top left, empty for the page.
        let mut c = CreateDialog::new_export(Export::Csv, &doc, None);
        assert_eq!(c.csv_rect().unwrap()[0], 0.0);
        c.area = ["10".into(), "20".into(), "50".into(), "5".into()];
        let r = c.csv_rect().unwrap();
        assert!((r[2] - 60.0 * MM).abs() < 1e-9 && (r[3] - 25.0 * MM).abs() < 1e-9);
        c.area[2] = "x".into();
        assert!(c.csv_rect().is_err());
    }

    #[test]
    fn image_sizes_are_read() {
        let png = pdfrust_edit::dib_to_png(&{
            let mut d = Vec::new();
            for v in [40u32, 3, 2] {
                d.extend_from_slice(&v.to_le_bytes());
            }
            d.extend_from_slice(&1u16.to_le_bytes());
            d.extend_from_slice(&24u16.to_le_bytes());
            d.extend_from_slice(&[0; 24]);
            d.extend_from_slice(&[0; 24]);
            d
        })
        .unwrap();
        assert_eq!(image_size(&png), Some((3, 2)));
        let jpeg = pdfrust_edit::encode_jpeg(&[0; 5 * 4], 5, 4, pdfrust_edit::JpegColor::Gray, &pdfrust_edit::JpegOptions::default()).unwrap();
        assert_eq!(image_size(&jpeg), Some((5, 4)));
        assert_eq!(image_size(b"nothing"), None);
    }
}
