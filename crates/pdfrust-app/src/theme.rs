//! Colours, metrics, typography and the egui style of Velor's interface.
//!
//! The chrome is strictly neutral grey, so that it never shifts how the
//! colours of a page are seen, and white is left to paper and to what floats
//! above the desk. The one accent marks where the reader is and what the main
//! action is. High contrast takes its colours from Windows. Normal text pairs are checked in both palettes.
//!
//! The colour names (`TEXT`, `ACCENT`, ...) are [`ThemeColor`]s: `Copy`
//! handles that read the current palette via an atomic load and array index
//! (zero per-frame allocations). A switch ([`set_light`]) bumps [`generation`],
//! part of `UiKey`, so egui runs once more in the new palette.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use egui::epaint::text::{FontTweak, VariationCoords};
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
        if light {
            LIGHT[self.0 as usize]
        } else {
            DARK[self.0 as usize]
        }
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

/// Dark desk (WCAG AA >=4.5:1 on every text pair).
const DARK: [Color32; SLOTS] = [
    rgb(30, 30, 30),                                         // ChromeBg
    rgb(36, 36, 36),                                         // SurfaceBg
    rgb(49, 49, 49),                                         // ChromeEdge
    rgb(20, 20, 20),                                         // CanvasBg
    rgb(22, 22, 22),                                         // FieldBg
    rgb(70, 70, 70),                                         // FieldEdge
    rgb(49, 49, 49),                                         // Hover
    rgb(62, 62, 62),                                         // Pressed
    rgb(233, 233, 233),                                      // Text
    rgb(170, 170, 170),                                      // TextDim
    rgb(118, 118, 118),                                      // TextDisabled
    rgb(126, 214, 193),                                      // Accent
    rgb(22, 122, 103),                                       // AccentFill
    rgb(41, 58, 54),                                         // AccentSoft
    rgb(255, 255, 255),                                      // OnAccentFill
    rgb(41, 41, 41),                                         // PopupBg
    rgb(63, 63, 63),                                         // PopupEdge
    rgb(45, 45, 45),                                         // CardBg
    rgb(60, 60, 60),                                         // CardEdge
    rgb(255, 152, 143),                                      // Danger
    rgb(193, 52, 56),                                        // DangerFill
    rgb(14, 36, 31),                                         // OnAccent
    rgb(98, 98, 98),                                         // HoverEdge
    rgb(251, 251, 251),                                      // TextStrong
    rgb(38, 84, 75),                                         // SelectionBg
    rgb(78, 78, 78),                                         // ThumbIdle
    rgb(120, 120, 120),                                      // ThumbHovered
    rgb(150, 150, 150),                                      // ThumbDragged
    rgb(58, 58, 58),                                         // Placeholder
    Color32::from_rgba_unmultiplied_const(126, 214, 193, 28),// DropFill
    rgb(112, 212, 166),                                      // Good
    rgb(243, 190, 104),                                      // Warn
    Color32::from_rgba_premultiplied(0, 0, 0, 120),          // PageEdge
    Color32::from_rgba_premultiplied(0, 0, 0, 120),          // Shadow
];

/// Light desk (WCAG AA >=4.5:1 on every pair).
const LIGHT: [Color32; SLOTS] = [
    rgb(243, 243, 243),                                      // ChromeBg
    rgb(248, 248, 248),                                      // SurfaceBg
    rgb(225, 225, 225),                                      // ChromeEdge
    rgb(229, 229, 229),                                      // CanvasBg
    rgb(255, 255, 255),                                      // FieldBg
    rgb(207, 207, 207),                                      // FieldEdge
    rgb(231, 231, 231),                                      // Hover
    rgb(217, 217, 217),                                      // Pressed
    rgb(40, 40, 40),                                         // Text
    rgb(93, 93, 93),                                         // TextDim
    rgb(158, 158, 158),                                      // TextDisabled
    rgb(0, 104, 88),                                         // Accent
    rgb(0, 108, 92),                                         // AccentFill
    rgb(217, 234, 229),                                      // AccentSoft
    rgb(255, 255, 255),                                      // OnAccentFill
    rgb(255, 255, 255),                                      // PopupBg
    rgb(217, 217, 217),                                      // PopupEdge
    rgb(255, 255, 255),                                      // CardBg
    rgb(222, 222, 222),                                      // CardEdge
    rgb(184, 42, 50),                                        // Danger
    rgb(188, 46, 54),                                        // DangerFill
    rgb(255, 255, 255),                                      // OnAccent
    rgb(172, 172, 172),                                      // HoverEdge
    rgb(20, 20, 20),                                         // TextStrong
    rgb(186, 226, 215),                                      // SelectionBg
    rgb(188, 188, 188),                                      // ThumbIdle
    rgb(146, 146, 146),                                      // ThumbHovered
    rgb(116, 116, 116),                                      // ThumbDragged
    rgb(222, 222, 222),                                      // Placeholder
    Color32::from_rgba_unmultiplied_const(0, 108, 92, 26),   // DropFill
    rgb(6, 112, 80),                                         // Good
    rgb(146, 80, 12),                                        // Warn
    Color32::from_rgba_premultiplied(0, 0, 0, 40),           // PageEdge
    Color32::from_rgba_premultiplied(0, 0, 0, 38),           // Shadow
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
    if is_light() {
        &LIGHT
    } else {
        &DARK
    }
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

/// Document title bar and file controls.
pub const TOOLBAR_H: f32 = 52.0;
/// Contextual ribbon strip height directly beneath the header.
pub const RIBBON_H: f32 = 46.0;
/// Contextual annotation/tool property strip height beneath the ribbon.
pub const SUB_RIBBON_H: f32 = 34.0;
/// Height reserved for the page control dock.
pub const STATUSBAR_H: f32 = 58.0;
/// Collapsible navigation panel width.
pub const SIDEBAR_W: f32 = 248.0;
pub const SCROLLBAR_W: f32 = 12.0;

/// Corner radius tokens.
pub const RADIUS_SM: u8 = 5;
pub const RADIUS: u8 = 8;
pub const RADIUS_LG: u8 = 12;
pub const RADIUS_MODAL: u8 = 16;

/// The type scale. Every label of the interface uses one of these sizes.
pub const CAPTION: f32 = 11.0;
pub const LABEL: f32 = 12.0;
pub const BODY: f32 = 13.0;
pub const SUBTITLE: f32 = 15.0;
pub const TITLE: f32 = 18.0;
pub const DISPLAY: f32 = 24.0;

/// The interface font, semibold.
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

/// Text that stands for text of a page while it is typed (a form field, a
/// text box): Segoe UI, close in width to the Helvetica it will be saved in.
pub fn page_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("page".into()))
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
        (TextStyle::Small, FontId::proportional(CAPTION)),
        (TextStyle::Body, FontId::proportional(BODY)),
        (TextStyle::Button, FontId::proportional(BODY)),
        (TextStyle::Heading, semibold(TITLE)),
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
    v.popup_shadow = Shadow { offset: [0, 8], blur: 28, spread: 0, color: c(SHADOW).gamma_multiply(0.85) };
    v.window_shadow = Shadow { offset: [0, 18], blur: 56, spread: 0, color: c(SHADOW).gamma_multiply(0.7) };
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

    // Native egui menus, modal areas and checkboxes follow the same motion preference.
    s.animation_time = if crate::motion::enabled() { 0.16 } else { 0. };
    s.visuals.text_cursor.blink = false;
}

/// Manrope (variable, digits of one width), then Windows' Segoe UI for the
/// scripts and symbols Manrope lacks, then egui's own fonts.
fn install_fonts(ctx: &egui::Context) {
    const LATIN: &[u8] = include_bytes!("../assets/fonts/Manrope.ttf");
    const LATIN_EXT: &[u8] = include_bytes!("../assets/fonts/Manrope-ext.ttf");
    let mut fonts = FontDefinitions::default();
    let base = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mut system = |file: &str, name: &str| -> Option<String> {
        fonts.font_data.insert(name.to_owned(), Arc::new(FontData::from_owned(system_font(file)?)));
        Some(name.to_owned())
    };
    let regular = system("segoeui.ttf", "system-ui");
    let bold = system("seguisb.ttf", "system-ui-sb").or_else(|| system("segoeuib.ttf", "system-ui-sb"));
    let mut chain = |family: FontFamily, weight: f32, fallback: Option<&String>| {
        let mut names = Vec::new();
        for (part, bytes) in [("latin", LATIN), ("latin-ext", LATIN_EXT)] {
            let name = format!("manrope-{part}-{weight}");
            let tweak = FontTweak { coords: VariationCoords::new([(b"wght", weight)]), ..Default::default() };
            fonts.font_data.insert(name.clone(), Arc::new(FontData::from_static(bytes).tweak(tweak)));
            names.push(name);
        }
        names.extend(fallback.or(regular.as_ref()).cloned());
        names.extend(base.iter().cloned());
        fonts.families.insert(family, names);
    };
    chain(FontFamily::Proportional, 500.0, None);
    chain(FontFamily::Name("semibold".into()), 680.0, bold.as_ref());
    let page = regular.iter().chain(&base).cloned().collect();
    fonts.families.insert(FontFamily::Name("page".into()), page);
    ctx.set_fonts(fonts);
}

/// Give the window's title bar the colour of the header below it, so the two
/// read as one surface (Windows 11; older versions ignore it).
pub fn tint_caption(hwnd: isize) {
    #[cfg(windows)]
    {
        #[link(name = "dwmapi")]
        extern "system" {
            fn DwmSetWindowAttribute(hwnd: isize, attribute: u32, value: *const core::ffi::c_void, size: u32) -> i32;
        }
        const DWMWA_CAPTION_COLOR: u32 = 35;
        const DWMWA_TEXT_COLOR: u32 = 36;
        const DWMWA_COLOR_DEFAULT: u32 = 0xFFFF_FFFF;
        if hwnd == 0 {
            return;
        }
        let bgr = |c: ThemeColor| {
            let [r, g, b, _] = c.get().to_array();
            u32::from_le_bytes([r, g, b, 0])
        };
        let (fill, text) = if is_high_contrast() { (DWMWA_COLOR_DEFAULT, DWMWA_COLOR_DEFAULT) } else { (bgr(CHROME_BG), bgr(TEXT_DIM)) };
        for (attribute, value) in [(DWMWA_CAPTION_COLOR, fill), (DWMWA_TEXT_COLOR, text)] {
            // SAFETY: a COLORREF and its size; an attribute the system does
            // not know is refused with an error code.
            unsafe { DwmSetWindowAttribute(hwnd, attribute, (&value as *const u32).cast(), 4) };
        }
    }
    #[cfg(not(windows))]
    let _ = hwnd;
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
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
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

    /// The colours of a page are judged against the chrome around it.
    #[test]
    fn chrome_is_neutral_grey() {
        for light in [false, true] {
            for c in [CHROME_BG, SURFACE_BG, CANVAS_BG, CHROME_EDGE, HOVER, POPUP_BG, FIELD_BG, TEXT, TEXT_DIM] {
                let [r, g, b, _] = c.of(light).to_array();
                assert!(r == g && g == b, "{c:?} has a tint: {r} {g} {b}");
            }
        }
    }

    #[test]
    fn colours_follow_the_palette_and_canvas_matches() {
        set_light(false);
        assert_eq!(TEXT.of(false), Color32::from_rgb(233, 233, 233));
        assert_eq!(CANVAS_BG.of(false), Color32::from_rgb(20, 20, 20));
        let dark = canvas_clear();
        assert_eq!([(dark[0] * 255.0).round() as u8, (dark[1] * 255.0).round() as u8, (dark[2] * 255.0).round() as u8], [20, 20, 20]);
        assert_ne!(TEXT.of(true), TEXT.of(false));
        assert!(resolve(ThemeMode::System, Some(true)));
        assert!(!resolve(ThemeMode::System, None));
        assert!(!resolve(ThemeMode::Dark, Some(true)));
        assert_eq!(ThemeMode::from_code("Light"), Some(ThemeMode::Light));
    }
}
