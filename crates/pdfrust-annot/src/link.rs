//! Link annotations: made, changed and removed; a destination in the
//! document (a page with a fit) or a URI, with a border.

use pdfrust_core::kurbo::{Point, Rect};

use crate::draw::Pen;
use crate::model::{color_obj, Annotation, Border, BorderStyle, Built, Rd, Shape};
use crate::obj::{Dict, Id, Obj};
use crate::session::{EditSession, PageGeo};

/// How the page of a link's destination is shown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fit {
    /// The whole page (`/Fit`).
    Page,
    /// The page's width, `top` (page space of that page) at the top (`/FitH`).
    Width { top: f64 },
    /// `at` (page space) at the upper left, at `zoom` (`None`: unchanged)
    /// (`/XYZ`).
    Xyz { at: Point, zoom: Option<f64> },
}

/// Where a link goes.
#[derive(Debug, Clone, PartialEq)]
pub enum LinkTarget {
    Page { page: usize, fit: Fit },
    Uri(String),
}

/// The highlighting of a link when clicked (`/H`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LinkHighlight {
    None,
    #[default]
    Invert,
    Outline,
    Push,
}

/// A link's border.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinkStyle {
    /// Points; 0: no border.
    pub width: f64,
    pub color: [f32; 3],
    pub dashed: bool,
    pub highlight: LinkHighlight,
}

impl Default for LinkStyle {
    fn default() -> Self {
        LinkStyle { width: 0.0, color: [0.0, 0.0, 1.0], dashed: false, highlight: LinkHighlight::Invert }
    }
}

pub(crate) fn read_target(s: &EditSession, r: &Rd<'_>) -> Option<LinkTarget> {
    let dest_of = |o: Obj| -> Option<LinkTarget> {
        let Obj::Array(a) = o else { return None };
        let pid = a.first()?.as_ref_id()?;
        let page = (0..s.page_count()).find(|&i| s.page(i).is_some_and(|g| g.id == pid))?;
        let geo = *s.page(page)?;
        let kind = match a.get(1) {
            Some(Obj::Name(n)) => n.clone(),
            _ => b"Fit".to_vec(),
        };
        let n = |i: usize| a.get(i).and_then(|o| o.as_f64());
        let fit = match kind.as_slice() {
            b"FitH" | b"FitBH" => Fit::Width { top: (geo.to_page * Point::new(0.0, n(2).unwrap_or(0.0))).y },
            b"XYZ" => {
                let p = geo.to_page * Point::new(n(2).unwrap_or(0.0), n(3).unwrap_or(0.0));
                Fit::Xyz { at: p, zoom: n(4).filter(|z| *z > 0.0) }
            }
            _ => Fit::Page,
        };
        Some(LinkTarget::Page { page, fit })
    };
    if let Some(d) = r.obj("Dest") {
        return dest_of(d);
    }
    let a = r.dict("A")?;
    let ar = Rd { s, d: &a };
    match ar.name("S").as_deref() {
        Some("URI") => match ar.obj("URI") {
            Some(Obj::Str(u)) => Some(LinkTarget::Uri(String::from_utf8_lossy(&u).into_owned())),
            _ => None,
        },
        Some("GoTo") => ar.obj("D").and_then(dest_of),
        _ => None,
    }
}

pub(crate) fn read_style(r: &Rd<'_>, border: &Border) -> LinkStyle {
    let highlight = match r.name("H").as_deref() {
        Some("N") => LinkHighlight::None,
        Some("O") => LinkHighlight::Outline,
        Some("P") => LinkHighlight::Push,
        _ => LinkHighlight::Invert,
    };
    // A link without /BS and /Border has a 1 point border by default; most
    // writers say 0.
    let width = if r.d.get("BS").is_none() && r.d.get("Border").is_none() { 0.0 } else { border.width };
    LinkStyle { width, color: r.color("C").unwrap_or([0.0, 0.0, 1.0]), dashed: border.style == BorderStyle::Dashed, highlight }
}

pub(crate) fn write_link(s: &EditSession, d: &mut Dict, a: &Annotation) -> Result<(), String> {
    if let Some(t) = &a.link {
        d.remove("Dest");
        d.remove("A");
        match t {
            LinkTarget::Uri(u) => {
                d.set("A", Obj::Dict(Dict::new().with("Type", Obj::name("Action")).with("S", Obj::name("URI")).with("URI", Obj::Str(u.as_bytes().to_vec()))))
            }
            LinkTarget::Page { page, fit } => {
                let geo = *s.page(*page).ok_or("the link's page is out of range")?;
                let mut dest = vec![Obj::reference(geo.id)];
                match fit {
                    Fit::Page => dest.push(Obj::name("Fit")),
                    Fit::Width { top } => {
                        let u = geo.to_user(Point::new(0.0, *top));
                        dest.extend([Obj::name("FitH"), Obj::num((u.y * 100.0).round() / 100.0)]);
                    }
                    Fit::Xyz { at, zoom } => {
                        let u = geo.to_user(*at);
                        dest.extend([
                            Obj::name("XYZ"),
                            Obj::num((u.x * 100.0).round() / 100.0),
                            Obj::num((u.y * 100.0).round() / 100.0),
                            zoom.map_or(Obj::Null, Obj::num),
                        ]);
                    }
                }
                d.set("Dest", Obj::Array(dest));
            }
        }
    }
    if let Some(st) = &a.link_style {
        let unit = s.page(a.page).map_or(1.0, |g| g.unit);
        let w = st.width / unit;
        let mut bs = Dict::new().with("Type", Obj::name("Border")).with("W", Obj::num(w)).with("S", Obj::name(if st.dashed { "D" } else { "S" }));
        if st.dashed {
            bs.set("D", Obj::nums(&[3.0 / unit]));
        }
        d.set("BS", Obj::Dict(bs));
        d.set("Border", Obj::nums(&[0.0, 0.0, w]));
        d.set("C", color_obj(Some(st.color)));
        d.set(
            "H",
            Obj::name(match st.highlight {
                LinkHighlight::None => "N",
                LinkHighlight::Invert => "I",
                LinkHighlight::Outline => "O",
                LinkHighlight::Push => "P",
            }),
        );
    }
    Ok(())
}

pub(crate) fn ap_link(a: &Annotation, geo: &PageGeo) -> Result<Built, String> {
    let inner = match &a.shape {
        Shape::Box { inner } => *inner,
        _ => a.rect,
    };
    let user = geo.to_page.inverse().transform_rect_bbox(inner);
    let st = a.link_style.unwrap_or_default();
    let w = st.width / geo.unit;
    let mut p = Pen::new();
    if w > 0.0 {
        p.rgb(st.color, true).width(w);
        if st.dashed {
            p.dash(&[3.0 / geo.unit]);
        }
        p.rect(user.inflate(-w * 0.5, -w * 0.5)).stroke();
    }
    Ok(Built::new(p.s, user, user, a.opacity))
}

impl EditSession {
    /// A link over `rect` (page space).
    pub fn add_link(&mut self, page: usize, rect: Rect, target: &LinkTarget, style: &LinkStyle) -> Result<Id, String> {
        self.check_annotate()?;
        let geo = *self.page_count_check(page)?;
        let r = geo.to_page.inverse().transform_rect_bbox(Rect::from_points(Point::new(rect.x0, rect.y0), Point::new(rect.x1, rect.y1)));
        let mut d = Dict::new()
            .with("Type", Obj::name("Annot"))
            .with("Subtype", Obj::name("Link"))
            .with("Rect", Obj::nums(&[r.x0, r.y0, r.x1, r.y1]))
            .with("P", Obj::reference(geo.id))
            .with("F", Obj::Int(crate::annot::flags::PRINT))
            .with("M", Obj::text(&crate::incr::pdf_date_now()));
        self.seq += 1;
        d.set("NM", Obj::text(&format!("pdfrust-link-{}", self.seq)));
        let mut probe = crate::shapes::dummy_annotation();
        probe.page = page;
        probe.link = Some(target.clone());
        probe.link_style = Some(*style);
        write_link(self, &mut d, &probe)?;
        self.insert_and_draw(page, d)
    }

    /// The links of `page` with their targets.
    pub fn links(&self, page: usize) -> Vec<Annotation> {
        self.list_annotations(page).into_iter().filter(|a| a.subtype == crate::model::Subtype::Link).collect()
    }
}
