//! The "Layers" tab of the side panel (only for a document with optional
//! content): the layer tree of the document's default configuration
//! (`/Order`, labels and nesting; the plain list of layers when it has
//! none), a check box per layer (a radio button for layers of a radio
//! group), locked layers greyed out, and Show all / Hide all / Reset.
//!
//! The panel only shows and asks: a change goes out as [`Action`] and the
//! application makes a new view of the document with it
//! (`Document::with_layers`, `app/views.rs`). What it shows is built once
//! per change ([`Panel::build`]), not on every egui run.

use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Color32, CornerRadius, FontId, Id, Popup, Rect, Sense, Stroke, StrokeKind, Vec2};
use pdfrust_scene::{Document, LayerId, LayerNode, Layers};

use crate::icons::{self, Icon};
use crate::l10n::{texts, Text};
use crate::theme::{ACCENT, FIELD_EDGE, HOVER, ON_ACCENT, RADIUS, TEXT, TEXT_DIM, TEXT_DISABLED};

texts! { pub enum T {
    Tab = "Layers", "Slojevi";
    TabTip = "Layers of the document (optional content)", "Slojevi dokumenta (neobavezni sadržaj)";
    ShowAll = "Show all layers", "Prikaži sve slojeve";
    HideAll = "Hide all layers", "Sakrij sve slojeve";
    Reset = "Reset to the document's default", "Vrati zadano stanje dokumenta";
    Options = "Layer options", "Mogućnosti slojeva";
    Locked = "Locked by the document: cannot be shown or hidden", "Dokument je zaključao ovaj sloj: ne može se prikazati ni sakriti";
    Ignored = "Always shown (meant for another kind of use)", "Uvijek prikazan (namijenjen drugoj vrsti upotrebe)";
    Radio = "Only one layer of this group can be shown at a time", "Iz ove skupine istodobno se može prikazati samo jedan sloj";
    Unnamed = "Unnamed layer", "Neimenovani sloj";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

/// Height of a row, points.
const ROW_H: f32 = 24.0;
/// Deepest indentation shown.
const MAX_INDENT: u16 = 12;
/// Rows shown at most (a malformed tree may be huge).
const MAX_ROWS: usize = 20_000;

/// What the panel asks for (through `UiAction::Layers`).
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Show (`true`) or hide a layer.
    Set(LayerId, bool),
    ShowAll,
    HideAll,
    /// Back to the document's own visibility.
    Reset,
    /// Collapse (`true`) or expand the row with this key.
    Collapse(u64, bool),
}

/// What a row shows.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Layer {
        id: LayerId,
        name: String,
        /// Shown in the current view.
        on: bool,
        locked: bool,
        /// Has no effect (always shown).
        ignored: bool,
        /// In a radio group.
        radio: bool,
    },
    /// A heading of the tree.
    Label(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// Stable per tree position (for collapsing).
    pub key: u64,
    pub depth: u16,
    pub has_children: bool,
    pub open: bool,
    pub kind: Kind,
}

/// What the tab shows, made by [`Panel::build`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Panel {
    pub rows: Vec<Row>,
    /// The user changed some layer (Reset does something).
    pub changed: bool,
    /// The configuration's name, if it has one.
    pub title: Option<String>,
}

fn key_of(path: &[usize]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut h);
    h.finish()
}

impl Panel {
    /// The rows of `layers` as `visible` says they are shown, without the
    /// children of `collapsed` rows.
    pub fn build(layers: &Layers, visible: impl Fn(LayerId) -> Option<bool>, collapsed: &HashSet<u64>, changed: bool) -> Self {
        let mut rows = Vec::new();
        let layer_kind = |id: LayerId| -> Option<Kind> {
            let l = layers.get(id)?;
            Some(Kind::Layer {
                id,
                name: if l.name.trim().is_empty() { T::Unnamed.get().to_owned() } else { l.name.clone() },
                on: visible(id).unwrap_or(l.visible) || l.ignored,
                locked: l.locked,
                ignored: l.ignored,
                radio: !l.radio_groups.is_empty(),
            })
        };
        if layers.order.is_empty() {
            for (i, l) in layers.layers.iter().enumerate().take(MAX_ROWS) {
                if let Some(kind) = layer_kind(l.id) {
                    rows.push(Row { key: key_of(&[i]), depth: 0, has_children: false, open: false, kind });
                }
            }
        } else {
            let mut path = Vec::new();
            walk(&layers.order, 0, &mut path, &mut rows, collapsed, &layer_kind);
        }
        let title = layers.name.clone().filter(|n| !n.trim().is_empty());
        Panel { rows, changed, title }
    }
}

fn walk(
    nodes: &[LayerNode],
    depth: u16,
    path: &mut Vec<usize>,
    rows: &mut Vec<Row>,
    collapsed: &HashSet<u64>,
    layer_kind: &dyn Fn(LayerId) -> Option<Kind>,
) {
    for (i, node) in nodes.iter().enumerate() {
        if rows.len() >= MAX_ROWS {
            return;
        }
        path.push(i);
        let key = key_of(path);
        let (kind, children) = match node {
            LayerNode::Layer { id, children } => (layer_kind(*id), children),
            LayerNode::Label { label, children } => (Some(Kind::Label(label.clone())), children),
        };
        let open = !collapsed.contains(&key);
        if let Some(kind) = kind {
            rows.push(Row { key, depth, has_children: !children.is_empty(), open, kind });
        }
        if open && !children.is_empty() {
            walk(children, depth.saturating_add(1), path, rows, collapsed, layer_kind);
        }
        path.pop();
    }
}

/// The changes Show all (`on`) / Hide all make: every layer that may be
/// changed.
pub fn all_changes(layers: &Layers, on: bool) -> Vec<(LayerId, bool)> {
    layers.layers.iter().filter(|l| !l.locked && !l.ignored).map(|l| (l.id, on)).collect()
}

/// The changes that bring `doc`'s view back to the document's own
/// visibility (`Layer::visible`).
pub fn reset_changes(doc: &Document) -> Vec<(LayerId, bool)> {
    let layers = doc.layers();
    // Those to hide first, so that showing a radio button's default does
    // not hide another default.
    let mut out: Vec<(LayerId, bool)> = layers
        .layers
        .iter()
        .filter(|l| !l.locked && doc.layer_visible(l.id).is_some_and(|v| v != l.visible))
        .map(|l| (l.id, l.visible))
        .collect();
    out.sort_by_key(|&(_, on)| on);
    out
}

/// The tab's content.
pub fn show(ui: &mut egui::Ui, panel: &Panel, actions: &mut Vec<Action>) {
    // Header: the configuration's name and the options.
    let full = ui.available_rect_before_wrap();
    let bar = Rect::from_min_size(full.min, Vec2::new(full.width(), 28.0));
    ui.allocate_rect(bar, Sense::hover());
    if let Some(t) = &panel.title {
        let r = Rect::from_min_max(egui::pos2(bar.left() + 12.0, bar.top()), egui::pos2(bar.right() - 36.0, bar.bottom()));
        if label_text(ui, r, t, FontId::proportional(crate::theme::CAPTION), *TEXT_DIM) {
            ui.interact(r, Id::unique("layers-title"), Sense::hover()).on_hover_text(t.as_str());
        }
    }
    let more = Rect::from_center_size(egui::pos2(bar.right() - 20.0, bar.center().y), Vec2::splat(24.0));
    let resp = ui.interact(more, Id::unique("layers-options"), Sense::click()).on_hover_text(T::Options.get());
    crate::a11y::label(&resp, egui::accesskit::Role::Button, T::Options.get());
    if resp.hovered() {
        ui.painter().rect_filled(more, CornerRadius::same(RADIUS), *HOVER);
    }
    icons::paint(ui.painter(), more.shrink(5.0), Icon::More, *TEXT_DIM);
    Popup::menu(&resp).align(egui::RectAlign::BOTTOM_END).show(|ui| {
        ui.set_min_width(220.0);
        if crate::ui::menu_item(ui, T::ShowAll.get(), "", false) {
            actions.push(Action::ShowAll);
        }
        if crate::ui::menu_item(ui, T::HideAll.get(), "", false) {
            actions.push(Action::HideAll);
        }
        ui.separator();
        ui.add_enabled_ui(panel.changed, |ui| {
            if crate::ui::menu_item(ui, T::Reset.get(), "", false) {
                actions.push(Action::Reset);
            }
        });
    });

    ui.spacing_mut().item_spacing.y = 0.0;
    ui.spacing_mut().scroll.fade.strength = 0.0;
    egui::ScrollArea::vertical().id_salt("layers-list").auto_shrink(false).show_rows(ui, ROW_H, panel.rows.len(), |ui, range| {
        for row in &panel.rows[range] {
            let (cell, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::click());
            // A check box per layer (shown or hidden), a tree item per label (`a11y.rs`).
            match &row.kind {
                Kind::Layer { name, on, .. } => crate::a11y::check_row(&resp, name, *on),
                Kind::Label(label) => crate::a11y::tree_item(&resp, label, row.depth as usize + 1, row.has_children.then_some(row.open), false),
            }
            if !ui.is_rect_visible(cell) {
                continue;
            }
            row_ui(ui, row, cell, resp, actions);
        }
    });
}

fn row_ui(ui: &mut egui::Ui, row: &Row, cell: Rect, resp: egui::Response, actions: &mut Vec<Action>) {
    // 8 pt of inset each side, like the other side-panel tabs.
    let indent = 10.0 + row.depth.min(MAX_INDENT) as f32 * 14.0;
    let arrow = Rect::from_min_size(egui::pos2(cell.left() + indent, cell.top()), Vec2::new(16.0, ROW_H));
    let p = ui.painter();
    let bg = Rect::from_min_max(egui::pos2(cell.left() + 8.0, cell.top() + 1.0), egui::pos2(cell.right() - 8.0, cell.bottom() - 1.0));
    let fixed = matches!(row.kind, Kind::Layer { locked: true, .. } | Kind::Layer { ignored: true, .. });
    if resp.hovered() && !fixed {
        p.rect_filled(bg, CornerRadius::same(RADIUS), *HOVER);
    }
    if row.has_children {
        paint_chevron(p, arrow.center(), row.open, if resp.hovered() { *TEXT } else { *TEXT_DIM });
    }
    let pointer = resp.interact_pointer_pos();
    let on_arrow = |q: Option<egui::Pos2>| q.is_some_and(|q| q.x < arrow.right() + 2.0);
    match &row.kind {
        Kind::Label(label) => {
            let text = Rect::from_min_max(egui::pos2(arrow.right() + 2.0, cell.top()), egui::pos2(cell.right() - 12.0, cell.bottom()));
            let resp = if label_text(ui, text, label, FontId::proportional(crate::theme::CAPTION), *TEXT_DIM) { resp.on_hover_text(label.as_str()) } else { resp };
            if resp.clicked() && row.has_children {
                actions.push(Action::Collapse(row.key, row.open));
            }
        }
        Kind::Layer { id, name, on, locked, ignored, radio } => {
            let mark = Rect::from_center_size(egui::pos2(arrow.right() + 9.0, cell.center().y), Vec2::splat(13.0));
            let enabled = !locked && !ignored;
            paint_mark(ui, mark, *on, *radio, enabled);
            let right = if *locked { cell.right() - 30.0 } else { cell.right() - 12.0 };
            let text = Rect::from_min_max(egui::pos2(mark.right() + 7.0, cell.top()), egui::pos2(right, cell.bottom()));
            let color = if enabled { *TEXT } else { *TEXT_DISABLED };
            let truncated = label_text(ui, text, name, FontId::proportional(crate::theme::LABEL), color);
            if *locked {
                let lock = Rect::from_center_size(egui::pos2(cell.right() - 20.0, cell.center().y), Vec2::splat(14.0));
                icons::paint(ui.painter(), lock, Icon::Lock, *TEXT_DISABLED);
            }
            let tip = if *locked {
                Some(T::Locked.get())
            } else if *ignored {
                Some(T::Ignored.get())
            } else if *radio {
                Some(T::Radio.get())
            } else {
                None
            };
            let resp = match (tip, truncated) {
                (Some(t), true) => resp.on_hover_text(format!("{name}\n{t}")),
                (Some(t), false) => resp.on_hover_text(t),
                (None, true) => resp.on_hover_text(name.as_str()),
                (None, false) => resp,
            };
            if resp.clicked() {
                if row.has_children && on_arrow(pointer) {
                    actions.push(Action::Collapse(row.key, row.open));
                } else if enabled {
                    actions.push(Action::Set(*id, !on));
                }
            }
        }
    }
}

/// `text` left-aligned on one line in `r`, cut short with an ellipsis when
/// it does not fit; returns whether it was cut (the caller then shows the
/// whole text as a tooltip).
fn label_text(ui: &egui::Ui, r: Rect, text: &str, font: FontId, color: Color32) -> bool {
    let mut job = LayoutJob::single_section(text.to_owned(), TextFormat::simple(font, color));
    job.wrap = TextWrapping::truncate_at_width(r.width().max(1.0));
    let galley = ui.painter().layout_job(job);
    let truncated = galley.elided;
    ui.painter().with_clip_rect(r.intersect(ui.clip_rect())).galley(egui::pos2(r.left(), r.center().y - galley.size().y * 0.5), galley, color);
    truncated
}

/// A disclosure chevron centred on `c` in the stroke of the toolbar icons:
/// pointing right (›) when shut, down (⌄) when open.
fn paint_chevron(p: &egui::Painter, c: egui::Pos2, open: bool, color: Color32) {
    let pts = if open {
        vec![c + Vec2::new(-3.5, -1.75), c + Vec2::new(0.0, 1.75), c + Vec2::new(3.5, -1.75)]
    } else {
        vec![c + Vec2::new(-1.75, -3.5), c + Vec2::new(1.75, 0.0), c + Vec2::new(-1.75, 3.5)]
    };
    p.line(pts, Stroke::new(1.45, color));
}

/// A check box (or radio button) in the interface's accent colour.
fn paint_mark(ui: &egui::Ui, r: Rect, on: bool, radio: bool, enabled: bool) {
    let p = ui.painter();
    let fill = if !on {
        Color32::TRANSPARENT
    } else if enabled {
        *ACCENT
    } else {
        *TEXT_DISABLED
    };
    let edge = if on { fill } else if enabled { *FIELD_EDGE } else { *TEXT_DISABLED };
    if radio {
        let c = r.center();
        p.circle(c, r.width() * 0.5, Color32::TRANSPARENT, Stroke::new(1.2, if on { fill } else { edge }));
        if on {
            p.circle_filled(c, r.width() * 0.25, fill);
        }
        return;
    }
    p.rect(r, CornerRadius::same(3), fill, Stroke::new(1.2, edge), StrokeKind::Inside);
    if on {
        let s = r.width() / 13.0;
        let at = |x: f32, y: f32| egui::pos2(r.left() + x * s, r.top() + y * s);
        p.line(vec![at(3.2, 6.8), at(5.6, 9.2), at(10.0, 4.2)], Stroke::new(1.6 * s, *ON_ACCENT));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// A one-page PDF with `catalog` in its catalog and `extra` objects.
    fn pdf(catalog: &str, extra: &[(u32, String)]) -> Vec<u8> {
        let mut objs: Vec<(u32, String)> = vec![
            (1, format!("<< /Type /Catalog /Pages 2 0 R {catalog} >>")),
            (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
            (3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".into()),
            (4, "<< /Length 0 >>\nstream\n\nendstream".into()),
        ];
        objs.extend(extra.iter().cloned());
        objs.sort_by_key(|o| o.0);
        let size = objs.last().map_or(1, |o| o.0 + 1);
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = vec![None; size as usize];
        for (id, o) in &objs {
            offs[*id as usize] = Some(out.len());
            out.extend_from_slice(format!("{id} 0 obj\n{o}\nendobj\n").as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {size}\n").as_bytes());
        for (i, o) in offs.iter().enumerate() {
            match o {
                Some(o) => out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes()),
                None if i == 0 => out.extend_from_slice(b"0000000000 65535 f \n"),
                None => out.extend_from_slice(b"0000000000 00000 f \n"),
            }
        }
        out.extend_from_slice(format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
        out
    }

    fn id(n: u32) -> LayerId {
        LayerId { object: n, generation: 0 }
    }

    fn layered(order: &str) -> Arc<Document> {
        let ocg = |name: &str| format!("<< /Type /OCG /Name ({name}) >>");
        let bytes = pdf(
            &format!(
                "/OCProperties << /OCGs [100 0 R 101 0 R 102 0 R 103 0 R] /D << /Name (Print view) /OFF [101 0 R 103 0 R] \
                 /Locked [102 0 R] /RBGroups [[100 0 R 103 0 R]] {order} >> >>"
            ),
            &[(100, ocg("Alpha")), (101, ocg("Beta")), (102, ocg("Gamma")), (103, ocg(""))],
        );
        Document::from_bytes(Arc::new(bytes)).expect("parse")
    }

    fn names(p: &Panel) -> Vec<(u16, String, Option<bool>)> {
        p.rows
            .iter()
            .map(|r| match &r.kind {
                Kind::Layer { name, on, .. } => (r.depth, name.clone(), Some(*on)),
                Kind::Label(l) => (r.depth, l.clone(), None),
            })
            .collect()
    }

    #[test]
    fn the_tree_shows_labels_nesting_and_states() {
        check_texts();
        let d = layered("/Order [100 0 R [101 0 R] (Loose) [(Group) 102 0 R 103 0 R]]");
        let l = d.layers();
        let p = Panel::build(&l, |i| d.layer_visible(i), &HashSet::new(), false);
        assert_eq!(p.title.as_deref(), Some("Print view"));
        assert_eq!(
            names(&p),
            [
                (0, "Alpha".to_string(), Some(true)),
                (1, "Beta".to_string(), Some(false)),
                (0, "Group".to_string(), None),
                (1, "Gamma".to_string(), Some(true)),
                (1, T::Unnamed.get().to_string(), Some(false)),
            ]
        );
        assert!(p.rows[0].has_children && !p.rows[1].has_children);
        assert!(matches!(p.rows[3].kind, Kind::Layer { locked: true, .. }));
        assert!(matches!(p.rows[0].kind, Kind::Layer { radio: true, .. }));
        // Collapsing Alpha hides Beta; the key stays the same.
        let collapsed: HashSet<u64> = [p.rows[0].key].into_iter().collect();
        let c = Panel::build(&l, |i| d.layer_visible(i), &collapsed, false);
        assert_eq!(c.rows.len(), 4);
        assert_eq!(c.rows[0].key, p.rows[0].key);
        assert!(!c.rows[0].open);
    }

    #[test]
    fn without_an_order_the_layers_are_listed_and_the_actions_follow_the_rules() {
        let d = layered("");
        let l = d.layers();
        let p = Panel::build(&l, |i| d.layer_visible(i), &HashSet::new(), false);
        assert_eq!(p.rows.len(), 4);
        assert!(p.rows.iter().all(|r| r.depth == 0 && !r.has_children));
        // Show all leaves the locked layer alone.
        assert_eq!(all_changes(&l, true), [(id(100), true), (id(101), true), (id(103), true)]);
        // A view with changes, and the way back.
        let v = d.with_layers(&[(id(101), true), (id(103), true)]).unwrap();
        assert_eq!((v.layer_visible(id(100)), v.layer_visible(id(103))), (Some(false), Some(true)), "radio group");
        let back = v.with_layers(&reset_changes(&v)).unwrap();
        for layer in &l.layers {
            assert_eq!(back.layer_visible(layer.id), d.layer_visible(layer.id), "{}", layer.name);
        }
        assert!(reset_changes(&back).is_empty());
    }
}
