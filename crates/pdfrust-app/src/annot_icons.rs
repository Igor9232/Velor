//! Markup commands use the same symbol family as the rest of the window.
use crate::{
    edit::Tool,
    icons::{self, Icon},
};
use egui::{Color32, Painter, Pos2, Rect, Vec2};

pub fn paint_tool(p: &Painter, rect: Rect, t: Tool, color: Color32, accent: Color32) {
    let symbol = match t {
        Tool::None => Icon::SelectCursor,
        Tool::Highlight => Icon::Marker,
        Tool::Underline => Icon::Underline,
        Tool::StrikeOut => Icon::Strike,
        Tool::Squiggly => Icon::Wavy,
        Tool::Caret => Icon::ChevronUp,
        Tool::Replace => Icon::Replace,
        Tool::Note => Icon::Sticky,
        Tool::Ink => Icon::Ink,
        Tool::TextBox => Icon::BoxText,
        Tool::Typewriter => Icon::Type,
        Tool::Callout => Icon::Callout,
        Tool::Line => Icon::Line,
        Tool::Arrow => Icon::Arrow,
        Tool::Rect => Icon::Box,
        Tool::Ellipse => Icon::Ellipse,
        Tool::Polygon => Icon::Polygon,
        Tool::Polyline => Icon::Polyline,
        Tool::Cloud => Icon::Cloud,
        Tool::Stamp => Icon::Stamp,
        Tool::Signature => Icon::Signature,
        Tool::Redact => Icon::Redact,
        Tool::Link => Icon::Link,
        Tool::Distance => Icon::Distance,
        Tool::Perimeter => Icon::Perimeter,
        Tool::Area => Icon::Area,
    };
    icons::paint(p, rect, symbol, color);
    if matches!(t, Tool::Highlight | Tool::Redact) {
        let c = if t == Tool::Redact { Color32::from_rgb(225, 64, 76) } else { accent };
        let line = Rect::from_center_size(rect.center_bottom() - Vec2::new(0., 0.6), Vec2::new(rect.width() * 0.83, 2.4));
        p.rect_filled(line, 1, c);
    }
}
pub fn paint_chevron(p: &Painter, centre: Pos2, color: Color32) {
    icons::paint(p, Rect::from_center_size(centre, Vec2::splat(13.)), Icon::Caret, color);
}
