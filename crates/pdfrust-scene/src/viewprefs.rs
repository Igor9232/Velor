//! How a document asks to be opened: `/OpenAction`, `/PageLayout`,
//! `/PageMode` and `/ViewerPreferences`, in one struct the viewer applies
//! when it opens the document (or ignores, as the user prefers).

use hayro_interpret::hayro_syntax::object::{Array, Dict, Name};

use crate::nav::{Action, DestView, Nav};

/// `/PageLayout`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageLayout {
    /// One page at a time.
    SinglePage,
    /// Pages in one continuous column.
    OneColumn,
    /// Two columns, odd pages on the left.
    TwoColumnLeft,
    /// Two columns, odd pages on the right.
    TwoColumnRight,
    /// Two pages at a time, odd pages on the left.
    TwoPageLeft,
    /// Two pages at a time, odd pages on the right.
    TwoPageRight,
}

/// `/PageMode` (and `/NonFullScreenPageMode`): which side panel is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageMode {
    UseNone,
    UseOutlines,
    UseThumbs,
    FullScreen,
    /// The layers (optional content) panel.
    UseOC,
    UseAttachments,
}

/// `/PrintScaling`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintScaling {
    /// Print at actual size.
    None,
    AppDefault,
}

/// `/Duplex`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Duplex {
    Simplex,
    DuplexFlipShortEdge,
    DuplexFlipLongEdge,
}

/// `/ViewerPreferences`. Missing entries are their defaults (false,
/// `None`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ViewerPreferences {
    pub hide_toolbar: bool,
    pub hide_menubar: bool,
    pub hide_window_ui: bool,
    /// Size the window to the first page.
    pub fit_window: bool,
    pub center_window: bool,
    /// Title bar shows the document title (`/Info /Title`, else
    /// `dc:title`) instead of the file name.
    pub display_doc_title: bool,
    /// The page mode when leaving full screen.
    pub non_full_screen_page_mode: Option<PageMode>,
    /// `/Direction /R2L`: pages run right to left (two-page layouts,
    /// thumbnails, page order).
    pub right_to_left: bool,
    pub print_scaling: Option<PrintScaling>,
    pub duplex: Option<Duplex>,
    /// Pick the paper tray by the PDF page size.
    pub pick_tray_by_pdf_size: Option<bool>,
    /// `/PrintPageRange`: 0-based inclusive page ranges, clamped to the
    /// document (empty: all pages).
    pub print_page_range: Vec<(usize, usize)>,
    /// `/NumCopies` (1 to 999).
    pub num_copies: Option<u32>,
    /// `/ViewArea`, `/ViewClip`, `/PrintArea`, `/PrintClip`: page box names.
    pub view_area: Option<String>,
    pub view_clip: Option<String>,
    pub print_area: Option<String>,
    pub print_clip: Option<String>,
}

/// What the document asks for when it is opened.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OpenSettings {
    /// `/OpenAction` as a place to show (a destination, or a `GoTo`
    /// action): page, position and fit / zoom.
    pub open_view: Option<DestView>,
    /// `/OpenAction` as actions of other kinds (a script, a named action,
    /// a URI, ...): never run here; the viewer decides.
    pub open_actions: Vec<Action>,
    pub page_layout: Option<PageLayout>,
    pub page_mode: Option<PageMode>,
    pub preferences: ViewerPreferences,
    /// `/Lang` of the catalog.
    pub lang: Option<String>,
}

impl OpenSettings {
    /// Whether the document asks for anything at all.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Two pages side by side (`TwoColumn*` / `TwoPage*`).
    pub fn two_up(&self) -> bool {
        matches!(
            self.page_layout,
            Some(PageLayout::TwoColumnLeft | PageLayout::TwoColumnRight | PageLayout::TwoPageLeft | PageLayout::TwoPageRight)
        )
    }

    /// Two-page layouts that start with a single (cover) page on the right
    /// (`*Right`: odd pages on the right).
    pub fn cover_page(&self) -> bool {
        matches!(self.page_layout, Some(PageLayout::TwoColumnRight | PageLayout::TwoPageRight))
    }
}

fn page_mode(n: &[u8]) -> Option<PageMode> {
    Some(match n {
        b"UseNone" => PageMode::UseNone,
        b"UseOutlines" => PageMode::UseOutlines,
        b"UseThumbs" => PageMode::UseThumbs,
        b"FullScreen" => PageMode::FullScreen,
        b"UseOC" => PageMode::UseOC,
        b"UseAttachments" => PageMode::UseAttachments,
        _ => return None,
    })
}

fn preferences(v: &Dict<'_>, pages: usize) -> ViewerPreferences {
    let flag = |k: &[u8]| v.get::<bool>(k).unwrap_or(false);
    let name = |k: &[u8]| v.get::<Name<'_>>(k).map(|n| String::from_utf8_lossy(n.as_ref()).into_owned());
    let mut ranges = Vec::new();
    if let Some(a) = v.get::<Array<'_>>(b"PrintPageRange") {
        let nums: Vec<i64> = a.iter::<i64>().take(2 * 1000).collect();
        for pair in nums.chunks_exact(2) {
            // 1-based in the file.
            let (lo, hi) = (pair[0].min(pair[1]), pair[0].max(pair[1]));
            if hi < 1 || pages == 0 || lo > pages as i64 {
                continue;
            }
            let lo = (lo.max(1) - 1) as usize;
            let hi = (hi.min(pages as i64) - 1) as usize;
            ranges.push((lo, hi));
        }
    }
    ViewerPreferences {
        hide_toolbar: flag(b"HideToolbar"),
        hide_menubar: flag(b"HideMenubar"),
        hide_window_ui: flag(b"HideWindowUI"),
        fit_window: flag(b"FitWindow"),
        center_window: flag(b"CenterWindow"),
        display_doc_title: flag(b"DisplayDocTitle"),
        non_full_screen_page_mode: v.get::<Name<'_>>(b"NonFullScreenPageMode").and_then(|n| page_mode(&n)),
        right_to_left: v.get::<Name<'_>>(b"Direction").is_some_and(|d| d.as_ref() == b"R2L"),
        print_scaling: match v.get::<Name<'_>>(b"PrintScaling").as_deref() {
            Some(b"None") => Some(PrintScaling::None),
            Some(b"AppDefault") => Some(PrintScaling::AppDefault),
            _ => None,
        },
        duplex: match v.get::<Name<'_>>(b"Duplex").as_deref() {
            Some(b"Simplex") => Some(Duplex::Simplex),
            Some(b"DuplexFlipShortEdge") => Some(Duplex::DuplexFlipShortEdge),
            Some(b"DuplexFlipLongEdge") => Some(Duplex::DuplexFlipLongEdge),
            _ => None,
        },
        pick_tray_by_pdf_size: v.get::<bool>(b"PickTrayByPDFSize"),
        print_page_range: ranges,
        num_copies: v.get::<i64>(b"NumCopies").filter(|n| (1..=999).contains(n)).map(|n| n as u32),
        view_area: name(b"ViewArea"),
        view_clip: name(b"ViewClip"),
        print_area: name(b"PrintArea"),
        print_clip: name(b"PrintClip"),
    }
}

pub(crate) fn read(nav: &Nav<'_>, pages: usize) -> OpenSettings {
    let Some(c) = nav.catalog() else { return OpenSettings::default() };
    let mut out = OpenSettings {
        page_layout: match c.get::<Name<'_>>(b"PageLayout").as_deref() {
            Some(b"SinglePage") => Some(PageLayout::SinglePage),
            Some(b"OneColumn") => Some(PageLayout::OneColumn),
            Some(b"TwoColumnLeft") => Some(PageLayout::TwoColumnLeft),
            Some(b"TwoColumnRight") => Some(PageLayout::TwoColumnRight),
            Some(b"TwoPageLeft") => Some(PageLayout::TwoPageLeft),
            Some(b"TwoPageRight") => Some(PageLayout::TwoPageRight),
            _ => None,
        },
        page_mode: c.get::<Name<'_>>(b"PageMode").and_then(|n| page_mode(&n)),
        preferences: c.get::<Dict<'_>>(b"ViewerPreferences").map(|v| preferences(&v, pages)).unwrap_or_default(),
        lang: c
            .get::<hayro_interpret::hayro_syntax::object::String<'_>>(b"Lang")
            .map(|s| crate::nav::text_string(&s))
            .filter(|s| !s.trim().is_empty()),
        ..Default::default()
    };
    for a in nav.open_action() {
        match a {
            // The first place to go to is the view; the rest is listed.
            Action::GoTo { view: Some(v), .. } if out.open_view.is_none() => out.open_view = Some(v),
            Action::GoTo { view: None, .. } => {}
            other => out.open_actions.push(other),
        }
    }
    out
}

impl crate::Document {
    /// What the document asks for when opened: the view to open at, the
    /// layout, the side panel, the viewer preferences. Objects only.
    pub fn open_settings(&self) -> OpenSettings {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(&Nav::new(&self.pdf, &self.nav), self.pdf.pages().len())))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nav::{Dest, ViewFit};
    use crate::testpdf::{V, simple};
    use crate::Document;
    use pdfrust_core::kurbo::Point;
    use std::sync::Arc;

    fn open(bytes: Vec<u8>) -> Arc<Document> {
        Document::from_bytes(Arc::new(bytes)).expect("test document opens")
    }

    #[test]
    fn reads_open_settings() {
        let prefs = V::dict(&[
            ("HideToolbar", V::Bool(true)),
            ("DisplayDocTitle", V::Bool(true)),
            ("Direction", V::name("R2L")),
            ("PrintScaling", V::name("None")),
            ("Duplex", V::name("DuplexFlipLongEdge")),
            ("NumCopies", V::Int(3)),
            ("PrintPageRange", V::Arr(vec![V::Int(1), V::Int(2), V::Int(4), V::Int(99), V::Int(50), V::Int(60)])),
            ("NonFullScreenPageMode", V::name("UseThumbs")),
            ("PickTrayByPDFSize", V::Bool(false)),
            ("ViewArea", V::name("CropBox")),
        ]);
        let doc = open(
            simple(
                5,
                &[
                    ("PageLayout", V::name("TwoPageRight")),
                    ("PageMode", V::name("UseAttachments")),
                    ("ViewerPreferences", prefs),
                    ("OpenAction", V::Arr(vec![V::Ref(14), V::name("XYZ"), V::Int(0), V::Int(600), V::Real(1.5)])),
                ],
                |_| Vec::new(),
            )
            .finish(1),
        );
        let s = doc.open_settings();
        assert_eq!(s.page_layout, Some(PageLayout::TwoPageRight));
        assert!(s.two_up() && s.cover_page());
        assert_eq!(s.page_mode, Some(PageMode::UseAttachments));
        let v = s.open_view.unwrap();
        assert_eq!(v.dest, Dest { page: 2, at: Some(Point::new(0.0, 0.0)), has_x: true });
        assert_eq!(v.fit, ViewFit::Xyz { left: Some(0.0), top: Some(600.0), zoom: Some(1.5) });
        assert_eq!(v.zoom(), Some(1.5));
        assert!(s.open_actions.is_empty());
        let p = &s.preferences;
        assert!(p.hide_toolbar && p.display_doc_title && p.right_to_left && !p.hide_menubar);
        assert_eq!(p.print_scaling, Some(PrintScaling::None));
        assert_eq!(p.duplex, Some(Duplex::DuplexFlipLongEdge));
        assert_eq!(p.num_copies, Some(3));
        assert_eq!(p.print_page_range, [(0, 1), (3, 4)], "clamped, the range past the end dropped");
        assert_eq!(p.non_full_screen_page_mode, Some(PageMode::UseThumbs));
        assert_eq!(p.pick_tray_by_pdf_size, Some(false));
        assert_eq!(p.view_area.as_deref(), Some("CropBox"));

        // A GoTo action to a fit, chained to a script: the view and the script.
        let doc = open(
            simple(
                2,
                &[(
                    "OpenAction",
                    V::dict(&[
                        ("S", V::name("GoTo")),
                        ("D", V::Arr(vec![V::Ref(12), V::name("Fit")])),
                        ("Next", V::dict(&[("S", V::name("JavaScript")), ("JS", V::str("app.alert(1)"))])),
                    ]),
                )],
                |_| Vec::new(),
            )
            .finish(1),
        );
        let s = doc.open_settings();
        assert_eq!(s.open_view.unwrap().fit, ViewFit::Fit);
        assert_eq!(s.open_view.unwrap().dest.page, 1);
        assert_eq!(s.open_actions, [Action::JavaScript { script: "app.alert(1)".into() }]);
        assert!(open(simple(1, &[], |_| Vec::new()).finish(1)).open_settings().is_default());
    }
}
