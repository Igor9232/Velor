//! Where the search bar looks: this document (the search thread of
//! `search.rs`, as before), all open tabs, the comments, the bookmarks,
//! the form fields, or the PDF files of a folder. Every scope compares text
//! with the same [`Query`] and options (match case, whole word, ignore
//! diacritics, regular expression).
//!
//! * Comments (contents, subject, author of every comment and reply),
//!   bookmarks (outline titles) and form fields (names, values, tooltips)
//!   are short lists the app already has: matched at once.
//! * Open tabs and folders go through [`MultiSearch`], on a thread of its
//!   own with progress and cancel, one document at a time (a document
//!   already open is searched as it is shown; others are opened, searched
//!   and dropped). Password-protected files are listed as skipped. Results
//!   are capped ([`MAX_GROUP_HITS`] per document, [`MAX_TOTAL_HITS`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

use egui::{Align, Color32, Layout, RichText, Vec2};
use pdfrust_core::PageSource;
use pdfrust_scene::{Document, PageText, Query, SearchOptions, Snippet};

use crate::l10n::{texts, Text};
use crate::ui::UiAction;
use crate::workflow::Action;

texts! { pub enum T {
    Scope = "Look in", "Traži u";
    ScopeDocument = "This document", "Ovaj dokument";
    ScopeTabs = "All open tabs", "Sve otvorene kartice";
    ScopeComments = "Comments", "Komentari";
    ScopeBookmarks = "Bookmarks", "Oznake";
    ScopeFields = "Form fields", "Polja obrasca";
    ScopeFolder = "Search in folder…", "Traži u mapi…";
    Subfolders = "Include subfolders", "Uključi podmape";
    Results = "Results", "Rezultati";
    // `{0}`: files done, `{1}`: all files.
    Progress = "Searching {0} of {1}…", "Pretraživanje {0} od {1}…";
    Listing = "Looking for PDF files…", "Traženje PDF datoteka…";
    Cancel = "Cancel", "Odustani";
    Close = "Close", "Zatvori";
    NothingFound = "Nothing found.", "Ništa nije pronađeno.";
    // `{0}`: count.
    Skipped = "Skipped ({0}):", "Preskočeno ({0}):";
    SkippedPassword = "password protected", "zaštićeno lozinkom";
    SkippedUnreadable = "cannot be read", "nije moguće pročitati";
    Truncated = "Only the first results are shown.", "Prikazani su samo prvi rezultati.";
    PageN = "page {0}", "stranica {0}";
    FolderTitle = "Search in folder", "Traži u mapi";
    ReadingOutline = "Reading the bookmarks…", "Čitanje oznaka…";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

pub const MAX_GROUP_HITS: usize = 500;
pub const MAX_TOTAL_HITS: usize = 5000;
/// Files looked at in a folder at most.
pub const MAX_FILES: usize = 5000;
const SNIPPET_CONTEXT: usize = 36;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    Document,
    Tabs,
    Comments,
    Bookmarks,
    Fields,
}

impl Scope {
    pub const ALL: [Scope; 5] = [Scope::Document, Scope::Tabs, Scope::Comments, Scope::Bookmarks, Scope::Fields];

    pub fn label(self) -> &'static str {
        match self {
            Scope::Document => T::ScopeDocument.get(),
            Scope::Tabs => T::ScopeTabs.get(),
            Scope::Comments => T::ScopeComments.get(),
            Scope::Bookmarks => T::ScopeBookmarks.get(),
            Scope::Fields => T::ScopeFields.get(),
        }
    }
}

/// The occurrences of `query` in a short `text` (a title, a comment), with
/// the text around the first; `None`: no match.
pub fn match_text(query: &Query, text: &str) -> Option<Snippet> {
    if text.trim().is_empty() {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    let boxes = chars.iter().map(|c| if c.is_whitespace() { [0.0; 4] } else { [0.0, 0.0, 1.0, 1.0] }).collect();
    let t = PageText::from_parts(chars, boxes);
    let m = t.search(query).into_iter().next()?;
    Some(t.snippet(m.range, SNIPPET_CONTEXT))
}

/// What a result leads to.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// Text on a page (page space rectangle).
    Text(Option<[f32; 4]>),
    Comment(pdfrust_annot::Id),
    /// An outline row.
    Bookmark(usize),
    Field,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub page: usize,
    pub snippet: Snippet,
    pub kind: Kind,
}

/// The results of one document.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub label: String,
    /// The tab it is open in (`app/tabs.rs` id).
    pub tab: Option<u64>,
    pub path: Option<PathBuf>,
    pub items: Vec<Item>,
}

/// Comments, their replies' too, that match (contents, subject, author).
pub fn match_comments(query: &Query, list: &[pdfrust_annot::Comment]) -> Vec<Item> {
    fn walk(query: &Query, c: &pdfrust_annot::Comment, out: &mut Vec<Item>) {
        let hit = [c.contents.as_str(), c.subject.as_str(), c.author.as_str()].into_iter().find_map(|t| match_text(query, t));
        if let Some(snippet) = hit {
            out.push(Item { page: c.page, snippet, kind: Kind::Comment(c.id) });
        }
        for r in &c.replies {
            walk(query, r, out);
        }
    }
    let mut out = Vec::new();
    for c in list {
        walk(query, c, &mut out);
    }
    out
}

/// Outline rows whose title matches (`(title, page)` per row).
pub fn match_bookmarks<'a>(query: &Query, rows: impl Iterator<Item = (&'a str, Option<usize>)>) -> Vec<Item> {
    rows.enumerate()
        .filter_map(|(i, (title, page))| match_text(query, title).map(|snippet| Item { page: page.unwrap_or(0), snippet, kind: Kind::Bookmark(i) }))
        .collect()
}

/// Form fields whose name, value or tooltip matches.
pub fn match_fields(query: &Query, fields: &[pdfrust_annot::Field]) -> Vec<Item> {
    fields
        .iter()
        .filter_map(|f| {
            let value = if f.values.len() > 1 { f.values.join(", ") } else { f.value.clone() };
            let snippet = [value.as_str(), f.name.as_str(), f.tooltip.as_deref().unwrap_or("")].into_iter().find_map(|t| match_text(query, t))?;
            let page = f.widgets.iter().find_map(|w| w.page).unwrap_or(0);
            Some(Item { page, snippet, kind: Kind::Field })
        })
        .collect()
}

// --------------------------------------------------------------- folders

/// The PDF files of `dir` (`recursive`: and its subfolders), sorted, at
/// most [`MAX_FILES`].
pub fn list_pdfs(dir: &Path, recursive: bool, cancel: &AtomicBool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        if cancel.load(Ordering::Relaxed) || out.len() >= MAX_FILES {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut subdirs = Vec::new();
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            let p = e.path();
            if ft.is_dir() {
                if recursive {
                    subdirs.push(p);
                }
            } else if ft.is_file() && p.extension().and_then(|x| x.to_str()).is_some_and(|x| x.eq_ignore_ascii_case("pdf")) {
                out.push(p);
            }
        }
        subdirs.sort();
        todo.extend(subdirs.into_iter().rev());
    }
    out.sort();
    out.truncate(MAX_FILES);
    out
}

/// A document to search.
pub enum Source {
    /// Opened, searched and dropped.
    Path(PathBuf),
    /// Already open (a tab), with what it shows.
    Doc(Arc<Document>, PathBuf),
}

pub struct Target {
    pub label: String,
    pub tab: Option<u64>,
    pub source: Source,
}

/// What the search covers.
pub enum Job {
    Targets(Vec<Target>),
    Folder { dir: PathBuf, recursive: bool },
}

enum Event {
    Total(usize),
    Doing(usize),
    Group(Group),
    Skipped(String, &'static str),
    Done(bool),
}

/// A search through several documents, on a thread of its own.
pub struct MultiSearch {
    rx: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    pub groups: Vec<Group>,
    /// (file, why).
    pub skipped: Vec<(String, &'static str)>,
    pub total: Option<usize>,
    pub done: usize,
    pub finished: bool,
    pub truncated: bool,
}

impl MultiSearch {
    pub fn start(job: Job, query: Query, wake: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let c = cancel.clone();
        std::thread::Builder::new()
            .name("pdfrust-search-many".into())
            .spawn(move || {
                let send = |e: Event| {
                    let ok = tx.send(e).is_ok();
                    wake();
                    ok
                };
                let targets = match job {
                    Job::Targets(t) => t,
                    Job::Folder { dir, recursive } => list_pdfs(&dir, recursive, &c)
                        .into_iter()
                        .map(|p| Target { label: p.strip_prefix(&dir).unwrap_or(&p).display().to_string(), tab: None, source: Source::Path(p) })
                        .collect(),
                };
                if !send(Event::Total(targets.len())) {
                    return;
                }
                let mut total = 0;
                let mut truncated = false;
                for (i, t) in targets.into_iter().enumerate() {
                    if c.load(Ordering::Relaxed) || !send(Event::Doing(i)) {
                        return;
                    }
                    let (doc, path) = match t.source {
                        Source::Doc(d, p) => (d, p),
                        Source::Path(p) => match Document::open(&p) {
                            Ok(d) => (d, p),
                            Err(pdfrust_core::SourceError::PasswordRequired) => {
                                send(Event::Skipped(t.label, T::SkippedPassword.get()));
                                continue;
                            }
                            Err(_) => {
                                send(Event::Skipped(t.label, T::SkippedUnreadable.get()));
                                continue;
                            }
                        },
                    };
                    let mut items = Vec::new();
                    for page in 0..doc.page_count() {
                        if c.load(Ordering::Relaxed) {
                            return;
                        }
                        let mut folded = None;
                        for h in crate::search::page_hits(&doc, page, &query, &mut folded).unwrap_or_default() {
                            if let Some(snippet) = h.snippet.clone() {
                                items.push(Item { page, snippet, kind: Kind::Text(h.rects.first().copied()) });
                            }
                        }
                        if items.len() >= MAX_GROUP_HITS || total + items.len() >= MAX_TOTAL_HITS {
                            items.truncate(MAX_GROUP_HITS.min(MAX_TOTAL_HITS - total.min(MAX_TOTAL_HITS)));
                            truncated = true;
                            break;
                        }
                    }
                    // (One document at a time: this one goes now.)
                    drop(doc);
                    total += items.len();
                    if !items.is_empty() && !send(Event::Group(Group { label: t.label, tab: t.tab, path: Some(path), items })) {
                        return;
                    }
                    if total >= MAX_TOTAL_HITS {
                        break;
                    }
                }
                send(Event::Done(truncated));
            })
            .map_err(|e| log::warn!("search: {e}"))
            .ok()?;
        Some(Self { rx, cancel, groups: Vec::new(), skipped: Vec::new(), total: None, done: 0, finished: false, truncated: false })
    }

    pub fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.finished = true;
    }

    /// Take what arrived; returns whether anything did.
    pub fn poll(&mut self) -> bool {
        let mut any = false;
        while let Ok(e) = self.rx.try_recv() {
            any = true;
            match e {
                Event::Total(n) => self.total = Some(n),
                Event::Doing(i) => self.done = i,
                Event::Group(g) => self.groups.push(g),
                Event::Skipped(f, why) => self.skipped.push((f, why)),
                Event::Done(t) => {
                    self.finished = true;
                    self.truncated = t;
                    self.done = self.total.unwrap_or(0);
                }
            }
        }
        any
    }
}

impl Drop for MultiSearch {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

// ------------------------------------------------------------ the interface

/// The search bar's scope, kept between runs of the interface.
#[derive(Debug, Default)]
struct BarState {
    scope: Scope,
    /// What was last asked for (scope, text, options).
    asked: Option<(Scope, String, SearchOptions)>,
    recursive: bool,
}

static BAR: Mutex<Option<BarState>> = Mutex::new(None);

fn bar<R>(f: impl FnOnce(&mut BarState) -> R) -> R {
    let mut g = BAR.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(BarState::default))
}

/// The scope chosen in the search bar.
pub fn scope() -> Scope {
    bar(|b| b.scope)
}

/// A search with this scope, text and options should run (it changed).
pub fn wants(scope: Scope, text: &str, opts: SearchOptions) -> bool {
    bar(|b| {
        let key = (scope, text.to_owned(), opts);
        if b.asked.as_ref() == Some(&key) {
            return false;
        }
        b.asked = Some(key);
        true
    })
}

/// Forget what was asked (the results were closed): the same search runs
/// again when asked for.
pub fn reset() {
    bar(|b| b.asked = None);
}

/// The second row of the search bar (`ui.rs`): the scope and "Search in
/// folder…".
pub fn bar_row(ui: &mut egui::Ui, text: &str, opts: SearchOptions, actions: &mut Vec<UiAction>) {
    let mut scope = scope();
    let mut folder = false;
    let mut recursive = bar(|b| b.recursive);
    ui.add_space(4.0);
    let sep = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover()).0;
    ui.painter().rect_filled(sep, egui::CornerRadius::ZERO, *crate::theme::CHROME_EDGE);
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.spacing_mut().interact_size.y = 26.0;
        ui.add(egui::Label::new(RichText::new(T::Scope.get()).size(crate::theme::LABEL).color(*crate::theme::TEXT_DIM)).selectable(false));
        let r = egui::ComboBox::from_id_salt("search-scope").selected_text(scope.label()).width(148.0).show_ui(ui, |ui| {
            for s in Scope::ALL {
                ui.selectable_value(&mut scope, s, s.label());
            }
        });
        crate::a11y::label(&r.response, egui::accesskit::Role::ComboBox, T::Scope.get());
        if ui.add(egui::Button::new(RichText::new(T::ScopeFolder.get()).size(crate::theme::LABEL)).min_size(Vec2::new(0.0, 26.0))).clicked() {
            folder = true;
        }
        if ui.checkbox(&mut recursive, RichText::new(T::Subfolders.get()).size(crate::theme::LABEL)).changed() {
            bar(|b| b.recursive = recursive);
        }
    });
    bar(|b| b.scope = scope);
    if folder {
        actions.push(UiAction::Workflow(Action::SearchFolder { text: text.to_owned(), opts, recursive }));
    } else if scope != Scope::Document && wants(scope, text, opts) {
        actions.push(UiAction::Workflow(Action::ScopeSearch { scope, text: text.to_owned(), opts }));
    } else if scope == Scope::Document {
        bar(|b| b.asked = None);
    }
}

/// The results of another scope than this document.
#[derive(Default)]
pub struct Results {
    pub open: bool,
    pub title: String,
    pub groups: Vec<Group>,
    pub running: Option<MultiSearch>,
    /// A message instead of results (the bookmarks are being read).
    pub note: Option<String>,
}

/// A result chosen in the list: (group, item).
pub fn results_window(ctx: &egui::Context, area: egui::Rect, r: &mut Results) -> Option<(usize, usize)> {
    if !r.open {
        return None;
    }
    let mut chosen = None;
    let mut open = true;
    let mut cancel = false;
    let pos = egui::pos2(area.right() - 12.0, area.top() + 96.0);
    egui::Window::new(format!("{} — {}", T::Results.get(), r.title))
        .id(egui::Id::unique("pdfrust-scope-results"))
        .open(&mut open)
        .pivot(egui::Align2::RIGHT_TOP)
        .default_pos(pos)
        .default_size(Vec2::new(crate::toolkit::dialog_width(ctx, 500.0), crate::toolkit::list_height(ctx, 0.7, 360.0, 540.0)))
        .collapsible(false)
        .resizable(true)
        .show(ctx, |ui| {
            if let Some(m) = &r.running {
                if !m.finished {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        let t = match m.total {
                            Some(n) => T::Progress.fill(&[&(m.done + 1).min(n), &n]),
                            None => T::Listing.get().to_owned(),
                        };
                        ui.label(RichText::new(t).color(*crate::theme::TEXT_DIM));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button(T::Cancel.get()).clicked() {
                                cancel = true;
                            }
                        });
                    });
                }
            }
            if let Some(n) = &r.note {
                ui.label(RichText::new(n).color(*crate::theme::TEXT_DIM));
            }
            let groups: &[Group] = match &r.running {
                Some(m) => &m.groups,
                None => &r.groups,
            };
            let finished = r.running.as_ref().is_none_or(|m| m.finished);
            if groups.is_empty() && finished && r.note.is_none() {
                ui.label(RichText::new(T::NothingFound.get()).color(*crate::theme::TEXT_DIM));
            }
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for (gi, g) in groups.iter().enumerate() {
                    let header = format!("{}  ({})", g.label, g.items.len());
                    egui::CollapsingHeader::new(RichText::new(header).strong()).id_salt(("scope-group", gi)).default_open(true).show(ui, |ui| {
                        for (ii, it) in g.items.iter().enumerate() {
                            if snippet_row(ui, it).clicked() {
                                chosen = Some((gi, ii));
                            }
                        }
                    });
                }
                if let Some(m) = &r.running {
                    if m.truncated {
                        ui.label(RichText::new(T::Truncated.get()).size(crate::theme::CAPTION).color(*crate::theme::TEXT_DIM));
                    }
                    if !m.skipped.is_empty() {
                        ui.add_space(6.0);
                        ui.label(RichText::new(T::Skipped.fill(&[&m.skipped.len()])).size(crate::theme::CAPTION).color(*crate::theme::TEXT_DIM));
                        for (f, why) in &m.skipped {
                            ui.label(RichText::new(format!("{f} — {why}")).size(crate::theme::CAPTION).color(*crate::theme::TEXT_DIM));
                        }
                    }
                }
            });
        });
    if cancel {
        if let Some(m) = &mut r.running {
            m.cancel();
        }
    }
    if !open {
        r.open = false;
        if let Some(m) = &mut r.running {
            m.cancel();
        }
        reset();
    }
    chosen
}

fn snippet_row(ui: &mut egui::Ui, it: &Item) -> egui::Response {
    use egui::text::{LayoutJob, TextFormat};
    let mut job = LayoutJob::default();
    let dim = TextFormat { color: (*crate::theme::TEXT_DIM).into(), font_id: egui::FontId::proportional(crate::theme::CAPTION), ..Default::default() };
    job.append(&format!("{}  ", T::PageN.fill(&[&(it.page + 1)])), 0.0, dim);
    let normal = TextFormat { color: (*crate::theme::TEXT).into(), font_id: egui::FontId::proportional(crate::theme::LABEL), ..Default::default() };
    let strong = TextFormat { background: Color32::from_rgba_unmultiplied(240, 170, 40, 90), ..normal.clone() };
    for (i, c) in it.snippet.text.chars().enumerate() {
        let f = if it.snippet.highlight.contains(&i) { strong.clone() } else { normal.clone() };
        let mut b = [0u8; 4];
        job.append(c.encode_utf8(&mut b), 0.0, f);
    }
    job.wrap.max_width = ui.available_width();
    ui.add(egui::Button::new(job).frame(false).wrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(text: &str, f: impl FnOnce(&mut SearchOptions)) -> Query {
        let mut o = SearchOptions::default();
        f(&mut o);
        Query::new(text, o).unwrap()
    }

    #[test]
    fn short_texts_match_with_every_option() {
        let s = match_text(&q("kovac", |o| o.ignore_diacritics = true), "Pregledao Ivan Kovač, ured").unwrap();
        assert!(s.text.contains("Kovač"));
        assert!(match_text(&q("kovac", |_| {}), "Ivan Kovač").is_none(), "diacritics kept");
        assert!(match_text(&q("Ivan", |o| o.case_sensitive = true), "ivan").is_none());
        assert!(match_text(&q("van", |o| o.whole_word = true), "Ivan").is_none());
        assert!(match_text(&q("van", |_| {}), "Ivan").is_some());
        assert!(match_text(&q(r"\d{4}", |o| o.regex = true), "Invoice 2026").is_some());
        assert!(match_text(&q("x", |_| {}), "   ").is_none());
    }

    #[test]
    fn lists_of_bookmarks_and_fields_match() {
        let rows = [("Introduction", Some(0)), ("Chapter two", Some(4)), ("Index", None)];
        let hits = match_bookmarks(&q("in", |_| {}), rows.iter().map(|(t, p)| (*t, *p)));
        assert_eq!(hits.iter().map(|h| (h.page, h.kind.clone())).collect::<Vec<_>>(), [(0, Kind::Bookmark(0)), (0, Kind::Bookmark(2))]);
    }

    #[test]
    fn folders_are_searched_one_file_at_a_time_and_locked_ones_skipped() {
        let d = std::env::temp_dir().join(format!("pdfrust-folder-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let bytes = pdfrust_scene::testpdf::simple(1, &[], |_| Vec::new()).finish(1);
        std::fs::write(d.join("a.pdf"), &bytes).unwrap();
        std::fs::write(d.join("broken.PDF"), b"not a pdf").unwrap();
        std::fs::write(d.join("notes.txt"), b"x").unwrap();
        std::fs::write(d.join("sub").join("b.pdf"), &bytes).unwrap();
        let no = AtomicBool::new(false);
        let names = |v: Vec<PathBuf>| v.iter().map(|p| p.strip_prefix(&d).unwrap().to_string_lossy().replace('\\', "/")).collect::<Vec<_>>();
        assert_eq!(names(list_pdfs(&d, false, &no)), ["a.pdf", "broken.PDF"]);
        assert_eq!(names(list_pdfs(&d, true, &no)), ["a.pdf", "broken.PDF", "sub/b.pdf"]);
        let mut m = MultiSearch::start(Job::Folder { dir: d.clone(), recursive: true }, q("zzz-nothing", |_| {}), Arc::new(|| {})).unwrap();
        for _ in 0..500 {
            m.poll();
            if m.finished {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(m.finished);
        assert_eq!(m.total, Some(3));
        assert!(m.groups.is_empty());
        assert_eq!(m.skipped, [("broken.PDF".to_owned(), T::SkippedUnreadable.get())]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_same_search_is_asked_for_once() {
        let o = SearchOptions::default();
        reset();
        assert!(wants(Scope::Comments, "a", o));
        assert!(!wants(Scope::Comments, "a", o));
        assert!(wants(Scope::Comments, "ab", o));
        assert!(wants(Scope::Bookmarks, "ab", o));
        reset();
        assert!(wants(Scope::Bookmarks, "ab", o));
    }
}
