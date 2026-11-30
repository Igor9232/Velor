//! Colours, metrics, typography and the egui style of Velor's interface.
//!
//! Modern minimalist dark and light palettes:
//! crisp neutral surface tiers, refined royal-cobalt interactive accents,
//! subtle hairlines, layered popup elevation, and WCAG AA (>=4.5:1) contrast
//! across every text pair in both modes (plus full Windows High Contrast).
//!
//! The colour names (`TEXT`, `ACCENT`, ...) are [`ThemeColor`]s: `Copy`
//! handles that read the current palette via an atomic load and array index
//! (zero per-frame allocations). A switch ([`set_light`]) bumps [`generation`],
//! part of `UiKey`, so egui runs once more in the new palette.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle, Vec2};

/// Which palette the user wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    /// Follow Windows (light or dark apps).
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn code(self) -> &'static str {
        match self {
            ThemeMode::System => "system",
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
        }
    }

    pub fn from_code(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "system" | "auto" => Some(ThemeMode::System),
            "light" => Some(ThemeMode::Light),
            "dark" => Some(ThemeMode::Dark),
            _ => None,
        }
    }
}

/// A colour of the current palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColor(Slot);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
enum Slot {
    ChromeBg,
    SurfaceBg,
    ChromeEdge,
    CanvasBg,
    FieldBg,
    FieldEdge,
    Hover,
    Pressed,
    Text,
    TextDim,
    TextDisabled,
    Accent,
    AccentFill,
    AccentSoft,
    OnAccentFill,
    PopupBg,
    PopupEdge,
    CardBg,
    CardEdge,
    Danger,
    DangerFill,
    OnAccent,
    HoverEdge,
    TextStrong,
    SelectionBg,
    ThumbIdle,
    ThumbHovered,
    ThumbDragged,
    Placeholder,
    DropFill,
    Good,
    Warn,
    PageEdge,
    Shadow,
}

const SLOTS: usize = Slot::Shadow as usize + 1;

impl ThemeColor {
    /// The colour in the current palette.
    #[inline]
    pub fn get(self) -> Color32 {
        palette()[self.0 as usize]
    }

    /// The colour in the dark or the light palette.
    pub fn of(self, light: bool) -> Color32 {
        if light { LIGHT[self.0 as usize] } else { DARK[self.0 as usize] }
    }
}

impl std::ops::Deref for ThemeColor {
    type Target = Color32;
    #[inline]
    fn deref(&self) -> &Color32 {
        &palette()[self.0 as usize]
    }
}

impl From<ThemeColor> for Color32 {
    #[inline]
    fn from(c: ThemeColor) -> Color32 {
        c.get()
    }
}

impl PartialEq<ThemeColor> for Color32 {
    fn eq(&self, other: &ThemeColor) -> bool {
        *self == other.get()
    }
}

impl PartialEq<Color32> for ThemeColor {
    fn eq(&self, other: &Color32) -> bool {
        self.get() == *other
    }
}

/// Primary chrome: top header bar, icon rail, bottom status bar.
pub const CHROME_BG: ThemeColor = ThemeColor(Slot::ChromeBg);
/// Elevated secondary chrome: contextual ribbon strip, side panel body.
pub const SURFACE_BG: ThemeColor = ThemeColor(Slot::SurfaceBg);
/// Hairline between chrome zones and the document viewport.
pub const CHROME_EDGE: ThemeColor = ThemeColor(Slot::ChromeEdge);
/// Document backdrop behind the pages (the frame's clear colour, [`canvas_clear`]).
pub const CANVAS_BG: ThemeColor = ThemeColor(Slot::CanvasBg);
/// Text inputs and segmented tracks.
pub const FIELD_BG: ThemeColor = ThemeColor(Slot::FieldBg);
pub const FIELD_EDGE: ThemeColor = ThemeColor(Slot::FieldEdge);
/// Buttons under the pointer / pressed.
pub const HOVER: ThemeColor = ThemeColor(Slot::Hover);
pub const PRESSED: ThemeColor = ThemeColor(Slot::Pressed);
pub const TEXT: ThemeColor = ThemeColor(Slot::Text);
pub const TEXT_DIM: ThemeColor = ThemeColor(Slot::TextDim);
pub const TEXT_DISABLED: ThemeColor = ThemeColor(Slot::TextDisabled);
/// Interactive highlight foreground (active icons, links, focus ring).
pub const ACCENT: ThemeColor = ThemeColor(Slot::Accent);
/// Solid primary CTA button fill (paired with [`ON_ACCENT_FILL`]).
pub const ACCENT_FILL: ThemeColor = ThemeColor(Slot::AccentFill);
/// Tinted background of a selected (toggled on) control.
pub const ACCENT_SOFT: ThemeColor = ThemeColor(Slot::AccentSoft);
/// Crisp foreground text on [`ACCENT_FILL`] and [`DANGER_FILL`].
pub const ON_ACCENT_FILL: ThemeColor = ThemeColor(Slot::OnAccentFill);
pub const POPUP_BG: ThemeColor = ThemeColor(Slot::PopupBg);
pub const POPUP_EDGE: ThemeColor = ThemeColor(Slot::PopupEdge);
/// Interactive cards (welcome quick tools, comment cards, secondary buttons).
pub const CARD_BG: ThemeColor = ThemeColor(Slot::CardBg);
pub const CARD_EDGE: ThemeColor = ThemeColor(Slot::CardEdge);
pub const DANGER: ThemeColor = ThemeColor(Slot::Danger);
/// Solid destructive CTA button fill (paired with [`ON_ACCENT_FILL`]).
pub const DANGER_FILL: ThemeColor = ThemeColor(Slot::DangerFill);
/// Text on an `ACCENT` or `DANGER` background.
pub const ON_ACCENT: ThemeColor = ThemeColor(Slot::OnAccent);
/// Border of a hovered control.
pub const HOVER_EDGE: ThemeColor = ThemeColor(Slot::HoverEdge);
/// Text of a hovered, pressed or active control.
pub const TEXT_STRONG: ThemeColor = ThemeColor(Slot::TextStrong);
/// Selected text in text fields.
pub const SELECTION_BG: ThemeColor = ThemeColor(Slot::SelectionBg);
/// Scrollbar thumb: idle, under the pointer, dragged.
pub const THUMB_IDLE: ThemeColor = ThemeColor(Slot::ThumbIdle);
pub const THUMB_HOVERED: ThemeColor = ThemeColor(Slot::ThumbHovered);
pub const THUMB_DRAGGED: ThemeColor = ThemeColor(Slot::ThumbDragged);
/// A thumbnail not drawn yet (the paper, dimmed).
pub const PLACEHOLDER: ThemeColor = ThemeColor(Slot::Placeholder);
/// The page area while a file is dragged over the window.
pub const DROP_FILL: ThemeColor = ThemeColor(Slot::DropFill);
/// Good / warning states (valid signature, unknown signer).
pub const GOOD: ThemeColor = ThemeColor(Slot::Good);
pub const WARN: ThemeColor = ThemeColor(Slot::Warn);
/// Outline of a thumbnail.
pub const PAGE_EDGE: ThemeColor = ThemeColor(Slot::PageEdge);
/// Shadow under popups, cards and dialogs.
pub const SHADOW: ThemeColor = ThemeColor(Slot::Shadow);

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// Modern Obsidian-Slate dark palette (WCAG AA >=4.5:1 on every text pair).
const DARK: [Color32; SLOTS] = [
    rgb(24, 25, 29),                                          // ChromeBg
    rgb(31, 33, 38),                                          // SurfaceBg
    rgb(45, 48, 56),                                          // ChromeEdge
    rgb(18, 19, 22),                                          // CanvasBg
    rgb(19, 20, 24),                                          // FieldBg
    rgb(56, 59, 69),                                          // FieldEdge
    rgb(43, 46, 54),                                          // Hover
    rgb(53, 57, 67),                                          // Pressed
    rgb(234, 236, 241),                                       // Text
    rgb(160, 165, 178),                                       // TextDim
    rgb(96, 100, 112),                                        // TextDisabled
    rgb(106, 168, 255),                                       // Accent
    rgb(42, 104, 228),                                        // AccentFill
    rgb(31, 49, 80),                                          // AccentSoft
    Color32::WHITE,                                           // OnAccentFill
    rgb(33, 35, 41),                                          // PopupBg
    rgb(58, 61, 72),                                          // PopupEdge
    rgb(30, 32, 37),                                          // CardBg
    rgb(48, 51, 60),                                          // CardEdge
    rgb(248, 128, 118),                                       // Danger
    rgb(206, 50, 44),                                         // DangerFill
    rgb(10, 18, 34),                                          // OnAccent
    rgb(76, 80, 94),                                          // HoverEdge
    Color32::WHITE,                                           // TextStrong
    rgb(46, 74, 122),                                         // SelectionBg
    rgb(82, 86, 98),                                          // ThumbIdle
    rgb(116, 122, 138),                                       // ThumbHovered
    rgb(154, 160, 178),                                       // ThumbDragged
    rgb(40, 42, 48),                                          // Placeholder
    Color32::from_rgba_unmultiplied_const(106, 168, 255, 28), // DropFill
    rgb(88, 206, 134),                                        // Good
    rgb(245, 192, 86),                                        // Warn
    Color32::from_rgba_premultiplied(0, 0, 0, 120),           // PageEdge
    Color32::from_rgba_premultiplied(0, 0, 0, 125),           // Shadow
];

/// Crisp Airy Pearl light palette (WCAG AA >=4.5:1 on every pair).
const LIGHT: [Color32; SLOTS] = [
    rgb(246, 247, 250),                                      // ChromeBg
    rgb(255, 255, 255),                                      // SurfaceBg
    rgb(223, 227, 234),                                      // ChromeEdge
    rgb(230, 233, 239),                                      // CanvasBg
    rgb(255, 255, 255),                                      // FieldBg
    rgb(204, 209, 220),                                      // FieldEdge
    rgb(235, 238, 245),                                      // Hover
    rgb(222, 227, 237),                                      // Pressed
    rgb(24, 27, 34),                                         // Text
    rgb(88, 95, 109),                                        // TextDim
    rgb(154, 160, 172),                                      // TextDisabled
    rgb(26, 86, 208),                                        // Accent
    rgb(37, 99, 235),                                        // AccentFill
    rgb(230, 239, 255),                                      // AccentSoft
    Color32::WHITE,                                          // OnAccentFill
    rgb(255, 255, 255),                                      // PopupBg
    rgb(212, 217, 227),                                      // PopupEdge
    rgb(255, 255, 255),                                      // CardBg
    rgb(222, 226, 234),                                      // CardEdge
    rgb(196, 39, 31),                                        // Danger
    rgb(196, 39, 31),                                        // DangerFill
    Color32::WHITE,                                          // OnAccent
    rgb(178, 185, 198),                                      // HoverEdge
    rgb(12, 14, 18),                                         // TextStrong
    rgb(186, 210, 250),                                      // SelectionBg
    rgb(176, 182, 194),                                      // ThumbIdle
    rgb(138, 145, 160),                                      // ThumbHovered
    rgb(104, 111, 126),                                      // ThumbDragged
    rgb(238, 240, 245),                                      // Placeholder
    Color32::from_rgba_unmultiplied_const(37, 99, 235, 24),  // DropFill
    rgb(20, 126, 63),                                        // Good
    rgb(156, 92, 8),                                         // Warn
    Color32::from_rgba_premultiplied(15, 23, 42, 48),        // PageEdge
    Color32::from_rgba_premultiplied(15, 23, 42, 36),        // Shadow
];

#[cfg(not(test))]
static LIGHT_ON: AtomicBool = AtomicBool::new(false);
#[cfg(not(test))]
static GENERATION: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    static LIGHT_ON: AtomicBool = const { AtomicBool::new(false) };
    static GENERATION: AtomicU64 = const { AtomicU64::new(0) };
}

#[inline]
fn light_cell<R>(f: impl FnOnce(&AtomicBool) -> R) -> R {
    #[cfg(test)]
    return LIGHT_ON.with(f);
    #[cfg(not(test))]
    f(&LIGHT_ON)
}

#[inline]
fn generation_cell<R>(f: impl FnOnce(&AtomicU64) -> R) -> R {
    #[cfg(test)]
    return GENERATION.with(f);
    #[cfg(not(test))]
    f(&GENERATION)
}

#[inline]
fn palette() -> &'static [Color32; SLOTS] {
    if let Some(hc) = high_contrast() {
        return hc;
    }
    if is_light() { &LIGHT } else { &DARK }
}

// ------------------------------------------------------------ high contrast

#[cfg(not(test))]
static HIGH_CONTRAST: std::sync::atomic::AtomicPtr<[Color32; SLOTS]> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
#[cfg(test)]
thread_local! {
    static HIGH_CONTRAST: std::sync::atomic::AtomicPtr<[Color32; SLOTS]> = const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) };
}

#[inline]
fn hc_cell<R>(f: impl FnOnce(&std::sync::atomic::AtomicPtr<[Color32; SLOTS]>) -> R) -> R {
    #[cfg(test)]
    return HIGH_CONTRAST.with(f);
    #[cfg(not(test))]
    f(&HIGH_CONTRAST)
}

#[inline]
fn high_contrast() -> Option<&'static [Color32; SLOTS]> {
    let p = hc_cell(|c| c.load(Ordering::Acquire));
    // SAFETY: only ever set to a leaked (never freed) palette or null.
    (!p.is_null()).then(|| unsafe { &*p })
}

/// Whether the chrome uses the Windows High Contrast colours.
pub fn is_high_contrast() -> bool {
    high_contrast().is_some()
}

/// The system colours a High Contrast theme defines (`GetSysColor`), sRGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SysColors {
    pub window: [u8; 3],
    pub window_text: [u8; 3],
    pub highlight: [u8; 3],
    pub highlight_text: [u8; 3],
    pub gray_text: [u8; 3],
    pub hot_light: [u8; 3],
    pub button_face: [u8; 3],
    pub button_text: [u8; 3],
}

fn c3(c: [u8; 3]) -> Color32 {
    rgb(c[0], c[1], c[2])
}

fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    rgb(m(a[0], b[0]), m(a[1], b[1]), m(a[2], b[2]))
}

/// Whether the High Contrast background is light (egui's light visuals).
pub fn high_contrast_is_light(sys: &SysColors) -> bool {
    let [r, g, b] = sys.window;
    (r as u32 * 299 + g as u32 * 587 + b as u32 * 114) / 1000 > 128
}

/// The chrome palette for a High Contrast theme.
pub fn high_contrast_palette(sys: &SysColors) -> [Color32; SLOTS] {
    let (bg, fg, hi) = (sys.window, sys.window_text, sys.highlight);
    let mut p = [c3(bg); SLOTS];
    let mut set = |s: Slot, c: Color32| p[s as usize] = c;
    set(Slot::ChromeBg, c3(bg));
    set(Slot::SurfaceBg, c3(bg));
    set(Slot::ChromeEdge, c3(fg));
    set(Slot::CanvasBg, c3(bg));
    set(Slot::FieldBg, c3(bg));
    set(Slot::FieldEdge, c3(fg));
    set(Slot::Hover, mix(bg, hi, 0.22));
    set(Slot::Pressed, mix(bg, hi, 0.32));
    set(Slot::Text, c3(fg));
    set(Slot::TextDim, c3(fg));
    set(Slot::TextDisabled, c3(sys.gray_text));
    set(Slot::Accent, c3(hi));
    set(Slot::AccentFill, c3(hi));
    set(Slot::AccentSoft, mix(bg, hi, 0.18));
    set(Slot::OnAccentFill, c3(sys.highlight_text));
    set(Slot::PopupBg, c3(bg));
    set(Slot::PopupEdge, c3(fg));
    set(Slot::CardBg, c3(bg));
    set(Slot::CardEdge, c3(fg));
    set(Slot::Danger, c3(fg));
    set(Slot::DangerFill, c3(hi));
    set(Slot::OnAccent, c3(sys.highlight_text));
    set(Slot::HoverEdge, c3(hi));
    set(Slot::TextStrong, c3(fg));
    set(Slot::SelectionBg, mix(bg, hi, 0.35));
    set(Slot::ThumbIdle, c3(fg));
    set(Slot::ThumbHovered, c3(hi));
    set(Slot::ThumbDragged, c3(hi));
    set(Slot::Placeholder, mix(bg, fg, 0.15));
    set(Slot::DropFill, Color32::from_rgba_unmultiplied(hi[0], hi[1], hi[2], 40));
    set(Slot::Good, c3(fg));
    set(Slot::Warn, c3(fg));
    set(Slot::PageEdge, c3(fg));
    set(Slot::Shadow, Color32::TRANSPARENT);
    p
}

pub fn set_high_contrast(sys: Option<&SysColors>) -> bool {
    let next = sys.map(high_contrast_palette);
    if next.as_ref() == high_contrast() {
        return false;
    }
    let ptr = next.map_or(std::ptr::null_mut(), |p| Box::into_raw(Box::new(p)));
    hc_cell(|c| c.store(ptr, Ordering::Release));
    bump_generation();
    true
}

pub fn system_high_contrast() -> Option<SysColors> {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct HighContrastW {
            cb_size: u32,
            flags: u32,
            default_scheme: *mut u16,
        }
        #[link(name = "user32")]
        extern "system" {
            fn SystemParametersInfoW(action: u32, param: u32, pv: *mut core::ffi::c_void, win_ini: u32) -> i32;
            fn GetSysColor(index: i32) -> u32;
        }
        const SPI_GETHIGHCONTRAST: u32 = 0x0042;
        const HCF_HIGHCONTRASTON: u32 = 1;
        let mut hc = HighContrastW { cb_size: std::mem::size_of::<HighContrastW>() as u32, flags: 0, default_scheme: std::ptr::null_mut() };
        // SAFETY: a correctly sized HIGHCONTRASTW the call fills in.
        let ok = unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cb_size, (&mut hc as *mut HighContrastW).cast(), 0) };
        if ok == 0 || hc.flags & HCF_HIGHCONTRASTON == 0 {
            return None;
        }
        // SAFETY: plain call; COLORREF is 0x00BBGGRR.
        let sys = |i: i32| {
            let c = unsafe { GetSysColor(i) };
            [(c & 0xff) as u8, ((c >> 8) & 0xff) as u8, ((c >> 16) & 0xff) as u8]
        };
        Some(SysColors {
            window: sys(5),
            window_text: sys(8),
            highlight: sys(13),
            highlight_text: sys(14),
            gray_text: sys(17),
            hot_light: sys(26),
            button_face: sys(15),
            button_text: sys(18),
        })
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn system_animations() -> bool {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn SystemParametersInfoW(action: u32, param: u32, pv: *mut core::ffi::c_void, win_ini: u32) -> i32;
        }
        const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;
        let mut on: i32 = 1;
        // SAFETY: the call writes one BOOL into `on`.
        let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&mut on as *mut i32).cast(), 0) };
        ok == 0 || on != 0
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// The light palette is in use.
#[inline]
pub fn is_light() -> bool {
    light_cell(|c| c.load(Ordering::Relaxed))
}

#[inline]
pub fn generation() -> u64 {
    generation_cell(|c| c.load(Ordering::Relaxed))
}

pub fn bump_generation() {
    generation_cell(|c| c.fetch_add(1, Ordering::Relaxed));
}

pub fn set_light(light: bool) {
    if light_cell(|c| c.swap(light, Ordering::Relaxed)) != light {
        bump_generation();
    }
}

/// Clear colour of the frame: the document canvas (sRGB, straight alpha).
pub fn canvas_clear() -> [f32; 4] {
    let [r, g, b, _] = CANVAS_BG.get().to_array();
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0]
}

pub fn system_prefers_light() -> Option<bool> {
    #[cfg(windows)]
    {
        #[link(name = "advapi32")]
        extern "system" {
            fn RegGetValueW(
                hkey: isize,
                subkey: *const u16,
                value: *const u16,
                flags: u32,
                kind: *mut u32,
                data: *mut core::ffi::c_void,
                len: *mut u32,
            ) -> i32;
        }
        const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
        const RRF_RT_REG_DWORD: u32 = 0x10;
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        let name = wide("AppsUseLightTheme");
        let mut value: u32 = 0;
        let mut len = 4u32;
        // SAFETY: NUL-terminated strings, a 4-byte buffer and its length.
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut value as *mut u32).cast(),
                &mut len,
            )
        };
        (r == 0).then_some(value != 0)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn resolve(mode: ThemeMode, system_light: Option<bool>) -> bool {
    match mode {
        ThemeMode::Light => true,
        ThemeMode::Dark => false,
        ThemeMode::System => system_light.unwrap_or(false),
    }
}

// ------------------------------------------------------------ layout metrics

/// Top primary header height (logo/file, mode tabs, utility icons).
pub const TOOLBAR_H: f32 = 42.0;
/// Contextual ribbon strip height directly beneath the header.
pub const RIBBON_H: f32 = 40.0;
/// Contextual annotation/tool property strip height beneath the ribbon.
pub const SUB_RIBBON_H: f32 = 34.0;
/// Bottom status bar height (doc info, page navigation, layout & zoom).
pub const STATUSBAR_H: f32 = 34.0;
/// Far-left vertical icon rail width.
pub const RAIL_W: f32 = 42.0;
/// Collapsible navigation panel width beside the icon rail.
pub const SIDEBAR_W: f32 = 244.0;
pub const SCROLLBAR_W: f32 = 12.0;

/// Corner radius tokens.
pub const RADIUS_SM: u8 = 5;
pub const RADIUS: u8 = 7;
pub const RADIUS_LG: u8 = 10;
pub const RADIUS_MODAL: u8 = 12;

/// Semibold UI font (Segoe UI Semibold on Windows, falls back cleanly to proportional).
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

pub fn setup(ctx: &egui::Context) {
    install_fonts(ctx);
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
    apply(ctx, is_light(), crate::settings::theme_mode() == ThemeMode::System);
}

pub fn apply(ctx: &egui::Context, light: bool, follow_system: bool) {
    set_light(light);
    ctx.style_mut_of(egui::Theme::Dark, |s| style(s, false));
    ctx.style_mut_of(egui::Theme::Light, |s| style(s, true));
    ctx.set_theme(match (follow_system, light) {
        (true, _) => egui::ThemePreference::System,
        (false, true) => egui::ThemePreference::Light,
        (false, false) => egui::ThemePreference::Dark,
    });
    ctx.options_mut(|o| o.fallback_theme = if light { egui::Theme::Light } else { egui::Theme::Dark });
}

fn style(s: &mut egui::Style, light: bool) {
    let hc = high_contrast();
    let light = hc.map_or(light, |p| {
        let [r, g, b, _] = p[Slot::ChromeBg as usize].to_array();
        high_contrast_is_light(&SysColors {
            window: [r, g, b],
            window_text: [0; 3],
            highlight: [0; 3],
            highlight_text: [0; 3],
            gray_text: [0; 3],
            hot_light: [0; 3],
            button_face: [0; 3],
            button_text: [0; 3],
        })
    });
    let c = |tc: ThemeColor| hc.map_or_else(|| tc.of(light), |p| p[tc.0 as usize]);
    s.text_styles = [
        (TextStyle::Small, FontId::proportional(11.5)),
        (TextStyle::Body, FontId::proportional(13.0)),
        (TextStyle::Button, FontId::proportional(13.0)),
        (TextStyle::Heading, semibold(17.5)),
        (TextStyle::Monospace, FontId::monospace(12.0)),
    ]
    .into();
    s.spacing.item_spacing = Vec2::new(6.0, 6.0);
    s.spacing.button_padding = Vec2::new(12.0, 6.0);
    s.spacing.interact_size.y = 28.0;
    s.spacing.menu_margin = Margin::same(6);
    s.spacing.window_margin = Margin::same(22);
    // Sleek macOS-style overlay scrollbars that subtly hint scrollability when content overflows.
    s.spacing.scroll.floating = true;
    s.spacing.scroll.bar_width = 6.0;
    s.spacing.scroll.floating_width = 4.0;
    s.spacing.scroll.dormant_handle_opacity = 0.45;
    s.spacing.scroll.dormant_background_opacity = 0.0;

    s.visuals = if light { egui::Visuals::light() } else { egui::Visuals::dark() };
    let v = &mut s.visuals;
    v.panel_fill = c(CHROME_BG);
    v.window_fill = c(POPUP_BG);
    v.window_stroke = Stroke::new(1.0, c(POPUP_EDGE));
    v.window_corner_radius = CornerRadius::same(RADIUS_MODAL);
    v.menu_corner_radius = CornerRadius::same(RADIUS_LG);
    let shadow = Shadow { offset: [0, 8], blur: 28, spread: 0, color: c(SHADOW) };
    v.popup_shadow = shadow;
    v.window_shadow = shadow;
    v.extreme_bg_color = c(FIELD_BG);
    v.faint_bg_color = c(HOVER);
    v.selection.bg_fill = c(SELECTION_BG);
    v.selection.stroke = Stroke::new(1.0, c(if light { TEXT } else { ACCENT }));
    v.hyperlink_color = c(ACCENT);
    v.override_text_color = None;
    v.error_fg_color = c(DANGER);
    v.warn_fg_color = c(WARN);

    let r = CornerRadius::same(RADIUS);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = c(POPUP_BG);
    w.noninteractive.weak_bg_fill = c(POPUP_BG);
    w.noninteractive.bg_stroke = Stroke::new(1.0, c(CHROME_EDGE));
    w.noninteractive.fg_stroke = Stroke::new(1.0, c(TEXT));
    w.noninteractive.corner_radius = r;
    // Secondary buttons get a subtle elevated fill and crisp hairline border.
    w.inactive.bg_fill = c(CARD_BG);
    w.inactive.weak_bg_fill = c(CARD_BG);
    w.inactive.bg_stroke = Stroke::new(1.0, c(FIELD_EDGE));
    w.inactive.fg_stroke = Stroke::new(1.0, c(TEXT));
    w.inactive.corner_radius = r;
    w.inactive.expansion = 0.0;
    w.hovered.bg_fill = c(HOVER);
    w.hovered.weak_bg_fill = c(HOVER);
    w.hovered.bg_stroke = Stroke::new(1.0, c(HOVER_EDGE));
    w.hovered.fg_stroke = Stroke::new(1.0, c(TEXT_STRONG));
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;
    w.active.bg_fill = c(PRESSED);
    w.active.weak_bg_fill = c(PRESSED);
    w.active.bg_stroke = Stroke::new(1.0, c(ACCENT));
    w.active.fg_stroke = Stroke::new(1.0, c(TEXT_STRONG));
    w.active.corner_radius = r;
    w.active.expansion = 0.0;
    w.open.bg_fill = c(HOVER);
    w.open.weak_bg_fill = c(HOVER);
    w.open.bg_stroke = Stroke::new(1.0, c(ACCENT));
    w.open.fg_stroke = Stroke::new(1.0, c(TEXT_STRONG));
    w.open.corner_radius = r;
    w.open.expansion = 0.0;

    // Our own zero-idle-CPU motion module drives transitions cleanly.
    s.animation_time = 0.0;
    s.visuals.text_cursor.blink = false;
}

/// Install Windows' native Segoe UI Regular and Semibold ahead of egui's fallbacks.
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    if let Some(bytes) = system_font("segoeui.ttf") {
        fonts.font_data.insert("system-ui".to_owned(), Arc::new(FontData::from_owned(bytes)));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "system-ui".to_owned());
    }
    let mut sb_chain = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    if let Some(bytes) = system_font("seguisb.ttf").or_else(|| system_font("segoeuib.ttf")) {
        fonts.font_data.insert("system-ui-sb".to_owned(), Arc::new(FontData::from_owned(bytes)));
        sb_chain.insert(0, "system-ui-sb".to_owned());
    }
    fonts.families.insert(FontFamily::Name("semibold".into()), sb_chain);
    ctx.set_fonts(fonts);
}

fn system_font(file: &str) -> Option<Vec<u8>> {
    if !cfg!(windows) {
        return None;
    }
    let windir = std::env::var_os("WINDIR").or_else(|| std::env::var_os("SystemRoot"))?;
    let path = std::path::PathBuf::from(windir).join("Fonts").join(file);
    let bytes = std::fs::read(path).ok()?;
    (bytes.len() > 10_000 && bytes.len() < 16 << 20).then_some(bytes)
}

/// WCAG 2 contrast ratio of two opaque colours.
#[cfg(test)]
pub fn contrast(a: Color32, b: Color32) -> f64 {
    fn lum(c: Color32) -> f64 {
        let ch = |v: u8| {
            let s = v as f64 / 255.0;
            if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
    }
    let (la, lb) = (lum(a), lum(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// The text/background pairs of the interface that carry normal-size text.
#[cfg(test)]
pub const TEXT_PAIRS: &[(&str, ThemeColor, ThemeColor)] = &[
    ("text on chrome", TEXT, CHROME_BG),
    ("text on surface", TEXT, SURFACE_BG),
    ("text on popup", TEXT, POPUP_BG),
    ("text on card", TEXT, CARD_BG),
    ("text on field", TEXT, FIELD_BG),
    ("text on hover", TEXT, HOVER),
    ("text on selected control", TEXT, ACCENT_SOFT),
    ("strong text on selected control", TEXT_STRONG, ACCENT_SOFT),
    ("strong text on hover", TEXT_STRONG, HOVER),
    ("dim text on chrome", TEXT_DIM, CHROME_BG),
    ("dim text on surface", TEXT_DIM, SURFACE_BG),
    ("dim text on popup", TEXT_DIM, POPUP_BG),
    ("dim text on card", TEXT_DIM, CARD_BG),
    ("dim text on canvas", TEXT_DIM, CANVAS_BG),
    ("dim text on hover", TEXT_DIM, HOVER),
    ("accent on popup", ACCENT, POPUP_BG),
    ("accent on chrome", ACCENT, CHROME_BG),
    ("accent on surface", ACCENT, SURFACE_BG),
    ("accent on selected control", ACCENT, ACCENT_SOFT),
    ("button text on accent", ON_ACCENT, ACCENT),
    ("cta text on accent fill", ON_ACCENT_FILL, ACCENT_FILL),
    ("cta text on danger fill", ON_ACCENT_FILL, DANGER_FILL),
    ("danger on popup", DANGER, POPUP_BG),
    ("danger on chrome", DANGER, CHROME_BG),
    ("good on popup", GOOD, POPUP_BG),
    ("warning on popup", WARN, POPUP_BG),
    ("text on canvas", TEXT, CANVAS_BG),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_palettes_meet_wcag_aa_for_normal_text() {
        for light in [false, true] {
            for &(what, fg, bg) in TEXT_PAIRS {
                let r = contrast(fg.of(light), bg.of(light));
                assert!(r >= 4.5, "{} theme, {what}: contrast {r:.2} < 4.5", if light { "light" } else { "dark" });
            }
        }
    }

    #[test]
    fn high_contrast_palettes_keep_text_readable() {
        let h = |v: u32| [(v >> 16) as u8, (v >> 8) as u8, v as u8];
        let theme = |w, t, hi, ht, g, l| SysColors {
            window: h(w),
            window_text: h(t),
            highlight: h(hi),
            highlight_text: h(ht),
            gray_text: h(g),
            hot_light: h(l),
            button_face: h(w),
            button_text: h(t),
        };
        let themes = [
            ("aquatic", theme(0x202020, 0xFFFFFF, 0x8EE3F0, 0x263B50, 0xA6A6A6, 0x75E9FC)),
            ("desert", theme(0xFFFAEF, 0x3D3D3D, 0x903909, 0xFFF5E3, 0x676767, 0x1C5E75)),
            ("dusk", theme(0x2D3236, 0xB6F6F0, 0xA1BFDE, 0x212D3B, 0xA6A6A6, 0x70EBDE)),
            ("night sky", theme(0x000000, 0xFFFFFF, 0xD6B4FD, 0x2B2B2B, 0xA6A6A6, 0x8080FF)),
            ("hc black", theme(0x000000, 0xFFFFFF, 0x1AEBFF, 0x000000, 0x3FF23F, 0xFFFF00)),
            ("hc white", theme(0xFFFFFF, 0x000000, 0x37006E, 0xFFFFFF, 0x600000, 0x00009F)),
        ];
        for (name, sys) in themes {
            let p = high_contrast_palette(&sys);
            for &(what, fg, bg) in TEXT_PAIRS {
                let r = contrast(p[fg.0 as usize], p[bg.0 as usize]);
                assert!(r >= 4.5, "{name}, {what}: contrast {r:.2} < 4.5");
            }
            assert!(set_high_contrast(Some(&sys)));
            assert!(is_high_contrast() && TEXT.get() == c3(sys.window_text) && CANVAS_BG.get() == c3(sys.window));
            assert!(!set_high_contrast(Some(&sys)), "the same colours again change nothing");
            assert_eq!(high_contrast_is_light(&sys), matches!(name, "desert" | "hc white"));
        }
        assert!(set_high_contrast(None));
        assert!(!is_high_contrast());
        assert_eq!(TEXT.get(), TEXT.of(is_light()));
    }

    #[test]
    fn colours_follow_the_palette_and_canvas_matches() {
        set_light(false);
        assert_eq!(TEXT.of(false), Color32::from_rgb(234, 236, 241));
        assert_eq!(CANVAS_BG.of(false), Color32::from_rgb(18, 19, 22));
        let dark = canvas_clear();
        assert_eq!(
            [(dark[0] * 255.0).round() as u8, (dark[1] * 255.0).round() as u8, (dark[2] * 255.0).round() as u8],
            [18, 19, 22]
        );
        assert_ne!(TEXT.of(true), TEXT.of(false));
        assert!(resolve(ThemeMode::System, Some(true)));
        assert!(!resolve(ThemeMode::System, None));
        assert!(!resolve(ThemeMode::Dark, Some(true)));
        assert_eq!(ThemeMode::from_code("Light"), Some(ThemeMode::Light));
    }
}
