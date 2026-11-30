//! Icons of the annotation tools, drawn as strokes on a 16 x 16 grid in
//! the style of `icons.rs` (crisp at every scale factor, no icon font).

use egui::{Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, StrokeKind, Vec2};

use crate::edit::Tool;

/// Draw the icon of `t` into `rect` in `color`; `accent` is the tool's
/// colour (shown by the highlighter's bar and the redaction's block).
pub fn paint_tool(p: &Painter, rect: Rect, t: Tool, color: Color32, accent: Color32) {
    let s = rect.width().min(rect.height()) / 16.0;
    let o = rect.center() - Vec2::splat(8.0 * s);
    let at = |x: f32, y: f32| Pos2::new(o.x + x * s, o.y + y * s);
    let stroke = Stroke::new(1.4 * s.max(0.75), color);
    let line = |pts: &[(f32, f32)]| {
        p.line(pts.iter().map(|&(x, y)| at(x, y)).collect(), stroke);
    };
    let letter = |l: &str, x: f32, y: f32, size: f32| {
        p.text(at(x, y), Align2::CENTER_CENTER, l, FontId::proportional(size * s), color);
    };
    let outline = |x0: f32, y0: f32, x1: f32, y1: f32, r: f32| {
        p.rect_stroke(Rect::from_min_max(at(x0, y0), at(x1, y1)), CornerRadius::same((r * s).round() as u8), stroke, StrokeKind::Middle);
    };
    let ellipse = |cx: f32, cy: f32, rx: f32, ry: f32| {
        let pts: Vec<(f32, f32)> = (0..=28).map(|i| {
            let a = i as f32 / 28.0 * std::f32::consts::TAU;
            (cx + rx * a.cos(), cy + ry * a.sin())
        })
        .collect();
        line(&pts);
    };
    match t {
        Tool::None => {
            // The pointer.
            line(&[(4.5, 2.0), (4.5, 13.0), (7.2, 10.4), (9.4, 14.6), (11.0, 13.8), (8.8, 9.6), (12.4, 9.6), (4.5, 2.0)]);
        }
        Tool::Highlight => {
            p.rect_filled(Rect::from_min_max(at(2.0, 11.5), at(14.0, 14.0)), CornerRadius::same(1), accent);
            letter("A", 8.0, 7.0, 12.0);
        }
        Tool::Underline => {
            letter("U", 8.0, 7.0, 12.0);
            line(&[(3.5, 13.5), (12.5, 13.5)]);
        }
        Tool::StrikeOut => {
            letter("S", 8.0, 7.0, 12.0);
            line(&[(2.5, 7.5), (13.5, 7.5)]);
        }
        Tool::Squiggly => {
            letter("A", 8.0, 6.5, 11.0);
            let pts: Vec<(f32, f32)> = (0..=12).map(|i| (2.0 + i as f32, if i % 2 == 0 { 13.8 } else { 12.2 })).collect();
            line(&pts);
        }
        Tool::Caret => {
            line(&[(2.0, 13.5), (14.0, 13.5)]);
            line(&[(4.5, 11.5), (8.0, 4.0), (11.5, 11.5)]);
        }
        Tool::Replace => {
            letter("ab", 6.5, 7.0, 10.0);
            line(&[(1.5, 7.5), (11.5, 7.5)]);
            line(&[(10.5, 14.0), (13.0, 9.5), (15.5, 14.0)]);
        }
        Tool::Note => {
            line(&[(2.0, 2.5), (14.0, 2.5), (14.0, 10.5), (8.0, 10.5), (5.0, 13.5), (5.0, 10.5), (2.0, 10.5), (2.0, 2.5)]);
            line(&[(4.5, 5.5), (11.5, 5.5)]);
            line(&[(4.5, 8.0), (9.5, 8.0)]);
        }
        Tool::Ink => {
            line(&[(3.0, 13.0), (4.0, 10.0), (11.5, 2.5), (13.5, 4.5), (6.0, 12.0), (3.0, 13.0)]);
            line(&[(10.0, 4.0), (12.0, 6.0)]);
        }
        Tool::TextBox => {
            outline(1.5, 2.5, 14.5, 13.5, 1.5);
            line(&[(5.0, 5.5), (11.0, 5.5)]);
            line(&[(8.0, 5.5), (8.0, 11.0)]);
        }
        Tool::Typewriter => {
            line(&[(3.0, 3.0), (13.0, 3.0)]);
            line(&[(8.0, 3.0), (8.0, 13.5)]);
            line(&[(5.5, 13.5), (10.5, 13.5)]);
            line(&[(3.0, 3.0), (3.0, 5.0)]);
            line(&[(13.0, 3.0), (13.0, 5.0)]);
        }
        Tool::Callout => {
            outline(4.0, 1.5, 15.0, 9.5, 1.5);
            line(&[(6.5, 9.5), (2.0, 14.5), (9.5, 9.5)]);
            line(&[(6.5, 5.5), (12.5, 5.5)]);
        }
        Tool::Line => line(&[(2.5, 13.5), (13.5, 2.5)]),
        Tool::Arrow => {
            line(&[(2.5, 13.5), (13.5, 2.5)]);
            line(&[(7.5, 2.5), (13.5, 2.5), (13.5, 8.5)]);
        }
        Tool::Rect => outline(2.0, 3.5, 14.0, 12.5, 0.0),
        Tool::Ellipse => ellipse(8.0, 8.0, 6.2, 4.6),
        Tool::Polygon => line(&[(8.0, 2.0), (14.0, 6.5), (11.8, 13.5), (4.2, 13.5), (2.0, 6.5), (8.0, 2.0)]),
        Tool::Polyline => line(&[(1.5, 12.5), (5.0, 4.0), (9.5, 11.0), (14.5, 3.5)]),
        Tool::Cloud => {
            // Bumps along an ellipse.
            let pts: Vec<(f32, f32)> = (0..=60)
                .map(|i| {
                    let a = i as f32 / 60.0 * std::f32::consts::TAU;
                    let bump = 1.0 + 0.16 * (a * 6.0).sin().abs();
                    (8.0 + 6.0 * bump * a.cos(), 8.0 + 4.3 * bump * a.sin())
                })
                .collect();
            line(&pts);
        }
        Tool::Stamp => {
            outline(6.0, 1.5, 10.0, 7.0, 1.5);
            outline(2.5, 7.0, 13.5, 11.0, 1.0);
            line(&[(2.5, 14.0), (13.5, 14.0)]);
        }
        Tool::Signature => {
            line(&[(1.5, 11.0), (3.5, 6.5), (5.0, 11.5), (7.0, 5.0), (8.5, 11.0), (10.0, 8.5), (11.0, 10.5), (14.5, 8.0)]);
            line(&[(1.5, 14.0), (14.5, 14.0)]);
        }
        Tool::Redact => {
            p.rect_filled(Rect::from_min_max(at(2.0, 6.0), at(14.0, 10.5)), CornerRadius::same(1), accent);
            line(&[(2.0, 3.5), (9.0, 3.5)]);
            line(&[(2.0, 13.0), (11.0, 13.0)]);
        }
        Tool::Link => {
            outline(1.5, 5.5, 9.5, 10.5, 2.5);
            outline(6.5, 5.5, 14.5, 10.5, 2.5);
        }
        Tool::Distance => {
            line(&[(2.0, 8.0), (14.0, 8.0)]);
            line(&[(2.0, 5.0), (2.0, 11.0)]);
            line(&[(14.0, 5.0), (14.0, 11.0)]);
            line(&[(4.5, 6.2), (2.6, 8.0), (4.5, 9.8)]);
            line(&[(11.5, 6.2), (13.4, 8.0), (11.5, 9.8)]);
        }
        Tool::Perimeter => {
            line(&[(3.0, 3.0), (3.0, 13.0), (13.0, 13.0)]);
            for y in [5.5f32, 8.0, 10.5] {
                line(&[(3.0, y), (4.8, y)]);
            }
            for x in [5.5f32, 8.0, 10.5] {
                line(&[(x, 13.0), (x, 11.2)]);
            }
        }
        Tool::Area => {
            line(&[(2.5, 3.0), (13.5, 3.0), (13.5, 13.0), (2.5, 13.0), (2.5, 3.0)]);
            line(&[(2.5, 8.0), (7.5, 3.0)]);
            line(&[(2.5, 13.0), (12.5, 3.0)]);
            line(&[(8.0, 13.0), (13.5, 7.5)]);
        }
    }
}

/// A chevron that opens a flyout (small, at the right of a button).
pub fn paint_chevron(p: &Painter, centre: Pos2, color: Color32) {
    let s = Stroke::new(1.1, color);
    p.line(vec![centre + Vec2::new(-2.2, -1.0), centre + Vec2::new(0.0, 1.2), centre + Vec2::new(2.2, -1.0)], s);
}
