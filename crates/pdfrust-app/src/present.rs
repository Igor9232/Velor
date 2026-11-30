//! Full screen and presentation mode (the decisions; the app side is in
//! `app/workflow.rs`).
//!
//! * F11: full screen with the interface hidden; Esc (or F11) leaves.
//! * Ctrl+L: presentation: full screen, one page fitted to the screen on
//!   black, page by page; the pointer hides after a moment without
//!   movement. Right, Down, Space, Page Down, Enter, N or a click: next;
//!   Left, Up, Page Up, Backspace, P or a right click: previous; Home / End;
//!   digits then Enter: that page; B or `.`: black screen; links stay
//!   clickable; Esc leaves and puts the view back as it was. No transitions.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::l10n::texts;

texts! { pub enum T {
    MenuPresent = "Presentation", "Prezentacija";
    MenuMarquee = "Marquee zoom", "Zumiranje okvirom";
    MenuLoupe = "Loupe", "Povećalo";
    MenuSnapshot = "Snapshot…", "Snimka područja…";
    MenuNewWindow = "Move tab to new window", "Premjesti karticu u novi prozor";
    LeaveHint = "Press Esc to leave full screen", "Pritisnite Esc za izlaz iz cijelog zaslona";
    PresentHint = "Esc leaves · B black screen · number + Enter goes to a page", "Esc za izlaz · B crni zaslon · broj + Enter za stranicu";
    GoTo = "Go to page {0}", "Idi na stranicu {0}";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

pub const SHORTCUT_PRESENT: &str = "Ctrl+L";
pub const SHORTCUT_MARQUEE: &str = "Z";
pub const SHORTCUT_LOUPE: &str = "M";
pub const SHORTCUT_SNAPSHOT: &str = "S";

/// Seconds without pointer movement before the pointer hides.
pub const HIDE_POINTER_AFTER: f64 = 2.0;

/// The interface is hidden (full screen or presentation); read by `ui.rs`.
static CHROME_HIDDEN: AtomicBool = AtomicBool::new(false);

pub fn chrome_hidden() -> bool {
    CHROME_HIDDEN.load(Ordering::Relaxed)
}

pub fn set_chrome_hidden(on: bool) -> bool {
    CHROME_HIDDEN.swap(on, Ordering::Relaxed) != on
}

/// What a key does in presentation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Next,
    Prev,
    First,
    Last,
    /// A digit typed (the page number being entered).
    Digit(u8),
    /// Enter with a number typed: go to it; without: next.
    Enter,
    /// Backspace: a typed digit goes; without one, previous.
    Back,
    Black,
    Leave,
}

/// The key `named` (winit's named key, by name) or `ch` (the character
/// typed), in presentation mode.
pub fn key_step(named: Option<&str>, ch: &str) -> Option<Step> {
    if let Some(n) = named {
        return Some(match n {
            "ArrowRight" | "ArrowDown" | "PageDown" | "Space" => Step::Next,
            "ArrowLeft" | "ArrowUp" | "PageUp" => Step::Prev,
            "Home" => Step::First,
            "End" => Step::Last,
            "Enter" => Step::Enter,
            "Backspace" => Step::Back,
            "Escape" | "F11" => Step::Leave,
            _ => return None,
        });
    }
    let c = ch.chars().next()?;
    if ch.chars().count() != 1 {
        return None;
    }
    Some(match c {
        '0'..='9' => Step::Digit(c as u8 - b'0'),
        'b' | 'B' | '.' => Step::Black,
        'n' | 'N' | ' ' => Step::Next,
        'p' | 'P' => Step::Prev,
        _ => return None,
    })
}

/// The page number being typed and the page it leads to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Typed(String);

impl Typed {
    pub fn push(&mut self, d: u8) {
        if self.0.len() < 6 {
            self.0.push((b'0' + d) as char);
        }
    }

    pub fn pop(&mut self) -> bool {
        self.0.pop().is_some()
    }

    pub fn text(&self) -> &str {
        &self.0
    }

    /// The 0-based page of the typed number for `count` pages (clamped).
    pub fn take(&mut self, count: usize) -> Option<usize> {
        let n: usize = std::mem::take(&mut self.0).parse().ok()?;
        (count > 0 && n >= 1).then(|| n.min(count) - 1)
    }
}

/// Whether the pointer is hidden now.
pub fn pointer_hidden(last_move: f64, now: f64) -> bool {
    now - last_move >= HIDE_POINTER_AFTER
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_step_through_the_pages() {
        assert_eq!(key_step(Some("ArrowRight"), ""), Some(Step::Next));
        assert_eq!(key_step(Some("PageUp"), ""), Some(Step::Prev));
        assert_eq!(key_step(Some("Space"), ""), Some(Step::Next));
        assert_eq!(key_step(Some("Escape"), ""), Some(Step::Leave));
        assert_eq!(key_step(Some("F5"), ""), None);
        assert_eq!(key_step(None, "7"), Some(Step::Digit(7)));
        assert_eq!(key_step(None, "B"), Some(Step::Black));
        assert_eq!(key_step(None, "."), Some(Step::Black));
        assert_eq!(key_step(None, "x"), None);
        assert_eq!(key_step(None, "12"), None);
        assert_eq!(key_step(None, ""), None);
    }

    #[test]
    fn typed_numbers_go_to_their_page() {
        let mut t = Typed::default();
        assert_eq!(t.take(10), None);
        t.push(1);
        t.push(2);
        assert_eq!(t.text(), "12");
        assert!(t.pop());
        t.push(3);
        assert_eq!(t.take(20), Some(12));
        assert_eq!(t.text(), "", "taken");
        t.push(9);
        t.push(9);
        assert_eq!(t.take(5), Some(4), "past the end: the last page");
        t.push(0);
        assert_eq!(t.take(5), None, "page 0 does not exist");
        assert!(!t.pop());
        assert!(!pointer_hidden(1.0, 2.5) && pointer_hidden(1.0, 3.0));
        assert!(set_chrome_hidden(true) && chrome_hidden() && !set_chrome_hidden(true));
        assert!(set_chrome_hidden(false) && !chrome_hidden());
    }
}
