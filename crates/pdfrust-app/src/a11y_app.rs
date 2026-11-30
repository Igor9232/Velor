//! The application's side of accessibility (`a11y.rs`, `a11y_doc.rs`): the
//! AccessKit adapter of the window, its requests, the document subtree
//! added to egui's tree, keyboard navigation between the regions of the
//! window and through the links of the pages, the High Contrast state and
//! the interface size.

// Without the `a11y` feature only the keyboard and High Contrast parts are used.
#![cfg_attr(not(feature = "a11y"), allow(dead_code, unused_imports))]

use std::collections::HashSet;
use std::sync::Arc;

use pdfrust_core::kurbo::Affine;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::keyboard::{Key, NamedKey};

use super::App;
use crate::l10n::Text;
use crate::a11y::{self, Region};
use crate::a11y_doc::{self as doc, DocA11y, PageView};
use crate::overlay::Quad;

#[cfg(feature = "a11y")]
use egui::accesskit::{NodeId, TreeUpdate};

/// Accessibility state of the window.
#[derive(Default)]
pub struct A11yState {
    /// An assistive technology asked for the tree (AccessKit is active).
    pub active: bool,
    /// A complete tree went out since it became active.
    full_sent: bool,
    /// The page models (made once active).
    doc: Option<DocA11y>,
    /// The pages in view as last sent (or to be sent with egui's tree).
    views: Vec<PageView>,
    /// The page area, points (the document node's bounds).
    viewport: Option<egui::Rect>,
    /// Pages whose item nodes went out since the last complete tree, and
    /// the document generation they belong to.
    sent_items: HashSet<usize>,
    sent_gen: u64,
    /// `DocA11y::change` when the views were last compared.
    seen_change: u64,
    /// The document has the keyboard (F6, Esc, a click on a page).
    pub doc_focus: bool,
    /// The focused link: page and index among its links (`Nav::links`).
    pub link_focus: Option<(usize, usize)>,
    /// The focus moved by keyboard: the focus ring shows.
    pub keyboard: bool,
    /// Alt went down and nothing else since: its release opens the menu.
    alt_alone: bool,
    /// The interface size applied to egui.
    zoom_applied: Option<f32>,
    /// The High Contrast colours (when on), and whether the offer for the
    /// pages is still to be answered.
    pub hc: Option<crate::theme::SysColors>,
    pub hc_offer: bool,
    /// Read aloud (`a11y_speech.rs`), started on first use.
    pub speech: crate::a11y_speech::Speech,
    /// The focus as last sent to AccessKit.
    #[cfg(feature = "a11y")]
    last_focus: Option<NodeId>,
}

impl App {
    /// Right after the window is made (hidden): its AccessKit adapter,
    /// which must exist before the window is first shown. It does nothing
    /// until an assistive technology asks.
    #[cfg(feature = "a11y")]
    pub(super) fn a11y_adapter(&self, event_loop: &winit::event_loop::ActiveEventLoop, window: &winit::window::Window) -> Option<egui_winit::accesskit_winit::Adapter> {
        Some(egui_winit::accesskit_winit::Adapter::with_event_loop_proxy(event_loop, window, self.proxy.clone()))
    }

    /// Once the window is up: the page models' thread waker, the High
    /// Contrast state, the interface size.
    pub(super) fn a11y_init(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.a11y.doc = Some(DocA11y::new(wake));
        self.a11y_check_high_contrast();
        self.a11y_apply_zoom();
    }

    /// An event of the AccessKit adapter.
    #[cfg(feature = "a11y")]
    pub(super) fn a11y_event(&mut self, ev: egui_winit::accesskit_winit::Event) {
        use egui_winit::accesskit_winit::WindowEvent as E;
        match ev.window_event {
            E::InitialTreeRequested => {
                log::info!("accessibility: an assistive technology is attached");
                self.egui_ctx.enable_accesskit();
                self.a11y.active = true;
                self.a11y.full_sent = false;
                self.a11y.sent_items.clear();
            }
            E::AccessibilityDeactivated => {
                log::info!("accessibility: the assistive technology is gone");
                self.egui_ctx.disable_accesskit();
                self.a11y.active = false;
                self.a11y.full_sent = false;
                self.a11y.sent_items.clear();
                if let Some(d) = &mut self.a11y.doc {
                    d.clear();
                }
            }
            E::ActionRequested(req) => {
                if !self.a11y_doc_action(&req) {
                    if let Some(g) = &mut self.gfx {
                        g.egui_state.on_accesskit_action_request(req);
                    }
                }
            }
        }
        self.ui_changed();
    }

    /// An action on a node of the document (or the scrollbar); returns
    /// whether it was one.
    #[cfg(feature = "a11y")]
    fn a11y_doc_action(&mut self, req: &egui::accesskit::ActionRequest) -> bool {
        use egui::accesskit::Action;
        let now = super::now_secs(self.epoch);
        if a11y::scrollbar_id(&self.egui_ctx).is_some_and(|id| id.accesskit_id() == req.target_node) {
            match req.action {
                Action::Increment | Action::ScrollDown => self.vp.page_down(now),
                Action::Decrement | Action::ScrollUp => self.vp.page_up(now),
                _ => return false,
            }
            return true;
        }
        let Some(d) = &self.a11y.doc else { return false };
        let Some(target) = doc::find(d.generation, req.target_node, &self.a11y.views, d) else { return false };
        match (target, req.action) {
            (doc::Target2::Document, Action::Focus) => self.a11y_focus_document(),
            (doc::Target2::Page(p), Action::ScrollIntoView) => self.vp.go_to_page(p),
            (doc::Target2::Item(p, i), action) => {
                let item = d.get(p).and_then(|m| m.items.get(i as usize)).cloned();
                let Some(item) = item else { return true };
                match (item.kind, action) {
                    (doc::Kind::Link(Some(li)), Action::Click) => {
                        let link = d.get(p).and_then(|m| m.links.get(li as usize)).cloned();
                        if let Some(l) = link {
                            self.a11y_follow(p, l);
                        }
                    }
                    (doc::Kind::Link(Some(li)), Action::Focus) => {
                        self.a11y.doc_focus = true;
                        self.a11y.link_focus = Some((p, li as usize));
                    }
                    (_, Action::ScrollIntoView | Action::Focus) => self.a11y_reveal(p, item.bounds),
                    _ => {}
                }
            }
            _ => {}
        }
        true
    }

    /// Show `bounds` of `page` (page space).
    fn a11y_reveal(&mut self, page: usize, bounds: Option<[f32; 4]>) {
        let Some(layout) = self.vp.layout().cloned() else { return };
        if page >= layout.page_count() {
            return;
        }
        match bounds {
            Some(b) => {
                let pr = layout.page_rect(page);
                let t = super::turned_rect(&b, pr, self.rotation);
                let r = pdfrust_core::kurbo::Rect::new(pr.x0 + t[0] as f64, pr.y0 + t[1] as f64, pr.x0 + t[2] as f64, pr.y0 + t[3] as f64);
                self.vp.reveal(r, super::now_secs(self.epoch));
            }
            None => self.vp.go_to_page(page),
        }
    }

    /// Follow a link of `page` (from the keyboard or a screen reader).
    fn a11y_follow(&mut self, page: usize, link: pdfrust_scene::Link) {
        self.extras.pressed_link = Some((page as u32, link.rect));
        if !self.extras_follow_link(&link.target) {
            match crate::nav::resolve(&link.target) {
                crate::nav::Go::Dest(d) => self.go_to_dest(d, true),
                crate::nav::Go::Prompt(p) => self.nav.prompt = Some(p),
            }
        }
        self.ui_changed();
    }

    /// The document takes the keyboard (egui's focus goes).
    pub(super) fn a11y_focus_document(&mut self) {
        self.egui_ctx.memory_mut(|m| {
            if let Some(f) = m.focused() {
                m.surrender_focus(f);
            }
        });
        self.a11y.doc_focus = true;
        self.ui_changed();
    }

    /// Every window event, before the application's own handling: who has
    /// the keyboard, keyboard versus pointer use, the High Contrast state.
    pub(super) fn a11y_window_event(&mut self, event: &WindowEvent) {
        match event {
            WindowEvent::MouseInput { state: ElementState::Pressed, .. } => {
                self.a11y.alt_alone = false;
                if self.a11y.keyboard {
                    self.a11y.keyboard = false;
                    self.ui_changed();
                }
                // A click on a page gives the document the keyboard.
                if self.cursor_in_viewport().is_some() {
                    self.a11y.doc_focus = true;
                    self.a11y.link_focus = None;
                } else {
                    self.a11y.doc_focus = false;
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let alt = matches!(event.logical_key, Key::Named(NamedKey::Alt));
                if event.state == ElementState::Pressed {
                    if !alt {
                        self.a11y.alt_alone = false;
                    } else if !event.repeat {
                        self.a11y.alt_alone = true;
                    }
                    if matches!(event.logical_key, Key::Named(NamedKey::Tab | NamedKey::F6 | NamedKey::ArrowDown | NamedKey::ArrowUp)) {
                        self.a11y.keyboard = true;
                    }
                }
            }
            WindowEvent::Focused(true) | WindowEvent::ThemeChanged(_) => self.a11y_check_high_contrast(),
            WindowEvent::Focused(false) => self.a11y.alt_alone = false,
            _ => {}
        }
    }

    /// The keys of this feature that come before every other: F6 /
    /// Shift+F6, F10 and Alt alone, Esc (back to the document; the key goes
    /// on to what else it closes). Returns whether the key was taken.
    pub(super) fn a11y_key(&mut self, ev: &KeyEvent) -> bool {
        let modal = self.modal_open();
        if ev.state == ElementState::Released {
            if matches!(ev.logical_key, Key::Named(NamedKey::Alt)) && std::mem::take(&mut self.a11y.alt_alone) && !modal && !self.modifiers.control_key() {
                self.a11y_open_menu();
                return true;
            }
            return false;
        }
        let shift = self.modifiers.shift_key();
        let (ctrl, alt) = (self.modifiers.control_key(), self.modifiers.alt_key());
        match &ev.logical_key {
            Key::Named(NamedKey::F6) if !ctrl && !alt => {
                self.a11y_cycle_region(shift);
                true
            }
            Key::Named(NamedKey::F10) if !ctrl && !alt && !shift && !ev.repeat && !modal => {
                self.a11y_open_menu();
                true
            }
            Key::Named(NamedKey::Escape) if !ev.repeat => {
                // Reading aloud: Esc stops it first.
                if self.a11y.speech.is_speaking() {
                    self.a11y.speech.stop();
                    return true;
                }
                // Esc in a field or on a button: the document has the
                // keyboard again (what Esc also closes is done after).
                if self.egui_ctx.memory(|m| m.focused()).is_some() && !modal {
                    self.a11y_focus_document();
                } else if self.a11y.link_focus.take().is_some() {
                    self.ui_changed();
                    return true;
                }
                false
            }
            // Ctrl+Shift+B reads aloud from the page in view, Ctrl+Shift+E stops.
            _ if super::input::Mods::from_state(self.modifiers).ctrl && shift && !ev.repeat && !modal => {
                let code = match ev.physical_key {
                    winit::keyboard::PhysicalKey::Code(c) => Some(c),
                    _ => None,
                };
                if super::input::is_letter(&ev.logical_key, code, crate::a11y_speech::KEY_READ) {
                    self.a11y_read_aloud(true);
                    return true;
                }
                if super::input::is_letter(&ev.logical_key, code, crate::a11y_speech::KEY_STOP) {
                    self.a11y_read_aloud(false);
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// Tab / Shift+Tab / Enter on the links of the pages in view while the
    /// document has the keyboard (after the form fields' own Tab). Returns
    /// whether the key was taken.
    pub(super) fn a11y_doc_key(&mut self, ev: &KeyEvent, egui_consumed: bool) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        let modal = self.modal_open();
        let shift = self.modifiers.shift_key();
        let (ctrl, alt) = (self.modifiers.control_key(), self.modifiers.alt_key());
        match &ev.logical_key {
            Key::Named(NamedKey::Tab) if !ctrl && !alt && !egui_consumed && self.a11y.doc_focus && !modal && self.has_doc() => {
                let has_egui_focus = self.egui_ctx.memory(|m| m.focused()).is_some();
                if has_egui_focus {
                    return false;
                }
                if self.a11y_next_link(shift) {
                    // egui must not move its own focus with this Tab.
                    if let Some(g) = &mut self.gfx {
                        g.egui_state.egui_input_mut().events.retain(|e| !matches!(e, egui::Event::Key { key: egui::Key::Tab, .. }));
                    }
                    self.ui_changed();
                    return true;
                }
                // Past the last link: the toolbar comes next (egui's Tab).
                self.a11y.doc_focus = false;
                self.a11y.link_focus = None;
                false
            }
            Key::Named(NamedKey::Enter) if self.a11y.doc_focus && !egui_consumed && !modal && !ctrl && !alt => {
                let Some((page, li)) = self.a11y.link_focus else { return false };
                let link = self.nav.links(page as u32).and_then(|l| l.get(li).cloned());
                match link {
                    Some(l) => {
                        self.a11y_follow(page, l);
                        true
                    }
                    None => false,
                }
            }
            _ => false,
        }
    }

    /// F10 / Alt: the main menu (showing the toolbar it hangs from).
    fn a11y_open_menu(&mut self) {
        if self.has_doc() && !self.ui.toolbar_visible() {
            self.ui.toggle_toolbar();
        }
        self.ui.open_menu = Some("main");
        self.a11y.keyboard = true;
        self.ui_changed();
    }

    /// F6 / Shift+F6.
    fn a11y_cycle_region(&mut self, back: bool) {
        let Some(out) = self.egui_frame.as_ref().map(|f| f.out) else { return };
        let toolbar = (self.ui.toolbar_visible() || !self.has_doc()).then_some(out.toolbar_bottom.max(crate::theme::TOOLBAR_H));
        let regions = a11y::region_widgets(&self.egui_ctx, out.viewport_rect, out.search_bar, toolbar);
        let present: Vec<Region> = regions.iter().map(|(r, _)| *r).collect();
        let egui_focus = self.egui_ctx.memory(|m| m.focused()).is_some();
        let current = if egui_focus { a11y::focused_region(&self.egui_ctx, &regions).or(Some(Region::Toolbar)) } else { Some(Region::Document) };
        let next = a11y::next_region(&present, current, back);
        self.a11y.keyboard = true;
        if next == Region::Document {
            self.a11y_focus_document();
        } else if let Some((_, ids)) = regions.iter().find(|(r, _)| *r == next) {
            let first = ids[0];
            self.egui_ctx.memory_mut(|m| m.request_focus(first));
            self.a11y.doc_focus = false;
            self.ui_changed();
        }
    }

    /// The links of the pages in view in reading order: (page, index into
    /// `Nav::links`), by position (top to bottom, then left to right).
    fn a11y_links_in_view(&mut self) -> Vec<(usize, usize, [f32; 4])> {
        let Some(layout) = self.vp.layout().cloned() else { return Vec::new() };
        let view = self.vp.view_state(self.viewport_origin, super::now_secs(self.epoch));
        let mut out = Vec::new();
        for p in super::visible_pages(&layout, &view) {
            if let Some(links) = self.nav.links(p as u32).cloned() {
                let mut mine: Vec<(usize, usize, [f32; 4])> = links.iter().enumerate().map(|(i, l)| (p, i, l.rect)).collect();
                mine.sort_by(|a, b| (a.2[1], a.2[0]).partial_cmp(&(b.2[1], b.2[0])).unwrap_or(std::cmp::Ordering::Equal));
                out.extend(mine);
            }
        }
        out
    }

    /// Read aloud from the page in view (`start`), or stop reading (the
    /// shortcuts and the View menu).
    pub(super) fn a11y_read_aloud(&mut self, start: bool) {
        if !start {
            self.a11y.speech.stop();
            return;
        }
        if let (Some(doc), true) = (self.edit.doc.clone(), self.has_doc()) {
            let from = self.vp.current_page().unwrap_or(0);
            log::info!("read aloud from page {}", from + 1);
            self.a11y.speech.read(doc, from, self.vp.page_count());
        }
    }

    /// The focused link is the first in view (Shift+Tab leaves the links).
    pub(super) fn a11y_link_is_first(&mut self) -> bool {
        let links = self.a11y_links_in_view();
        match (self.a11y.link_focus, links.first()) {
            (Some((p, i)), Some(&(lp, li, _))) => (p, i) == (lp, li),
            _ => false,
        }
    }

    /// Tab / Shift+Tab: the next link in view; returns whether there was one.
    pub(super) fn a11y_next_link(&mut self, back: bool) -> bool {
        let links = self.a11y_links_in_view();
        if links.is_empty() {
            return false;
        }
        let at = self.a11y.link_focus.and_then(|(p, i)| links.iter().position(|&(lp, li, _)| lp == p && li == i));
        let next = match (at, back) {
            (None, false) => Some(0),
            (None, true) => Some(links.len() - 1),
            (Some(i), false) => (i + 1 < links.len()).then_some(i + 1),
            (Some(i), true) => i.checked_sub(1),
        };
        match next {
            Some(n) => {
                let (p, i, r) = links[n];
                self.a11y.link_focus = Some((p, i));
                self.a11y.keyboard = true;
                self.a11y_reveal(p, Some(r));
                true
            }
            None => {
                self.a11y.link_focus = None;
                false
            }
        }
    }

    /// Per frame, after the page area is known: the interface size, the
    /// focus ring of a focused link, and (while a screen reader is
    /// attached) the page models and the page nodes' places.
    pub(super) fn a11y_frame(&mut self, view: &pdfrust_core::ViewState, quads: &mut Vec<Quad>) {
        self.a11y_apply_zoom();
        let layout = self.vp.layout().cloned();
        // The focused link's ring.
        if let (Some((p, i)), Some(layout)) = (self.a11y.link_focus.filter(|_| self.a11y.doc_focus), &layout) {
            let rect = self.nav.links(p as u32).and_then(|l| l.get(i)).map(|l| l.rect);
            if let Some(r) = rect.filter(|_| p < layout.page_count()) {
                let pr = layout.page_rect(p);
                let t = super::turned_rect(&r, pr, self.rotation);
                let c = crate::overlay::color(crate::theme::ACCENT.get());
                let w = 2.0f32 * self.egui_ctx.pixels_per_point() / 1.5;
                if let Some(q) = super::page_quad(&t, pr, view, c, 0.0) {
                    let [x0, y0, x1, y1] = q.rect;
                    for rect in [[x0 - w, y0 - w, x1 + w, y0], [x0 - w, y1, x1 + w, y1 + w], [x0 - w, y0, x0, y1], [x1, y0, x1 + w, y1]] {
                        quads.push(Quad { rect, color: c, radius: 0.0 });
                    }
                }
            }
        }
        if !self.a11y.active {
            return;
        }
        let Some(layout) = layout else {
            self.a11y.views.clear();
            return;
        };
        let doc_now = self.edit.doc.clone();
        let Some(d) = &mut self.a11y.doc else { return };
        d.set_document(doc_now);
        let arrived = d.poll();
        if d.generation != self.a11y.sent_gen {
            // Another document: other node ids.
            self.a11y.sent_gen = d.generation;
            self.a11y.sent_items.clear();
        }
        let pages: Vec<usize> = super::visible_pages(&layout, view).take(8).collect();
        if super::input::wants_page_text(view.zooming, view.velocity.hypot(), false) {
            d.want(pages.iter().copied());
        }
        let ppp = self.egui_ctx.pixels_per_point() as f64;
        let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
        let (z, s) = (view.zoom, view.scroll);
        let views: Vec<PageView> = pages
            .iter()
            .map(|&p| {
                let pr = layout.page_rect(p);
                let inner = self.rotation.inner_size(pr.size());
                let a = Affine::scale(1.0 / ppp)
                    * Affine::translate((ox, oy))
                    * Affine::scale(z)
                    * Affine::translate((pr.x0 - s.x, pr.y0 - s.y))
                    * self.rotation.transform(inner);
                PageView { page: p, transform: a.as_coeffs(), size: (inner.width, inner.height), name: crate::l10n::common::T::RecentPage.fill(&[&self.extras.page_label(p)]) }
            })
            .collect();
        let viewport = self.egui_frame.as_ref().map(|f| f.out.viewport_rect);
        let changed = arrived || views != self.a11y.views || viewport != self.a11y.viewport || d.change != self.a11y.seen_change;
        self.a11y.seen_change = d.change;
        if !changed {
            return;
        }
        let old_pages: Vec<usize> = self.a11y.views.iter().map(|v| v.page).collect();
        self.a11y.views = views;
        self.a11y.viewport = viewport;
        self.a11y.sent_items.retain(|p| pages.contains(p));
        #[cfg(feature = "a11y")]
        {
            // Between egui runs: only what changed (the page nodes, the
            // items of pages new in view or just read).
            if !self.a11y.full_sent {
                return;
            }
            let mut nodes = Vec::new();
            // The document node goes with every update. It names the page
            // nodes as its children, and AccessKit aborts the program on a
            // node that is neither in its tree nor a child of a node in the
            // same update: page ids change when the shown document does
            // (a reading-mode or layer change, an edit), with the very same
            // pages in view, so "the set of pages changed" is not the test.
            let _ = &old_pages;
            self.a11y_nodes(&mut nodes, true, false);
            if nodes.is_empty() {
                return;
            }
            // Safety net for the same rule: an update with a node that is in
            // nobody's children is never sent (the panic it would cause
            // crosses a window procedure and ends the program, unsaved work
            // included). It is dropped, and the next egui run sends the whole
            // tree again.
            if !update_is_closed(&nodes, doc::document_id()) {
                log::warn!("accessibility: dropped an inconsistent tree update");
                self.a11y.full_sent = false;
                self.egui_ctx.request_repaint();
                return;
            }
            let focus = self.a11y.last_focus.unwrap_or_else(|| egui::accesskit_root_id().accesskit_id());
            if let Some(adapter) = self.gfx.as_mut().and_then(|g| g.egui_state.accesskit.as_mut()) {
                adapter.update_if_active(|| TreeUpdate { nodes, tree: None, tree_id: egui::accesskit::TreeId::ROOT, focus });
            }
        }
        #[cfg(not(feature = "a11y"))]
        let _ = old_pages;
    }

    /// The document's nodes: the document node (with `with_document`),
    /// the page nodes, and the item nodes of pages not sent yet (all of
    /// them with `all`).
    #[cfg(feature = "a11y")]
    fn a11y_nodes(&mut self, out: &mut Vec<(NodeId, egui::accesskit::Node)>, with_document: bool, all: bool) {
        use egui::accesskit::{Node, Role};
        let Some(d) = &self.a11y.doc else { return };
        let g = d.generation;
        if all {
            self.a11y.sent_items.clear();
        }
        if with_document || all {
            let mut n = Node::new(Role::Document);
            let name = self.doc.as_ref().map(|i| super::file_name(&i.path));
            n.set_label(name.map_or_else(|| a11y::T::Document.get().to_owned(), |f| a11y::T::DocumentNamed.fill(&[&f])));
            if let Some(r) = self.a11y.viewport {
                n.set_bounds(egui::accesskit::Rect { x0: r.min.x as f64, y0: r.min.y as f64, x1: r.max.x as f64, y1: r.max.y as f64 });
            }
            if let Some(l) = &d.lang {
                n.set_language(l.clone());
            }
            n.add_action(egui::accesskit::Action::Focus);
            n.set_children(self.a11y.views.iter().map(|v| doc::page_id(g, v.page)).collect::<Vec<_>>());
            out.push((doc::document_id(), n));
        }
        let loading = a11y::T::Loading.get();
        let views = self.a11y.views.clone();
        for v in &views {
            // The form fields of the page (sent with the page: their values change).
            let fields = self.a11y_field_nodes(g, v.page);
            let ids: Vec<NodeId> = fields.iter().map(|(id, _)| *id).collect();
            let Some(d) = &self.a11y.doc else { return };
            let model = d.get(v.page).cloned();
            out.push((doc::page_id(g, v.page), doc::page_node(g, v, model.as_deref(), &ids, loading)));
            out.extend(fields);
            if let Some(m) = model {
                if self.a11y.sent_items.insert(v.page) {
                    doc::item_nodes(g, v.page, &m, out);
                }
            }
        }
    }

    /// The form fields on `page`: name (its tooltip, else its name), value,
    /// state, bounds in page space. Only for documents with a form.
    #[cfg(feature = "a11y")]
    fn a11y_field_nodes(&mut self, generation: u64, page: usize) -> Vec<(NodeId, egui::accesskit::Node)> {
        use egui::accesskit::{Node, Role, Toggled};
        use pdfrust_annot::FieldKind;
        const MAX_FIELDS: usize = 300;
        let mut out = Vec::new();
        if !self.edit.check_form() {
            return out;
        }
        let Some(s) = self.edit.session() else { return out };
        let widgets: Vec<(usize, usize)> = s.forms().by_page.get(page).cloned().unwrap_or_default();
        for (f, w) in widgets.into_iter().take(MAX_FIELDS) {
            let Some(field) = s.forms().fields.get(f).cloned() else { continue };
            if field.widgets.get(w).is_none_or(|wd| wd.hidden) {
                continue;
            }
            let rect = s.widget_rect(f, w).map(|(_, r)| r);
            let (role, value, toggled) = match field.kind {
                FieldKind::Text => (if field.multiline() { Role::MultilineTextInput } else if field.password() { Role::PasswordInput } else { Role::TextInput }, (!field.password()).then(|| field.value.clone()), None),
                FieldKind::CheckBox => (Role::CheckBox, None, Some(field.is_on(w))),
                FieldKind::Radio => (Role::RadioButton, None, Some(field.is_on(w))),
                FieldKind::PushButton => (Role::Button, None, None),
                FieldKind::Combo => (Role::ComboBox, Some(field.display_of(&field.value)), None),
                FieldKind::List => (Role::ListBox, Some(field.values.iter().map(|v| field.display_of(v)).collect::<Vec<_>>().join(", ")), None),
                FieldKind::Signature => (Role::Button, None, None),
            };
            let mut n = Node::new(role);
            let name = field.tooltip.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| field.name.clone());
            n.set_label(name);
            if let Some(v) = value.filter(|v| !v.is_empty()) {
                n.set_value(v);
            }
            if let Some(t) = toggled {
                n.set_toggled(if t { Toggled::True } else { Toggled::False });
            }
            if field.read_only() {
                n.set_read_only();
            }
            if field.flags & pdfrust_annot::field_flags::REQUIRED != 0 {
                n.set_required();
            }
            if let Some(r) = rect {
                n.set_bounds(egui::accesskit::Rect { x0: r.x0, y0: r.y0, x1: r.x1, y1: r.y1 });
            }
            out.push((egui::Id::unique(("pdfrust-a11y-field", generation, f, w)).accesskit_id(), n));
        }
        out
    }

    /// egui ran with AccessKit on: its tree gets the document's nodes and
    /// the document's focus.
    #[cfg(feature = "a11y")]
    pub(super) fn a11y_augment(&mut self, update: &mut TreeUpdate) {
        let root = egui::accesskit_root_id().accesskit_id();
        a11y::fill_missing_names(update);
        let all = !self.a11y.full_sent;
        let mut nodes = Vec::new();
        if self.a11y.doc.is_some() && self.has_doc() {
            self.a11y_nodes(&mut nodes, true, all);
            if let Some((_, r)) = update.nodes.iter_mut().find(|(id, _)| *id == root) {
                r.push_child(doc::document_id());
            }
        }
        update.nodes.extend(nodes);
        if update.focus == root && self.a11y.doc_focus && self.has_doc() {
            update.focus = self.a11y_focus_node().unwrap_or(doc::document_id());
        }
        self.a11y.full_sent = true;
        self.a11y.last_focus = Some(update.focus);
    }

    /// The node of the focused link, if its page model is at hand.
    #[cfg(feature = "a11y")]
    fn a11y_focus_node(&self) -> Option<NodeId> {
        let (p, li) = self.a11y.link_focus?;
        let d = self.a11y.doc.as_ref()?;
        let m = d.get(p)?;
        let i = m.items.iter().position(|it| it.kind == doc::Kind::Link(Some(li as u32)))?;
        Some(doc::item_id(d.generation, p, i as u32))
    }

    /// Windows' High Contrast on or off: the chrome's palette follows.
    pub(super) fn a11y_check_high_contrast(&mut self) {
        let sys = crate::theme::system_high_contrast();
        if sys == self.a11y.hc {
            return;
        }
        log::info!("high contrast {}", if sys.is_some() { "on" } else { "off" });
        let was_on = self.a11y.hc.is_some();
        self.a11y.hc = sys;
        crate::theme::set_high_contrast(sys.as_ref());
        self.a11y.hc_offer = sys.is_some() && !was_on && a11y::prefs().offer_hc_pages && crate::settings::get().reading.paper == crate::readmode::Paper::Day;
        self.apply_theme();
    }

    /// The interface size of the settings as egui's zoom factor.
    fn a11y_apply_zoom(&mut self) {
        let z = a11y::ui_zoom();
        if self.a11y.zoom_applied != Some(z) {
            self.a11y.zoom_applied = Some(z);
            self.egui_ctx.set_zoom_factor(z);
            self.ui_changed();
        }
    }
}

/// Whether every node of a partial update, other than `top` (which is
/// already in the tree), is a child of another node in the same update.
/// AccessKit panics on an update that is not closed in this way.
#[cfg(feature = "a11y")]
fn update_is_closed(nodes: &[(NodeId, egui::accesskit::Node)], top: NodeId) -> bool {
    let kids: HashSet<NodeId> = nodes.iter().flat_map(|(_, n)| n.children().iter().copied()).collect();
    nodes.iter().all(|(id, _)| *id == top || kids.contains(id))
}

#[cfg(all(test, feature = "a11y"))]
mod closed_update_tests {
    use super::*;
    use egui::accesskit::{Node, Role};

    fn id(n: u64) -> NodeId {
        NodeId(n)
    }

    fn node(children: &[u64]) -> Node {
        let mut n = Node::new(Role::Region);
        n.set_children(children.iter().map(|&c| id(c)).collect::<Vec<_>>());
        n
    }

    /// The update that crashed the program: page nodes with new ids (the
    /// shown document changed, the pages in view did not) sent without the
    /// document node that names them.
    #[test]
    fn page_nodes_without_their_parent_are_not_a_closed_update() {
        let pages_only = vec![(id(10), node(&[])), (id(11), node(&[]))];
        assert!(!update_is_closed(&pages_only, id(1)));
    }

    #[test]
    fn the_document_node_with_its_pages_and_their_items_is_closed() {
        let update = vec![(id(1), node(&[10, 11])), (id(10), node(&[100])), (id(100), node(&[])), (id(11), node(&[]))];
        assert!(update_is_closed(&update, id(1)));
        // An item nobody names is caught as well.
        let stray = vec![(id(1), node(&[10])), (id(10), node(&[])), (id(100), node(&[]))];
        assert!(!update_is_closed(&stray, id(1)));
    }
}
