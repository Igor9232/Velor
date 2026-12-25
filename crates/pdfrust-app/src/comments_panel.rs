//! The Comments tab of the side panel: every comment of the document
//! (`EditSession::all_comments`), grouped by page, with type, author,
//! date, text, review state and the thread of replies; a click jumps to
//! the annotation and selects it; reply, set a state, edit the text,
//! delete; filter by author, type, state and text, and sort. The panel's
//! own state (filters, the reply being written) lives in egui's memory.

use std::sync::Arc;

use egui::{Button, CornerRadius, Id, RichText, Sense, Stroke, StrokeKind, TextEdit, Vec2};
use pdfrust_annot::{filter_comments, sort_comments, Comment, CommentFilter, CommentSort, Subtype};

use crate::annot_text::T;
use crate::context_menu::{state_label, REVIEW_STATES};
use crate::edit::{EditAction, Tool};
use crate::l10n::Text;
use crate::theme::{ACCENT, ACCENT_SOFT, CARD_BG, CARD_EDGE, DANGER, GOOD, HOVER_EDGE, POPUP_EDGE, TEXT, TEXT_DIM, TEXT_DISABLED};

/// What the panel shows, made by the editor when the tab is open.
#[derive(Debug, Clone, Default)]
pub struct CommentsData {
    pub list: Vec<Comment>,
    pub authors: Vec<String>,
    /// The selected annotations.
    pub selected: Vec<pdfrust_annot::Id>,
    /// Comments may be added and changed.
    pub can_edit: bool,
    /// Open the reply box of this one (from the page's menu).
    pub reply_to: Option<pdfrust_annot::Id>,
    /// The document can be edited at all (a session exists).
    pub available: bool,
}

/// A command of the panel.
#[derive(Debug, Clone, PartialEq)]
pub enum CommentCmd {
    Jump { page: usize, id: pdfrust_annot::Id },
    Reply { page: usize, id: pdfrust_annot::Id, text: String },
    State { page: usize, id: pdfrust_annot::Id, state: &'static str },
    /// `reply`: the text of a reply (a note in reply), not a markup's comment.
    SetText { page: usize, id: pdfrust_annot::Id, text: String, reply: bool },
    Delete { page: usize, id: pdfrust_annot::Id },
    /// The reply box asked for from the page's menu was opened.
    ReplyShown,
}

/// Kinds of comments for the filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    All,
    Notes,
    TextMarkup,
    Drawings,
    Text,
    Stamps,
}

impl Kind {
    const ALL: [Kind; 6] = [Kind::All, Kind::Notes, Kind::TextMarkup, Kind::Drawings, Kind::Text, Kind::Stamps];

    fn label(self) -> &'static str {
        match self {
            Kind::All => T::FilterAllTypes.get(),
            Kind::Notes => T::KindNotes.get(),
            Kind::TextMarkup => T::KindTextMarkup.get(),
            Kind::Drawings => T::KindDrawings.get(),
            Kind::Text => T::KindText.get(),
            Kind::Stamps => T::KindStamps.get(),
        }
    }

    pub fn subtypes(self) -> Vec<Subtype> {
        match self {
            Kind::All => Vec::new(),
            Kind::Notes => vec![Subtype::Text],
            Kind::TextMarkup => vec![Subtype::Highlight, Subtype::Underline, Subtype::StrikeOut, Subtype::Squiggly, Subtype::Caret],
            Kind::Drawings => vec![Subtype::Ink, Subtype::Line, Subtype::Square, Subtype::Circle, Subtype::Polygon, Subtype::PolyLine],
            Kind::Text => vec![Subtype::FreeText],
            Kind::Stamps => vec![Subtype::Stamp],
        }
    }
}

/// The panel's state in egui's memory.
#[derive(Debug, Clone, Default)]
struct State {
    text: String,
    author: Option<String>,
    kind: Kind,
    /// Review state filter (`None`: all).
    state: Option<&'static str>,
    sort: CommentSort,
    reply_to: Option<pdfrust_annot::Id>,
    reply: String,
    editing: Option<pdfrust_annot::Id>,
    edit: String,
    focus: u8,
}

/// The filter the panel's choices make.
pub fn filter_of(text: &str, author: Option<&str>, kind: Kind, state: Option<&str>) -> CommentFilter {
    CommentFilter {
        authors: author.map(|a| vec![a.to_owned()]).unwrap_or_default(),
        types: kind.subtypes(),
        states: state.map(|s| vec![s.to_owned()]).unwrap_or_default(),
        text: text.to_owned(),
    }
}

/// The comments to show, in order, with a page heading before each new
/// page when they are in page order.
pub fn rows(list: &[Comment], f: &CommentFilter, sort: CommentSort) -> Vec<(Option<usize>, Comment)> {
    let mut v = filter_comments(list, f);
    sort_comments(&mut v, sort);
    let mut out = Vec::with_capacity(v.len());
    let mut last = None;
    for c in v {
        let head = (sort == CommentSort::Position && last != Some(c.page)).then_some(c.page);
        last = Some(c.page);
        out.push((head, c));
    }
    out
}

/// "21.11.2026. 14:05" / "2026-11-21 14:05" of a comment's date, local time.
pub fn date_text(unix: Option<i64>) -> String {
    let Some(u) = unix else { return String::new() };
    let (y, mo, d, h, mi, _) = pdfrust_sign::time::to_civil(u + pdfrust_sign::time::local_offset(u));
    format!("{} {h:02}:{mi:02}", crate::l10n::date_in(crate::l10n::lang(), y as i32, mo, d))
}

/// The tool whose icon stands for a comment.
pub fn tool_icon(c: &Comment) -> Tool {
    match c.subtype {
        Subtype::Text => Tool::Note,
        Subtype::Highlight => Tool::Highlight,
        Subtype::Underline => Tool::Underline,
        Subtype::StrikeOut => Tool::StrikeOut,
        Subtype::Squiggly => Tool::Squiggly,
        Subtype::Caret if c.intent.as_deref() == Some("Replace") => Tool::Replace,
        Subtype::Caret => Tool::Caret,
        Subtype::Line if c.intent.as_deref().is_some_and(|i| i.ends_with("Dimension")) => Tool::Distance,
        Subtype::Line => Tool::Line,
        Subtype::Square => Tool::Rect,
        Subtype::Circle => Tool::Ellipse,
        Subtype::Polygon if c.intent.as_deref().is_some_and(|i| i.ends_with("Dimension")) => Tool::Area,
        Subtype::Polygon => Tool::Polygon,
        Subtype::PolyLine => Tool::Polyline,
        Subtype::FreeText if c.intent.as_deref() == Some("FreeTextTypeWriter") => Tool::Typewriter,
        Subtype::FreeText if c.intent.as_deref() == Some("FreeTextCallout") => Tool::Callout,
        Subtype::FreeText => Tool::TextBox,
        Subtype::Stamp => Tool::Stamp,
        Subtype::Ink => Tool::Ink,
        Subtype::Redact => Tool::Redact,
        _ => Tool::Note,
    }
}

/// The name of a comment's type ("Highlight", "Rectangle" ...).
pub fn type_name(c: &Comment) -> &'static str {
    crate::annot_text::tool_name(tool_icon(c))
}

fn combo<V: PartialEq + Clone>(ui: &mut egui::Ui, salt: &str, width: f32, value: &mut V, options: &[(V, String)]) {
    let shown = options.iter().find(|(v, _)| v == value).map_or(String::new(), |(_, l)| l.clone());
    egui::ComboBox::from_id_salt(salt).width(width).selected_text(shown).show_ui(ui, |ui| {
        for (v, l) in options {
            ui.selectable_value(value, v.clone(), l.as_str());
        }
    });
}

/// The tab's contents, pages by their numbers.
#[allow(dead_code)]
pub fn show(ui: &mut egui::Ui, data: Option<&Arc<CommentsData>>, actions: &mut Vec<crate::ui::UiAction>) {
    let number = |p: usize| (p + 1).to_string();
    show_with(ui, data, &number, &|p| T::PageHeading.fill(&[&(p + 1)]), actions);
}

/// The tab's contents, pages named as the document names them: `label`
/// gives a page's label ("iv", "3"), `heading` the heading of its group
/// (`docextras_ui::page_name`).
pub fn show_with(
    ui: &mut egui::Ui,
    data: Option<&Arc<CommentsData>>,
    label: &dyn Fn(usize) -> String,
    heading: &dyn Fn(usize) -> String,
    actions: &mut Vec<crate::ui::UiAction>,
) {
    let mut act = |c: CommentCmd| actions.push(crate::ui::UiAction::Edit(EditAction::Comment(c)));
    let Some(data) = data else {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| ui.label(RichText::new(T::CommentsLoading.get()).color(*TEXT_DIM)));
        return;
    };
    let sid = Id::unique("pdfrust-comments-panel");
    let mut st: State = ui.data_mut(|d| d.get_temp(sid)).unwrap_or_default();
    if let Some(id) = data.reply_to {
        if st.reply_to != Some(id) {
            st.reply_to = Some(id);
            st.reply.clear();
            st.focus = 4;
        }
        act(CommentCmd::ReplyShown);
    }
    ui.add_space(4.0);
    // Filters.
    egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 2)).show(ui, |ui| {
        ui.add(TextEdit::singleline(&mut st.text).margin(egui::Margin::symmetric(8, 5)).hint_text(T::FilterHint.get()).desired_width(ui.available_width()));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
            let w = ((ui.available_width() - 8.0) / 2.0).max(80.0);
            let mut authors: Vec<(Option<String>, String)> = vec![(None, T::FilterAllAuthors.get().to_owned())];
            authors.extend(data.authors.iter().map(|a| (Some(a.clone()), if a.is_empty() { T::NoAuthor.get().to_owned() } else { a.clone() })));
            combo(ui, "pdfrust-comments-author", w - 12.0, &mut st.author, &authors);
            let kinds: Vec<(Kind, String)> = Kind::ALL.iter().map(|k| (*k, k.label().to_owned())).collect();
            combo(ui, "pdfrust-comments-kind", w - 12.0, &mut st.kind, &kinds);
            let mut states: Vec<(Option<&'static str>, String)> = vec![(None, T::FilterAllStates.get().to_owned())];
            states.extend(REVIEW_STATES.iter().map(|s| (Some(*s), state_label(s).to_owned())));
            combo(ui, "pdfrust-comments-state", w - 12.0, &mut st.state, &states);
            let sorts = [
                (CommentSort::Position, T::SortPage.get().to_owned()),
                (CommentSort::Date, T::SortDate.get().to_owned()),
                (CommentSort::Author, T::SortAuthor.get().to_owned()),
                (CommentSort::Type, T::SortType.get().to_owned()),
            ];
            combo(ui, "pdfrust-comments-sort", w - 12.0, &mut st.sort, &sorts);
        });
    });
    ui.add_space(2.0);
    let f = filter_of(&st.text, st.author.as_deref(), st.kind, st.state);
    let rows = rows(&data.list, &f, st.sort);
    if data.list.is_empty() {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new(T::CommentsNone.get()).color(*TEXT_DIM));
            ui.add_space(4.0);
            ui.label(RichText::new(T::CommentsNoneHint.get()).size(crate::theme::CAPTION).color(*TEXT_DISABLED));
        });
    } else if rows.is_empty() {
        ui.add_space(16.0);
        ui.vertical_centered(|ui| ui.label(RichText::new(T::CommentsNoMatch.get()).color(*TEXT_DIM)));
    }
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        for (head, c) in &rows {
            if let Some(p) = head {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    ui.label(RichText::new(heading(*p)).size(crate::theme::CAPTION).strong().color(*TEXT_DIM));
                });
            }
            card(ui, c, data, &mut st, label, &mut act);
        }
        ui.add_space(8.0);
    });
    ui.data_mut(|d| d.insert_temp(sid, st));
}

fn card(ui: &mut egui::Ui, c: &Comment, data: &CommentsData, st: &mut State, label: &dyn Fn(usize) -> String, act: &mut dyn FnMut(CommentCmd)) {
    let selected = data.selected.contains(&c.id);
    // 8 pt of inset each side, like every other side-panel tab.
    let w = ui.available_width() - 16.0;
    let frame = egui::Frame::new()
        .inner_margin(egui::Margin::same(8))
        .outer_margin(egui::Margin::symmetric(8, 0))
        .corner_radius(CornerRadius::same(8))
        .fill(if selected { *ACCENT_SOFT } else { *CARD_BG })
        .stroke(Stroke::new(1.0, if selected { ACCENT.get() } else { CARD_EDGE.get() }));
    let inner = frame.show(ui, |ui| {
        ui.set_width(w - 16.0);
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
            let accent = c.color.map_or(*TEXT_DIM, crate::annot_props::color32);
            crate::annot_icons::paint_tool(ui.painter(), r, tool_icon(c), accent, accent);
            let who = if c.author.is_empty() { T::NoAuthor.get() } else { c.author.as_str() };
            ui.label(RichText::new(who).strong().color(*TEXT)).on_hover_text(type_name(c));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if st.sort != CommentSort::Position {
                    ui.label(RichText::new(T::PageShort.fill(&[&label(c.page)])).size(crate::theme::CAPTION).color(*TEXT_DIM));
                }
            });
        });
        let date = date_text(c.modified_unix);
        ui.horizontal(|ui| {
            if !date.is_empty() {
                ui.label(RichText::new(date).size(crate::theme::CAPTION).color(*TEXT_DIM));
            }
            if let Some(s) = c.review_state().filter(|s| *s != "None") {
                let color = match s {
                    "Accepted" | "Completed" => GOOD.get(),
                    "Rejected" => DANGER.get(),
                    _ => TEXT_DIM.get(),
                };
                ui.label(RichText::new(state_label(s)).size(crate::theme::CAPTION).color(color).strong());
            }
        });
        if st.editing == Some(c.id) {
            let mut text = std::mem::take(&mut st.edit);
            let mut done = None;
            edit_box(ui, &mut text, &mut st.focus, |t| done = Some(t));
            st.edit = text;
            if let Some(t) = done {
                if let Some(t) = t {
                    act(CommentCmd::SetText { page: c.page, id: c.id, text: t, reply: false });
                }
                st.editing = None;
            }
        } else if !c.contents.is_empty() {
            ui.add(egui::Label::new(RichText::new(c.contents.as_str()).color(*TEXT)).wrap());
        } else if !c.subject.is_empty() {
            ui.label(RichText::new(c.subject.as_str()).italics().color(*TEXT_DIM));
        }
        // The thread.
        for r in &c.replies {
            reply_row(ui, c.page, r, 1, st, data.can_edit, act);
        }
        if st.reply_to == Some(c.id) && data.can_edit {
            ui.add_space(2.0);
            let mut reply = std::mem::take(&mut st.reply);
            let mut done = None;
            edit_box(ui, &mut reply, &mut st.focus, |text| done = Some(text));
            st.reply = reply;
            if let Some(text) = done {
                if let Some(text) = text.filter(|t| !t.trim().is_empty()) {
                    act(CommentCmd::Reply { page: c.page, id: c.id, text });
                }
                st.reply_to = None;
                st.reply.clear();
            }
        }
        // Actions: always laid out (so that hovering a card never grows it
        // and pushes the cards below down), faint until the card is
        // selected or under the pointer.
        if data.can_edit && st.editing != Some(c.id) {
            let active = selected || ui.rect_contains_pointer(ui.min_rect().expand(8.0));
            ui.horizontal(|ui| {
                if !active {
                    ui.multiply_opacity(0.35);
                }
                ui.spacing_mut().item_spacing.x = 2.0;
                if small(ui, T::Reply.get()).clicked() {
                    st.reply_to = Some(c.id);
                    st.reply.clear();
                    st.focus = 4;
                }
                let r = small(ui, T::CmSetState.get());
                egui::Popup::menu(&r).show(|ui| {
                    let now = c.review_state();
                    for s in REVIEW_STATES {
                        if crate::ui::menu_item(ui, state_label(s), "", now == Some(s)) {
                            act(CommentCmd::State { page: c.page, id: c.id, state: s });
                        }
                    }
                });
                if small(ui, T::EditText.get()).clicked() {
                    st.editing = Some(c.id);
                    st.edit = c.contents.clone();
                    st.focus = 4;
                }
                if ui.add(Button::new(RichText::new(T::Delete.get()).size(crate::theme::CAPTION).color(*DANGER)).frame(false)).clicked() {
                    act(CommentCmd::Delete { page: c.page, id: c.id });
                }
            });
        }
    });
    let resp = ui.interact(inner.response.rect, Id::unique(("pdfrust-comment", c.id)), Sense::click());
    // The author and the text, for screen readers (`a11y.rs`).
    if crate::a11y::on(&resp) {
        let who = if c.author.is_empty() { T::NoAuthor.get() } else { c.author.as_str() };
        crate::a11y::row(&resp, &format!("{who}: {}", c.contents.chars().take(300).collect::<String>()), selected);
    }
    if resp.hovered() && !selected {
        ui.painter().rect_stroke(inner.response.rect.shrink(0.5), CornerRadius::same(8), Stroke::new(1.0, *HOVER_EDGE), StrokeKind::Inside);
    }
    if resp.clicked() {
        act(CommentCmd::Jump { page: c.page, id: c.id });
    }
}

fn reply_row(ui: &mut egui::Ui, page: usize, r: &Comment, depth: usize, st: &mut State, can_edit: bool, act: &mut dyn FnMut(CommentCmd)) {
    ui.horizontal(|ui| {
        ui.add_space(10.0 * depth.min(4) as f32);
        // The rail beside the reply, as tall as the reply itself (painted
        // once the block below is laid out).
        let rail_x = ui.cursor().left() + 1.0;
        ui.add_space(2.0);
        let block = ui.vertical(|ui| {
            ui.horizontal(|ui| {
                let who = if r.author.is_empty() { T::NoAuthor.get() } else { r.author.as_str() };
                ui.label(RichText::new(who).size(crate::theme::LABEL).strong().color(*TEXT));
                ui.label(RichText::new(date_text(r.modified_unix)).size(crate::theme::CAPTION).color(*TEXT_DIM));
            });
            if st.editing == Some(r.id) {
                let mut text = std::mem::take(&mut st.edit);
                let mut done = None;
                edit_box(ui, &mut text, &mut st.focus, |t| done = Some(t));
                st.edit = text;
                if let Some(t) = done {
                    if let Some(t) = t {
                        act(CommentCmd::SetText { page, id: r.id, text: t, reply: true });
                    }
                    st.editing = None;
                }
            } else {
                let resp = ui.add(egui::Label::new(RichText::new(r.contents.as_str()).color(*TEXT)).wrap().sense(Sense::click()));
                if can_edit {
                    resp.context_menu(|ui| {
                        if ui.button(T::EditText.get()).clicked() {
                            st.editing = Some(r.id);
                            st.edit = r.contents.clone();
                            st.focus = 4;
                            ui.close();
                        }
                        if ui.button(T::Delete.get()).clicked() {
                            act(CommentCmd::Delete { page, id: r.id });
                            ui.close();
                        }
                    });
                }
            }
        });
        let br = block.response.rect;
        let rail = egui::Rect::from_min_max(egui::pos2(rail_x - 1.0, br.top() + 1.0), egui::pos2(rail_x + 1.0, br.bottom() - 1.0));
        ui.painter().rect_filled(rail, CornerRadius::same(1), POPUP_EDGE.get());
    });
    for rr in &r.replies {
        reply_row(ui, page, rr, depth + 1, st, can_edit, act);
    }
}

fn small(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(Button::new(RichText::new(label).size(crate::theme::CAPTION).color(*TEXT_DIM)).frame(false))
}

/// A text box with Done / Cancel; `done(Some(text))` or `done(None)`.
fn edit_box(ui: &mut egui::Ui, text: &mut String, focus: &mut u8, done: impl FnOnce(Option<String>)) {
    let id = ui.scope_id().with("pdfrust-comment-edit");
    if *focus > 0 {
        ui.ctx().memory_mut(|m| m.request_focus(id));
    }
    let r = ui.add(TextEdit::multiline(text).id(id).desired_rows(2).desired_width(ui.available_width()).hint_text(T::ReplyHint.get()));
    if *focus > 0 {
        if r.has_focus() {
            *focus = 0;
        } else {
            *focus -= 1;
            ui.ctx().request_repaint();
        }
    }
    let ctrl_enter = r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && i.modifiers.command);
    let esc = r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape));
    let mut answer = None;
    ui.horizontal(|ui| {
        if ui.button(crate::edit::text::T::NoteDone.get()).clicked() || ctrl_enter {
            answer = Some(Some(text.clone()));
        }
        if ui.button(crate::edit::text::T::PromptCancel.get()).clicked() || esc {
            answer = Some(None);
        }
    });
    if let Some(a) = answer {
        done(a);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comment(page: usize, y: f64, author: &str, subtype: Subtype, text: &str, unix: i64) -> Comment {
        Comment {
            id: (page as u32 * 100 + y as u32, 0),
            page,
            subtype,
            subtype_name: subtype.name().into(),
            intent: None,
            author: author.into(),
            subject: String::new(),
            contents: text.into(),
            rich_text: None,
            modified: String::new(),
            modified_unix: Some(unix),
            color: None,
            rect: pdfrust_core::kurbo::Rect::new(0.0, y, 10.0, y + 10.0),
            states: Vec::new(),
            replies: Vec::new(),
            group: Vec::new(),
        }
    }

    #[test]
    fn rows_are_grouped_by_page_filtered_and_sorted() {
        let list = vec![
            comment(1, 50.0, "Ana", Subtype::Highlight, "druga", 200),
            comment(0, 80.0, "Ivo", Subtype::Text, "prva bilješka", 100),
            comment(0, 10.0, "Ana", Subtype::Square, "kvadrat", 300),
        ];
        let all = rows(&list, &CommentFilter::default(), CommentSort::Position);
        let heads: Vec<Option<usize>> = all.iter().map(|r| r.0).collect();
        assert_eq!(heads, vec![Some(0), None, Some(1)]);
        assert_eq!(all[0].1.contents, "kvadrat", "top of page 1 first");
        // No headings in date order; newest first.
        let by_date = rows(&list, &CommentFilter::default(), CommentSort::Date);
        assert!(by_date.iter().all(|r| r.0.is_none()));
        assert_eq!(by_date[0].1.contents, "kvadrat");
        assert_eq!(rows(&list, &filter_of("", Some("Ana"), Kind::All, None), CommentSort::Position).len(), 2);
        assert_eq!(rows(&list, &filter_of("BILJEŠ", None, Kind::All, None), CommentSort::Position).len(), 1);
        assert_eq!(rows(&list, &filter_of("", None, Kind::Drawings, None), CommentSort::Position).len(), 1);
        assert_eq!(rows(&list, &filter_of("", None, Kind::Notes, Some("None")), CommentSort::Position).len(), 1);
        assert_eq!(rows(&list, &filter_of("", None, Kind::All, Some("Accepted")), CommentSort::Position).len(), 0);
        assert_eq!(tool_icon(&list[2]), Tool::Rect);
        assert!(!type_name(&list[1]).is_empty());
        assert!(date_text(None).is_empty());
        assert!(!date_text(Some(1_700_000_000)).is_empty());
    }
}
