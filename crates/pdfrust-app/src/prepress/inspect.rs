//! The object inspector and the geometry snapping of the measure tools:
//! a thread of their own with one [`InspectCache`] per document (the first
//! question about a page interprets it there; later ones are answered from
//! the recording), and the texts the panel shows for an object.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use pdfrust_core::kurbo::Point;
use pdfrust_scene::Document;
use pdfrust_scene::prepress::{ColorDesc, HitObject, InspectCache, ObjectKind, PaintDesc, SnapIndex};

use super::T;
use crate::l10n::Text;
use super::worker::Wake;

enum Job {
    Hit { doc_gen: u64, doc: Arc<Document>, page: usize, p: Point, tolerance: f64, id: u64 },
    Snap { doc_gen: u64, doc: Arc<Document>, page: usize },
}

impl Job {
    fn doc_gen(&self) -> u64 {
        match self {
            Job::Hit { doc_gen, .. } | Job::Snap { doc_gen, .. } => *doc_gen,
        }
    }
}

pub enum Done {
    /// The objects under `p` (topmost first), or why the page could not be
    /// read.
    Hit { id: u64, page: usize, p: Point, result: Result<Vec<HitObject>, String> },
    Snap { doc_gen: u64, page: usize, result: Result<Arc<SnapIndex>, String> },
}

pub struct InspectWorker {
    tx: Sender<Job>,
    rx: Receiver<Done>,
    dead: std::cell::Cell<bool>,
}

impl InspectWorker {
    pub fn start(wake: Wake) -> Option<Self> {
        let (tx, jobs) = channel::<Job>();
        let (done_tx, rx) = channel::<Done>();
        std::thread::Builder::new()
            .name("pdfrust-inspect".into())
            .spawn(move || {
                let mut cache: Option<(u64, InspectCache)> = None;
                while let Ok(first) = jobs.recv() {
                    // Of a burst, every snap index and the newest question.
                    let mut burst = vec![first];
                    while let Ok(j) = jobs.try_recv() {
                        burst.push(j);
                    }
                    let newest_hit = burst.iter().rposition(|j| matches!(j, Job::Hit { .. }));
                    for (i, job) in burst.into_iter().enumerate() {
                        if matches!(job, Job::Hit { .. }) && Some(i) != newest_hit {
                            continue;
                        }
                        let g = job.doc_gen();
                        if cache.as_ref().is_none_or(|c| c.0 != g) {
                            cache = Some((g, InspectCache::new()));
                        }
                        let c = &mut cache.as_mut().unwrap().1;
                        let done = match job {
                            Job::Hit { doc, page, p, tolerance, id, .. } => {
                                let r = catch_unwind(AssertUnwindSafe(|| doc.objects_at(page, p, tolerance, c)));
                                let result = match r {
                                    Ok(Ok(v)) => Ok(v),
                                    Ok(Err(e)) => Err(e.to_string()),
                                    Err(_) => Err("the page could not be interpreted".into()),
                                };
                                Done::Hit { id, page, p, result }
                            }
                            Job::Snap { doc, page, doc_gen } => {
                                let r = catch_unwind(AssertUnwindSafe(|| doc.snap_index(page, c)));
                                let result = match r {
                                    Ok(Ok(s)) => Ok(s),
                                    Ok(Err(e)) => Err(e.to_string()),
                                    Err(_) => Err("the page could not be interpreted".into()),
                                };
                                Done::Snap { doc_gen, page, result }
                            }
                        };
                        if done.is_err_panic() {
                            // A panic may leave the cache half made.
                            cache = None;
                        }
                        if done_tx.send(done).is_err() {
                            return;
                        }
                        wake();
                    }
                }
            })
            .ok()?;
        Some(Self { tx, rx, dead: std::cell::Cell::new(false) })
    }

    pub fn hit(&self, doc_gen: u64, doc: Arc<Document>, page: usize, p: Point, tolerance: f64, id: u64) {
        if self.tx.send(Job::Hit { doc_gen, doc, page, p, tolerance, id }).is_err() {
            self.dead.set(true);
        }
    }

    pub fn snap(&self, doc_gen: u64, doc: Arc<Document>, page: usize) {
        if self.tx.send(Job::Snap { doc_gen, doc, page }).is_err() {
            self.dead.set(true);
        }
    }

    pub fn poll(&self) -> Vec<Done> {
        let mut out = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(d) => out.push(d),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.dead.set(true);
                    break;
                }
            }
        }
        out
    }

    pub fn is_dead(&self) -> bool {
        self.dead.get()
    }
}

impl Done {
    fn is_err_panic(&self) -> bool {
        matches!(self, Done::Hit { result: Err(e), .. } | Done::Snap { result: Err(e), .. } if e == "the page could not be interpreted")
    }
}

// ------------------------------------------------------------------ texts

/// One line of an object's details.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub key: &'static str,
    pub value: String,
    /// Shown in the warning colour.
    pub warn: bool,
}

pub fn kind_text(k: ObjectKind) -> &'static str {
    match k {
        ObjectKind::Text => T::KText.get(),
        ObjectKind::Fill => T::KFill.get(),
        ObjectKind::Stroke => T::KStroke.get(),
        ObjectKind::Image => T::KImage.get(),
        ObjectKind::ImageMask => T::KImageMask.get(),
        ObjectKind::Shading => T::KShading.get(),
        ObjectKind::Pattern => T::KPattern.get(),
        ObjectKind::Form => T::KForm.get(),
        ObjectKind::Annotation => T::KAnnotation.get(),
    }
}

fn pct(v: f32) -> String {
    format!("{:.0}", (v * 100.0).clamp(-1000.0, 1000.0))
}

/// The values of a colour as people read them: CMYK and tints in percent,
/// RGB in 0..255, others as the file gives them.
pub fn color_values(c: &ColorDesc) -> String {
    let n = c.components.len();
    if !c.colorants.is_empty() && c.colorants.len() == n {
        return c.colorants.iter().zip(&c.components).map(|(name, t)| format!("{name} {} %", pct(*t))).collect::<Vec<_>>().join(", ");
    }
    let cmyk = c.space.contains("CMYK") && n == 4;
    let rgb = c.space.contains("RGB") && n == 3;
    let gray = c.space.contains("Gray") && n == 1;
    if cmyk {
        let v: Vec<String> = c.components.iter().map(|v| pct(*v)).collect();
        format!("C {} · M {} · Y {} · K {} %", v[0], v[1], v[2], v[3])
    } else if rgb {
        let v: Vec<String> = c.components.iter().map(|v| format!("{:.0}", (v * 255.0).clamp(0.0, 255.0))).collect();
        format!("R {} · G {} · B {}", v[0], v[1], v[2])
    } else if gray {
        // Gray 0 is black: shown as the black it prints.
        format!("K {} %", pct(1.0 - c.components[0]))
    } else {
        c.components.iter().map(|v| crate::l10n::num(*v as f64, 3)).collect::<Vec<_>>().join(" ")
    }
}

/// The colour space line: its name, the ICC profile, the alternate.
pub fn color_space(c: &ColorDesc) -> String {
    let mut s = c.space.clone();
    if let Some(d) = &c.icc_description {
        s.push_str(&format!(" ({d})"));
    }
    if let Some(a) = &c.alternate {
        s.push_str(&format!(" → {a}"));
    }
    s
}

pub fn paint_text(p: &PaintDesc) -> String {
    match p {
        PaintDesc::Color(c) => format!("{} · {}", color_space(c), color_values(c)),
        PaintDesc::Shading { space, colorants } => {
            let mut s = T::DShading.fill(&[space]);
            if !colorants.is_empty() {
                s.push_str(&format!(" ({})", colorants.join(", ")));
            }
            s
        }
        PaintDesc::Tiling => T::DTiling.get().to_owned(),
    }
}

/// The paint's swatch colour (sRGB), if it is a plain colour.
pub fn swatch(p: Option<&PaintDesc>) -> Option<[u8; 3]> {
    match p? {
        PaintDesc::Color(c) => Some(c.rgb),
        _ => None,
    }
}

/// The lowest effective resolution of an image placement.
pub fn image_ppi(o: &HitObject) -> Option<f64> {
    o.image.as_ref().map(|i| i.ppi.0.min(i.ppi.1))
}

/// One line for the list: what it is and its main property.
pub fn summary(o: &HitObject) -> String {
    let kind = kind_text(o.kind);
    let extra = match o.kind {
        ObjectKind::Text => o.font.as_ref().map(|f| {
            let name = f.name.clone().unwrap_or_else(|| "?".into());
            format!("{name} {} pt", crate::l10n::num(f.size, 1))
        }),
        ObjectKind::Image | ObjectKind::ImageMask => image_ppi(o).map(|p| T::IPpi.fill(&[&format!("{p:.0}")])),
        ObjectKind::Annotation => o.annotation.clone(),
        _ => None,
    }
    .or_else(|| match o.fill.as_ref().or(o.stroke.as_ref()) {
        Some(PaintDesc::Color(c)) => Some(c.space.clone()),
        Some(p) => Some(paint_text(p)),
        None => None,
    });
    match extra {
        Some(e) => format!("{kind} · {e}"),
        None => kind.to_owned(),
    }
}

/// Every detail of an object, for the expanded row and "Copy details".
pub fn rows(o: &HitObject, min_ppi: f64) -> Vec<Row> {
    let mut out = Vec::new();
    let mut row = |key: &'static str, value: String, warn: bool| out.push(Row { key, value, warn });
    if let Some(t) = o.text.as_ref().filter(|t| !t.trim().is_empty()) {
        let mut s: String = t.chars().take(80).collect();
        if t.chars().count() > 80 {
            s.push('…');
        }
        row(T::DText.get(), s, false);
    }
    if let Some(f) = &o.fill {
        row(T::DFill.get(), paint_text(f), false);
    }
    if let Some(s) = &o.stroke {
        row(T::DStroke.get(), paint_text(s), false);
    }
    if let Some(w) = o.line_width {
        row(T::DLineWidth.get(), format!("{} pt", crate::l10n::num(w, 3)), w < 0.25);
    }
    let op = &o.overprint;
    let op_text = if op.on {
        let mut s = format!("{} ({})", T::DOn.get(), if op.effective { T::DEffective.get() } else { T::DNoEffect.get() });
        if op.mode1 {
            s.push_str(", OPM 1");
        }
        s
    } else {
        T::DOff.get().to_owned()
    };
    row(T::DOverprint.get(), op_text, op.on && op.effective);
    let blend = format!("{:?}", o.blend_mode);
    row(T::DBlend.get(), format!("{blend}, {} %", pct(o.opacity)), o.blend_mode != Default::default() || o.opacity < 1.0);
    if o.soft_mask {
        row(T::DSoftMask.get(), T::DYes.get().to_owned(), true);
    }
    if let Some(f) = &o.font {
        let mut parts = vec![f.name.clone().unwrap_or_else(|| "?".into())];
        parts.extend(f.subtype.clone());
        let embedded = match (f.embedded, f.subset) {
            (Some(true), Some(true)) => Some((T::IEmbeddedSubset.get(), false)),
            (Some(true), _) => Some((T::IEmbedded.get(), false)),
            (Some(false), _) => Some((T::INotEmbedded.get(), true)),
            (None, _) => None,
        };
        let warn = embedded.is_some_and(|e| e.1);
        if let Some((e, _)) = embedded {
            parts.push(e.to_owned());
        }
        parts.push(format!("{} pt", crate::l10n::num(f.size, 2)));
        if !f.exact {
            parts.push("?".into());
        }
        row(T::DFont.get(), parts.join(" · "), warn);
    }
    if let Some(i) = &o.image {
        row(T::DImage.get(), T::DPixels.fill(&[&i.pixels.0, &i.pixels.1]), false);
        let (px, py) = i.ppi;
        let ppi = if (px - py).abs() < 0.5 { format!("{px:.0} ppi") } else { format!("{px:.0} × {py:.0} ppi") };
        row(T::DPpi.get(), ppi, px.min(py) < min_ppi);
        let mut cs = i.color_space.clone();
        if let Some(b) = i.bits {
            cs.push_str(&format!(", {b} bit"));
        }
        if !i.filters.is_empty() {
            cs.push_str(&format!(", {}", i.filters.join(" + ")));
        }
        if i.soft_mask || i.mask {
            cs.push_str(", mask");
        }
        row(T::ISpaces.get(), cs, false);
    }
    if !o.layers.is_empty() {
        row(T::DLayer.get(), o.layers.join(" › "), false);
    }
    for g in &o.groups {
        let mut parts: Vec<String> = Vec::new();
        if g.isolated {
            parts.push(T::DIsolated.get().into());
        }
        if g.knockout {
            parts.push(T::DKnockout.get().into());
        }
        parts.extend(g.color_space.clone());
        parts.push(format!("{:?} {} %", g.blend_mode, pct(g.opacity)));
        if g.soft_mask {
            parts.push(T::DSoftMask.get().to_lowercase());
        }
        row(T::DGroup.get(), parts.join(", "), g.color_space.as_deref().is_some_and(|s| s.contains("RGB")));
    }
    if let Some(a) = &o.annotation {
        row(T::KAnnotation.get(), a.clone(), false);
    }
    let b = o.bbox;
    let mm = |v: f64| crate::l10n::num(v * super::measure::MM_PER_PT, 1);
    let bbox = T::DBox.fill(&[&mm(b.x0), &mm(b.y0), &mm(b.width()), &mm(b.height())]);
    row(T::DBounds.get(), if o.approximate { format!("{bbox} ({})", T::DApprox.get()) } else { bbox }, false);
    out
}

/// The details as text ("Copy details").
pub fn details_text(o: &HitObject, min_ppi: f64) -> String {
    let mut s = summary(o);
    s.push('\n');
    for r in rows(o, min_ppi) {
        s.push_str(&format!("{}: {}\n", r.key, r.value));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_scene::prepress::{FontDesc, GroupDesc, ImageDesc, OverprintDesc};

    fn object() -> HitObject {
        HitObject {
            order: 3,
            kind: ObjectKind::Text,
            bbox: pdfrust_core::kurbo::Rect::new(72.0, 72.0, 144.0, 84.0),
            fill: Some(PaintDesc::Color(ColorDesc {
                space: "Separation".into(),
                components: vec![0.4],
                colorants: vec!["PANTONE 185 C".into()],
                alternate: Some("DeviceCMYK".into()),
                icc_description: None,
                rgb: [230, 30, 50],
            })),
            stroke: None,
            line_width: None,
            overprint: OverprintDesc { on: true, mode1: true, effective: true },
            blend_mode: Default::default(),
            opacity: 1.0,
            soft_mask: false,
            font: Some(FontDesc { name: Some("Helvetica".into()), subtype: Some("Type1".into()), embedded: Some(false), subset: Some(false), size: 12.0, exact: true }),
            text: Some("Hello".into()),
            image: None,
            layers: vec!["Print".into(), "Text".into()],
            groups: vec![GroupDesc { isolated: true, knockout: false, color_space: Some("DeviceRGB".into()), opacity: 0.5, blend_mode: Default::default(), soft_mask: false }],
            annotation: None,
            approximate: false,
        }
    }

    #[test]
    fn details_name_spots_overprint_fonts_and_groups() {
        crate::l10n::set_lang(crate::l10n::Lang::En);
        let o = object();
        assert_eq!(summary(&o), "Text · Helvetica 12.0 pt");
        let r = rows(&o, 150.0);
        let get = |k: &str| r.iter().find(|r| r.key == k).unwrap_or_else(|| panic!("no {k} in {r:?}"));
        assert_eq!(get("Fill").value, "Separation → DeviceCMYK · PANTONE 185 C 40 %");
        assert!(get("Overprint").value.contains("effective") && get("Overprint").warn);
        let font = get("Font");
        assert!(font.value.contains("Helvetica") && font.value.contains("not embedded") && font.warn);
        assert!(get("Layer").value == "Print › Text");
        assert!(get("Group").warn, "blending in RGB is flagged");
        let t = details_text(&o, 150.0);
        assert!(t.starts_with("Text · Helvetica") && t.contains("Fill: Separation"));
    }

    #[test]
    fn colours_and_low_resolution_images() {
        crate::l10n::set_lang(crate::l10n::Lang::En);
        let c = |space: &str, v: Vec<f32>| ColorDesc { space: space.into(), components: v, colorants: vec![], alternate: None, icc_description: None, rgb: [0; 3] };
        assert_eq!(color_values(&c("DeviceCMYK", vec![0.0, 1.0, 0.5, 0.2])), "C 0 · M 100 · Y 50 · K 20 %");
        assert_eq!(color_values(&c("DeviceRGB", vec![1.0, 0.0, 0.5])), "R 255 · G 0 · B 128");
        assert_eq!(color_values(&c("DeviceGray", vec![0.0])), "K 100 %");
        let mut o = object();
        o.kind = ObjectKind::Image;
        o.font = None;
        o.image = Some(ImageDesc {
            pixels: (600, 400),
            ppi: (100.0, 100.4),
            bits: Some(8),
            color_space: "DeviceRGB".into(),
            filters: vec!["DCTDecode".into()],
            interpolate: false,
            soft_mask: false,
            mask: false,
            stencil: false,
        });
        assert_eq!(summary(&o), "Image · 100 ppi");
        let r = rows(&o, 150.0);
        let ppi = r.iter().find(|r| r.key == T::DPpi.get()).unwrap();
        assert!(ppi.warn && ppi.value == "100 ppi");
        assert!(!rows(&o, 72.0).iter().find(|r| r.key == T::DPpi.get()).unwrap().warn);
        assert!(r.iter().any(|r| r.value == "600 × 400 px"));
    }
}
