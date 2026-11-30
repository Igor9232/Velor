//! Command line parsing (hand-rolled, no extra dependency).

use std::path::PathBuf;

use pdfrust_core::wgpu::PresentMode;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InitialZoom {
    Percent(f64),
    FitWidth,
    FitPage,
}

#[derive(Debug, Clone, Default)]
pub struct Args {
    pub file: Option<PathBuf>,
    pub present_mode: Option<PresentMode>,
    pub screenshot: Option<PathBuf>,
    pub size: Option<(u32, u32)>,
    /// 1-based page requested with `--page`.
    pub page: Option<usize>,
    pub zoom: Option<InitialZoom>,
    pub max_wait_ms: u64,
    pub hud: bool,
    pub bench_scroll: Option<f64>,
    /// `--bench-zoom SECONDS`: wheel-notch zooms in and out about the centre,
    /// then a continuous (pinch-like) zoom; reports how stretched the picture
    /// is while zooming and how long it takes to be sharp after each zoom.
    pub bench_zoom: Option<f64>,
    /// Print one line per rendered frame (idle check / debugging).
    pub log_frames: bool,
    /// Exit after this many seconds (interactive mode; for automated checks).
    pub quit_after: Option<f64>,
    /// Run egui (and let it paint the scrollbar) on every frame, as before
    /// the UI cache; for A/B measurements and as a fallback.
    pub egui_every_frame: bool,
    /// `--menu main|main-view|zoom`: start with that menu open (offscreen
    /// screenshots); `main-view` is the main menu with View open.
    pub open_menu: Option<String>,
    /// `--ui-pointer X,Y`: egui sees the pointer at this point (logical
    /// points) in the automation modes, for hover screenshots.
    pub ui_pointer: Option<(f32, f32)>,
    /// Do not read or write the on-disk preview cache.
    pub no_preview_cache: bool,
    /// Do not read or write the list of recent documents.
    pub no_history: bool,
    /// Start with the thumbnail panel open.
    pub sidebar: bool,
    /// ... on its outline tab (`--sidebar outline`).
    pub outline_tab: bool,
    /// `--pointer X,Y`: the pointer at this window position (physical
    /// pixels) once the document is shown; with `--click`, click there.
    pub pointer: Option<(f64, f64)>,
    pub click: bool,
    /// Start with a dialog open: "shortcuts" or "properties".
    pub dialog: Option<String>,
    /// Start with the search bar open, looking for this text.
    pub find: Option<String>,
    /// View rotation of the first document.
    pub rotate: Option<pdfrust_core::Rotation>,
    /// Page layout to start with.
    pub page_mode: Option<crate::ui::PageMode>,
    /// Graphics API (`--backend`).
    pub backend: Option<pdfrust_core::wgpu::Backends>,
    /// Print production: page box outlines on (`--boxes`).
    pub boxes: bool,
    /// Print production: a measurement (page space x0, y0, x1, y1 on the
    /// `--page` page) and whether it is a rectangle.
    pub measure: Option<([f64; 4], bool)>,
    /// Print production: output preview of `composite`, `tac` or one plate.
    pub output_preview: Option<String>,
    /// Print production: ink coverage limit, percent.
    pub tac_limit: Option<f32>,
    /// Annotate and fill in the first page once shown (screenshots).
    pub edit_demo: bool,
    /// With `--edit-demo`: then show "Save changes?".
    pub edit_prompt: bool,
    /// `--edit-script`: input steps to run once the document is shown.
    pub edit_script: Option<String>,
    /// Documents after the first (`--tabs`, or simply several files): each
    /// opens in a tab of its own (see `app/tabs.rs`).
    pub more_files: Vec<PathBuf>,
    /// `--tab N`: the tab shown first (1-based; default the first).
    pub active_tab: Option<usize>,
    /// `--tab-script STEPS`: tab switches and scrolling once the first view
    /// is ready (offscreen measurements, see `app/tabs.rs`).
    pub tab_script: Option<String>,
    /// `--new-window`: never hand the documents to a running window.
    pub new_window: bool,
    /// `--instance-test NAME`: single-instance test (see `instance.rs`).
    pub instance_test: Option<String>,
    /// `--instance-log FILE`: what the test server received.
    pub instance_log: Option<PathBuf>,
    /// Interface language for this run (`--lang`).
    pub lang: Option<crate::l10n::Lang>,
    /// Theme for this run (`--theme`).
    pub theme: Option<crate::theme::ThemeMode>,
    /// Read and write `settings.txt` also in the automation modes (tests).
    pub use_settings: bool,
}

/// The menus `--menu` opens.
pub const MENUS: &[&str] = &["main", "main-view", "zoom"];

pub const USAGE: &str = "\
usage: Velor [FILE.pdf] [options]

  --present-mode fifo|mailbox|immediate   swapchain present mode (default fifo = vsync)
  --screenshot OUT.png    render offscreen once everything is ready, save, exit
  --size WxH              window / screenshot size in physical pixels
  --page N                initial page (1-based)
  --zoom PERCENT          initial zoom, e.g. 150
  --fit width|page        initial fit mode (default: width)
  --max-wait-ms N         screenshot timeout (default 20000)
  --hud                   show the HUD (F12) from the start
  --bench-scroll SECONDS  scroll down at constant speed, print frame stats, exit
  --bench-zoom SECONDS    wheel zooms, a continuous zoom, then quarter turns: print how
                          stretched the picture is while zooming and how long a zoom
                          or a turn takes to be sharp, exit
  --log-frames            print one line per rendered frame to stderr
  --quit-after SECONDS    exit after SECONDS (for automated checks)
  --egui-every-frame      run egui on every frame (no UI cache; A/B checks)
  --menu main|main-view|zoom
                          start with that menu open (screenshots; main-view:
                          the main menu with its View section open)
  --ui-pointer X,Y        the interface sees the pointer there (screenshots of
                          hover states; points, with --egui-every-frame)
  --no-preview-cache      do not store page previews on disk (also
                          PDFRUST_NO_PREVIEW_CACHE=1; PDFRUST_CACHE_DIR=DIR
                          moves the cache to DIR/previews)
  --no-history            do not remember recent documents and the page each
                          was left on (also PDFRUST_NO_HISTORY=1)
  --sidebar [outline]     start with the side panel open (on its outline tab)
  --pointer X,Y           put the pointer there once the document is shown
                          (window pixels; to see a link's tooltip offscreen)
  --click                 and click there (follows a link, shows its dialog)
  --find TEXT             start with the search bar open, looking for TEXT
  --rotate 90|180|270     turn the view of the first document clockwise
  --backend dx12|vulkan   graphics API (default: the one that worked last,
                          else wgpu's choice; also WGPU_BACKEND)
  --layout single|two|cover   one page per row, two side by side, or two
                          after a cover page alone
  --dialog shortcuts|properties|print-info   start with that dialog open
                          (also print, print-progress)
                          (also page-extract, page-split, page-merge,
                          page-delete, page-insert, page-rotate)
                          (also about, install, default-app, setup: the
                          first-run wizard a copy that is not installed
                          shows when started without a document)
  --install, --uninstall  install for this user / remove again
                          (`pdfrust --install --help` for details)
  --dialog signatures     start with the signature details open
  --boxes                 show the page boxes (print production)
  --measure X0,Y0,X1,Y1   show a measuring line on the --page page (points,
                          page space: from the top left of the shown page)
  --measure-rect X0,Y0,X1,Y1   the same as a rectangle
  --output-preview composite|tac|PLATE   output preview (PLATE: Cyan,
                          Magenta, Yellow, Black or a spot colour name)
  --tac-limit PERCENT     mark ink coverage above PERCENT in the preview
  --print-test DIR        print offscreen into simulated sheets (see
                          --print-test --help)
  --edit-demo             annotate (and fill in) the first page shown, with
                          the annotation toolbar and a note open (screenshots)
  --edit-prompt           with --edit-demo: then ask \"Save changes?\"
  --edit-script STEPS     run input steps once the document is shown, e.g.
                          \"tool highlight; drag 0.2 0.3 0.6 0.3; save out.pdf\"
                          (click X Y, drag X1 Y1 X2 Y2 with X, Y fractions of
                          the page area; tool NAME; type TEXT; tab; enter;
                          escape; delete; wait; save [PATH])
  FILE.pdf FILE2.pdf ..., --tabs FILE...   open each document in a tab
  --tab N                 show the N-th of them first (1-based)
  --tab-script STEPS      once the first view is ready: \"switch N\" (wait
                          until its view is ready), \"scroll FRAMES\" (scroll
                          offscreen, count egui runs), e.g. \"switch 2; switch 1\"
  --new-window            open a window of its own, even if Velor runs
                          (documents opened otherwise go to the running window)
  --instance-test NAME    single-instance test under NAME (--instance-log FILE)
  --lang en|hr            interface language for this run (default: the
                          setting, else the Windows display language)
  --theme light|dark|system   colours for this run (default: the setting)
  --dialog settings       start with the settings open
  --use-settings          read and write settings.txt also with --screenshot
                          and the other automation modes (tests)
";

/// `x0,y0,x1,y1`.
fn four_numbers(v: &str) -> Option<[f64; 4]> {
    let n: Vec<f64> = v.split(',').map(|s| s.trim().parse().ok()).collect::<Option<Vec<f64>>>()?;
    (n.len() == 4 && n.iter().all(|x| x.is_finite())).then(|| [n[0], n[1], n[2], n[3]])
}

impl Args {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut out = Args { max_wait_ms: 20_000, ..Default::default() };
        let mut it = args.into_iter().peekable();
        while let Some(a) = it.next() {
            let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
            match a.as_str() {
                "-h" | "--help" => return Err(String::new()),
                "--present-mode" => {
                    out.present_mode = Some(match value("--present-mode")?.as_str() {
                        "fifo" | "vsync" => PresentMode::Fifo,
                        "mailbox" => PresentMode::Mailbox,
                        "immediate" => PresentMode::Immediate,
                        other => return Err(format!("unknown present mode `{other}`")),
                    })
                }
                "--screenshot" => out.screenshot = Some(value("--screenshot")?.into()),
                "--size" => {
                    let v = value("--size")?;
                    let (w, h) = v
                        .split_once(['x', 'X'])
                        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                        .filter(|&(w, h): &(u32, u32)| (16..=16384).contains(&w) && (16..=16384).contains(&h))
                        .ok_or_else(|| format!("bad --size `{v}`, expected WxH"))?;
                    out.size = Some((w, h));
                }
                "--page" => {
                    let v = value("--page")?;
                    out.page = Some(v.parse().ok().filter(|&n: &usize| n >= 1).ok_or_else(|| format!("bad --page `{v}`"))?);
                }
                "--zoom" => {
                    let v = value("--zoom")?;
                    let p: f64 = v
                        .trim_end_matches('%')
                        .parse()
                        .ok()
                        .filter(|p: &f64| p.is_finite() && *p > 0.0)
                        .ok_or_else(|| format!("bad --zoom `{v}`"))?;
                    out.zoom = Some(InitialZoom::Percent(p));
                }
                "--fit" => {
                    out.zoom = Some(match value("--fit")?.as_str() {
                        "width" => InitialZoom::FitWidth,
                        "page" => InitialZoom::FitPage,
                        other => return Err(format!("unknown fit mode `{other}`")),
                    })
                }
                "--max-wait-ms" => {
                    let v = value("--max-wait-ms")?;
                    out.max_wait_ms = v.parse().map_err(|_| format!("bad --max-wait-ms `{v}`"))?;
                }
                "--hud" => out.hud = true,
                "--bench-scroll" => {
                    let v = value("--bench-scroll")?;
                    out.bench_scroll = Some(
                        v.parse().ok().filter(|s: &f64| *s > 0.0).ok_or_else(|| format!("bad --bench-scroll `{v}`"))?,
                    );
                }
                "--bench-zoom" => {
                    let v = value("--bench-zoom")?;
                    out.bench_zoom =
                        Some(v.parse().ok().filter(|s: &f64| *s > 0.0).ok_or_else(|| format!("bad --bench-zoom `{v}`"))?);
                }
                "--log-frames" => out.log_frames = true,
                "--egui-every-frame" => out.egui_every_frame = true,
                "--menu" => {
                    let v = it.next().ok_or("--menu needs main, main-view or zoom")?;
                    if !MENUS.contains(&v.as_str()) {
                        return Err(format!("unknown menu {v:?}"));
                    }
                    out.open_menu = Some(v);
                }
                "--ui-pointer" => {
                    let v = it.next().ok_or("--ui-pointer needs X,Y")?;
                    let xy = v.split_once(',').and_then(|(x, y)| Some((x.trim().parse().ok()?, y.trim().parse().ok()?)));
                    out.ui_pointer = Some(xy.ok_or_else(|| format!("bad --ui-pointer `{v}`"))?);
                }
                "--no-preview-cache" => out.no_preview_cache = true,
                "--no-history" => out.no_history = true,
                "--sidebar" => {
                    out.sidebar = true;
                    if it.peek().is_some_and(|v| v == "outline" || v == "pages") {
                        out.outline_tab = it.next().as_deref() == Some("outline");
                    }
                }
                "--pointer" => {
                    let v = it.next().ok_or("--pointer needs X,Y")?;
                    let xy = v.split_once(',').and_then(|(x, y)| Some((x.trim().parse().ok()?, y.trim().parse().ok()?)));
                    out.pointer = Some(xy.filter(|&(x, y): &(f64, f64)| x >= 0.0 && y >= 0.0).ok_or_else(|| format!("bad --pointer `{v}`"))?);
                }
                "--click" => out.click = true,
                "--edit-demo" => out.edit_demo = true,
                "--edit-prompt" => out.edit_prompt = true,
                "--edit-script" => out.edit_script = Some(it.next().ok_or("--edit-script needs steps")?),
                "--find" => out.find = Some(it.next().ok_or("--find needs a text")?),
                "--lang" => {
                    let v = it.next().ok_or("--lang needs en or hr")?;
                    out.lang = Some(crate::l10n::Lang::from_code(&v).ok_or_else(|| format!("unknown language {v:?}"))?);
                }
                "--theme" => {
                    let v = it.next().ok_or("--theme needs light, dark or system")?;
                    out.theme = Some(crate::theme::ThemeMode::from_code(&v).ok_or_else(|| format!("unknown theme {v:?}"))?);
                }
                "--use-settings" => out.use_settings = true,
                "--backend" => {
                    let v = it.next().ok_or("--backend needs dx12 or vulkan")?;
                    out.backend = Some(crate::startup::parse_api(&v).ok_or_else(|| format!("unknown graphics API {v:?}"))?);
                }
                "--layout" => {
                    let v = it.next().ok_or("--layout needs single, two or cover")?;
                    out.page_mode = Some(crate::ui::PageMode::from_name(&v).ok_or_else(|| format!("unknown layout {v:?}"))?);
                }
                "--rotate" => {
                    let v = it.next().ok_or("--rotate needs 90, 180 or 270")?;
                    let deg: i32 = v.trim().parse().map_err(|_| format!("--rotate: {v:?} is not a number"))?;
                    out.rotate = Some(pdfrust_core::Rotation::from_degrees(deg).ok_or("--rotate takes a multiple of 90")?);
                }
                "--dialog" => {
                    let v = it.next().ok_or("--dialog needs shortcuts or properties")?;
                    if v != "shortcuts"
                        && v != "properties"
                        && v != "signatures"
                        && v != "print-info"
                        && v != "print"
                        && v != "print-progress"
                        && v != "settings"
                        && v != "palette"
                        && crate::pagetools::Tool::from_name(&v).is_none()
                        && crate::install::dialogs::Which::from_name(&v).is_none()
                    {
                        return Err(format!("unknown dialog {v:?}"));
                    }
                    out.dialog = Some(v);
                }
                "--boxes" => out.boxes = true,
                "--measure" | "--measure-rect" => {
                    let v = it.next().ok_or("--measure needs x0,y0,x1,y1")?;
                    let r = four_numbers(&v).ok_or_else(|| format!("bad {a} `{v}`, expected x0,y0,x1,y1"))?;
                    out.measure = Some((r, a == "--measure-rect"));
                }
                "--output-preview" => out.output_preview = Some(it.next().ok_or("--output-preview needs a plate name")?),
                "--tac-limit" => {
                    let v = it.next().ok_or("--tac-limit needs a percentage")?;
                    out.tac_limit = Some(v.trim_end_matches('%').parse().ok().filter(|p: &f32| *p > 0.0).ok_or_else(|| format!("bad --tac-limit `{v}`"))?);
                }
                "--quit-after" => {
                    let v = value("--quit-after")?;
                    out.quit_after =
                        Some(v.parse().ok().filter(|s: &f64| *s >= 0.0).ok_or_else(|| format!("bad --quit-after `{v}`"))?);
                }
                "--tabs" => {
                    while it.peek().is_some_and(|v| !v.starts_with("--")) {
                        out.add_file(it.next().unwrap_or_default().into());
                    }
                }
                "--tab" => {
                    let v = it.next().ok_or("--tab needs a number")?;
                    out.active_tab = Some(v.parse().ok().filter(|&n: &usize| n >= 1).ok_or_else(|| format!("bad --tab `{v}`"))?);
                }
                "--tab-script" => out.tab_script = Some(it.next().ok_or("--tab-script needs steps")?),
                "--new-window" => out.new_window = true,
                "--instance-test" => out.instance_test = Some(it.next().ok_or("--instance-test needs a name")?),
                "--instance-log" => out.instance_log = Some(it.next().ok_or("--instance-log needs a file")?.into()),
                s if s.starts_with("--") => return Err(format!("unknown option `{s}`")),
                _ => out.add_file(a.into()),
            }
        }
        if out.bench_scroll.is_some() && out.file.is_none() {
            return Err("--bench-scroll needs a document".into());
        }
        if out.bench_scroll.is_some() && out.screenshot.is_some() {
            return Err("--bench-scroll and --screenshot are exclusive".into());
        }
        if let Some(seconds) = out.bench_zoom {
            if out.file.is_none() {
                return Err("--bench-zoom needs a document".into());
            }
            if out.bench_scroll.is_some() || out.screenshot.is_some() {
                return Err("--bench-zoom, --bench-scroll and --screenshot are exclusive".into());
            }
            // The zoom benchmark is the scroll benchmark's run with a
            // different motion (`Bench::zoom`).
            out.bench_scroll = Some(seconds);
        }
        Ok(out)
    }

    /// One more document from the command line.
    fn add_file(&mut self, p: PathBuf) {
        if self.file.is_none() {
            self.file = Some(p);
        } else {
            self.more_files.push(p);
        }
    }

    /// All documents of the command line, in order.
    pub fn files(&self) -> impl Iterator<Item = &PathBuf> {
        self.file.iter().chain(self.more_files.iter())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<Args, String> {
        Args::parse(s.split_whitespace().map(String::from))
    }

    #[test]
    fn parses_screenshot_options() {
        let a = parse("doc.pdf --screenshot out/a.png --size 800x600 --page 3 --zoom 150% --hud").unwrap();
        assert_eq!(a.file.unwrap().to_str(), Some("doc.pdf"));
        assert_eq!(a.size, Some((800, 600)));
        assert_eq!(a.page, Some(3));
        assert_eq!(a.zoom, Some(InitialZoom::Percent(150.0)));
        assert!(a.hud);
        assert!(!a.no_preview_cache);
        assert!(parse("--no-preview-cache").unwrap().no_preview_cache);
        assert_eq!(a.max_wait_ms, 20_000);
        assert_eq!(parse("--fit page").unwrap().zoom, Some(InitialZoom::FitPage));
        assert!(parse("--size 10").is_err());
        assert!(parse("--page 0").is_err());
        assert!(parse("--bench-scroll 5").is_err());
        assert_eq!(parse("a.pdf b.pdf").unwrap().files().count(), 2, "several files: tabs");
        let a = parse("--sidebar outline doc.pdf --pointer 120,340 --click").unwrap();
        assert!(a.sidebar && a.outline_tab && a.click);
        assert_eq!((a.file.unwrap().to_str(), a.pointer), (Some("doc.pdf"), Some((120.0, 340.0))));
        let a = parse("--sidebar doc.pdf").unwrap();
        assert!(a.sidebar && !a.outline_tab && a.file.is_some());
        assert!(parse("--pointer 5").is_err());
    }

    #[test]
    fn parses_tab_options() {
        let a = parse("--tabs a.pdf b.pdf c.pdf --tab 2 --screenshot s.png").unwrap();
        let files: Vec<_> = a.files().map(|p| p.to_str().unwrap()).collect();
        assert_eq!(files, ["a.pdf", "b.pdf", "c.pdf"]);
        assert_eq!((a.active_tab, a.screenshot.is_some()), (Some(2), true));
        let a = parse("x.pdf --tab-script switch --new-window --instance-test t1 --instance-log r.txt").unwrap();
        assert_eq!(a.tab_script.as_deref(), Some("switch"));
        assert!(a.new_window && a.more_files.is_empty());
        assert_eq!((a.instance_test.as_deref(), a.instance_log.is_some()), (Some("t1"), true));
        assert!(parse("--tab 0").is_err());
        assert_eq!(parse("--tabs").unwrap().files().count(), 0);
    }

    #[test]
    fn parses_menu_and_ui_pointer() {
        let a = parse("--menu main --ui-pointer 10.5,20").unwrap();
        assert_eq!((a.open_menu.as_deref(), a.ui_pointer), (Some("main"), Some((10.5, 20.0))));
        assert!(parse("--menu file").is_err());
        assert!(parse("--menu").is_err(), "a menu has to be named");
        for m in MENUS {
            assert_eq!(parse(&format!("--menu {m}")).unwrap().open_menu.as_deref(), Some(*m));
        }
        assert_eq!(parse("--menu main-view").unwrap().open_menu.as_deref(), Some("main-view"));
        assert!(parse("--menu main-View").is_err() && parse("--menu view").is_err());
        assert!(USAGE.contains("main-view"));
        assert!(parse("--ui-pointer 5").is_err());
    }

    #[test]
    fn parses_language_theme_and_settings_options() {
        let a = parse("--lang hr --theme light --dialog settings --use-settings").unwrap();
        assert_eq!((a.lang, a.theme), (Some(crate::l10n::Lang::Hr), Some(crate::theme::ThemeMode::Light)));
        assert!(a.use_settings && a.dialog.as_deref() == Some("settings"));
        assert!(parse("--lang de").is_err());
        assert!(parse("--theme blue").is_err());
        assert!(parse("doc.pdf").unwrap().lang.is_none());
    }

    #[test]
    fn parses_the_install_dialogs() {
        let a = Args::parse(["--dialog", "setup"].map(String::from)).unwrap();
        assert_eq!(a.dialog.as_deref(), Some("setup"));
        assert_eq!(a.dialog.as_deref().and_then(crate::install::dialogs::Which::from_name), Some(crate::install::dialogs::Which::Setup));
        for d in ["install", "default-app", "about"] {
            assert_eq!(parse(&format!("--dialog {d}")).unwrap().dialog.as_deref(), Some(d));
        }
        assert!(parse("--dialog wizard").is_err());
        assert!(USAGE.contains("setup"));
    }
}
