//! The Tags tab of the side panel (shown for tagged documents only): the
//! structure tree, read in the background when the tab is first shown,
//! expanded on demand. Each element shows its kind (heading level), its
//! title or alternate text and its page; a click goes to the page.

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Color32, CornerRadius, FontId, Rect, RichText, Sense, Stroke, Vec2};
use pdfrust_scene::{StructKid, StructTree};

use crate::docextras::{Action, DocExtras, Lazy, T};
use crate::l10n::Text;
use crate::theme::{ACCENT, ACCENT_SOFT, HOVER, RADIUS, TEXT, TEXT_DIM};

const ROW_H: f32 = 22.0;
/// Rows shown at most (a huge tree is expanded in parts).
const MAX_ROWS: usize = 50_000;
/// Elements looked through to find a page.
const PAGE_SEARCH: usize = 64;
/// Deepest nesting shown.
const MAX_DEPTH: usize = 128;

/// The elements below `e` that are elements.
fn children(tree: &StructTree, e: usize) -> impl Iterator<Item = usize> + '_ {
    tree.elements[e].kids.iter().filter_map(|k| match k {
        StructKid::Element(c) if *c < tree.elements.len() => Some(*c),
        _ => None,
    })
}

/// The rows shown with the expanded elements `open`: (element, depth).
pub fn visible(tree: &StructTree, open: &std::collections::HashSet<usize>) -> Vec<(usize, u16)> {
    let mut out = Vec::new();
    let mut stack: Vec<(usize, u16)> = tree.roots.iter().rev().filter(|&&r| r < tree.elements.len()).map(|&r| (r, 0)).collect();
    while let Some((e, d)) = stack.pop() {
        if out.len() >= MAX_ROWS {
            break;
        }
        out.push((e, d));
        if open.contains(&e) && (d as usize) < MAX_DEPTH {
            let kids: Vec<usize> = children(tree, e).collect();
            for &c in kids.iter().rev() {
                stack.push((c, d + 1));
            }
        }
    }
    out
}

/// The page an element is on: its own `/Pg`, else its first content's,
/// else its first child's (looking a little way down).
pub fn element_page(tree: &StructTree, e: usize) -> Option<usize> {
    let mut todo = vec![e];
    let mut looked = 0;
    while let Some(e) = todo.pop() {
        looked += 1;
        if looked > PAGE_SEARCH {
            break;
        }
        let el = &tree.elements[e];
        if let Some(p) = el.page {
            return Some(p);
        }
        for k in &el.kids {
            match k {
                StructKid::Content { page: Some(p), .. } | StructKid::Object { page: Some(p), .. } => return Some(*p),
                _ => {}
            }
        }
        let kids: Vec<usize> = children(tree, e).collect();
        todo.extend(kids.into_iter().rev());
    }
    None
}

/// What a row says: the kind ("H2", "Figure"), then the title, alternate
/// or actual text.
pub fn row_text(tree: &StructTree, e: usize) -> (String, Option<String>) {
    let el = &tree.elements[e];
    let kind = if el.raw_type != el.kind() { format!("{} ({})", el.kind(), el.raw_type) } else { el.kind().to_owned() };
    let detail = el
        .alt
        .as_ref()
        .map(|a| T::TagAlt.fill(&[a]))
        .or_else(|| el.title.clone())
        .or_else(|| el.actual_text.clone())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "));
    (kind, detail)
}

/// The Tags tab.
pub fn panel(ui: &mut egui::Ui, x: &DocExtras, current: Option<usize>, label: &dyn Fn(usize) -> String, actions: &mut Vec<Action>) {
    let tree = match &x.tree {
        Lazy::Ready(Some(t)) => t.clone(),
        Lazy::Ready(None) | Lazy::Failed => return message(ui, T::TagsNone.get()),
        state => {
            if state.not_asked() {
                x.want_tree();
                ui.ctx().request_repaint();
            }
            return message(ui, T::Reading.get());
        }
    };
    if tree.roots.is_empty() {
        return message(ui, T::TagsNone.get());
    }
    if tree.truncated {
        // The same 8 pt inset as the rows below.
        egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(T::TagsTruncated.get()).size(crate::theme::CAPTION).color(TEXT_DIM)).wrap());
        });
    }
    let rows = visible(&tree, &x.tag_open);
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.spacing_mut().scroll.fade.strength = 0.0;
    egui::ScrollArea::vertical().id_salt("tags-tree").auto_shrink(false).show_rows(ui, ROW_H, rows.len(), |ui, range| {
        for &(e, depth) in &rows[range] {
            let (cell, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::click());
            let (kind, detail) = row_text(&tree, e);
            let page = element_page(&tree, e);
            let spoken = match (&detail, page) {
                (Some(d), Some(p)) => format!("{kind}: {d}, {}", T::SourcePage.fill(&[&label(p)])),
                (Some(d), None) => format!("{kind}: {d}"),
                (None, Some(p)) => format!("{kind}, {}", T::SourcePage.fill(&[&label(p)])),
                (None, None) => kind.clone(),
            };
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &spoken));
            if !ui.is_rect_visible(cell) {
                continue;
            }
            let has_kids = children(&tree, e).next().is_some();
            let open = x.tag_open.contains(&e);
            // 8 pt of inset each side, like the other side-panel tabs.
            let indent = 10.0 + depth.min(14) as f32 * 10.0;
            let arrow = Rect::from_min_size(egui::pos2(cell.left() + indent, cell.top()), Vec2::new(14.0, ROW_H));
            let p = ui.painter();
            let bg = cell.shrink2(Vec2::new(8.0, 1.0));
            let on_page = page.is_some() && page == current;
            if resp.hovered() {
                p.rect_filled(bg, CornerRadius::same(RADIUS), *HOVER);
            } else if on_page {
                p.rect_filled(bg, CornerRadius::same(RADIUS), ACCENT_SOFT.get().gamma_multiply(0.5));
            }
            if has_kids {
                paint_chevron(p, arrow.center(), open, if resp.hovered() { *TEXT } else { *TEXT_DIM });
            }
            let heading = tree.elements[e].heading_level().is_some();
            let kind_color: Color32 = if heading { *ACCENT } else { *TEXT };
            let x0 = arrow.right() + 2.0;
            let page_text = page.map(|p| label(p)).unwrap_or_default();
            let pg = p.layout_no_wrap(page_text, FontId::proportional(crate::theme::CAPTION), *TEXT_DIM);
            let pw = pg.size().x;
            p.galley(egui::pos2(cell.right() - 12.0 - pw, cell.center().y - pg.size().y * 0.5), pg, *TEXT_DIM);
            // The kind and the detail on one line, cut short with an
            // ellipsis before the page number.
            let room = (cell.right() - 18.0 - pw - x0).max(1.0);
            let mut job = LayoutJob::default();
            job.append(&kind, 0.0, TextFormat::simple(FontId::proportional(crate::theme::LABEL), kind_color));
            if let Some(d) = &detail {
                job.append(d, 6.0, TextFormat::simple(FontId::proportional(crate::theme::CAPTION), *TEXT_DIM));
            }
            job.wrap = TextWrapping::truncate_at_width(room);
            let galley = p.layout_job(job);
            let cut = galley.elided;
            p.with_clip_rect(cell.intersect(ui.clip_rect())).galley(egui::pos2(x0, cell.center().y - galley.size().y * 0.5), galley, kind_color);
            let pointer = resp.interact_pointer_pos();
            let resp = if detail.is_some() || cut { resp.on_hover_text(spoken.as_str()) } else { resp };
            if resp.clicked() {
                let on_arrow = pointer.is_some_and(|q| q.x < arrow.right() + 2.0);
                if has_kids && (on_arrow || page.is_none()) {
                    actions.push(Action::ToggleTag(e));
                } else if let Some(p) = page {
                    actions.push(Action::GoToPage(p));
                }
            }
            if resp.double_clicked() && has_kids {
                actions.push(Action::ToggleTag(e));
            }
        }
    });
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

fn message(ui: &mut egui::Ui, text: &str) {
    ui.add_space(18.0);
    ui.vertical_centered(|ui| {
        ui.add(egui::Label::new(RichText::new(text).color(TEXT_DIM)).wrap());
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_scene::StructElement;

    fn tree() -> StructTree {
        let el = |t: &str, parent: Option<usize>, kids: Vec<StructKid>, page: Option<usize>| StructElement {
            raw_type: t.into(),
            standard_type: Some(t.into()),
            parent,
            page,
            kids,
            ..Default::default()
        };
        let mut t = StructTree::default();
        t.elements = vec![
            el("Document", None, vec![StructKid::Element(1), StructKid::Element(2)], None),
            el("H1", Some(0), vec![StructKid::Content { page: Some(3), mcid: 0, in_xobject: false }], None),
            el("Figure", Some(0), vec![], Some(5)),
        ];
        t.roots = vec![0];
        t
    }

    #[test]
    fn the_tree_expands_on_demand_and_knows_its_pages() {
        let t = tree();
        let mut open = std::collections::HashSet::new();
        assert_eq!(visible(&t, &open), vec![(0, 0)]);
        open.insert(0);
        assert_eq!(visible(&t, &open), vec![(0, 0), (1, 1), (2, 1)]);
        assert_eq!(element_page(&t, 1), Some(3));
        assert_eq!(element_page(&t, 0), Some(3), "from its first child");
        assert_eq!(element_page(&t, 2), Some(5));
        let mut fig = t.clone();
        fig.elements[2].alt = Some("A  chart\nof sales".into());
        assert_eq!(row_text(&fig, 2), ("Figure".to_owned(), Some("Alt: A chart of sales".to_owned())));
        assert_eq!(fig.elements[1].heading_level(), Some(1));
    }
}
