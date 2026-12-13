//! An opening file folder in three moving planes. All measurements are in
//! drawing space. The front pivots about the spine, the pages fan out behind it.
use crate::motion::mix;
use egui::{pos2, vec2, Color32, Mesh, Painter, Pos2, Rect, Shape, Stroke, Vec2};

fn color(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

fn round_rect(r: Rect, radius: f32) -> Vec<Pos2> {
    let mut pts = Vec::with_capacity(36);
    let inner = r.shrink(radius);
    for (i, c) in [inner.right_bottom(), inner.left_bottom(), inner.left_top(), inner.right_top()].into_iter().enumerate() {
        for n in 0..=8 {
            let a = (i as f32 + n as f32 / 8.) * std::f32::consts::FRAC_PI_2;
            pts.push(c + Vec2::angled(a) * radius);
        }
    }
    pts
}

/// Convex sheet with a continuous two-axis colour wash and a fine cut edge.
fn sheet(p: &Painter, project: &impl Fn(Pos2) -> Pos2, rect: Rect, r: f32, colors: [u32; 3], edge: Color32) {
    let mut mesh = Mesh::default();
    let pts = round_rect(rect, r);
    for pt in &pts {
        let uv = (*pt - rect.min) / rect.size();
        let top = mix(color(colors[0]), color(colors[1]), uv.x);
        mesh.colored_vertex(project(*pt), mix(top, color(colors[2]), uv.y));
    }
    for i in 2..pts.len() as u32 {
        mesh.add_triangle(0, i - 1, i);
    }
    p.add(mesh);
    p.add(Shape::closed_line(pts.into_iter().map(project).collect(), Stroke::new(1., edge)));
}

pub(super) fn paint(p: &Painter, center: Pos2, s: f32, enter: f32, hot: f32, lean: f32) {
    let arrive = 1. - enter;
    let origin = center + vec2(-7., -4. + 17. * arrive) * s;
    let world = |p: Pos2| origin + p.to_vec2() * s;
    let at = |x, y| world(pos2(x, y));
    let rect = |x, y, w, h| Rect::from_min_size(pos2(x, y), vec2(w, h));
    let rim = Color32::from_white_alpha(135);
    let light = crate::theme::is_light();
    for i in 0..12 {
        let spread = i as f32;
        let size = vec2(71. + spread * 5., 3. + spread * 1.35) * s;
        let shade = if light { Color32::from_rgba_unmultiplied(12, 75, 73, 4) } else { Color32::from_black_alpha(9) };
        p.add(Shape::ellipse_filled(at(8., 84.), size, shade));
    }
    let spine = |v: Pos2| at(v.x + v.y * 0.095, -0.086 * v.x + v.y);
    sheet(p, &spine, rect(-96., -54., 87., 64.), 13., [0x1AA88D, 0x0F9B8B, 0x006969], rim);
    sheet(p, &spine, rect(-96., -39., 190., 111.), 13., [0x0C907F, 0x087467, 0x024F4F], Color32::from_black_alpha(38));
    // Two reports and a small photo, each rotating around its own lower edge.
    for (i, angle, dx, dy) in [(0, -0.31, -22., -18.), (1, 0.22, 29., -23.), (2, -0.072, 2., -39.)] {
        let a = angle * (1. + hot * 0.42) * enter + lean * 0.045;
        let lift = arrive * 41. - hot * (6. + i as f32 * 4.);
        let project = |v: Pos2| {
            let x = v.x;
            let y = v.y - 46.;
            at(x * a.cos() - y * a.sin() + dx, x * a.sin() + y * a.cos() + dy + 46. + lift)
        };
        let face = match i {
            0 => [0xCEFBEC, 0xAAE9DB, 0x2BB69F],
            1 => [0xC9E6FE, 0xF5FCFF, 0x89B4CE],
            _ => [0xFFFFFF, 0xF9FDFF, 0xDFEDEB],
        };
        let bounds = rect(-59., -53., 118., 103. - arrive * 27.);
        let shade = |v| project(v) + vec2(-2., 2.) * s;
        p.add(Shape::convex_polygon(round_rect(bounds, 9.).into_iter().map(shade).collect(), Color32::from_black_alpha(16), Stroke::NONE));
        sheet(p, &project, bounds, 9., face, Color32::from_rgb(203, 224, 220));
        if i == 2 {
            sheet(p, &project, rect(-43., -37., 32., 6.), 2.9, [0x027768, 0x25B09F, 0x16998D], Color32::TRANSPARENT);
            for (j, w) in [87., 70., 81., 52.].into_iter().enumerate() {
                let y = -20. + 9. * j as f32;
                p.line_segment([project(pos2(-42., y)), project(pos2(w - 42., y))], Stroke::new(3.2 * s, color(0xC4DADD)));
            }
        }
    }
    let face = |v: Pos2| {
        let amount = (71. - v.y) / 98.;
        at(v.x + 7. + amount * (13. + 9. * hot + 4. * lean), v.y - 0.085 * v.x + amount * (hot * 12. + arrive * 18.))
    };
    sheet(p, &face, rect(-96., -25., 192., 98.), 14., [0x27C6AB, 0x0D9589, 0x06695E], Color32::from_black_alpha(21));
    sheet(p, &face, rect(-96., -29., 192., 98.), 14., [0x86F0D8, 0x37D7BE, 0x029480], rim);
    // Fine, curved embossed contours sweep across the pocket.
    for j in 0..10 {
        let y = 25. + j as f32 * 3.25;
        let path = (0..=52)
            .map(|i| {
                let t = i as f32 / 52.;
                face(pos2(-95. + t * 190., y - 10. * t - 18. * (t * 4. + 0.5).cos()))
            })
            .collect();
        p.line(path, Stroke::new(0.85 * s, Color32::from_white_alpha(45)));
    }
    for i in 0..2 {
        let x = -75. + i as f32 * 10.;
        p.circle_filled(face(pos2(x, -10.)), 2.35 * s, Color32::from_white_alpha(205));
    }
    for (x, y, k) in [(-134., -26., 8.), (124., -72., 11.), (142., -48., 4.5), (-105., -73., 3.8)] {
        let center = at(x * (1. + hot * 0.07), y - hot * 5.);
        let size = k * s * enter * (1. + 0.2 * hot);
        let c = color(if light { 0x199D8C } else { 0x7DF3D4 });
        for axis in [Vec2::X, Vec2::Y] {
            let x = axis * size;
            let y = axis.rot90() * size * 0.22;
            p.add(Shape::convex_polygon(vec![center - x, center + y, center + x, center - y], c, Stroke::NONE));
        }
    }
}
