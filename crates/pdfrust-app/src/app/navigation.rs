//! The application side of links, the outline, the back/forward history
//! and the password dialog (see `crate::nav` and `crate::password`): how
//! they hook into input, frames and document loading.

use pdfrust_core::kurbo::{Point, Vec2};
use pdfrust_scene::{Dest, Target};
use winit::event::{ElementState, MouseButton};
use winit::keyboard::{Key, NamedKey};

use super::{file_name, now_secs, App};
use crate::nav::{self, Go, Hover, NavAction, Place, Prompt};
use crate::password::{PasswordPrompt, Secret};
use crate::ui::DocStatus;

/// State of this feature that is not part of `Nav`.
#[derive(Default)]
pub struct NavExtra {
    pub password: PasswordPrompt,
    /// The password to open the next document with (taken by `open_path`).
    pub pending_password: Option<Secret>,
    /// Pressing on behalf of a link that turned into a drag: not a link press.
    pub replaying: bool,
    /// `--pointer X,Y` (and `--click`): put the pointer there once the
    /// first document is shown (offscreen checks).
    pub scripted: Option<(Point, bool)>,
}

impl App {
    /// A dialog of this feature is open (it takes the keyboard).
    pub(super) fn nav_modal_open(&self) -> bool {
        self.nav.modal_open() || self.nav_extra.password.is_open() || self.extras.modal_open()
    }

    /// The top left of the view, as a place (page and point of its own space).
    fn here(&self) -> Option<Place> {
        let layout = self.vp.layout()?;
        let (page, p) = layout.doc_to_page(self.vp.screen_to_doc(Point::ZERO))?;
        let inner = self.rotation.inner_size(layout.page_rect(page).size());
        Some(Place { page, at: self.rotation.unmap_point(inner, p) })
    }

    /// Show `dest`: its page, and its position (in the page's own space) at
    /// the top left of the view. With `remember`, the place left is kept for
    /// "back".
    pub(super) fn go_to_dest(&mut self, dest: Dest, remember: bool) {
        if !self.has_doc() || self.pending_view.is_some() {
            return;
        }
        let Some(layout) = self.vp.layout().cloned() else { return };
        if dest.page >= layout.page_count() {
            return;
        }
        if remember {
            if let Some(h) = self.here() {
                self.nav.history.push(h);
            }
        }
        let now = now_secs(self.epoch);
        self.vp.go_to_page(dest.page);
        if let Some(at) = dest.at {
            let page = layout.page_rect(dest.page);
            let inner = self.rotation.inner_size(page.size());
            let p = page.origin() + (self.rotation.transform(inner) * at).to_vec2();
            self.vp.set_scroll_y(p.y, now);
            // In a turned view the page's "top" runs sideways.
            if (dest.has_x || self.rotation.swaps()) && self.vp.can_scroll_x() {
                let dx = (p.x - self.vp.scroll().x) * self.vp.zoom();
                self.vp.scroll_immediate(Vec2::new(dx, 0.0), now);
            }
        }
        self.nav.hover = None;
        self.ui_changed();
    }

    /// Follow a link or outline item.
    fn follow(&mut self, target: Target) {
        match nav::resolve(&target) {
            Go::Dest(d) => self.go_to_dest(d, true),
            Go::Prompt(p) => {
                self.nav.prompt = Some(p);
                self.nav.hover = None;
                self.ui_changed();
            }
        }
    }

    /// Alt+Left / Alt+Right. Returns whether the key was taken.
    pub(super) fn history_key(&mut self, key: &Key) -> bool {
        if !self.modifiers.alt_key() || self.modifiers.control_key() || self.modifiers.shift_key() {
            return false;
        }
        match key {
            Key::Named(NamedKey::ArrowLeft) => self.history_step(true),
            Key::Named(NamedKey::ArrowRight) => self.history_step(false),
            _ => return false,
        };
        true
    }

    /// The mouse's back / forward buttons. Returns whether it was one.
    pub(super) fn history_button(&mut self, button: MouseButton, state: ElementState) -> bool {
        let back = match button {
            MouseButton::Back => true,
            MouseButton::Forward => false,
            _ => return false,
        };
        if state == ElementState::Pressed && self.has_doc() && !self.nav_modal_open() {
            self.history_step(back);
        }
        true
    }

    pub(super) fn history_step(&mut self, back: bool) -> bool {
        let Some(here) = self.here() else { return false };
        let to = if back { self.nav.history.back(here) } else { self.nav.history.forward(here) };
        let Some(to) = to else { return false };
        self.go_to_dest(Dest { page: to.page, at: Some(to.at), has_x: true }, false);
        true
    }

    /// The link under the pointer (hand cursor, and the tooltip of an
    /// address). Asks for the links of the page under the pointer the first
    /// time it is there.
    pub(super) fn update_link_hover(&mut self) {
        let dragging = self.textsel.as_ref().is_some_and(|t| t.is_dragging());
        let over = match self.cursor {
            Some(c)
                if self.has_doc()
                    && self.pending_view.is_none()
                    && self.pan.is_none()
                    && !dragging
                    && !self.nav_modal_open()
                    && !self.ui.dialog_open()
                    && self.point_in_viewport(c) =>
            {
                self.page_point(c).and_then(|(page, p)| self.nav.link_at(page, p).map(|l| (page, l, c)))
            }
            _ => None,
        };
        let changed = match (&self.nav.hover, &over) {
            (None, None) => false,
            (Some(h), Some((page, l, _))) => h.page != *page || h.link != *l,
            _ => true,
        };
        if changed {
            let ppp = self.egui_ctx.pixels_per_point() as f64;
            self.nav.hover = over.map(|(page, link, c)| Hover { page, link, at: egui::pos2((c.x / ppp) as f32, (c.y / ppp) as f32) });
            self.ui_changed();
        }
    }

    /// A left press. On a link it is held: released in place, the link is
    /// followed. Returns whether it was on a link.
    pub(super) fn link_press(&mut self) -> bool {
        self.nav.press = None;
        if self.nav_extra.replaying
            || self.modifiers.shift_key()
            || self.pan.is_some()
            || !self.has_doc()
            || self.egui_ctx.egui_is_using_pointer()
            || self.nav_modal_open()
            || self.ui.dialog_open()
        {
            return false;
        }
        let Some(c) = self.cursor.filter(|&c| self.point_in_viewport(c)) else { return false };
        let Some((page, p)) = self.page_point(c) else { return false };
        let Some(link) = self.nav.link_at(page, p) else { return false };
        // Its typed actions are looked up by page and rectangle (`app/extras.rs`).
        self.extras.pressed_link = Some((page, link.rect));
        self.nav.press = Some((c, link.target));
        true
    }

    /// The left button went up: follows a held link. Returns whether one was held.
    pub(super) fn link_release(&mut self) -> bool {
        let Some((_, target)) = self.nav.press.take() else { return false };
        if !self.extras_follow_link(&target) {
            self.follow(target);
        }
        true
    }

    /// The pointer moved to `p` while a link is held: a few pixels away,
    /// the press becomes what it would have been without the link (a text
    /// selection or a pan), from where it began.
    pub(super) fn link_drag(&mut self, p: Point) {
        let Some((start, _)) = &self.nav.press else { return };
        let start = *start;
        if (p - start).hypot() <= self.vp.logical(nav::CLICK_SLOP) {
            return;
        }
        self.nav.press = None;
        self.nav.hover = None;
        self.cursor = Some(start);
        self.nav_extra.replaying = true;
        self.on_mouse_button(MouseButton::Left, ElementState::Pressed);
        self.nav_extra.replaying = false;
        self.cursor = Some(p);
        self.ui_changed();
    }

    /// Per frame: what the navigation thread produced, and the scripted
    /// pointer of `--pointer` / `--click`.
    pub(super) fn poll_nav(&mut self, now: f64) {
        let before = self.nav.change();
        if self.nav.poll() {
            self.update_link_hover();
        }
        if self.nav.change() != before {
            self.ui_changed();
        }
        // The page moves under a still pointer: the hover is stale.
        if self.nav.hover.is_some() && self.vp.is_animating(now) {
            self.nav.hover = None;
            self.ui_changed();
        }
        if let Some((at, click)) = self.nav_extra.scripted {
            if !self.has_doc() || self.pending_view.is_some() || !self.cli_view_applied {
                return;
            }
            self.cursor = Some(at);
            self.update_link_hover();
            let page = self.page_point(at).map(|(page, _)| page);
            if page.is_some_and(|p| self.nav.is_pending(p)) {
                return; // its links are being read
            }
            self.nav_extra.scripted = None;
            if click && self.link_press() {
                log::info!("--click: on a link");
                self.link_release();
            }
        }
    }

    /// `--pointer` / `--click` still to be done (a screenshot waits for it).
    pub(super) fn nav_busy(&self) -> bool {
        self.nav_extra.scripted.is_some()
    }

    /// A document did not open because it wants a password (none was
    /// given, or a wrong one).
    pub(super) fn on_locked(&mut self, path: &std::path::Path, wrong: bool) {
        let name = file_name(path);
        log::info!("{name} is protected by a password{}", if wrong { "; the password given is wrong" } else { "" });
        self.status = DocStatus::Error { name: name.clone(), message: crate::l10n::t(crate::password::T::Locked).to_owned() };
        self.nav_extra.password.ask(path.to_path_buf(), name, wrong);
        self.ui_changed();
    }

    pub(super) fn nav_action(&mut self, a: NavAction) {
        match a {
            NavAction::LoadOutline => self.nav.load_outline(),
            NavAction::Toggle(i) => self.nav.toggle(i),
            NavAction::Activate(i) => {
                // Its typed actions (`app/extras.rs`), else its target.
                if !self.extras_follow_outline(i) {
                    if let Some(t) = self.nav.row_target(i) {
                        self.follow(t);
                    }
                }
            }
            NavAction::OpenUri => {
                if let Some(Prompt::Confirm(uri)) = self.nav.prompt.take() {
                    if let Err(e) = nav::open_external(&uri) {
                        log::warn!("could not open a link: {e}");
                        self.nav.prompt = Some(Prompt::Failed(e));
                    }
                }
            }
            NavAction::DismissPrompt => self.nav.prompt = None,
            NavAction::PasswordSubmit => {
                if let Some((path, secret)) = self.nav_extra.password.take() {
                    self.nav_extra.pending_password = Some(secret);
                    self.open_path(path);
                }
            }
            NavAction::PasswordCancel => self.nav_extra.password.cancel(),
        }
        self.ui_changed();
    }
}
