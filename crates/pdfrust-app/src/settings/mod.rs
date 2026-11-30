//! The user's settings: language, theme, how new documents open, what is
//! remembered on disk.
//!
//! Stored by hand as `key=value` lines in `settings.txt` next to
//! `recent.txt` in the data folder (`%LOCALAPPDATA%\Velor`,
//! `PDFRUST_CACHE_DIR` moves it). A missing file, a line that cannot be read
//! or an unknown value means the default for that setting. The automation
//! modes (`--screenshot`, `--bench-scroll`, `--quit-after`) neither read nor
//! write it unless `--use-settings` asks them to.
//!
//! The graphics API is not in this file: it is `backend.txt`, which the
//! start-up fallback also writes (see `startup.rs`), so the settings always
//! show the API the next start will use.
//!
//! Command-line options (`--lang`, `--theme`, `--layout`, `--zoom`/`--fit`,
//! `--backend`, `--no-history`, `--no-preview-cache`) override the settings
//! for that run without changing them.

pub mod dialog;

use std::path::PathBuf;
use std::sync::Mutex;

use crate::l10n::Lang;
use crate::theme::ThemeMode;
use crate::ui::PageMode;

/// Zoom a document opens with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DefaultZoom {
    #[default]
    FitWidth,
    FitPage,
    Actual,
}

impl DefaultZoom {
    fn code(self) -> &'static str {
        match self {
            DefaultZoom::FitWidth => "width",
            DefaultZoom::FitPage => "page",
            DefaultZoom::Actual => "100",
        }
    }

    fn from_code(s: &str) -> Option<Self> {
        match s {
            "width" => Some(DefaultZoom::FitWidth),
            "page" => Some(DefaultZoom::FitPage),
            "100" | "actual" => Some(DefaultZoom::Actual),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// `None`: the Windows display language.
    pub language: Option<Lang>,
    pub theme: ThemeMode,
    /// Page layout of new documents.
    pub layout: PageMode,
    /// Zoom of new documents.
    pub zoom: DefaultZoom,
    /// Open a document on the page it was left on.
    pub restore_position: bool,
    /// Keep the list of recent documents (`recent.txt`).
    pub remember_recent: bool,
    /// Keep page previews on disk (`previews\`).
    pub keep_previews: bool,
    /// Apply a document's own initial view (first page, zoom, layout, side
    /// panel; `open_behavior.rs`).
    pub honour_open_view: bool,
    /// Day, night, sepia or custom colours (`readmode.rs`).
    pub reading: crate::readmode::ReadingMode,
    /// Draw every line at least one pixel wide, as Acrobat's "Enhance thin
    /// lines" does. Off: lines have the width they print with
    /// (`EncodeOptions::enhance_thin_lines`).
    pub enhance_thin_lines: bool,
    /// When the page view simulates overprint (`pdfrust_scene::OverprintPreview`).
    pub overprint: pdfrust_scene::OverprintPreview,
    /// "Check for updates" and the update check's state (`updater.rs`).
    pub updates: crate::updater::Prefs,
    /// The first-run Setup wizard was answered (installed, or "Run without
    /// installing"): a copy that is not installed does not offer it again
    /// at start (`install/dialogs.rs`; the main menu still has "Install
    /// Velor…"). State, not a choice: Reset keeps it.
    pub setup_dismissed: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: None,
            theme: ThemeMode::System,
            layout: PageMode::Single,
            zoom: DefaultZoom::FitWidth,
            restore_position: true,
            remember_recent: true,
            keep_previews: true,
            honour_open_view: true,
            reading: crate::readmode::ReadingMode::default(),
            enhance_thin_lines: false,
            overprint: pdfrust_scene::OverprintPreview::PdfX,
            updates: crate::updater::Prefs::default(),
            setup_dismissed: false,
        }
    }
}

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "yes" | "true" | "1" | "on" => Some(true),
        "no" | "false" | "0" | "off" => Some(false),
        _ => None,
    }
}

impl Settings {
    /// The file's text.
    pub fn format(&self) -> String {
        format!(
            "# Velor settings (key=value; a line that cannot be read means the default)\n\
             language={}\ntheme={}\nlayout={}\nzoom={}\nrestore_position={}\nremember_recent={}\nkeep_previews={}\n",
            self.language.map_or("auto", Lang::code),
            self.theme.code(),
            self.layout.name(),
            self.zoom.code(),
            yes_no(self.restore_position),
            yes_no(self.remember_recent),
            yes_no(self.keep_previews),
        ) + &format!("honour_open_view={}\n", yes_no(self.honour_open_view))
            + &format!("enhance_thin_lines={}\n", yes_no(self.enhance_thin_lines))
            + &format!("overprint_preview={}\n", self.overprint.code())
            + &self.reading.format()
            + &self.updates.format()
            + &format!("setup_dismissed={}\n", yes_no(self.setup_dismissed))
    }

    /// Whether the user's choices are the defaults (the settings dialog's
    /// Reset button): what the program keeps for itself does not count.
    pub fn is_default(&self) -> bool {
        Settings { setup_dismissed: false, ..*self } == Settings::default()
    }

    /// Reads what it can of `text`; everything else stays at its default.
    pub fn parse(text: &str) -> Self {
        let mut s = Settings::default();
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim().to_ascii_lowercase();
            let v = v.as_str();
            match k.trim() {
                "language" => {
                    if v == "auto" {
                        s.language = None;
                    } else if let Some(l) = Lang::from_code(v) {
                        s.language = Some(l);
                    }
                }
                "theme" => s.theme = ThemeMode::from_code(v).unwrap_or(s.theme),
                "layout" => s.layout = PageMode::from_name(v).unwrap_or(s.layout),
                "zoom" => s.zoom = DefaultZoom::from_code(v).unwrap_or(s.zoom),
                "restore_position" => s.restore_position = parse_bool(v).unwrap_or(s.restore_position),
                "remember_recent" => s.remember_recent = parse_bool(v).unwrap_or(s.remember_recent),
                "keep_previews" => s.keep_previews = parse_bool(v).unwrap_or(s.keep_previews),
                "honour_open_view" => s.honour_open_view = parse_bool(v).unwrap_or(s.honour_open_view),
                "enhance_thin_lines" => s.enhance_thin_lines = parse_bool(v).unwrap_or(s.enhance_thin_lines),
                "overprint_preview" => s.overprint = pdfrust_scene::OverprintPreview::from_code(v).unwrap_or(s.overprint),
                "setup_dismissed" => s.setup_dismissed = parse_bool(v).unwrap_or(s.setup_dismissed),
                k => {
                    s.reading.parse_line(k, v);
                    s.updates.parse_line(k, v);
                }
            }
        }
        s
    }
}

/// What the command line sets for this run only.
#[derive(Debug, Clone, Copy, Default)]
struct Overrides {
    lang: Option<Lang>,
    theme: Option<ThemeMode>,
}

#[derive(Debug, Default)]
struct State {
    settings: Settings,
    /// `None`: nothing is read or written (automation modes).
    file: Option<PathBuf>,
    overrides: Overrides,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

/// Where the settings live (`None`: no data folder).
pub fn settings_file() -> Option<PathBuf> {
    Some(crate::previews::data_root()?.join("settings.txt"))
}

/// Whether settings are read and written in this run (not in the
/// automation modes); other stored preferences (`annot_props.rs`) follow it.
pub fn persists() -> bool {
    with(|s| s.file.is_some())
}

/// Read the settings (unless `persist` is off: automation modes) and set the
/// interface language and palette. `lang` / `theme`: command-line overrides.
pub fn init(persist: bool, lang: Option<Lang>, theme: Option<ThemeMode>) {
    let file = if persist { settings_file() } else { None };
    let settings = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).map(|t| Settings::parse(&t)).unwrap_or_default();
    with(|s| {
        *s = State { settings, file, overrides: Overrides { lang, theme } };
    });
    apply_language();
    crate::theme::set_light(crate::theme::resolve(theme_mode(), crate::theme::system_prefers_light()));
    pdfrust_scene::set_overprint_preview(get().overprint);
}

/// The current settings.
pub fn get() -> Settings {
    with(|s| s.settings)
}

/// Change the settings (and save them). A changed language or theme drops
/// its command-line override and takes effect at once.
pub fn update(f: impl FnOnce(&mut Settings)) {
    let (file, text) = with(|s| {
        let before = s.settings;
        f(&mut s.settings);
        if s.settings.language != before.language {
            s.overrides.lang = None;
        }
        if s.settings.theme != before.theme {
            s.overrides.theme = None;
        }
        (s.file.clone(), s.settings.format())
    });
    apply_language();
    if let Some(f) = file {
        save(&f, &text);
    }
}

/// The interface language chosen in the Setup or Install dialog: shown at
/// once (also over this run's `--lang`) and saved. `None`: the Windows
/// display language.
pub fn choose_language(l: Option<Lang>) {
    // (`update` drops the override only when the setting changes; a
    // language picked over `--lang` that equals the setting must show too.)
    with(|s| s.overrides.lang = None);
    update(|s| s.language = l);
}

/// The first-run Setup wizard was answered: not offered again at start.
/// Saved like every setting (not in the automation modes, see [`init`]).
pub fn mark_setup_dismissed() {
    if !get().setup_dismissed {
        update(|s| s.setup_dismissed = true);
    }
}

fn save(f: &std::path::Path, text: &str) {
    let write = || -> std::io::Result<()> {
        if let Some(dir) = f.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = f.with_extension(format!("tmp{}", std::process::id()));
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, f).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    };
    if let Err(e) = write() {
        log::warn!("could not save the settings {}: {e}", f.display());
    }
}

/// The language the interface shows: the command line's, else the
/// setting, else Windows'.
pub fn language() -> Lang {
    let (o, s) = with(|s| (s.overrides.lang, s.settings.language));
    o.or(s).unwrap_or_else(crate::l10n::system_lang)
}

fn apply_language() {
    crate::l10n::set_lang(language());
}

/// The theme the interface follows (command line, else setting).
pub fn theme_mode() -> ThemeMode {
    with(|s| s.overrides.theme.unwrap_or(s.settings.theme))
}

/// Page layout for a new document (the command line's `--layout` comes first).
pub fn default_page_mode() -> PageMode {
    get().layout
}

/// Zoom for a new document, as the command line would give it.
pub fn default_zoom() -> crate::args::InitialZoom {
    match get().zoom {
        DefaultZoom::FitWidth => crate::args::InitialZoom::FitWidth,
        DefaultZoom::FitPage => crate::args::InitialZoom::FitPage,
        DefaultZoom::Actual => crate::args::InitialZoom::Percent(100.0),
    }
}

/// A change made in the settings dialog.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change {
    Language(Option<Lang>),
    Theme(ThemeMode),
    Layout(PageMode),
    Zoom(DefaultZoom),
    RestorePosition(bool),
    /// Off: the list is cleared (the dialog asked first).
    RememberRecent(bool),
    /// Off: the stored previews are deleted (the dialog asked first).
    KeepPreviews(bool),
    /// Apply a document's own initial view.
    HonourOpenView(bool),
    /// Graphics API of the next start (`None`: automatic).
    GraphicsApi(Option<pdfrust_core::wgpu::Backends>),
    /// The reading mode (View > Reading mode, Ctrl+Shift+N).
    Reading(crate::readmode::ReadingMode),
    /// Draw every line at least one pixel wide.
    EnhanceThinLines(bool),
    /// When the page view simulates overprint.
    Overprint(pdfrust_scene::OverprintPreview),
    Reset,
}

impl Change {
    /// Store the change (side effects such as clearing lists are the app's).
    pub fn store(self) {
        update(|s| match self {
            Change::Language(l) => s.language = l,
            Change::Theme(t) => s.theme = t,
            Change::Layout(l) => s.layout = l,
            Change::Zoom(z) => s.zoom = z,
            Change::RestorePosition(b) => s.restore_position = b,
            Change::RememberRecent(b) => s.remember_recent = b,
            Change::KeepPreviews(b) => s.keep_previews = b,
            Change::HonourOpenView(b) => s.honour_open_view = b,
            Change::Reading(r) => s.reading = r,
            Change::EnhanceThinLines(b) => s.enhance_thin_lines = b,
            Change::Overprint(o) => s.overprint = o,
            Change::GraphicsApi(_) => {}
            // The update check's rollback counters and the answered Setup
            // wizard survive a reset.
            Change::Reset => *s = Settings { updates: s.updates.reset(), setup_dismissed: s.setup_dismissed, ..Settings::default() },
        });
        // Documents opened from now on (`app/prefs.rs` reopens the shown one).
        pdfrust_scene::set_overprint_preview(get().overprint);
        match self {
            Change::GraphicsApi(api) => crate::startup::set_saved_api(api),
            Change::Reset => crate::startup::set_saved_api(None),
            _ => {}
        }
    }
}

/// Delete the stored page previews (the cache thread must be stopped).
pub fn delete_previews() {
    let Some(dir) = crate::previews::cache_dir(false) else { return };
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => log::info!("deleted the stored previews in {}", dir.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("could not delete the stored previews in {}: {e}", dir.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_round_trips_and_damage_means_defaults() {
        let s = Settings {
            language: Some(Lang::Hr),
            theme: ThemeMode::Light,
            layout: PageMode::TwoCover,
            zoom: DefaultZoom::Actual,
            restore_position: false,
            remember_recent: false,
            keep_previews: false,
            honour_open_view: false,
            reading: crate::readmode::ReadingMode { paper: crate::readmode::Paper::Sepia, invert_images: true, ..Default::default() },
            enhance_thin_lines: true,
            overprint: pdfrust_scene::OverprintPreview::Always,
            updates: crate::updater::Prefs { mode: crate::updater::CheckMode::OnRequest, ..Default::default() },
            setup_dismissed: true,
        };
        assert_eq!(Settings::parse(&s.format()), s);
        assert!(!Settings::default().enhance_thin_lines, "lines have their printed width unless asked otherwise");
        assert_eq!(Settings::parse(&Settings::default().format()), Settings::default());
        assert_eq!(Settings::parse(""), Settings::default());
        assert_eq!(Settings::parse("\u{0}\u{ff}garbage\n==\ntheme=purple\nzoom=\nlanguage=xx\n"), Settings::default());
        let partial = Settings::parse("theme = dark\r\nkeep_previews=NO\nunknown=1\n");
        assert_eq!((partial.theme, partial.keep_previews, partial.remember_recent), (ThemeMode::Dark, false, true));
    }

    /// The answered Setup wizard: off by default and in files written
    /// before it existed, both values round-trip, a damaged value means
    /// the default, and it is not a choice the Reset button undoes.
    #[test]
    fn setup_dismissed_round_trips() {
        assert!(!Settings::default().setup_dismissed);
        for b in [false, true] {
            let s = Settings { setup_dismissed: b, ..Settings::default() };
            let text = s.format();
            assert!(text.contains(&format!("setup_dismissed={}\n", yes_no(b))), "{text}");
            assert_eq!(Settings::parse(&text), s);
            assert_eq!(Settings::parse(&text).setup_dismissed, b);
        }
        let old = "language=hr\ntheme=dark\nremember_recent=yes\n";
        assert!(!Settings::parse(old).setup_dismissed, "an older file");
        assert!(Settings::parse("setup_dismissed = YES\n").setup_dismissed);
        assert!(!Settings::parse("setup_dismissed=maybe\n").setup_dismissed);
        let dismissed = Settings { setup_dismissed: true, ..Settings::default() };
        assert!(dismissed.is_default(), "state, not a choice");
        assert!(!Settings { language: Some(Lang::Hr), ..dismissed }.is_default());
    }
}
