//! Reading modes: the pages in day (as printed), night, sepia or custom
//! paper and ink colours (`pdfrust_scene::Recolor`, applied when the pages
//! are encoded: no page is interpreted again to switch).
//!
//! One choice for every document, kept in the settings (`reading=` lines of
//! `settings.txt`, see [`ReadingMode::format`]); chosen in View > Reading
//! mode or cycled with Ctrl+Shift+N (day, night, sepia). Printing and print
//! production always use the document's own colours (`docview.rs`). The
//! area around the pages keeps following the interface theme.

use pdfrust_scene::{ImageRecolor, Recolor, RecolorMode};

use crate::l10n::{texts, Text};
use crate::ui::UiAction;

texts! { pub enum T {
    Menu = "Reading mode", "Način čitanja";
    Day = "Day", "Dnevni";
    Night = "Night", "Noćni";
    Sepia = "Sepia", "Sepija";
    Custom = "Custom colours", "Vlastite boje";
    InvertImages = "Also invert images", "Obrni i slike";
    InvertImagesTip = "For scanned text: images get their colours inverted too", "Za skenirani tekst: i slikama se obrću boje";
    Paper = "Paper", "Papir";
    Ink = "Text", "Tekst";
    PaperTip = "Colour of the paper", "Boja papira";
    InkTip = "Colour of black text and lines", "Boja crnog teksta i crta";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

/// The shortcut that cycles day, night and sepia.
pub const SHORTCUT: &str = "Ctrl+Shift+N";

/// Which colours the pages are shown in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Paper {
    /// As the document is (no recolouring).
    #[default]
    Day,
    Night,
    Sepia,
    /// [`ReadingMode::custom`].
    Custom,
}

impl Paper {
    fn code(self) -> &'static str {
        match self {
            Paper::Day => "day",
            Paper::Night => "night",
            Paper::Sepia => "sepia",
            Paper::Custom => "custom",
        }
    }

    fn from_code(s: &str) -> Option<Self> {
        match s {
            "day" | "off" | "none" => Some(Paper::Day),
            "night" | "dark" => Some(Paper::Night),
            "sepia" => Some(Paper::Sepia),
            "custom" => Some(Paper::Custom),
            _ => None,
        }
    }
}

/// The reading mode setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReadingMode {
    pub paper: Paper,
    /// Paper and ink of [`Paper::Custom`] (sRGB), kept while another mode
    /// is chosen.
    pub custom: ([u8; 3], [u8; 3]),
    /// Raster images are inverted too (scans of text); off: photos stay
    /// photos.
    pub invert_images: bool,
}

/// Custom colours until the user picks others: a blue-grey dark paper with
/// light ink (an alternative to the pure night mode).
pub const CUSTOM_DEFAULT: ([u8; 3], [u8; 3]) = ([0x1E, 0x24, 0x2C], [0xD8, 0xDE, 0xE6]);

impl Default for ReadingMode {
    fn default() -> Self {
        Self { paper: Paper::Day, custom: CUSTOM_DEFAULT, invert_images: false }
    }
}

fn hex(c: [u8; 3]) -> String {
    format!("{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn parse_hex(s: &str) -> Option<[u8; 3]> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 || !s.is_ascii() {
        return None;
    }
    let v = u32::from_str_radix(s, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

impl ReadingMode {
    /// What the pages are encoded with (`None`: as the document is).
    pub fn recolor(&self) -> Option<Recolor> {
        let mode = match self.paper {
            Paper::Day => return None,
            Paper::Night => RecolorMode::Night,
            Paper::Sepia => RecolorMode::Sepia,
            Paper::Custom => RecolorMode::Custom { paper: self.custom.0, ink: self.custom.1 },
        };
        let images = if self.invert_images { ImageRecolor::Invert } else { ImageRecolor::Keep };
        Some(Recolor { mode, images })
    }

    /// The next mode of the shortcut: day, night, sepia, day (custom
    /// colours go back to day).
    pub fn cycled(self) -> Self {
        let paper = match self.paper {
            Paper::Day => Paper::Night,
            Paper::Night => Paper::Sepia,
            Paper::Sepia | Paper::Custom => Paper::Day,
        };
        Self { paper, ..self }
    }

    /// The lines of `settings.txt` (each ends with a newline).
    pub fn format(&self) -> String {
        format!(
            "reading={}\nreading_paper={}\nreading_ink={}\nreading_images={}\n",
            self.paper.code(),
            hex(self.custom.0),
            hex(self.custom.1),
            if self.invert_images { "invert" } else { "keep" }
        )
    }

    /// One `key=value` line of `settings.txt` (lower-cased value); returns
    /// whether the key is one of the reading mode's. A value that cannot be
    /// read leaves the setting as it is.
    pub fn parse_line(&mut self, key: &str, value: &str) -> bool {
        match key {
            "reading" => self.paper = Paper::from_code(value).unwrap_or(self.paper),
            "reading_paper" => self.custom.0 = parse_hex(value).unwrap_or(self.custom.0),
            "reading_ink" => self.custom.1 = parse_hex(value).unwrap_or(self.custom.1),
            "reading_images" => {
                self.invert_images = match value {
                    "invert" | "yes" | "on" => true,
                    "keep" | "no" | "off" => false,
                    _ => self.invert_images,
                }
            }
            _ => return false,
        }
        true
    }

    pub fn label(paper: Paper) -> &'static str {
        match paper {
            Paper::Day => T::Day.get(),
            Paper::Night => T::Night.get(),
            Paper::Sepia => T::Sepia.get(),
            Paper::Custom => T::Custom.get(),
        }
    }
}

/// Body of the Reading mode menu (usable directly in a ribbon popup or inside
/// the View submenu).
pub fn menu_body(ui: &mut egui::Ui, current: ReadingMode, actions: &mut Vec<UiAction>) {
    ui.set_min_width(230.0);
    let mut chosen = current;
    // The shortcut is shown on the mode it leads to next.
    let next = current.cycled().paper;
    for paper in [Paper::Day, Paper::Night, Paper::Sepia, Paper::Custom] {
        let keys = if paper == next { SHORTCUT } else { "" };
        if crate::ui::menu_item(ui, ReadingMode::label(paper), keys, current.paper == paper) {
            chosen.paper = paper;
        }
    }
    ui.separator();
    ui.add_enabled_ui(current.paper != Paper::Day, |ui| {
        let mut invert = current.invert_images;
        if ui.checkbox(&mut invert, T::InvertImages.get()).on_hover_text(T::InvertImagesTip.get()).changed() {
            chosen.invert_images = invert;
        }
    });
    if current.paper == Paper::Custom {
        ui.add_space(4.0);
        // While a colour is being dragged it is only shown here; it
        // goes out (and into the settings file) when the button is let go.
        let pending = egui::Id::unique("reading-custom-pending");
        let mut custom = ui.data(|d| d.get_temp::<([u8; 3], [u8; 3])>(pending)).unwrap_or(current.custom);
        ui.horizontal(|ui| {
            ui.color_edit_button_srgb(&mut custom.0).on_hover_text(T::PaperTip.get());
            ui.label(T::Paper.get());
            ui.add_space(12.0);
            ui.color_edit_button_srgb(&mut custom.1).on_hover_text(T::InkTip.get());
            ui.label(T::Ink.get());
        });
        if ui.input(|i| i.pointer.any_down()) {
            if custom != current.custom {
                ui.data_mut(|d| d.insert_temp(pending, custom));
            }
        } else {
            ui.data_mut(|d| d.remove::<([u8; 3], [u8; 3])>(pending));
            chosen.custom = custom;
        }
    }
    if chosen != current {
        actions.push(UiAction::Settings(crate::settings::Change::Reading(chosen)));
    }
}

/// View > Reading mode: the modes, "also invert images" and, for custom
/// colours, the two colour buttons. Changes go out as a settings change.
pub fn menu(ui: &mut egui::Ui, current: ReadingMode, actions: &mut Vec<UiAction>) {
    crate::ui::submenu(ui, T::Menu.get(), |ui| menu_body(ui, current, actions));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_round_trips_and_damage_keeps_defaults() {
        check_texts();
        let m = ReadingMode { paper: Paper::Custom, custom: ([1, 2, 3], [0xfe, 0x80, 0x0a]), invert_images: true };
        let mut back = ReadingMode::default();
        for line in m.format().lines() {
            let (k, v) = line.split_once('=').unwrap();
            assert!(back.parse_line(k, v));
        }
        assert_eq!(back, m);
        let mut d = ReadingMode::default();
        assert!(d.parse_line("reading", "purple"));
        assert!(d.parse_line("reading_paper", "#12345"));
        assert!(d.parse_line("reading_ink", "zzzzzz"));
        assert!(!d.parse_line("theme", "dark"));
        assert_eq!(d, ReadingMode::default());
        assert!(d.parse_line("reading_paper", "#a0B0c0"));
        assert_eq!(d.custom.0, [0xa0, 0xb0, 0xc0]);
    }

    #[test]
    fn modes_map_to_recolouring_and_the_shortcut_cycles() {
        let day = ReadingMode::default();
        assert_eq!(day.recolor(), None);
        let night = day.cycled();
        assert_eq!(night.recolor(), Some(Recolor::night()));
        let sepia = night.cycled();
        assert_eq!(sepia.recolor(), Some(Recolor::sepia()));
        assert_eq!(sepia.cycled(), day);
        let custom = ReadingMode { paper: Paper::Custom, invert_images: true, ..day };
        assert_eq!(
            custom.recolor(),
            Some(Recolor { mode: RecolorMode::Custom { paper: CUSTOM_DEFAULT.0, ink: CUSTOM_DEFAULT.1 }, images: ImageRecolor::Invert })
        );
        assert_eq!(custom.cycled().paper, Paper::Day);
        // Night paper is dark: no white page.
        let p = Recolor::night().paper().components;
        assert!(p[0] < 0.2 && p[1] < 0.2 && p[2] < 0.2);
    }
}
