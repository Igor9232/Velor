//! How a document asks to be opened (`/OpenAction`, `/PageLayout`,
//! `/PageMode`, `/ViewerPreferences`), mapped to the reader's own view: the
//! first place and its zoom, the page layout, the side panel, the window
//! title. Applied once when a document is first shown, unless the setting
//! "Honour the document's initial view" is off; the page a recent document
//! was left on wins over the document's open view. Scripts and other
//! actions of `/OpenAction` are never run.

use pdfrust_scene::{DestView, OpenSettings, PageLayout, PageMode as DocPageMode};

use crate::ui::PageMode;

/// The side panel a document asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Outline,
    Thumbnails,
    Attachments,
    /// The layers panel (`/UseOC`): opened when the document has layers.
    Layers,
}

/// What the reader does with a document's open settings.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Plan {
    /// Where to go, with its zoom or fit (`None`: the reader's default).
    pub view: Option<DestView>,
    pub layout: Option<PageMode>,
    pub panel: Option<Panel>,
    /// Show the document's title in the window title.
    pub title: bool,
    /// Pages run right to left: two-page rows are laid out right to left.
    pub right_to_left: bool,
}

/// The reader's layout for `/PageLayout`. (`SinglePage`, one page at a
/// time, is shown as a continuous column.)
pub fn layout(l: PageLayout) -> PageMode {
    match l {
        PageLayout::SinglePage | PageLayout::OneColumn => PageMode::Single,
        PageLayout::TwoColumnLeft | PageLayout::TwoPageLeft => PageMode::Two,
        PageLayout::TwoColumnRight | PageLayout::TwoPageRight => PageMode::TwoCover,
    }
}

fn panel(m: DocPageMode) -> Option<Panel> {
    match m {
        DocPageMode::UseOutlines => Some(Panel::Outline),
        DocPageMode::UseThumbs => Some(Panel::Thumbnails),
        DocPageMode::UseAttachments => Some(Panel::Attachments),
        DocPageMode::UseOC => Some(Panel::Layers),
        DocPageMode::UseNone | DocPageMode::FullScreen => None,
    }
}

/// The plan for `s`. `remembered`: the user's last page and zoom of this
/// file are restored (the document's open view then does not apply).
pub fn plan(s: &OpenSettings, remembered: bool) -> Plan {
    // Full screen is never entered by a document; its panel is the one for
    // leaving it.
    let mode = match s.page_mode {
        Some(DocPageMode::FullScreen) => s.preferences.non_full_screen_page_mode,
        m => m,
    };
    Plan {
        view: if remembered { None } else { s.open_view },
        layout: s.page_layout.map(layout),
        panel: mode.and_then(panel),
        title: s.preferences.display_doc_title,
        right_to_left: s.preferences.right_to_left,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_scene::{Dest, ViewFit, ViewerPreferences};

    #[test]
    fn open_settings_map_to_the_view() {
        let view = DestView { dest: Dest { page: 2, at: None, has_x: false }, fit: ViewFit::Xyz { left: None, top: None, zoom: Some(1.5) } };
        let s = OpenSettings {
            open_view: Some(view),
            page_layout: Some(PageLayout::TwoPageRight),
            page_mode: Some(DocPageMode::UseOutlines),
            preferences: ViewerPreferences { display_doc_title: true, ..Default::default() },
            ..Default::default()
        };
        let p = plan(&s, false);
        assert_eq!(p.view, Some(view));
        assert_eq!(p.layout, Some(PageMode::TwoCover));
        assert_eq!(p.panel, Some(Panel::Outline));
        assert!(p.title);
        assert_eq!(plan(&s, true).view, None, "the remembered page wins");
        let full = OpenSettings {
            page_mode: Some(DocPageMode::FullScreen),
            preferences: ViewerPreferences { non_full_screen_page_mode: Some(DocPageMode::UseThumbs), ..Default::default() },
            ..Default::default()
        };
        assert_eq!(plan(&full, false).panel, Some(Panel::Thumbnails));
        assert_eq!(plan(&OpenSettings::default(), false), Plan::default());
        assert_eq!(layout(PageLayout::SinglePage), PageMode::Single);
        assert_eq!(layout(PageLayout::TwoColumnLeft), PageMode::Two);
        let rtl = OpenSettings {
            page_mode: Some(DocPageMode::UseOC),
            preferences: ViewerPreferences { right_to_left: true, ..Default::default() },
            ..Default::default()
        };
        let p = plan(&rtl, true);
        assert!(p.right_to_left, "also for a remembered page");
        assert_eq!(p.panel, Some(Panel::Layers));
    }
}
