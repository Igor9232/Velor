//! Decisions of the input handling that need no window: which modifiers
//! count for a shortcut, whether a key types text, gesture factors, the
//! middle-button autoscroll and the horizontal scrollbar. Kept pure so they
//! can be unit tested.

use pdfrust_core::kurbo::{Point, Vec2};
use winit::keyboard::{Key, KeyCode, ModifiersState};

/// Viewer input state that is not part of the view.
#[derive(Debug, Default)]
pub struct Viewer {
    /// Hand tool (H): the left button always pans; off is the select
    /// tool (V): on text it selects.
    pub hand: bool,
    /// Space is held: the left button pans meanwhile.
    pub space_held: bool,
    /// This hold of Space already paged (a key repeat) or panned: its
    /// release does not page again.
    pub space_used: bool,
    /// Middle-button autoscroll: where it was clicked (window pixels).
    pub autoscroll: Option<Point>,
    /// The middle button went down here, then (seconds): released in place
    /// soon after, it starts autoscroll instead of having panned.
    pub middle_press: Option<(f64, Point)>,
    /// The horizontal scrollbar of the last frame.
    pub hbar: Option<HBar>,
    /// Dragging its thumb: the grab point from the thumb's left edge.
    pub hbar_grab: Option<f64>,
    /// The pointer is over the bar (it shows stronger).
    pub hbar_hover: bool,
}

impl Viewer {
    /// The left button pans instead of selecting text.
    pub fn pans(&self) -> bool {
        self.hand || self.space_held
    }
}

/// A middle click (not a drag) starts autoscroll: released within `slop_px`
/// of where it went down and within half a second.
pub fn is_middle_click(down: (f64, Point), up: (f64, Point), slop_px: f64) -> bool {
    up.0 - down.0 < 0.5 && (up.1 - down.1).hypot() <= slop_px
}

/// Modifiers as shortcuts see them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    /// Ctrl without Alt. On Windows AltGr is Ctrl+Alt (and Ctrl+Alt types
    /// what AltGr types): `[`, `]`, `{`, `}`, `@`, `\` … on Croatian and
    /// most European layouts. That is typing, never a Ctrl shortcut.
    pub ctrl: bool,
    pub shift: bool,
    /// Alt without Ctrl (Alt+Left, Alt+1 …).
    pub alt: bool,
}

impl Mods {
    pub fn from_state(m: ModifiersState) -> Self {
        let (ctrl, alt) = (m.control_key(), m.alt_key());
        Self { ctrl: ctrl && !alt, shift: m.shift_key(), alt: alt && !ctrl }
    }
}

/// Whether the key is the letter `letter` (lower case ASCII) for a
/// shortcut. The character the layout gives wins when it is an ASCII
/// letter (AZERTY's A is Q's key, QWERTZ swaps Y and Z); on layouts whose
/// keys give other letters (Cyrillic, Greek) the key's position decides,
/// as US labels show it.
pub fn is_letter(logical: &Key, code: Option<KeyCode>, letter: char) -> bool {
    if let Key::Character(s) = logical {
        let mut cs = s.chars();
        if let (Some(c), None) = (cs.next(), cs.next()) {
            if c.is_ascii_alphabetic() {
                return c.eq_ignore_ascii_case(&letter);
            }
        }
    }
    code.is_some() && code == letter_code(letter)
}

fn letter_code(c: char) -> Option<KeyCode> {
    use KeyCode::*;
    const CODES: [KeyCode; 26] = [
        KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO, KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU,
        KeyV, KeyW, KeyX, KeyY, KeyZ,
    ];
    let c = c.to_ascii_lowercase();
    c.is_ascii_lowercase().then(|| CODES[(c as u8 - b'a') as usize])
}

/// Whether a key press types text (into a focused text field, which then
/// gets it before any shortcut): it produces printable text and is not a
/// Ctrl shortcut. AltGr / Ctrl+Alt characters count as text.
pub fn types_text(text: Option<&str>, mods: Mods) -> bool {
    !mods.ctrl && text.is_some_and(|t| !t.is_empty() && !t.chars().any(char::is_control))
}

/// Zoom factor of a touchpad pinch step (winit's `PinchGesture::delta`,
/// positive = magnify). Exponential, so pinching in and out by the same
/// amount comes back to the same zoom, as egui does.
pub fn pinch_factor(delta: f64) -> f64 {
    delta.clamp(-2.0, 2.0).exp()
}

/// Whether the text of the pages in view is wanted this frame: once the
/// view rests, and always while a selection is dragged (the view then
/// scrolls itself, and the selection must reach the pages it brings in).
pub fn wants_page_text(zooming: bool, speed_px_s: f64, selecting: bool) -> bool {
    !zooming && (selecting || speed_px_s < 1.0)
}

/// Middle-button autoscroll: the view's speed (physical px/s) for the
/// pointer `offset` from where the button was clicked. Nothing inside the
/// dead zone, then faster the farther the pointer is.
pub fn autoscroll_speed(offset: Vec2, dead_px: f64, max_px_s: f64) -> Vec2 {
    let axis = |d: f64| {
        let over = d.abs() - dead_px;
        if over <= 0.0 {
            0.0
        } else {
            (over * 6.0 + over * over * 0.04).min(max_px_s) * d.signum()
        }
    };
    Vec2::new(axis(offset.x), axis(offset.y))
}

/// The horizontal scrollbar along the bottom of the page area, when the
/// pages are wider than it: the track and the thumb, `[x0, y0, x1, y1]` in
/// window pixels. `area` is the page area; `x`, `(x_min, x_max)` the
/// horizontal scroll and its range, `view_w` the width shown (all in
/// document points).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HBar {
    pub track: [f64; 4],
    pub thumb: [f64; 4],
}

impl HBar {
    pub fn new(area: [f64; 4], thickness: f64, x: f64, x_range: (f64, f64), view_w: f64) -> Option<Self> {
        let (x_min, x_max) = x_range;
        let span = x_max - x_min;
        let w = area[2] - area[0];
        if span <= 1e-6 || view_w <= 0.0 || w < 4.0 * thickness || area[3] - area[1] < 2.0 * thickness {
            return None;
        }
        let track = [area[0] + thickness * 0.5, area[3] - thickness * 1.25, area[2] - thickness * 0.5, area[3] - thickness * 0.25];
        let tw = track[2] - track[0];
        let thumb_w = (tw * view_w / (view_w + span)).clamp(thickness * 2.0, tw);
        let f = ((x - x_min) / span).clamp(0.0, 1.0);
        let x0 = track[0] + f * (tw - thumb_w);
        Some(Self { track, thumb: [x0, track[1], x0 + thumb_w, track[3]] })
    }

    /// Whether window point `(x, y)` is on the bar (with a little slack
    /// above it, it is thin).
    pub fn contains(&self, x: f64, y: f64, slack: f64) -> bool {
        x >= self.track[0] && x < self.track[2] && y >= self.track[1] - slack && y < self.track[3] + slack
    }

    /// The scroll `x` (document points) that puts the thumb's left edge at
    /// window `left`.
    pub fn scroll_for(&self, left: f64, x_range: (f64, f64)) -> f64 {
        let free = (self.track[2] - self.track[0]) - (self.thumb[2] - self.thumb[0]);
        let f = if free > 0.0 { ((left - self.track[0]) / free).clamp(0.0, 1.0) } else { 0.0 };
        x_range.0 + f * (x_range.1 - x_range.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::NamedKey;

    fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }

    #[test]
    fn altgr_is_never_ctrl() {
        let altgr = ModifiersState::CONTROL | ModifiersState::ALT;
        let m = Mods::from_state(altgr);
        assert!(!m.ctrl && !m.alt, "Ctrl+Alt (AltGr) is neither a Ctrl nor an Alt shortcut");
        assert_eq!(Mods::from_state(ModifiersState::CONTROL), Mods { ctrl: true, shift: false, alt: false });
        assert_eq!(Mods::from_state(ModifiersState::ALT), Mods { ctrl: false, shift: false, alt: true });
        let cs = Mods::from_state(ModifiersState::CONTROL | ModifiersState::SHIFT);
        assert!(cs.ctrl && cs.shift);
        // Croatian AltGr+F types "[", AltGr+G "]": text, not Ctrl+F / Ctrl+G.
        assert!(types_text(Some("["), m));
        assert!(types_text(Some("]"), m));
        assert!(types_text(Some("@"), m));
    }

    #[test]
    fn letters_follow_the_layout_then_the_key_position() {
        assert!(is_letter(&ch("f"), Some(KeyCode::KeyF), 'f'));
        assert!(is_letter(&ch("F"), Some(KeyCode::KeyF), 'f'));
        // AZERTY: the key at Q's place gives "a".
        assert!(is_letter(&ch("a"), Some(KeyCode::KeyQ), 'a'));
        assert!(!is_letter(&ch("a"), Some(KeyCode::KeyQ), 'q'));
        // QWERTZ (Croatian): Z's place gives "y".
        assert!(is_letter(&ch("z"), Some(KeyCode::KeyY), 'z'));
        // Cyrillic: the key at F's place (giving "а") counts as F.
        assert!(is_letter(&ch("а"), Some(KeyCode::KeyF), 'f'));
        // Croatian "đ", "š" are not letters of a shortcut by themselves.
        assert!(!is_letter(&ch("š"), Some(KeyCode::BracketLeft), 'f'));
        assert!(!is_letter(&ch("["), None, 'f'));
        assert!(is_letter(&Key::Named(NamedKey::Enter), Some(KeyCode::KeyO), 'o'));
        assert!(!is_letter(&Key::Named(NamedKey::Enter), None, 'o'));
    }

    #[test]
    fn text_keys_belong_to_a_focused_field() {
        let none = Mods::default();
        let ctrl = Mods { ctrl: true, ..none };
        assert!(types_text(Some("a"), none));
        assert!(types_text(Some(" "), none));
        assert!(types_text(Some("č"), Mods { shift: true, ..none }));
        assert!(!types_text(Some("f"), ctrl), "Ctrl+F is a shortcut");
        assert!(!types_text(None, none), "F-keys, arrows");
        assert!(!types_text(Some(""), none));
        assert!(!types_text(Some("\u{8}"), none), "Backspace");
        assert!(!types_text(Some("\r"), none), "Enter");
        assert!(!types_text(Some("\u{1b}"), none), "Escape");
    }

    #[test]
    fn pinch_is_exponential() {
        assert_eq!(pinch_factor(0.0), 1.0);
        let (a, b) = (pinch_factor(0.3), pinch_factor(-0.3));
        assert!((a * b - 1.0).abs() < 1e-12, "in and out by the same amount cancel");
        assert!(a > 1.0 && b < 1.0 && b > 0.0);
        // A big step can never make the zoom zero or negative (1 + delta could).
        assert!(pinch_factor(-1.5) > 0.0);
        assert!(pinch_factor(-100.0) > 0.0 && pinch_factor(100.0).is_finite());
    }

    #[test]
    fn page_text_while_selecting_even_when_the_view_moves() {
        assert!(wants_page_text(false, 0.0, false));
        assert!(!wants_page_text(false, 500.0, false), "scrolling: wait");
        assert!(wants_page_text(false, 500.0, true), "drag-selection autoscroll");
        assert!(!wants_page_text(true, 0.0, true), "zooming");
    }

    #[test]
    fn middle_click_versus_drag() {
        let p = Point::new(100.0, 100.0);
        assert!(is_middle_click((1.0, p), (1.2, Point::new(102.0, 101.0)), 4.0));
        assert!(!is_middle_click((1.0, p), (1.2, Point::new(130.0, 100.0)), 4.0), "a drag pans");
        assert!(!is_middle_click((1.0, p), (2.0, p), 4.0), "held long");
        let mut v = Viewer::default();
        assert!(!v.pans());
        v.space_held = true;
        assert!(v.pans());
        v.space_held = false;
        v.hand = true;
        assert!(v.pans());
    }

    #[test]
    fn autoscroll_has_a_dead_zone_and_a_cap() {
        assert_eq!(autoscroll_speed(Vec2::new(5.0, -5.0), 10.0, 5000.0), Vec2::ZERO);
        let v = autoscroll_speed(Vec2::new(0.0, 60.0), 10.0, 5000.0);
        assert!(v.x == 0.0 && v.y > 0.0);
        let up = autoscroll_speed(Vec2::new(0.0, -60.0), 10.0, 5000.0);
        assert_eq!(up.y, -v.y);
        assert!(autoscroll_speed(Vec2::new(0.0, 100.0), 10.0, 5000.0).y > v.y, "farther is faster");
        assert_eq!(autoscroll_speed(Vec2::new(1e6, 0.0), 10.0, 5000.0).x, 5000.0);
    }

    #[test]
    fn horizontal_bar_geometry() {
        let area = [100.0, 50.0, 900.0, 650.0];
        assert!(HBar::new(area, 8.0, 0.0, (0.0, 0.0), 400.0).is_none(), "nothing to scroll");
        let b = HBar::new(area, 8.0, 0.0, (0.0, 400.0), 400.0).unwrap();
        // Half the width shows: the thumb is half the track, at the left.
        let tw = b.track[2] - b.track[0];
        assert!(((b.thumb[2] - b.thumb[0]) - tw * 0.5).abs() < 1e-9);
        assert_eq!(b.thumb[0], b.track[0]);
        assert!(b.track[3] <= area[3] && b.track[1] > area[1]);
        let end = HBar::new(area, 8.0, 400.0, (0.0, 400.0), 400.0).unwrap();
        assert!((end.thumb[2] - end.track[2]).abs() < 1e-9);
        // Dragging the thumb back to the start and to the end.
        assert_eq!(b.scroll_for(b.track[0] - 50.0, (0.0, 400.0)), 0.0);
        assert_eq!(b.scroll_for(b.track[2], (0.0, 400.0)), 400.0);
        let mid = b.track[0] + (tw - (b.thumb[2] - b.thumb[0])) * 0.5;
        assert!((b.scroll_for(mid, (0.0, 400.0)) - 200.0).abs() < 1e-9);
        assert!(b.contains(500.0, b.track[1] + 1.0, 4.0));
        assert!(!b.contains(500.0, area[1] + 10.0, 4.0));
    }
}
