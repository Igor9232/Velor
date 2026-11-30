//! Vector UI icons drawn as crisp strokes on a 16 × 16 grid.
//!
//! Stay razor-sharp at every DPI scale factor without any icon font.

use egui::{Color32, CornerRadius, Painter, Pos2, Rect, Stroke, StrokeKind};

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Sidebar,
    Open,
    Up,
    Down,
    Left,
    Right,
    FirstPage,
    LastPage,
    Minus,
    Plus,
    FitWidth,
    FitPage,
    FitVisible,
    More,
    Caret,
    ChevronUp,
    ChevronDown,
    Search,
    Close,
    /// Turn clockwise.
    Rotate,
    /// Turn counter-clockwise.
    RotateCcw,
    Save,
    Print,
    /// Single page view.
    SinglePage,
    /// Two pages side by side.
    TwoPages,
    /// Two pages with cover alone.
    TwoCover,
    /// Continuous vs page-by-page.
    Paged,
    /// Crop marks round a page (print production).
    CropMarks,
    Undo,
    Redo,
    List,
    Lock,
    Pages,
    Bookmark,
    Paperclip,
    Tag,
    Layers,
    Signature,
    Comment,
    // Modern redesign icons (ribbon, status bar, welcome dashboard, content editor)
    Sun,
    Moon,
    Settings,
    Command,
    Hand,
    SelectCursor,
    EditText,
    AddText,
    AddImage,
    Trash,
    BringForward,
    SendBackward,
    ReplaceImage,
    ExtractImage,
    Organize,
    Merge,
    Split,
    Crop,
    Watermark,
    BlankPage,
    Compare,
    Ocr,
    Shield,
    Redact,
    Compress,
    Form,
    BookOpen,
    Marquee,
    Loupe,
    Snapshot,
    Speaker,
    FileDoc,
    Eye,
    Info,
    Export,
    Check,
    Link,
}

/// Draw `icon` into `rect` (designed on a 16 × 16 grid) in `color`.
pub fn paint(p: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let s = rect.width().min(rect.height()) / 16.0;
    let o = rect.center() - egui::vec2(8.0 * s, 8.0 * s);
    let at = |x: f32, y: f32| Pos2::new(o.x + x * s, o.y + y * s);
    let stroke = Stroke::new(1.4 * s.max(0.75), color);
    let thin = Stroke::new(1.2 * s.max(0.75), color);
    let line = |pts: &[(f32, f32)]| {
        p.line(pts.iter().map(|&(x, y)| at(x, y)).collect(), stroke);
    };
    let line_thin = |pts: &[(f32, f32)]| {
        p.line(pts.iter().map(|&(x, y)| at(x, y)).collect(), thin);
    };
    let outline = |x0: f32, y0: f32, x1: f32, y1: f32, r: f32| {
        p.rect_stroke(
            Rect::from_min_max(at(x0, y0), at(x1, y1)),
            CornerRadius::same((r * s).round() as u8),
            stroke,
            StrokeKind::Middle,
        );
    };
    match icon {
        Icon::Sidebar => {
            outline(2.0, 2.8, 14.0, 13.2, 2.0);
            line(&[(6.0, 2.8), (6.0, 13.2)]);
        }
        Icon::Open => {
            line(&[(2.0, 4.2), (6.0, 4.2), (7.6, 5.9), (14.0, 5.9), (14.0, 12.8), (2.0, 12.8), (2.0, 4.2)]);
        }
        Icon::Up | Icon::ChevronUp => line(&[(4.0, 10.0), (8.0, 6.0), (12.0, 10.0)]),
        Icon::Down | Icon::ChevronDown => line(&[(4.0, 6.0), (8.0, 10.0), (12.0, 6.0)]),
        Icon::Left => line(&[(10.0, 4.0), (6.0, 8.0), (10.0, 12.0)]),
        Icon::Right => line(&[(6.0, 4.0), (10.0, 8.0), (6.0, 12.0)]),
        Icon::FirstPage => {
            line(&[(4.0, 4.0), (4.0, 12.0)]);
            line(&[(11.5, 4.0), (7.5, 8.0), (11.5, 12.0)]);
        }
        Icon::LastPage => {
            line(&[(4.5, 4.0), (8.5, 8.0), (4.5, 12.0)]);
            line(&[(12.0, 4.0), (12.0, 12.0)]);
        }
        Icon::Minus => line(&[(3.5, 8.0), (12.5, 8.0)]),
        Icon::Plus => {
            line(&[(3.5, 8.0), (12.5, 8.0)]);
            line(&[(8.0, 3.5), (8.0, 12.5)]);
        }
        Icon::FitWidth => {
            line(&[(2.0, 3.0), (2.0, 13.0)]);
            line(&[(14.0, 3.0), (14.0, 13.0)]);
            line(&[(4.8, 8.0), (11.2, 8.0)]);
            line(&[(6.8, 6.0), (4.8, 8.0), (6.8, 10.0)]);
            line(&[(9.2, 6.0), (11.2, 8.0), (9.2, 10.0)]);
        }
        Icon::FitPage => {
            outline(3.5, 2.0, 12.5, 14.0, 1.5);
            line(&[(8.0, 5.0), (8.0, 11.0)]);
            line(&[(6.4, 6.6), (8.0, 5.0), (9.6, 6.6)]);
            line(&[(6.4, 9.4), (8.0, 11.0), (9.6, 9.4)]);
        }
        Icon::FitVisible => {
            line(&[(2.5, 5.5), (2.5, 2.5), (5.5, 2.5)]);
            line(&[(10.5, 2.5), (13.5, 2.5), (13.5, 5.5)]);
            line(&[(13.5, 10.5), (13.5, 13.5), (10.5, 13.5)]);
            line(&[(5.5, 13.5), (2.5, 13.5), (2.5, 10.5)]);
            line(&[(5.0, 8.0), (11.0, 8.0)]);
        }
        Icon::More => {
            for x in [3.5, 8.0, 12.5] {
                p.circle_filled(at(x, 8.0), 1.15 * s, color);
            }
        }
        Icon::Caret => line(&[(5.0, 6.8), (8.0, 9.8), (11.0, 6.8)]),
        Icon::Search => {
            p.circle_stroke(at(7.0, 7.0), 4.3 * s, stroke);
            line(&[(10.2, 10.2), (13.6, 13.6)]);
        }
        Icon::Close => {
            line(&[(4.5, 4.5), (11.5, 11.5)]);
            line(&[(11.5, 4.5), (4.5, 11.5)]);
        }
        Icon::Rotate | Icon::RotateCcw => {
            let cw = icon == Icon::Rotate;
            let m = |x: f32| if cw { x } else { 16.0 - x };
            let (cx, cy, r) = (8.0f32, 8.6f32, 4.9f32);
            let pts: Vec<(f32, f32)> = (0..=24)
                .map(|i| {
                    let a = (30.0f32 + 270.0 * i as f32 / 24.0).to_radians();
                    (m(cx + r * a.cos()), cy + r * a.sin())
                })
                .collect();
            line(&pts);
            let a = 300.0f32.to_radians();
            let (ex, ey) = (cx + r * a.cos(), cy + r * a.sin());
            let (tx, ty) = (-a.sin(), a.cos());
            let barb = |turn: f32| {
                let (sn, cs) = turn.to_radians().sin_cos();
                let (bx, by) = (-(tx * cs - ty * sn), -(tx * sn + ty * cs));
                (m(ex + 3.0 * bx), ey + 3.0 * by)
            };
            line(&[barb(40.0), (m(ex), ey), barb(-40.0)]);
        }
        Icon::Save => {
            outline(2.5, 2.5, 13.5, 13.5, 1.5);
            line(&[(5.2, 2.5), (5.2, 6.2), (10.8, 6.2), (10.8, 2.5)]);
            line(&[(5.0, 13.5), (5.0, 9.4), (11.0, 9.4), (11.0, 13.5)]);
        }
        Icon::Print => {
            outline(2.0, 5.6, 14.0, 11.4, 1.5);
            line(&[(4.8, 5.6), (4.8, 2.2), (11.2, 2.2), (11.2, 5.6)]);
            line(&[(4.8, 11.4), (4.8, 14.0), (11.2, 14.0), (11.2, 11.4)]);
            line(&[(4.8, 9.2), (11.2, 9.2)]);
        }
        Icon::SinglePage => {
            outline(4.0, 2.2, 12.0, 13.8, 1.5);
        }
        Icon::TwoPages => {
            outline(1.5, 3.0, 7.3, 13.0, 1.2);
            outline(8.7, 3.0, 14.5, 13.0, 1.2);
        }
        Icon::TwoCover => {
            outline(1.5, 2.5, 7.3, 9.0, 1.0);
            outline(8.7, 2.5, 14.5, 9.0, 1.0);
            outline(5.0, 10.6, 11.0, 14.0, 0.8);
        }
        Icon::Paged => {
            outline(3.2, 2.2, 12.8, 10.8, 1.3);
            line(&[(5.2, 13.5), (10.8, 13.5)]);
        }
        Icon::Undo | Icon::Redo => {
            let m = |x: f32| if icon == Icon::Undo { x } else { 16.0 - x };
            let (cx, cy, r) = (10.0f32, 9.5f32, 3.5f32);
            let mut pts: Vec<(f32, f32)> = vec![(m(3.0), 6.0)];
            for i in 0..=12 {
                let a = (-90.0f32 + 180.0 * i as f32 / 12.0).to_radians();
                pts.push((m(cx + r * a.cos()), cy + r * a.sin()));
            }
            pts.push((m(6.0), 13.0));
            line(&pts);
            line(&[(m(5.4), 3.6), (m(3.0), 6.0), (m(5.4), 8.4)]);
        }
        Icon::Lock => {
            outline(3.5, 7.0, 12.5, 14.0, 1.5);
            let arc: Vec<(f32, f32)> = (0..=12)
                .map(|i| {
                    let a = (180.0f32 + 180.0 * i as f32 / 12.0).to_radians();
                    (8.0 + 2.8 * a.cos(), 5.2 + 2.8 * a.sin())
                })
                .collect();
            let mut shackle = vec![(5.2, 7.0)];
            shackle.extend(arc);
            shackle.push((10.8, 7.0));
            line(&shackle);
        }
        Icon::List => {
            for y in [4.5f32, 8.0, 11.5] {
                p.circle_filled(at(3.5, y), 0.95 * s, color);
                line(&[(6.0, y), (13.5, y)]);
            }
        }
        Icon::CropMarks => {
            outline(4.6, 4.6, 11.4, 11.4, 0.0);
            for &(x, y, dx, dy) in &[
                (4.6f32, 4.6f32, -1.0f32, -1.0f32),
                (11.4, 4.6, 1.0, -1.0),
                (4.6, 11.4, -1.0, 1.0),
                (11.4, 11.4, 1.0, 1.0),
            ] {
                line(&[(x + dx * 1.2, y), (x + dx * 3.2, y)]);
                line(&[(x, y + dy * 1.2), (x, y + dy * 3.2)]);
            }
        }
        Icon::Pages | Icon::Organize => {
            outline(2.3, 2.3, 7.1, 7.1, 1.1);
            outline(8.9, 2.3, 13.7, 7.1, 1.1);
            outline(2.3, 8.9, 7.1, 13.7, 1.1);
            outline(8.9, 8.9, 13.7, 13.7, 1.1);
        }
        Icon::Bookmark => line(&[(4.5, 2.0), (11.5, 2.0), (11.5, 14.0), (8.0, 10.8), (4.5, 14.0), (4.5, 2.0)]),
        Icon::Paperclip => {
            let arc = |cx: f32, cy: f32, r: f32, from: f32, to: f32| -> Vec<(f32, f32)> {
                (0..=10)
                    .map(|i| {
                        let a = (from + (to - from) * i as f32 / 10.0).to_radians();
                        (cx + r * a.cos(), cy + r * a.sin())
                    })
                    .collect()
            };
            let mut pts = vec![(10.8, 5.0), (10.8, 11.0)];
            pts.extend(arc(8.3, 11.0, 2.5, 0.0, 180.0));
            pts.extend([(5.8, 4.2)]);
            pts.extend(arc(7.55, 4.2, 1.75, 180.0, 360.0));
            pts.extend([(9.3, 10.5)]);
            pts.extend(arc(8.55, 10.5, 0.75, 0.0, 180.0));
            pts.push((7.8, 5.5));
            line(&pts);
        }
        Icon::Tag => {
            line(&[(2.5, 2.5), (8.2, 2.5), (14.0, 8.3), (8.3, 14.0), (2.5, 8.2), (2.5, 2.5)]);
            p.circle_filled(at(5.6, 5.6), 1.1 * s, color);
        }
        Icon::Layers => {
            line(&[(8.0, 2.5), (14.0, 5.8), (8.0, 9.1), (2.0, 5.8), (8.0, 2.5)]);
            line(&[(2.0, 8.6), (8.0, 11.9), (14.0, 8.6)]);
            line(&[(2.0, 11.2), (8.0, 14.5), (14.0, 11.2)]);
        }
        Icon::Signature => {
            line(&[(13.2, 2.0), (14.8, 3.6), (7.0, 11.4), (4.6, 12.2), (5.4, 9.8), (13.2, 2.0)]);
            line(&[(11.6, 3.6), (13.2, 5.2)]);
            line(&[(1.5, 14.2), (14.5, 14.2)]);
        }
        Icon::Comment => {
            line(&[(2.0, 3.0), (14.0, 3.0), (14.0, 11.0), (8.0, 11.0), (5.0, 14.0), (5.0, 11.0), (2.0, 11.0), (2.0, 3.0)]);
            line(&[(4.5, 6.0), (11.5, 6.0)]);
            line(&[(4.5, 8.4), (9.5, 8.4)]);
        }
        Icon::Sun => {
            p.circle_stroke(at(8.0, 8.0), 3.1 * s, stroke);
            for i in 0..8 {
                let a = (i as f32 * 45.0).to_radians();
                let (cs, sn) = (a.cos(), a.sin());
                line_thin(&[(8.0 + 4.9 * cs, 8.0 + 4.9 * sn), (8.0 + 6.5 * cs, 8.0 + 6.5 * sn)]);
            }
        }
        Icon::Moon => {
            // Crisp geometric crescent moon (outer arc 260°->10° CCW, inner cutout 56°->214°).
            let mut pts = Vec::with_capacity(38);
            for i in 0..=20 {
                let a = (260.0 - 250.0 * i as f32 / 20.0).to_radians();
                pts.push((8.0 + 5.4 * a.cos(), 8.0 + 5.4 * a.sin()));
            }
            for i in 0..=16 {
                let a = (56.0 + 158.0 * i as f32 / 16.0).to_radians();
                pts.push((10.8 + 4.51 * a.cos(), 5.2 + 4.51 * a.sin()));
            }
            if let Some(&first) = pts.first() {
                pts.push(first);
            }
            line(&pts);
        }
        Icon::Settings => {
            p.circle_stroke(at(8.0, 8.0), 2.3 * s, stroke);
            p.circle_stroke(at(8.0, 8.0), 5.0 * s, thin);
            for i in 0..6 {
                let a = (i as f32 * 60.0).to_radians();
                let (cs, sn) = (a.cos(), a.sin());
                line(&[(8.0 + 5.0 * cs, 8.0 + 5.0 * sn), (8.0 + 6.6 * cs, 8.0 + 6.6 * sn)]);
            }
        }
        Icon::Command => {
            outline(5.8, 5.8, 10.2, 10.2, 0.5);
            for &(cx, cy) in &[(4.2, 4.2), (11.8, 4.2), (4.2, 11.8), (11.8, 11.8)] {
                p.circle_stroke(at(cx, cy), 1.65 * s, thin);
            }
        }
        Icon::Hand => {
            line(&[
                (5.0, 9.0),
                (5.0, 4.2),
                (6.8, 4.2),
                (6.8, 7.6),
                (6.8, 2.8),
                (8.6, 2.8),
                (8.6, 7.4),
                (8.6, 3.6),
                (10.4, 3.6),
                (10.4, 7.8),
                (10.4, 5.2),
                (12.2, 5.2),
                (12.2, 10.8),
                (10.6, 13.6),
                (5.8, 13.6),
                (3.4, 10.2),
                (3.4, 7.8),
                (5.0, 9.0),
            ]);
        }
        Icon::SelectCursor => {
            line(&[(4.2, 2.2), (4.2, 13.0), (7.1, 10.2), (9.4, 14.3), (11.0, 13.5), (8.7, 9.4), (12.4, 9.4), (4.2, 2.2)]);
        }
        Icon::EditText => {
            line(&[(3.0, 13.0), (4.0, 10.0), (11.3, 2.7), (13.3, 4.7), (6.0, 12.0), (3.0, 13.0)]);
            line(&[(9.8, 4.2), (11.8, 6.2)]);
        }
        Icon::AddText => {
            line(&[(3.2, 3.4), (12.8, 3.4)]);
            line(&[(8.0, 3.4), (8.0, 13.0)]);
            line(&[(5.8, 13.0), (10.2, 13.0)]);
            line(&[(3.2, 3.4), (3.2, 5.2)]);
            line(&[(12.8, 3.4), (12.8, 5.2)]);
        }
        Icon::AddImage => {
            outline(2.2, 2.8, 13.8, 13.2, 1.8);
            p.circle_filled(at(5.5, 6.0), 1.15 * s, color);
            line(&[(2.8, 11.6), (6.4, 8.2), (9.0, 10.6), (11.0, 8.8), (13.4, 11.6)]);
        }
        Icon::Trash => {
            line(&[(2.8, 4.2), (13.2, 4.2)]);
            line(&[(6.0, 4.2), (6.5, 2.4), (9.5, 2.4), (10.0, 4.2)]);
            line(&[(4.2, 4.2), (5.0, 13.6), (11.0, 13.6), (11.8, 4.2)]);
            line_thin(&[(6.8, 6.8), (6.8, 11.2)]);
            line_thin(&[(9.2, 6.8), (9.2, 11.2)]);
        }
        Icon::BringForward => {
            outline(5.8, 2.4, 13.6, 10.2, 1.2);
            line(&[(5.8, 5.8), (2.4, 5.8), (2.4, 13.6), (10.2, 13.6), (10.2, 10.2)]);
        }
        Icon::SendBackward => {
            outline(2.4, 5.8, 10.2, 13.6, 1.2);
            line(&[(5.8, 5.8), (5.8, 2.4), (13.6, 2.4), (13.6, 10.2), (10.2, 10.2)]);
        }
        Icon::ReplaceImage => {
            line(&[(3.0, 5.6), (13.0, 5.6)]);
            line(&[(10.4, 3.2), (13.0, 5.6), (10.4, 8.0)]);
            line(&[(13.0, 10.4), (3.0, 10.4)]);
            line(&[(5.6, 8.0), (3.0, 10.4), (5.6, 12.8)]);
        }
        Icon::ExtractImage | Icon::Export => {
            line(&[(8.0, 2.5), (8.0, 10.2)]);
            line(&[(5.2, 5.3), (8.0, 2.5), (10.8, 5.3)]);
            line(&[(2.8, 9.5), (2.8, 13.2), (13.2, 13.2), (13.2, 9.5)]);
        }
        Icon::Merge => {
            outline(2.2, 2.4, 7.0, 8.4, 1.0);
            outline(9.0, 2.4, 13.8, 8.4, 1.0);
            line(&[(4.6, 8.4), (4.6, 11.0), (11.4, 11.0), (11.4, 8.4)]);
            line(&[(8.0, 11.0), (8.0, 14.0)]);
        }
        Icon::Split => {
            outline(2.2, 2.5, 6.4, 13.5, 1.0);
            outline(9.6, 2.5, 13.8, 13.5, 1.0);
            line_thin(&[(8.0, 2.2), (8.0, 4.6)]);
            line_thin(&[(8.0, 6.8), (8.0, 9.2)]);
            line_thin(&[(8.0, 11.4), (8.0, 13.8)]);
        }
        Icon::Crop => {
            line(&[(4.5, 2.0), (4.5, 11.5), (14.0, 11.5)]);
            line(&[(2.0, 4.5), (11.5, 4.5), (11.5, 14.0)]);
        }
        Icon::Watermark => {
            outline(2.5, 2.5, 13.5, 13.5, 1.6);
            line(&[(4.5, 11.5), (11.5, 4.5)]);
            p.circle_filled(at(5.8, 5.8), 1.0 * s, color);
            p.circle_filled(at(10.2, 10.2), 1.0 * s, color);
        }
        Icon::BlankPage | Icon::FileDoc => {
            line(&[(3.6, 2.0), (9.6, 2.0), (12.6, 5.0), (12.6, 14.0), (3.6, 14.0), (3.6, 2.0)]);
            line(&[(9.6, 2.0), (9.6, 5.0), (12.6, 5.0)]);
        }
        Icon::Compare => {
            outline(1.8, 2.8, 7.2, 13.2, 1.2);
            outline(8.8, 2.8, 14.2, 13.2, 1.2);
            line_thin(&[(3.4, 6.2), (5.6, 6.2)]);
            line_thin(&[(10.4, 6.2), (12.6, 6.2)]);
            line_thin(&[(10.4, 9.4), (12.6, 9.4)]);
        }
        Icon::Ocr => {
            line(&[(2.2, 5.2), (2.2, 2.5), (5.2, 2.5)]);
            line(&[(10.8, 2.5), (13.8, 2.5), (13.8, 5.2)]);
            line(&[(13.8, 10.8), (13.8, 13.5), (10.8, 13.5)]);
            line(&[(5.2, 13.5), (2.2, 13.5), (2.2, 10.8)]);
            line(&[(5.0, 10.8), (8.0, 4.6), (11.0, 10.8)]);
            line(&[(6.1, 8.8), (9.9, 8.8)]);
        }
        Icon::Shield => {
            line(&[(8.0, 2.0), (13.2, 4.2), (13.2, 8.2), (8.0, 14.0), (2.8, 8.2), (2.8, 4.2), (8.0, 2.0)]);
            line(&[(5.8, 8.0), (7.4, 9.6), (10.6, 6.2)]);
        }
        Icon::Redact => {
            p.rect_filled(Rect::from_min_max(at(2.0, 6.0), at(14.0, 10.2)), CornerRadius::same(1), color);
            line(&[(2.4, 3.4), (9.6, 3.4)]);
            line(&[(2.4, 12.8), (11.2, 12.8)]);
        }
        Icon::Compress => {
            line(&[(3.0, 3.0), (6.5, 6.5)]);
            line(&[(4.0, 6.5), (6.5, 6.5), (6.5, 4.0)]);
            line(&[(13.0, 13.0), (9.5, 9.5)]);
            line(&[(12.0, 9.5), (9.5, 9.5), (9.5, 12.0)]);
            line(&[(13.0, 3.0), (9.5, 6.5)]);
            line(&[(9.5, 4.0), (9.5, 6.5), (12.0, 6.5)]);
            line(&[(3.0, 13.0), (6.5, 9.5)]);
            line(&[(6.5, 12.0), (6.5, 9.5), (4.0, 9.5)]);
        }
        Icon::Form => {
            outline(2.0, 2.5, 14.0, 13.5, 1.6);
            outline(4.2, 4.8, 7.0, 7.6, 0.5);
            line(&[(8.8, 6.2), (12.0, 6.2)]);
            line(&[(4.2, 10.4), (12.0, 10.4)]);
        }
        Icon::BookOpen => {
            line(&[(8.0, 4.0), (8.0, 13.2)]);
            line(&[(8.0, 4.0), (2.2, 2.8), (2.2, 12.0), (8.0, 13.2)]);
            line(&[(8.0, 4.0), (13.8, 2.8), (13.8, 12.0), (8.0, 13.2)]);
        }
        Icon::Marquee => {
            outline(2.5, 2.5, 11.2, 11.2, 1.2);
            line(&[(10.2, 10.2), (13.8, 13.8)]);
            line(&[(6.8, 4.8), (6.8, 8.8)]);
            line(&[(4.8, 6.8), (8.8, 6.8)]);
        }
        Icon::Loupe => {
            p.circle_stroke(at(7.2, 7.2), 4.6 * s, stroke);
            line(&[(10.6, 10.6), (13.8, 13.8)]);
            p.circle_filled(at(7.2, 7.2), 1.3 * s, color);
        }
        Icon::Snapshot => {
            outline(2.0, 4.4, 14.0, 12.8, 1.6);
            line(&[(5.5, 4.4), (6.5, 2.6), (9.5, 2.6), (10.5, 4.4)]);
            p.circle_stroke(at(8.0, 8.6), 2.3 * s, stroke);
        }
        Icon::Speaker => {
            line(&[(2.2, 6.2), (5.0, 6.2), (8.4, 3.2), (8.4, 12.8), (5.0, 9.8), (2.2, 9.8), (2.2, 6.2)]);
            line(&[(10.8, 5.8), (12.0, 8.0), (10.8, 10.2)]);
            line(&[(12.6, 4.2), (14.2, 8.0), (12.6, 11.8)]);
        }
        Icon::Eye => {
            line(&[(1.8, 8.0), (5.0, 4.5), (11.0, 4.5), (14.2, 8.0), (11.0, 11.5), (5.0, 11.5), (1.8, 8.0)]);
            p.circle_stroke(at(8.0, 8.0), 2.0 * s, stroke);
        }
        Icon::Info => {
            p.circle_stroke(at(8.0, 8.0), 5.6 * s, stroke);
            p.circle_filled(at(8.0, 5.2), 0.9 * s, color);
            line(&[(8.0, 7.4), (8.0, 11.2)]);
        }
        Icon::Check => {
            line(&[(3.2, 8.4), (6.4, 11.6), (12.8, 4.8)]);
        }
        Icon::Link => {
            line(&[(6.5, 9.5), (9.5, 6.5)]);
            line(&[(7.0, 12.2), (5.2, 14.0), (2.2, 11.0), (4.0, 9.2)]);
            line(&[(9.0, 3.8), (10.8, 2.0), (13.8, 5.0), (12.0, 6.8)]);
        }
    }
}
