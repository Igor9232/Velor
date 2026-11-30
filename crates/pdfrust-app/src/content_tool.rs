//! "Edit content": changing what a page draws (its text, images and
//! drawings) with `pdfrust_edit::content_edit`.
//!
//! The tool lists the objects of the page in view on a background thread
//! (the library's interpretation of the page: ids, boxes, what each object
//! allows), and the user selects, moves, scales, turns, deletes, reorders,
//! recolours, replaces and edits them. Nothing is written while they do:
//! each change is a pending [`Edit`], previewed by drawing over the page
//! (`content_tool_ui.rs`), with an undo/redo stack of its own; every new
//! change is checked by the library in the background (an edit it cannot
//! do exactly is taken back, with the reason). "Apply" writes them all at
//! once through the page tools' write flow (`toolkit::WriteFlow`: notices
//! for signed and encrypted files, keep-encryption, replacing the open
//! file, the view shown again); "Cancel" drops them, after asking.
//!
//! Content editing is a full rewrite of the file (signatures go), unlike
//! the annotation editor's incremental saves: it needs the annotation
//! changes saved first, as the page tools do.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pdfrust_edit::content_edit::{self, ContentEditError, Edit, Kind, Note, ObjectId, PageContent, TextPlan};
use pdfrust_edit::{Doc, EditError, Options, Output, ProcessError, Progress};

use crate::l10n::Text;
use crate::toolkit::{Done, Poll, Task, Wake, WriteFlow};

pub type M = [f64; 6];

/// `a` then `b` (row vectors, as PDF).
pub fn mul(a: &M, b: &M) -> M {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

pub fn apply(m: &M, p: [f64; 2]) -> [f64; 2] {
    [p[0] * m[0] + p[1] * m[2] + m[4], p[0] * m[1] + p[1] * m[3] + m[5]]
}

pub fn invert(m: &M) -> Option<M> {
    let det = m[0] * m[3] - m[1] * m[2];
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let (a, b, c, d) = (m[3] / det, -m[1] / det, -m[2] / det, m[0] / det);
    Some([a, b, c, d, -(m[4] * a + m[5] * c), -(m[4] * b + m[5] * d)])
}

pub const IDENTITY: M = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// Whether a matrix changes nothing.
pub fn is_identity(m: &M) -> bool {
    m.iter().zip(IDENTITY).all(|(a, b)| (a - b).abs() < 1e-9)
}

// ------------------------------------------------------------ requests

thread_local! {
    static OPEN: Cell<bool> = const { Cell::new(false) };
    static MENU: Cell<MenuState> = const { Cell::new(MenuState { open: false, denied: false }) };
    static SCROLL: Cell<Option<(f32, f32)>> = const { Cell::new(None) };
}

/// What the menu shows of the tool (as of the last run).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MenuState {
    pub open: bool,
    /// The document's permissions do not allow changing it.
    pub denied: bool,
}

/// The menu asked for the tool.
pub fn request_open() {
    OPEN.with(|o| o.set(true));
}

pub(crate) fn take_open() -> bool {
    OPEN.with(|o| o.replace(false))
}

pub fn menu_state() -> MenuState {
    MENU.with(|m| m.get())
}

pub(crate) fn set_menu_state(s: MenuState) {
    MENU.with(|m| m.set(s));
}

/// The wheel turned over the tool's layer on the page (egui points): the
/// application scrolls the view by it (the layer takes the pointer).
pub fn take_scroll() -> Option<(f32, f32)> {
    SCROLL.with(|s| s.take())
}

pub(crate) fn add_scroll(dx: f32, dy: f32) {
    SCROLL.with(|s| {
        let (x, y) = s.get().unwrap_or((0.0, 0.0));
        s.set(Some((x + dx, y + dy)));
    });
}

// -------------------------------------------------------------- context

/// The shown document as the tool sees it.
pub struct ContentCtx<'a> {
    pub path: &'a Path,
    /// 0-based page in view.
    pub page: usize,
    pub count: usize,
    /// Page `page` on screen and the page area (egui points), the view's
    /// turn (degrees clockwise).
    pub page_rect: Option<egui::Rect>,
    pub viewport: Option<egui::Rect>,
    pub rotation: u32,
    /// The annotation editor has unsaved changes.
    pub dirty: bool,
    /// The document's permissions allow changing it.
    pub modify: bool,
    /// The password the document was opened with.
    pub password: Option<String>,
}

// ---------------------------------------------------------------- state

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Select,
    AddText,
    AddImage,
}

/// A drag on the page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Drag {
    /// Moving the selection from this screen point.
    Move { from: [f32; 2] },
    /// A handle: the fixed screen point, the screen box when it started,
    /// which edges move (left, top, right, bottom).
    Scale { anchor: [f32; 2], start: [f32; 4], edges: [bool; 4] },
    /// Turning about this screen point, from this angle.
    Rotate { centre: [f32; 2], from: f32 },
}

/// What the text editor writes.
#[derive(Debug, Clone, PartialEq)]
pub enum TextTarget {
    Line(ObjectId),
    New { at: [f64; 2] },
}

/// The in-place text editor.
pub struct TextEditor {
    pub page: usize,
    pub target: TextTarget,
    pub text: String,
    pub original: String,
    /// The line has a paragraph that can be re-wrapped; the user's choice.
    pub paragraph_ok: bool,
    pub as_paragraph: bool,
    /// What the library says of the text as it is now.
    pub plan: Option<Result<TextPlan, String>>,
    pub plan_for: Option<(String, bool)>,
    pub plan_task: Option<((String, bool), Task<Result<TextPlan, content_edit::Refusal>>)>,
    pub focused: bool,
    /// The editor's box on screen (last run), for clicks away.
    pub rect: Option<egui::Rect>,
}

/// A file dialog or image job of the tool.
pub enum FileJob {
    Replace(ObjectId),
    Add([f64; 2]),
    Extract,
}

pub struct ContentTool {
    pub open: bool,
    pub wake: Option<Wake>,
    pub path: PathBuf,
    pub password: Option<String>,
    pub page: usize,
    /// The objects of `page` (or of the form `inside` on it).
    pub listing: Option<Arc<PageContent>>,
    pub listing_error: Option<String>,
    listing_task: Option<((usize, Option<ObjectId>), Task<Result<PageContent, String>>)>,
    pub inside: Option<ObjectId>,
    pub selected: Option<ObjectId>,
    pub hover: Option<ObjectId>,
    /// Where the last click was (user space) and which of the objects
    /// there Tab picked.
    pub cycle: Option<([f64; 2], usize)>,
    pub edits: Vec<Edit>,
    pub redo: Vec<Edit>,
    pub drag: Option<Drag>,
    /// The change the drag makes now (user space).
    pub live: Option<M>,
    pub text: Option<TextEditor>,
    pub mode: Mode,
    pub flow: WriteFlow,
    pub done: Option<Done>,
    /// A refusal or error to show (in the interface language).
    pub message: Option<String>,
    check: Option<(usize, Task<Result<Vec<Note>, ContentEditError>>)>,
    pub notes: Vec<Note>,
    pub checking: bool,
    pub hint: bool,
    pub confirm_cancel: bool,
    /// "Save first": shown instead of opening.
    pub blocked: Option<String>,
    pub file: Option<(FileJob, Task<Result<Option<(PathBuf, Vec<u8>)>, String>>)>,
    pub colour: [f32; 3],
    pub add_size: f32,
    pub add_style: pdfrust_edit::content_edit::FontStyle,
    /// The document can be changed (its permissions).
    pub modify: bool,
    /// Added images' file names (by their edit), for the preview.
    pub added_names: Vec<(usize, String)>,
}

static HINT_SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Default for ContentTool {
    fn default() -> Self {
        Self::new()
    }
}

impl ContentTool {
    pub fn new() -> Self {
        ContentTool {
            open: false,
            wake: None,
            path: PathBuf::new(),
            password: None,
            page: 0,
            listing: None,
            listing_error: None,
            listing_task: None,
            inside: None,
            selected: None,
            hover: None,
            cycle: None,
            edits: Vec::new(),
            redo: Vec::new(),
            drag: None,
            live: None,
            text: None,
            mode: Mode::Select,
            flow: WriteFlow::new(None),
            done: None,
            message: None,
            check: None,
            notes: Vec::new(),
            checking: false,
            hint: false,
            confirm_cancel: false,
            blocked: None,
            file: None,
            colour: [0.8, 0.0, 0.0],
            add_size: 12.0,
            add_style: Default::default(),
            modify: true,
            added_names: Vec::new(),
        }
    }

    pub fn set_wake(&mut self, wake: Wake) {
        self.wake = Some(wake);
    }

    pub fn is_open(&self) -> bool {
        self.open || self.blocked.is_some()
    }

    fn wake(&self) -> Wake {
        self.wake.clone().unwrap_or_else(|| Arc::new(|| {}))
    }

    /// Open on the shown document (not with unsaved annotation changes).
    pub fn start(&mut self, cx: &ContentCtx<'_>) {
        if cx.dirty {
            self.blocked = Some(crate::content_tool_ui::T::SaveFirst.get().to_owned());
            return;
        }
        *self = ContentTool { wake: self.wake.take(), colour: self.colour, add_size: self.add_size, add_style: self.add_style, ..ContentTool::new() };
        self.open = true;
        self.path = cx.path.to_path_buf();
        self.password = cx.password.clone();
        self.flow = WriteFlow::new(cx.password.as_deref());
        self.page = cx.page;
        self.modify = cx.modify;
        self.hint = !HINT_SHOWN.swap(true, std::sync::atomic::Ordering::Relaxed);
        self.load();
    }

    pub fn dismiss_hint(&mut self) {
        self.hint = false;
    }

    /// Close without writing.
    pub fn close(&mut self) {
        self.open = false;
        self.edits.clear();
        self.redo.clear();
        self.text = None;
        self.drag = None;
        self.listing = None;
        self.listing_task = None;
        self.confirm_cancel = false;
        self.done = None;
    }

    /// Read the objects of the page in view (or of the form entered).
    pub fn load(&mut self) {
        let key = (self.page, self.inside.clone());
        if self.listing_task.as_ref().is_some_and(|t| t.0 == key) {
            return;
        }
        let (path, pw, page, inside) = (self.path.clone(), self.password.clone(), self.page, self.inside.clone());
        self.listing_error = None;
        self.listing_task = Task::spawn(&self.wake(), "pdfrust-content-list", move |_| {
            let doc = Doc::open_with(&path, pw.as_deref()).map_err(|e| crate::pagetools::text::edit_error(&e))?;
            content_edit::list(&doc, page, inside.as_ref()).map_err(|e| error_text(&e))
        })
        .map(|t| (key, t));
    }

    /// The page in view changed (or the form left): the selection goes.
    pub fn set_page(&mut self, page: usize) {
        if page == self.page || self.drag.is_some() || self.text.is_some() {
            return;
        }
        self.page = page;
        self.inside = None;
        self.selected = None;
        self.hover = None;
        self.cycle = None;
        self.listing = None;
        self.load();
    }

    pub fn enter(&mut self, form: ObjectId) {
        self.inside = Some(form);
        self.selected = None;
        self.listing = None;
        self.load();
    }

    pub fn leave(&mut self) {
        if self.inside.take().is_some() {
            self.selected = None;
            self.listing = None;
            self.load();
        }
    }

    /// Answers of the background work.
    pub fn poll(&mut self) -> Option<Done> {
        if let Some((key, t)) = &mut self.listing_task {
            match t.poll() {
                Poll::Pending => {}
                Poll::Done(r) => {
                    let key = key.clone();
                    self.listing_task = None;
                    if key == (self.page, self.inside.clone()) {
                        match r {
                            Ok(c) => self.listing = Some(Arc::new(c)),
                            Err(e) => self.listing_error = Some(e),
                        }
                    }
                }
                Poll::Lost => self.listing_task = None,
            }
        }
        if let Some((n, t)) = &mut self.check {
            match t.poll() {
                Poll::Pending => {}
                Poll::Done(r) => {
                    let n = *n;
                    self.check = None;
                    self.checking = false;
                    if n == self.edits.len() {
                        match r {
                            Ok(notes) => self.notes = notes,
                            Err(ContentEditError::Refused { edit, reason }) if edit < self.edits.len() => {
                                // The change that cannot be done is taken back.
                                self.edits.remove(edit);
                                self.added_names.retain(|(e, _)| *e != edit);
                                self.message = Some(crate::content_tool_ui::refused_text(&reason));
                                self.recheck();
                            }
                            Err(e) => self.message = Some(error_text(&e)),
                        }
                    } else {
                        self.recheck();
                    }
                }
                Poll::Lost => {
                    self.check = None;
                    self.checking = false;
                }
            }
        }
        if let Some(t) = &mut self.text {
            if let Some((key, task)) = &mut t.plan_task {
                match task.poll() {
                    Poll::Pending => {}
                    Poll::Done(r) => {
                        t.plan_for = Some(key.clone());
                        t.plan = Some(r.map_err(|e| crate::content_tool_ui::refused_text(&e)));
                        t.plan_task = None;
                    }
                    Poll::Lost => t.plan_task = None,
                }
            }
        }
        let wake = self.wake();
        if let Some(d) = self.flow.poll(&wake) {
            return Some(d);
        }
        None
    }

    /// The file job finished: its result.
    pub fn poll_file(&mut self) -> Option<(FileJob, Result<Option<(PathBuf, Vec<u8>)>, String>)> {
        let (_, t) = self.file.as_mut()?;
        match t.poll() {
            Poll::Pending => None,
            Poll::Done(r) => {
                let (job, _) = self.file.take().expect("file job");
                Some((job, r))
            }
            Poll::Lost => {
                self.file = None;
                None
            }
        }
    }

    /// Check the pending edits with the library (in the background).
    pub fn recheck(&mut self) {
        if self.edits.is_empty() {
            self.notes.clear();
            self.checking = false;
            self.check = None;
            return;
        }
        if self.check.is_some() {
            // The answer is for fewer edits: asked again when it comes.
            return;
        }
        let (path, pw, edits) = (self.path.clone(), self.password.clone(), self.edits.clone());
        let n = edits.len();
        self.checking = true;
        self.check = Task::spawn(&self.wake(), "pdfrust-content-check", move |_| {
            let doc = Doc::open_with(&path, pw.as_deref())?;
            content_edit::check(&doc, &edits)
        })
        .map(|t| (n, t));
    }

    /// A new change.
    pub fn push(&mut self, e: Edit) {
        self.edits.push(e);
        self.redo.clear();
        self.message = None;
        self.recheck();
    }

    pub fn undo(&mut self) {
        if let Some(e) = self.edits.pop() {
            let n = self.edits.len();
            self.added_names.retain(|(k, _)| *k != n);
            self.redo.push(e);
            self.message = None;
            self.recheck();
        }
    }

    pub fn redo(&mut self) {
        if let Some(e) = self.redo.pop() {
            self.edits.push(e);
            self.recheck();
        }
    }

    /// Background work is running: the interface looks at it again soon
    /// (a finished thread only wakes the window, it does not run egui).
    pub fn pending_work(&self) -> bool {
        self.listing_task.is_some()
            || self.check.is_some()
            || self.file.is_some()
            || self.text.as_ref().is_some_and(|t| t.plan_task.is_some())
            || self.flow.busy()
            || !self.flow.idle()
    }

    pub fn selected_object(&self) -> Option<&content_edit::ContentObject> {
        let id = self.selected.as_ref()?;
        self.listing.as_ref()?.get(id)
    }

    /// The text plan for the editor's text (asked in the background when
    /// it changed).
    pub fn plan_editor(&mut self) {
        let (path, pw) = (self.path.clone(), self.password.clone());
        let wake = self.wake();
        let Some(t) = &mut self.text else { return };
        let TextTarget::Line(id) = &t.target else { return };
        let key = (t.text.clone(), t.as_paragraph);
        if t.plan_for.as_ref() == Some(&key) || t.plan_task.as_ref().is_some_and(|p| p.0 == key) || t.plan_task.is_some() {
            return;
        }
        if t.text.trim().is_empty() {
            return;
        }
        let (id, page, k2) = (id.clone(), t.page, key.clone());
        t.plan_task = Task::spawn(&wake, "pdfrust-content-plan", move |_| {
            let doc = Doc::open_with(&path, pw.as_deref()).map_err(|_| content_edit::Refusal::Unreadable)?;
            content_edit::plan_text(&doc, page, &id, &k2.0, k2.1)
        })
        .map(|task| (key, task));
    }

    /// Write the pending edits: over the open file (`over`) or into a new
    /// one.
    pub fn apply(&mut self, cx: &ContentCtx<'_>, over: bool) {
        if cx.dirty {
            self.message = Some(crate::toolkit::text::T::SaveFirst.get().to_owned());
            return;
        }
        if self.edits.is_empty() || self.checking {
            return;
        }
        let (path, edits) = (self.path.clone(), self.edits.clone());
        let job: crate::toolkit::JobOut = Arc::new(move |out: &Path, opts: &Options, output: &Output, p: &Progress| {
            let doc = Doc::open_with(&path, opts.password.as_deref())?;
            match content_edit::apply(doc, &edits, out, opts, output, p) {
                Ok(r) => {
                    let mut d = Done::of(&r.outcome);
                    for n in &r.notes {
                        d.notes.push(crate::content_tool_ui::note_text(n));
                    }
                    d.notes.dedup();
                    Ok(d)
                }
                Err(ContentEditError::Process(e)) => Err(e),
                Err(ContentEditError::Refused { reason, .. }) => Err(ProcessError::Edit(EditError::Write {
                    path: out.to_path_buf(),
                    error: std::io::Error::other(crate::content_tool_ui::refused_text(&reason)),
                })),
            }
        });
        let target = if over {
            crate::toolkit::Target::Over(self.path.clone())
        } else {
            crate::toolkit::Target::AskFile {
                dir: self.path.parent().map(Path::to_path_buf),
                name: crate::pagetools::text::T::NameEdited.fill(&[&crate::toolkit::stem(&self.path)]),
            }
        };
        let wake = self.wake();
        self.flow.start_out(&wake, vec![self.path.clone()], target, job);
    }

    /// Pick an image file (to replace `id` or to add at `at`), or save the
    /// selected image.
    pub fn file_job(&mut self, job: FileJob) {
        if self.file.is_some() {
            return;
        }
        use crate::content_tool_ui::T;
        let (path, pw, page) = (self.path.clone(), self.password.clone(), self.page);
        let dir = self.path.parent().map(Path::to_path_buf);
        let sel = self.selected.clone();
        let stem = crate::toolkit::stem(&self.path);
        let t = match &job {
            FileJob::Replace(_) | FileJob::Add(_) => {
                let title = if matches!(job, FileJob::Add(_)) { T::AddImageTitle.get() } else { T::ReplaceTitle.get() };
                Task::spawn(&self.wake(), "pdfrust-content-file", move |_| {
                    let Some(p) = crate::toolkit::open_dialog(title, crate::toolkit::text::T::ImagesFilter.get(), crate::toolkit::IMAGES, dir) else {
                        return Ok(None);
                    };
                    let data = std::fs::read(&p).map_err(|e| e.to_string())?;
                    if image_size(&data).is_none() {
                        return Err(T::NotImage.get().to_owned());
                    }
                    Ok(Some((p, data)))
                })
            }
            FileJob::Extract => {
                let Some(id) = sel else { return };
                Task::spawn(&self.wake(), "pdfrust-content-file", move |_| {
                    let doc = Doc::open_with(&path, pw.as_deref()).map_err(|e| crate::pagetools::text::edit_error(&e))?;
                    let x = content_edit::extract_image(&doc, page, &id).map_err(|e| crate::content_tool_ui::refused_text(&e))?;
                    drop(doc);
                    let name = format!("{stem}-image.{}", x.ext);
                    let filter = if x.ext == "jpg" { "JPEG" } else { "PNG" };
                    let ext: &'static [&'static str] = if x.ext == "jpg" { &["jpg"] } else { &["png"] };
                    let Some(out) = crate::toolkit::save_dialog(T::ExtractTitle.get(), filter, ext, dir, &name) else { return Ok(None) };
                    std::fs::write(&out, &x.data).map_err(|e| e.to_string())?;
                    Ok(Some((out, Vec::new())))
                })
            }
        };
        if let Some(t) = t {
            self.file = Some((job, t));
        }
    }
}

/// A content-editing error in the interface language.
pub fn error_text(e: &ContentEditError) -> String {
    match e {
        ContentEditError::Process(p) => crate::security_ui::process_error(p),
        ContentEditError::Refused { reason, .. } => crate::content_tool_ui::refused_text(reason),
    }
}

/// Pixel size of a PNG or JPEG file.
pub fn image_size(d: &[u8]) -> Option<(u32, u32)> {
    if d.starts_with(b"\x89PNG\r\n\x1a\n") && d.len() >= 24 {
        let w = u32::from_be_bytes([d[16], d[17], d[18], d[19]]);
        let h = u32::from_be_bytes([d[20], d[21], d[22], d[23]]);
        return (w > 0 && h > 0).then_some((w, h));
    }
    if !d.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    while i + 9 < d.len() {
        if d[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = d[i + 1];
        if m == 0xFF || m == 0x01 || (0xD0..=0xD7).contains(&m) {
            i += if m == 0xFF { 1 } else { 2 };
            continue;
        }
        let len = usize::from(u16::from_be_bytes([d[i + 2], d[i + 3]]));
        if (0xC0..=0xCF).contains(&m) && !matches!(m, 0xC4 | 0xC8 | 0xCC) {
            let h = u32::from(u16::from_be_bytes([d[i + 5], d[i + 6]]));
            let w = u32::from(u16::from_be_bytes([d[i + 7], d[i + 8]]));
            return (w > 0 && h > 0).then_some((w, h));
        }
        i += 2 + len;
    }
    None
}

// ------------------------------------------------------------- geometry

/// User space of the page to the screen (egui points) and back.
#[derive(Debug, Clone, Copy)]
pub struct Map {
    /// User space to screen.
    pub m: M,
    pub inv: M,
    /// Screen points per user unit.
    pub zoom: f64,
}

impl Map {
    /// The page `rect` on screen shows the page as `content` says it is
    /// shown, turned by the view's `rot`.
    pub fn new(content: &PageContent, rect: egui::Rect, rot: u32) -> Option<Map> {
        let c = content.crop;
        let corners = [[c[0], c[1]], [c[2], c[1]], [c[0], c[3]], [c[2], c[3]]];
        let (mut w, mut h) = (0.0f64, 0.0f64);
        for p in corners {
            let s = apply(&content.to_shown, p);
            w = w.max(s[0]);
            h = h.max(s[1]);
        }
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        // Shown points to 0..1, the view's turn, to the screen rectangle.
        let unit = [1.0 / w, 0.0, 0.0, 1.0 / h, 0.0, 0.0];
        let turn: M = match rot % 360 {
            90 => [0.0, 1.0, -1.0, 0.0, 1.0, 0.0],
            180 => [-1.0, 0.0, 0.0, -1.0, 1.0, 1.0],
            270 => [0.0, -1.0, 1.0, 0.0, 0.0, 1.0],
            _ => IDENTITY,
        };
        let screen = [f64::from(rect.width()), 0.0, 0.0, f64::from(rect.height()), f64::from(rect.left()), f64::from(rect.top())];
        let m = mul(&mul(&mul(&content.to_shown, &unit), &turn), &screen);
        let inv = invert(&m)?;
        let zoom = (m[0] * m[0] + m[1] * m[1]).sqrt();
        Some(Map { m, inv, zoom })
    }

    pub fn screen(&self, p: [f64; 2]) -> egui::Pos2 {
        let s = apply(&self.m, p);
        egui::pos2(s[0] as f32, s[1] as f32)
    }

    pub fn user(&self, p: egui::Pos2) -> [f64; 2] {
        apply(&self.inv, [f64::from(p.x), f64::from(p.y)])
    }

    /// A change made on the screen (`s`, screen points) as a change in
    /// user space.
    pub fn to_user_change(&self, s: &M) -> M {
        mul(&mul(&self.m, s), &self.inv)
    }
}

/// A move on the screen.
pub fn screen_move(dx: f64, dy: f64) -> M {
    [1.0, 0.0, 0.0, 1.0, dx, dy]
}

/// Scaling about a screen point.
pub fn screen_scale(a: [f64; 2], sx: f64, sy: f64) -> M {
    [sx, 0.0, 0.0, sy, a[0] * (1.0 - sx), a[1] * (1.0 - sy)]
}

/// Turning about a screen point (radians, clockwise on the screen).
pub fn screen_turn(c: [f64; 2], a: f64) -> M {
    let (s, co) = a.sin_cos();
    [co, s, -s, co, c[0] - c[0] * co + c[1] * s, c[1] - c[0] * s - c[1] * co]
}

/// The scale factors of a handle drag: the box `start` (screen: x0, y0,
/// x1, y1) with `edges` moved to `p`, kept the same shape with `keep`.
pub fn handle_scale(start: [f32; 4], edges: [bool; 4], anchor: [f32; 2], p: [f32; 2], keep: bool) -> (f64, f64) {
    let w = f64::from((start[2] - start[0]).max(1e-3));
    let h = f64::from((start[3] - start[1]).max(1e-3));
    let mut sx = 1.0;
    let mut sy = 1.0;
    if edges[0] || edges[2] {
        sx = f64::from(p[0] - anchor[0]).abs() / w;
    }
    if edges[1] || edges[3] {
        sy = f64::from(p[1] - anchor[1]).abs() / h;
    }
    let horizontal = edges[0] || edges[2];
    let vertical = edges[1] || edges[3];
    if keep {
        let s = match (horizontal, vertical) {
            (true, true) => sx.max(sy),
            (true, false) => sx,
            _ => sy,
        };
        sx = s;
        sy = s;
    }
    (sx.max(0.02), sy.max(0.02))
}

/// What the pending edits do to each object of a page, for the preview
/// and for hit testing.
#[derive(Debug, Clone, Default)]
pub struct Effect {
    pub deleted: bool,
    pub transform: Option<M>,
    pub fill: Option<[f32; 3]>,
    pub stroke: Option<[f32; 3]>,
    pub text: Option<(String, bool)>,
    pub image: bool,
    pub order: i32,
}

/// The effect of `edits` on object `id` of page `page`.
pub fn effect(edits: &[Edit], page: usize, id: &ObjectId) -> Effect {
    let mut e = Effect::default();
    for ed in edits.iter().filter(|x| x.page() == page && x.id() == Some(id)) {
        match ed {
            Edit::Delete { .. } => e.deleted = true,
            Edit::Transform { matrix, .. } => e.transform = Some(e.transform.map_or(*matrix, |t| mul(&t, matrix))),
            Edit::Order { step, .. } => e.order += if *step == content_edit::OrderStep::Forward { 1 } else { -1 },
            Edit::SetColor { fill, stroke, .. } => {
                e.fill = fill.or(e.fill);
                e.stroke = stroke.or(e.stroke);
            }
            Edit::ReplaceText { text, paragraph, .. } => e.text = Some((text.clone(), *paragraph)),
            Edit::ReplaceImage { .. } => e.image = true,
            Edit::AddText { .. } | Edit::AddImage { .. } => {}
        }
    }
    e
}

/// The object's corners after the pending edits (user space).
pub fn effective_quad(o: &content_edit::ContentObject, e: &Effect) -> [[f64; 2]; 4] {
    match &e.transform {
        Some(t) => o.quad.map(|p| apply(t, p)),
        None => o.quad,
    }
}

fn inside_quad(q: &[egui::Pos2; 4], p: egui::Pos2, tol: f32) -> bool {
    let r = egui::Rect::from_points(q).expand(tol);
    if !r.contains(p) {
        return false;
    }
    // Thin objects (lines, a flat box): their box is enough.
    let area = ((q[1] - q[0]).length() * (q[3] - q[0]).length()).abs();
    if area < 4.0 {
        return true;
    }
    let mut sign = 0.0f32;
    for i in 0..4 {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        let c = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
        if c.abs() < 1e-3 {
            continue;
        }
        if sign == 0.0 {
            sign = c.signum();
        } else if c.signum() != sign {
            // Near an edge still counts.
            let d = seg_distance(a, b, p);
            if d > tol {
                return false;
            }
        }
    }
    true
}

fn seg_distance(a: egui::Pos2, b: egui::Pos2, p: egui::Pos2) -> f32 {
    let d = b - a;
    let l2 = d.length_sq();
    if l2 <= 0.0 {
        return (p - a).length();
    }
    let t = ((p - a).dot(d) / l2).clamp(0.0, 1.0);
    (p - (a + d * t)).length()
}

/// The objects under screen point `p`, topmost first (as the pending edits
/// put them: deleted ones are not there, moved ones are where they went).
pub fn hits(c: &PageContent, edits: &[Edit], map: &Map, p: egui::Pos2) -> Vec<ObjectId> {
    let mut v: Vec<(usize, ObjectId)> = Vec::new();
    for o in &c.objects {
        let e = effect(edits, c.page, &o.id);
        if e.deleted {
            continue;
        }
        let q = effective_quad(o, &e).map(|u| map.screen(u));
        if inside_quad(&q, p, 3.0) {
            v.push((o.z, o.id.clone()));
        }
    }
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.into_iter().map(|x| x.1).collect()
}

/// The text of a line's paragraph (its lines joined).
pub fn paragraph_text(c: &PageContent, id: &ObjectId) -> Option<String> {
    let o = c.get(id)?;
    let k = o.text.as_ref()?.paragraph?;
    let p = c.paragraphs.get(k)?;
    let lines: Vec<String> = p.lines.iter().filter_map(|l| c.get(l)?.text.as_ref().map(|t| t.text.trim().to_owned())).collect();
    Some(lines.join(" "))
}

/// Whether the kind draws in a fill colour the user can change.
pub fn colours_fill(o: &content_edit::ContentObject) -> bool {
    o.fill.is_some() && matches!(o.kind, Kind::Text | Kind::Path | Kind::Image | Kind::InlineImage)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content(rotate: bool) -> PageContent {
        // 612 x 792, shown as is or turned a quarter (by /Rotate 90).
        let to_shown = if rotate { mul(&[0.0, -1.0, 1.0, 0.0, 0.0, 612.0], &[1.0, 0.0, 0.0, -1.0, 0.0, 612.0]) } else { [1.0, 0.0, 0.0, -1.0, 0.0, 792.0] };
        PageContent { page: 0, inside: None, objects: Vec::new(), paragraphs: Vec::new(), to_shown, crop: [0.0, 0.0, 612.0, 792.0], unreadable: false }
    }

    /// Equal within what screen points (f32) keep.
    fn close(a: [f64; 2], b: [f64; 2]) -> bool {
        (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3
    }

    #[test]
    fn user_space_maps_to_the_screen_and_back() {
        let rect = egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(306.0, 396.0));
        let m = Map::new(&content(false), rect, 0).unwrap();
        let s = m.screen([0.0, 792.0]);
        assert!((s.x - 100.0).abs() < 1e-3 && (s.y - 50.0).abs() < 1e-3, "the top left: {s:?}");
        assert!(close(m.user(m.screen([72.0, 700.0])), [72.0, 700.0]));
        assert!((m.zoom - 0.5).abs() < 1e-9);
        // A move to the right on the screen is a move to the right in user
        // space, twice as long at half the size.
        let u = m.to_user_change(&screen_move(10.0, 0.0));
        assert!(close(apply(&u, [0.0, 0.0]), [20.0, 0.0]));
        // The view turned: still the inverse of each other.
        let r2 = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(792.0, 612.0));
        for rot in [90, 180, 270] {
            let m = Map::new(&content(false), r2, rot).unwrap();
            assert!(close(m.user(m.screen([300.0, 200.0])), [300.0, 200.0]), "{rot}");
        }
        let m = Map::new(&content(true), r2, 0).unwrap();
        assert!(close(m.user(m.screen([10.0, 20.0])), [10.0, 20.0]));
    }

    #[test]
    fn handles_scale_about_the_opposite_corner() {
        let start = [0.0, 0.0, 100.0, 50.0];
        let (sx, sy) = handle_scale(start, [false, false, true, true], [0.0, 0.0], [200.0, 75.0], false);
        assert_eq!((sx, sy), (2.0, 1.5));
        let (sx, sy) = handle_scale(start, [false, false, true, true], [0.0, 0.0], [200.0, 75.0], true);
        assert_eq!((sx, sy), (2.0, 2.0), "Shift keeps the shape");
        let (sx, sy) = handle_scale(start, [false, false, true, false], [0.0, 0.0], [50.0, 999.0], false);
        assert_eq!((sx, sy), (0.5, 1.0));
        let t = screen_turn([10.0, 10.0], std::f64::consts::FRAC_PI_2);
        assert!(close(apply(&t, [20.0, 10.0]), [10.0, 20.0]));
        assert!(close(apply(&screen_scale([10.0, 10.0], 2.0, 3.0), [10.0, 10.0]), [10.0, 10.0]));
    }

    #[test]
    fn pending_edits_add_up_per_object() {
        let id = ObjectId::top(5);
        let other = ObjectId::top(9);
        let edits = vec![
            Edit::Transform { page: 0, id: id.clone(), matrix: screen_move(1.0, 0.0) },
            Edit::Transform { page: 0, id: id.clone(), matrix: screen_move(2.0, 3.0) },
            Edit::SetColor { page: 0, id: id.clone(), fill: Some([1.0, 0.0, 0.0]), stroke: None },
            Edit::Delete { page: 0, id: other.clone() },
            Edit::Delete { page: 1, id: id.clone() },
        ];
        let e = effect(&edits, 0, &id);
        assert!(!e.deleted);
        assert_eq!(e.transform, Some(screen_move(3.0, 3.0)));
        assert_eq!(e.fill, Some([1.0, 0.0, 0.0]));
        assert!(effect(&edits, 0, &other).deleted);
    }

    #[test]
    fn image_files_tell_their_size() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&300u32.to_be_bytes());
        png.extend_from_slice(&200u32.to_be_bytes());
        assert_eq!(image_size(&png), Some((300, 200)));
        let jpg = [0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8, 0, 20, 0, 40, 3, 0, 0, 0, 0, 0];
        assert_eq!(image_size(&jpg), Some((40, 20)));
        assert_eq!(image_size(b"GIF89a"), None);
    }

    /// The whole flow without a window: the page is listed, a change is
    /// checked by the library, Apply writes over the file.
    #[test]
    fn edits_are_checked_and_applied_over_the_file() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let path = crate::toolkit::temp_file("content-tool", "pdf");
        std::fs::copy(&src, &path).unwrap();
        let mut t = ContentTool::new();
        t.set_wake(Arc::new(|| {}));
        let cx = ContentCtx { path: &path, page: 0, count: 1, page_rect: None, viewport: None, rotation: 0, dirty: false, modify: true, password: None };
        t.start(&cx);
        let wait = |t: &mut ContentTool, f: &dyn Fn(&ContentTool) -> bool| {
            for _ in 0..1000 {
                let _ = t.poll();
                if f(t) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("timed out: {:?} {:?}", t.message, t.flow.error);
        };
        wait(&mut t, &|t| t.listing.is_some());
        let c = t.listing.clone().unwrap();
        let before = c.objects.len();
        let first = c.objects[0].clone();
        assert_eq!(first.kind, Kind::Text);
        // A change the library refuses is taken back with the reason.
        t.push(Edit::Order { page: 0, id: c.objects.last().unwrap().id.clone(), step: content_edit::OrderStep::Forward });
        wait(&mut t, &|t| !t.checking);
        assert!(t.edits.is_empty(), "taken back");
        assert!(t.message.is_some());
        t.push(Edit::Delete { page: 0, id: first.id.clone() });
        wait(&mut t, &|t| !t.checking);
        assert_eq!(t.edits.len(), 1);
        t.apply(&cx, true);
        let mut done = None;
        for _ in 0..1000 {
            if let Some(d) = t.poll() {
                done = Some(d);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let d = done.unwrap_or_else(|| panic!("not written: {:?}", t.flow.error));
        assert_eq!(d.over.as_deref(), Some(path.as_path()));
        let after = content_edit::list(&Doc::open(&path).unwrap(), 0, None).unwrap();
        assert_eq!(after.objects.len(), before - 1);
        // "Undo" after Apply puts the file as it was back, "Redo" the edit
        // (`file_undo.rs`; the application opens the file again after each).
        let original = std::fs::read(&src).unwrap();
        let edited = std::fs::read(&path).unwrap();
        assert!(crate::file_undo::can_undo(&path), "the version before Apply was kept");
        crate::file_undo::undo(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert!(crate::file_undo::can_redo(&path));
        crate::file_undo::redo(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), edited);
        crate::file_undo::forget(&path);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn opening_needs_saved_annotations() {
        let mut t = ContentTool::new();
        let p = PathBuf::from("C:/x/a.pdf");
        let cx = ContentCtx { path: &p, page: 0, count: 1, page_rect: None, viewport: None, rotation: 0, dirty: true, modify: true, password: None };
        t.start(&cx);
        assert!(!t.open && t.blocked.is_some() && t.is_open());
        t.blocked = None;
        let cx = ContentCtx { dirty: false, ..cx };
        t.start(&cx);
        assert!(t.open && t.path == p);
        // Undo and redo of pending edits.
        t.edits.push(Edit::Delete { page: 0, id: ObjectId::top(1) });
        t.undo();
        assert!(t.edits.is_empty() && t.redo.len() == 1);
        t.redo();
        assert_eq!(t.edits.len(), 1);
    }
}
