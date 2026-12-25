//! Session restore: the open tabs (file, page, zoom or fit, rotation, page
//! layout, side panel tab), the window's place and the shown tab, kept in
//! `session.txt` in the data folder and reopened at the next start without
//! documents on the command line ("On startup: Reopen last session").
//!
//! * The file is small, versioned text (`pdfrust-session 1`), one line per
//!   item; a file that cannot be read is ignored.
//! * Privacy: it names documents, so it follows the history setting: with
//!   history off (`--no-history`, `PDFRUST_NO_HISTORY`, "Remember recent
//!   documents" unticked) nothing is written and an existing file is
//!   deleted. The automation modes never read or write it.
//! * Crash loops: every start counts itself in `session-starts.txt` and a
//!   start that got going (its first frame on screen with the restored
//!   document shown, or a clean exit) sets the count back. When the two
//!   starts before did not get that far, the session is not restored.
//! * "Reopen closed tab" (Ctrl+Shift+T) keeps the last closed tabs in
//!   memory only ([`ClosedTabs`]).

use std::path::{Path, PathBuf};

use crate::l10n::texts;
use crate::nav::SideTab;
use crate::ui::PageMode;
use crate::viewport::Fit;

texts! { pub enum T {
    OnStartup = "On startup", "Pri pokretanju";
    OpenNothing = "Open nothing", "Ne otvaraj ništa";
    ReopenSession = "Reopen last session", "Ponovno otvori zadnju sesiju";
    ReopenHint = "Needs \"Remember recent documents\": the session names the documents.", "Potrebno je „Pamti nedavne dokumente“: sesija sadrži nazive dokumenata.";
    // `{0}`: how many files.
    Missing = "{0} document(s) of the last session no longer exist and were not reopened.", "Dokumenata iz zadnje sesije koji više ne postoje i nisu ponovno otvoreni: {0}.";
    CrashLoop = "Velor did not start properly the last two times: the last session was not reopened.", "Velor se zadnja dva puta nije ispravno pokrenuo: zadnja sesija nije ponovno otvorena.";
    ReopenClosed = "Reopen closed tab", "Ponovno otvori zatvorenu karticu";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

/// The shortcut of "Reopen closed tab".
pub const SHORTCUT_REOPEN: &str = "Ctrl+Shift+T";

const HEADER: &str = "pdfrust-session 1";
/// Tabs kept in a session at most.
pub const MAX_TABS: usize = 64;
/// Closed tabs remembered for Ctrl+Shift+T.
pub const MAX_CLOSED: usize = 16;

/// How a tab's view was fitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitKind {
    Width,
    Page,
    Height,
    /// A zoom of its own (`TabState::zoom`).
    Zoom,
}

impl FitKind {
    fn code(self) -> &'static str {
        match self {
            FitKind::Width => "width",
            FitKind::Page => "page",
            FitKind::Height => "height",
            FitKind::Zoom => "zoom",
        }
    }

    fn from_code(s: &str) -> Option<Self> {
        Some(match s {
            "width" => FitKind::Width,
            "page" => FitKind::Page,
            "height" => FitKind::Height,
            "zoom" => FitKind::Zoom,
            _ => return None,
        })
    }
}

fn side_code(t: SideTab) -> &'static str {
    match t {
        SideTab::Pages => "pages",
        SideTab::Outline => "outline",
        SideTab::Results => "results",
        SideTab::Attachments => "attachments",
        SideTab::Tags => "tags",
        SideTab::Layers => "layers",
        SideTab::Signatures => "signatures",
        SideTab::Comments => "comments",
    }
}

fn side_from(s: &str) -> SideTab {
    match s {
        "outline" => SideTab::Outline,
        "attachments" => SideTab::Attachments,
        "tags" => SideTab::Tags,
        "layers" => SideTab::Layers,
        "signatures" => SideTab::Signatures,
        "comments" => SideTab::Comments,
        // (The results tab needs a search: back to the pages.)
        _ => SideTab::Pages,
    }
}

/// One tab of a session.
#[derive(Debug, Clone, PartialEq)]
pub struct TabState {
    pub path: PathBuf,
    /// 0-based.
    pub page: usize,
    pub fit: FitKind,
    /// Zoom relative to 100 % (used with [`FitKind::Zoom`]).
    pub zoom: f64,
    /// Document point in the middle of the view (with [`FitKind::Width`] and
    /// [`FitKind::Zoom`]).
    pub centre: (f64, f64),
    /// Clockwise, a multiple of 90.
    pub rotation: u32,
    pub layout: PageMode,
    pub side_tab: SideTab,
}

/// The window's place, physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowState {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Session {
    pub window: Option<WindowState>,
    pub sidebar: bool,
    /// Index into `tabs` of the shown one.
    pub active: usize,
    pub tabs: Vec<TabState>,
}

fn clean_f64(v: f64, lo: f64, hi: f64, default: f64) -> f64 {
    if v.is_finite() { v.clamp(lo, hi) } else { default }
}

impl Session {
    pub fn format(&self) -> String {
        let mut s = format!("{HEADER}\n");
        if let Some(w) = self.window {
            s.push_str(&format!("window\t{}\t{}\t{}\t{}\t{}\n", w.x, w.y, w.width, w.height, u8::from(w.maximized)));
        }
        s.push_str(&format!("sidebar\t{}\n", u8::from(self.sidebar)));
        let mut written = 0;
        let mut active = 0;
        for (i, t) in self.tabs.iter().enumerate().take(MAX_TABS) {
            let p = t.path.to_string_lossy();
            // A path with a tab or a line break cannot be stored in this format.
            if p.is_empty() || p.contains(['\n', '\r', '\t']) {
                continue;
            }
            if i == self.active {
                active = written;
            }
            s.push_str(&format!(
                "tab\t{}\t{}\t{:.4}\t{:.2}\t{:.2}\t{}\t{}\t{}\t{}\n",
                t.page,
                t.fit.code(),
                t.zoom,
                t.centre.0,
                t.centre.1,
                t.rotation % 360,
                t.layout.name(),
                side_code(t.side_tab),
                p
            ));
            written += 1;
        }
        s.push_str(&format!("active\t{active}\n"));
        s
    }

    /// `None`: not a session file (or another version).
    pub fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next()?.trim_end() != HEADER {
            return None;
        }
        let mut out = Session::default();
        for line in lines {
            let f: Vec<&str> = line.split('\t').collect();
            match f.as_slice() {
                ["window", x, y, w, h, m] => {
                    let (Ok(x), Ok(y), Ok(w), Ok(h)) = (x.parse(), y.parse(), w.parse::<u32>(), h.parse::<u32>()) else { continue };
                    if (64..=65536).contains(&w) && (64..=65536).contains(&h) {
                        out.window = Some(WindowState { x, y, width: w, height: h, maximized: *m == "1" });
                    }
                }
                ["sidebar", v] => out.sidebar = *v == "1",
                ["active", v] => out.active = v.parse().unwrap_or(0),
                ["tab", page, fit, zoom, cx, cy, rot, layout, side, path] if !path.is_empty() && out.tabs.len() < MAX_TABS => {
                    let (Ok(page), Some(fit)) = (page.parse::<usize>(), FitKind::from_code(fit)) else { continue };
                    let zoom = clean_f64(zoom.parse().unwrap_or(1.0), crate::viewport::MIN_ZOOM_REL, crate::viewport::MAX_ZOOM_REL, 1.0);
                    let centre = (clean_f64(cx.parse().unwrap_or(0.0), -1e7, 1e7, 0.0), clean_f64(cy.parse().unwrap_or(0.0), -1e9, 1e9, 0.0));
                    let rotation = rot.parse::<u32>().ok().filter(|r| r % 90 == 0).map_or(0, |r| r % 360);
                    let layout = PageMode::from_name(layout).unwrap_or(PageMode::Single);
                    out.tabs.push(TabState { path: PathBuf::from(path), page, fit, zoom, centre, rotation, layout, side_tab: side_from(side) });
                }
                _ => {}
            }
        }
        if out.active >= out.tabs.len() {
            out.active = 0;
        }
        Some(out)
    }
}

/// Whether two paths name the same file (Windows: ignoring case).
pub fn same_file(a: &Path, b: &Path) -> bool {
    a == b || (cfg!(windows) && a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase())
}

/// What to reopen of `s`: the tabs whose files still exist (`exists`), the
/// shown one among them, and how many were left out.
pub fn plan(s: &Session, exists: impl Fn(&Path) -> bool) -> (Vec<TabState>, usize, usize) {
    let mut kept = Vec::new();
    let mut active = 0;
    let mut missing = 0;
    for (i, t) in s.tabs.iter().enumerate() {
        if kept.iter().any(|k: &TabState| same_file(&k.path, &t.path)) {
            continue;
        }
        if !exists(&t.path) {
            missing += 1;
            continue;
        }
        if i <= s.active {
            active = kept.len();
        }
        kept.push(t.clone());
    }
    let active = active.min(kept.len().saturating_sub(1));
    (kept, active, missing)
}

/// How a tab's view is restored (`edit::ViewSnapshot` drives
/// `edit_restore_view`).
pub fn snapshot_of(t: &TabState) -> crate::edit::ViewSnapshot {
    crate::edit::ViewSnapshot {
        rotation: pdfrust_core::Rotation::from_degrees(t.rotation as i32).unwrap_or_default(),
        fit: match t.fit {
            FitKind::Width => Some(Fit::Width),
            FitKind::Page => Some(Fit::Page),
            FitKind::Height | FitKind::Zoom => None,
        },
        fit_height: t.fit == FitKind::Height,
        zoom_relative: t.zoom,
        centre: pdfrust_core::kurbo::Point::new(t.centre.0, t.centre.1),
        page: Some(t.page),
    }
}

/// The tab state of a view snapshot.
pub fn state_of(path: &Path, v: &crate::edit::ViewSnapshot, layout: PageMode, side_tab: SideTab) -> TabState {
    let fit = match (v.fit, v.fit_height) {
        (Some(Fit::Width), _) => FitKind::Width,
        (Some(Fit::Page), _) => FitKind::Page,
        (None, true) => FitKind::Height,
        (None, false) => FitKind::Zoom,
    };
    TabState {
        path: path.to_path_buf(),
        page: v.page.unwrap_or(0),
        fit,
        zoom: if v.zoom_relative.is_finite() && v.zoom_relative > 0.0 { v.zoom_relative } else { 1.0 },
        centre: (v.centre.x, v.centre.y),
        rotation: v.rotation.degrees(),
        layout,
        side_tab,
    }
}

// ------------------------------------------------------------------ files

/// `session.txt` in `dir`.
pub fn session_file(dir: &Path) -> PathBuf {
    dir.join("session.txt")
}

fn guard_file(dir: &Path) -> PathBuf {
    dir.join("session-starts.txt")
}

/// Read the session of `dir` (`None`: none, or unreadable).
pub fn load(dir: &Path) -> Option<Session> {
    Session::parse(&std::fs::read_to_string(session_file(dir)).ok()?)
}

/// Write `text` atomically as the session of `dir`.
pub fn store(dir: &Path, text: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let f = session_file(dir);
    let tmp = f.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &f).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Delete the session of `dir` (history switched off).
pub fn forget(dir: &Path) {
    let _ = std::fs::remove_file(session_file(dir));
}

/// This start begins: counts it. Returns whether the starts before got
/// going (false: two in a row did not; do not restore).
pub fn begin_start(dir: &Path) -> bool {
    let n: u32 = std::fs::read_to_string(guard_file(dir)).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(guard_file(dir), (n.saturating_add(1)).to_string());
    n < 2
}

/// This start got going (or ended cleanly).
pub fn mark_started(dir: &Path) {
    let _ = std::fs::remove_file(guard_file(dir));
}

// ------------------------------------------------------- the startup choice

/// What a start without documents opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnStartup {
    Nothing,
    Reopen,
}

static ON_STARTUP: std::sync::Mutex<Option<OnStartup>> = std::sync::Mutex::new(None);

fn prefs_path() -> Option<PathBuf> {
    if !crate::settings::persists() {
        return None;
    }
    Some(crate::previews::data_root()?.join("session-settings.txt"))
}

/// The setting as stored (`on_startup=reopen|nothing`; default: reopen).
pub fn parse_on_startup(text: &str) -> OnStartup {
    for line in text.lines() {
        if let Some(("on_startup", v)) = line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
            return if v == "nothing" { OnStartup::Nothing } else { OnStartup::Reopen };
        }
    }
    OnStartup::Reopen
}

pub fn on_startup() -> OnStartup {
    let mut g = ON_STARTUP.lock().unwrap_or_else(|e| e.into_inner());
    *g.get_or_insert_with(|| prefs_path().and_then(|p| std::fs::read_to_string(p).ok()).map_or(OnStartup::Reopen, |t| parse_on_startup(&t)))
}

pub fn set_on_startup(v: OnStartup) {
    *ON_STARTUP.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
    if let Some(p) = prefs_path() {
        let text = format!("on_startup={}\n", if v == OnStartup::Nothing { "nothing" } else { "reopen" });
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Err(e) = std::fs::write(&p, text) {
            log::warn!("could not save the startup setting: {e}");
        }
    }
}

/// The settings dialog's row (`settings/dialog.rs`).
pub fn settings_section(ui: &mut egui::Ui) {
    use crate::l10n::Text;
    let history = crate::settings::get().remember_recent && !crate::startup::history_off();
    let current = on_startup();
    ui.add_space(2.0);
    egui::Grid::new("settings-startup").num_columns(2).min_col_width(146.0).spacing([14.0, 9.0]).show(ui, |ui| {
        ui.add(egui::Label::new(egui::RichText::new(T::OnStartup.get()).color(*crate::theme::TEXT)).selectable(false));
        ui.add_enabled_ui(history, |ui| {
            let shown = if history { current } else { OnStartup::Nothing };
            let opts = [(OnStartup::Nothing, T::OpenNothing.get()), (OnStartup::Reopen, T::ReopenSession.get())];
            if let Some(v) = crate::motion::segmented_pill(ui, "startup", shown, &opts) {
                set_on_startup(v);
            }
        });
        ui.end_row();
    });
    if !history {
        ui.add(egui::Label::new(egui::RichText::new(T::ReopenHint.get()).size(crate::theme::CAPTION).color(*crate::theme::TEXT_DIM)).selectable(false).wrap());
    }
}

// --------------------------------------------------------- closed tabs

/// Tabs closed in this run, most recent last (in memory only).
#[derive(Debug, Default)]
pub struct ClosedTabs {
    items: Vec<TabState>,
}

impl ClosedTabs {
    pub fn push(&mut self, t: TabState) {
        self.items.retain(|x| !same_file(&x.path, &t.path));
        self.items.push(t);
        if self.items.len() > MAX_CLOSED {
            self.items.remove(0);
        }
    }

    /// The most recently closed tab not open now (`is_open`).
    pub fn pop(&mut self, is_open: impl Fn(&Path) -> bool) -> Option<TabState> {
        while let Some(t) = self.items.pop() {
            if !is_open(&t.path) {
                return Some(t);
            }
        }
        None
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(p: &str, page: usize) -> TabState {
        TabState {
            path: PathBuf::from(p),
            page,
            fit: FitKind::Zoom,
            zoom: 1.5,
            centre: (100.25, 2000.5),
            rotation: 90,
            layout: PageMode::TwoCover,
            side_tab: SideTab::Outline,
        }
    }

    #[test]
    fn the_file_round_trips_and_damage_is_ignored() {
        let s = Session {
            window: Some(WindowState { x: -8, y: 20, width: 1280, height: 900, maximized: true }),
            sidebar: true,
            active: 1,
            tabs: vec![tab(r"C:\docs\a b.pdf", 3), TabState { fit: FitKind::Page, side_tab: SideTab::Pages, ..tab("/tmp/č.pdf", 0) }],
        };
        let text = s.format();
        assert_eq!(Session::parse(&text), Some(s.clone()));
        assert_eq!(Session::parse("pdfrust-session 2\n"), None, "another version");
        assert_eq!(Session::parse(""), None);
        let damaged = format!("{text}tab\tx\twidth\t1\t0\t0\t0\tsingle\tpages\tq.pdf\ngarbage\nwindow\t1\t2\t3\t4\t0\n");
        assert_eq!(Session::parse(&damaged), Some(s), "bad lines are dropped");
        // Values out of range are made safe.
        let odd = format!("{HEADER}\ntab\t2\tzoom\tNaN\tinf\t1\t45\tweird\tresults\tz.pdf\nactive\t9\n");
        let p = Session::parse(&odd).unwrap();
        assert_eq!((p.tabs[0].zoom, p.tabs[0].centre.0, p.tabs[0].rotation, p.tabs[0].layout, p.tabs[0].side_tab), (1.0, 0.0, 0, PageMode::Single, SideTab::Pages));
        assert_eq!(p.active, 0);
        // A path that cannot be stored is left out, the shown one stays shown.
        let s = Session { active: 1, tabs: vec![tab("a\tb.pdf", 0), tab("c.pdf", 1)], ..Default::default() };
        let p = Session::parse(&s.format()).unwrap();
        assert_eq!((p.tabs.len(), p.active, p.tabs[0].page), (1, 0, 1));
    }

    #[test]
    fn missing_files_are_skipped_and_the_shown_tab_follows() {
        let s = Session { active: 2, tabs: vec![tab("a.pdf", 0), tab("gone.pdf", 0), tab("c.pdf", 0), tab("A.pdf", 0)], ..Default::default() };
        let (kept, active, missing) = plan(&s, |p| p != Path::new("gone.pdf"));
        let names: Vec<_> = kept.iter().map(|t| t.path.to_str().unwrap()).collect();
        assert_eq!(missing, 1);
        // (On Windows `A.pdf` is `a.pdf`.)
        if cfg!(windows) {
            assert_eq!(names, ["a.pdf", "c.pdf"]);
        } else {
            assert_eq!(names, ["a.pdf", "c.pdf", "A.pdf"]);
        }
        assert_eq!(kept[active].path, Path::new("c.pdf"));
        // The shown one is gone: the one before it.
        let s = Session { active: 1, tabs: vec![tab("a.pdf", 0), tab("gone.pdf", 0), tab("c.pdf", 0)], ..Default::default() };
        let (kept, active, _) = plan(&s, |p| p != Path::new("gone.pdf"));
        assert_eq!(kept[active].path, Path::new("a.pdf"));
        let (kept, active, missing) = plan(&s, |_| false);
        assert!(kept.is_empty() && active == 0 && missing == 3);
    }

    #[test]
    fn views_go_through_snapshots_unchanged() {
        for fit in [FitKind::Width, FitKind::Page, FitKind::Height, FitKind::Zoom] {
            let t = TabState { fit, ..tab("x.pdf", 4) };
            let back = state_of(&t.path, &snapshot_of(&t), t.layout, t.side_tab);
            assert_eq!(back, t);
        }
    }

    #[test]
    fn two_starts_that_never_got_going_stop_the_restore() {
        let d = std::env::temp_dir().join(format!("pdfrust-session-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(begin_start(&d), "first start");
        mark_started(&d);
        assert!(begin_start(&d));
        // That start crashed; so did the next.
        assert!(begin_start(&d), "one start that crashed: still restored");
        assert!(!begin_start(&d), "two in a row: start empty");
        assert!(!begin_start(&d));
        mark_started(&d);
        assert!(begin_start(&d));
        // Storing, reading, forgetting.
        let s = Session { tabs: vec![tab("a.pdf", 2)], ..Default::default() };
        store(&d, &s.format()).unwrap();
        assert_eq!(load(&d), Some(s));
        forget(&d);
        assert_eq!(load(&d), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn closed_tabs_come_back_newest_first_and_not_twice() {
        let mut c = ClosedTabs::default();
        assert!(c.is_empty());
        for i in 0..(MAX_CLOSED + 3) {
            c.push(tab(&format!("{i}.pdf"), i));
        }
        c.push(tab("5.pdf", 99));
        let open = |p: &Path| p == Path::new("18.pdf");
        assert_eq!(c.pop(open).map(|t| (t.path, t.page)), Some((PathBuf::from("5.pdf"), 99)));
        assert_eq!(c.pop(open).map(|t| t.path), Some(PathBuf::from("17.pdf")), "an open one is skipped");
        let mut n = 0;
        while c.pop(|_| false).is_some() {
            n += 1;
        }
        assert_eq!(n, MAX_CLOSED - 3, "only the newest are kept");
    }

    #[test]
    fn the_startup_choice_reads_its_line() {
        assert_eq!(parse_on_startup(""), OnStartup::Reopen);
        assert_eq!(parse_on_startup("x=1\non_startup = nothing\n"), OnStartup::Nothing);
        assert_eq!(parse_on_startup("on_startup=reopen"), OnStartup::Reopen);
    }
}
