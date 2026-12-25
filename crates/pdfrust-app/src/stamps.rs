//! Stamps and Fill & Sign: the stamp flyout (the 14 standard stamps with
//! their labels in the interface language, the dynamic stamp with the
//! author and the date, a stamp from an image or from the first page of a
//! PDF), the operations they make, the saved signatures (kept in the data
//! folder, `signatures.bin`, unless history is off or settings are not
//! kept in this run) and the pad a signature is drawn in.

use std::path::PathBuf;
use std::sync::Arc;

use egui::{Button, Color32, CornerRadius, FontId, RichText, Sense, Stroke, StrokeKind, Vec2};
use pdfrust_annot::{AnnotOp, DateStyle, SignatureBlob, StampName, StampSpec, StampTime};
use pdfrust_core::kurbo::{Point, Rect};

use crate::annot_text::T;
use crate::edit::EditAction;
use crate::l10n::Text;
use crate::theme::{ACCENT, ON_ACCENT, TEXT, TEXT_DIM};

/// The stamp the stamp tool places.
#[derive(Debug, Clone, PartialEq)]
pub enum StampChoice {
    /// A standard stamp; `dynamic`: with the author, date and time.
    Standard { name: StampName, dynamic: bool },
    /// A PNG or JPEG image.
    Image(Arc<Vec<u8>>),
    /// The first page of a PDF.
    Pdf(Arc<Vec<u8>>),
}

impl Default for StampChoice {
    fn default() -> Self {
        StampChoice::Standard { name: StampName::Approved, dynamic: false }
    }
}

/// The label of a standard stamp in the interface language.
pub fn label(n: StampName) -> &'static str {
    match n {
        StampName::Approved => T::StampApproved.get(),
        StampName::Draft => T::StampDraft.get(),
        StampName::Confidential => T::StampConfidential.get(),
        StampName::Final => T::StampFinal.get(),
        StampName::NotApproved => T::StampNotApproved.get(),
        StampName::Expired => T::StampExpired.get(),
        StampName::ForComment => T::StampForComment.get(),
        StampName::ForPublicRelease => T::StampForPublicRelease.get(),
        StampName::NotForPublicRelease => T::StampNotForPublicRelease.get(),
        StampName::Experimental => T::StampExperimental.get(),
        StampName::AsIs => T::StampAsIs.get(),
        StampName::Sold => T::StampSold.get(),
        StampName::Departmental => T::StampDepartmental.get(),
        StampName::TopSecret => T::StampTopSecret.get(),
    }
}

/// What the toolbar says the stamp tool places.
pub fn choice_label(c: &StampChoice) -> String {
    match c {
        StampChoice::Standard { name, dynamic: false } => label(*name).to_owned(),
        StampChoice::Standard { name, dynamic: true } => format!("{} · {}", label(*name), T::StampDynamicShort.get()),
        StampChoice::Image(_) => T::StampImage.get().to_owned(),
        StampChoice::Pdf(_) => T::StampPdf.get().to_owned(),
    }
}

/// Now, in the local time zone.
pub fn local_now() -> StampTime {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    StampTime::from_unix(secs, (pdfrust_sign::time::local_offset(secs) / 60) as i32)
}

fn date_style() -> DateStyle {
    match crate::l10n::lang() {
        crate::l10n::Lang::Hr => DateStyle::Croatian,
        crate::l10n::Lang::En => DateStyle::English,
    }
}

/// The stamp placed by a drag from `from` to `to` (a click: the stamp's
/// own size there). `time`: for a dynamic stamp.
pub fn stamp_op(c: &StampChoice, page: usize, from: Point, to: Point, min: f64, author: &str, opacity: f32, time: &StampTime) -> AnnotOp {
    let rect = crate::annot_tools::drag_box(from, to, min);
    match c {
        StampChoice::Standard { name, dynamic } => {
            let mut spec =
                if *dynamic { StampSpec::dynamic(page, from, *name, author, time, date_style()) } else { StampSpec::new(page, from, *name) };
            if let Some(r) = rect {
                spec.rect = r;
            }
            spec.label = Some(label(*name).to_owned());
            spec.opacity = opacity;
            AnnotOp::Stamp(spec)
        }
        StampChoice::Image(bytes) => {
            AnnotOp::Image { page, rect: crate::annot_tools::image_rect(from, to, min), image: bytes.clone(), name: None }
        }
        StampChoice::Pdf(bytes) => {
            let r = rect.unwrap_or_else(|| Rect::new(from.x - 100.0, from.y, from.x + 100.0, from.y));
            AnnotOp::PdfStamp { page, rect: r, pdf: bytes.clone() }
        }
    }
}

// ------------------------------------------------------------ signatures

const MAGIC: &[u8] = b"PDFRUST-SIGS\x01";

/// The saved signatures as the file holds them.
pub fn encode(list: &[SignatureBlob]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&(list.len() as u32).to_le_bytes());
    for s in list {
        let b = s.to_bytes();
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(&b);
    }
    out
}

/// The signatures of a file (what cannot be read is left out).
pub fn decode(b: &[u8]) -> Vec<SignatureBlob> {
    let Some(mut rest) = b.strip_prefix(MAGIC) else { return Vec::new() };
    let mut take = |n: usize| -> Option<&[u8]> {
        if rest.len() < n {
            return None;
        }
        let (a, r) = rest.split_at(n);
        rest = r;
        Some(a)
    };
    let Some(n) = take(4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]) as usize) else { return Vec::new() };
    let mut out = Vec::new();
    for _ in 0..n.min(64) {
        let Some(len) = take(4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]) as usize) else { break };
        let Some(blob) = take(len) else { break };
        if let Ok(s) = SignatureBlob::from_bytes(blob) {
            out.push(s);
        }
    }
    out
}

/// Where signatures are kept (`None`: they are not, this run).
fn file() -> Option<PathBuf> {
    if crate::startup::history_off() || !crate::settings::persists() {
        return None;
    }
    Some(crate::previews::data_root()?.join("signatures.bin"))
}

/// Whether saved signatures outlive this run.
pub fn kept() -> bool {
    file().is_some()
}

pub fn load() -> Vec<SignatureBlob> {
    file().and_then(|f| std::fs::read(f).ok()).map(|b| decode(&b)).unwrap_or_default()
}

/// The saved signatures of this run: one list for every tab and for the
/// signing dialog (read from the file on first use).
static SAVED: std::sync::Mutex<Option<Vec<SignatureBlob>>> = std::sync::Mutex::new(None);

/// The saved signatures (Fill & Sign), as every tab sees them.
pub fn saved() -> Vec<SignatureBlob> {
    SAVED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(load).clone()
}

/// Make `list` the saved signatures: in this run (every tab) and in the
/// file (unless history is off).
pub fn store(list: &[SignatureBlob]) {
    *SAVED.lock().unwrap_or_else(|e| e.into_inner()) = Some(list.to_vec());
    write_file(list);
}

/// A saved signature as a PNG or JPEG image (what a visible digital
/// signature shows): an image as it is, drawn strokes in black on a
/// transparent background `height` pixels high.
pub fn signature_image(s: &SignatureBlob, height: u32) -> Option<Vec<u8>> {
    match s {
        SignatureBlob::Image(b) => Some(b.as_ref().clone()),
        SignatureBlob::Ink { strokes, width, aspect } => {
            let h = height.clamp(16, 1024);
            let w = ((f64::from(h) * aspect.clamp(0.05, 20.0)).round() as u32).clamp(16, 4096);
            let mut rgba = vec![0u8; (w * h * 4) as usize];
            let (fw, fh) = (f64::from(w), f64::from(h));
            let r = (width * fh * 0.5).max(0.8);
            for st in strokes {
                let pts: Vec<(f64, f64)> = st.iter().map(|p| (p.x * fw, p.y * fh)).collect();
                let segs: Vec<((f64, f64), (f64, f64))> = match pts.len() {
                    0 => continue,
                    1 => vec![(pts[0], pts[0])],
                    _ => pts.windows(2).map(|s| (s[0], s[1])).collect(),
                };
                for (a, b) in segs {
                    let (x0, x1) = ((a.0.min(b.0) - r - 1.0).max(0.0) as u32, ((a.0.max(b.0) + r + 1.0).min(fw - 1.0)).max(0.0) as u32);
                    let (y0, y1) = ((a.1.min(b.1) - r - 1.0).max(0.0) as u32, ((a.1.max(b.1) + r + 1.0).min(fh - 1.0)).max(0.0) as u32);
                    for y in y0..=y1 {
                        for x in x0..=x1 {
                            let (px, py) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                            let len2 = dx * dx + dy * dy;
                            let t = if len2 > 0.0 { (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
                            let d = ((px - a.0 - t * dx).powi(2) + (py - a.1 - t * dy).powi(2)).sqrt();
                            // Anti-aliased edge, one pixel wide.
                            let cover = (r + 0.5 - d).clamp(0.0, 1.0);
                            let i = ((y * w + x) * 4 + 3) as usize;
                            rgba[i] = rgba[i].max((cover * 255.0) as u8);
                        }
                    }
                }
            }
            crate::previews::encode(w, h, &rgba).ok()
        }
    }
}

fn write_file(list: &[SignatureBlob]) {
    let Some(path) = file() else { return };
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if list.is_empty() {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        std::fs::write(&tmp, encode(list))?;
        std::fs::rename(&tmp, &path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    };
    if let Err(e) = write() {
        log::warn!("could not save the signatures: {e}");
    }
}

/// The pad a signature is drawn in: strokes in pad points (x right, y down).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pad {
    pub strokes: Vec<Vec<[f32; 2]>>,
}

/// Size of the drawing area, points.
const PAD: Vec2 = Vec2::new(420.0, 150.0);

/// Pad strokes as page-space-like points for `SignatureBlob::from_strokes`.
pub fn pad_points(strokes: &[Vec<[f32; 2]>]) -> Vec<Vec<Point>> {
    strokes.iter().filter(|s| !s.is_empty()).map(|s| s.iter().map(|p| Point::new(p[0] as f64, p[1] as f64)).collect()).collect()
}

/// The pad (a modal dialog). Sends `SignatureSave`, `SignatureImage` or
/// `SignaturePadClose`.
pub fn pad(ctx: &egui::Context, pad: &mut Pad, frame: egui::Frame, act: &mut dyn FnMut(EditAction)) {
    let r = egui::Modal::new(egui::Id::unique("pdfrust-signature-pad")).frame(frame).show(ctx, |ui| {
        ui.set_width(PAD.x);
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.label(RichText::new(T::SigPadTitle.get()).size(crate::theme::SUBTITLE).color(*TEXT));
        ui.label(RichText::new(T::SigPadHint.get()).color(*TEXT_DIM));
        let (rect, resp) = ui.allocate_exact_size(PAD, Sense::drag());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, CornerRadius::same(6), Color32::WHITE);
        p.rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, crate::theme::POPUP_EDGE), StrokeKind::Inside);
        let base = rect.bottom() - 34.0;
        p.line_segment([egui::pos2(rect.left() + 24.0, base), egui::pos2(rect.right() - 24.0, base)], Stroke::new(1.0, Color32::from_gray(200)));
        p.text(egui::pos2(rect.left() + 14.0, base - 2.0), egui::Align2::LEFT_BOTTOM, "×", FontId::proportional(crate::theme::BODY), Color32::from_gray(170));
        if let Some(pos) = resp.interact_pointer_pos() {
            let q = [pos.x - rect.left(), pos.y - rect.top()];
            if resp.drag_started() || pad.strokes.is_empty() {
                pad.strokes.push(vec![q]);
            } else if let Some(s) = pad.strokes.last_mut() {
                if s.last().is_none_or(|l| (l[0] - q[0]).hypot(l[1] - q[1]) >= 1.0) {
                    s.push(q);
                }
            }
        }
        if resp.drag_stopped() {
            // A tap is a dot.
            if let Some(s) = pad.strokes.last_mut() {
                if s.len() == 1 {
                    let d = s[0];
                    s.push([d[0] + 0.8, d[1] + 0.8]);
                }
            }
        }
        let ink = Color32::from_rgb(13, 31, 115);
        for s in &pad.strokes {
            let pts: Vec<egui::Pos2> = s.iter().map(|q| egui::pos2(rect.left() + q[0], rect.top() + q[1])).collect();
            p.add(egui::Shape::line(pts, Stroke::new(2.2, ink)));
        }
        let mut answer = None;
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui.button(T::SigClear.get()).clicked() {
                pad.strokes.clear();
            }
            if ui.button(T::SigFromImage.get()).clicked() {
                answer = Some(EditAction::SignatureImage);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let ok = Button::new(RichText::new(T::SigSave.get()).color(*ON_ACCENT)).fill(*ACCENT).stroke(Stroke::NONE);
                if ui.add_enabled(pad.strokes.iter().any(|s| s.len() > 1), ok).clicked() {
                    answer = Some(EditAction::SignatureSave(pad.strokes.clone()));
                }
                if ui.button(crate::edit::text::T::PromptCancel.get()).clicked() {
                    answer = Some(EditAction::SignaturePadClose);
                }
            });
        });
        if !kept() {
            ui.label(RichText::new(T::SigNotKept.get()).size(crate::theme::CAPTION).color(*TEXT_DIM));
        }
        answer
    });
    match r.inner {
        Some(a) => act(a),
        None if r.should_close() => act(EditAction::SignaturePadClose),
        None => {}
    }
}

/// A small drawing of a signature into `rect`.
pub fn paint_signature(p: &egui::Painter, rect: egui::Rect, s: &SignatureBlob, color: Color32) {
    match s {
        SignatureBlob::Ink { strokes, aspect, .. } => {
            let aspect = if aspect.is_finite() && *aspect > 0.0 { *aspect as f32 } else { 3.0 };
            let (w, h) = if rect.width() / rect.height() > aspect { (rect.height() * aspect, rect.height()) } else { (rect.width(), rect.width() / aspect) };
            let o = rect.center() - Vec2::new(w, h) * 0.5;
            for st in strokes {
                let pts: Vec<egui::Pos2> = st.iter().map(|q| egui::pos2(o.x + q.x as f32 * w, o.y + q.y as f32 * h)).collect();
                p.add(egui::Shape::line(pts, Stroke::new(1.3, color)));
            }
        }
        SignatureBlob::Image(_) => {
            p.text(rect.center(), egui::Align2::CENTER_CENTER, T::SigImage.get(), FontId::proportional(crate::theme::LABEL), color);
        }
    }
}

/// The signature flyout: saved signatures, a new one.
pub fn signature_menu(ui: &mut egui::Ui, list: &[SignatureBlob], current: Option<usize>, act: &mut dyn FnMut(EditAction)) {
    ui.set_min_width(240.0);
    if list.is_empty() {
        ui.label(RichText::new(T::SigNone.get()).color(*TEXT_DIM));
    }
    for (i, s) in list.iter().enumerate() {
        ui.horizontal(|ui| {
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(190.0, 40.0), Sense::click());
            let on = current == Some(i);
            if on || resp.hovered() {
                ui.painter().rect_filled(rect, CornerRadius::same(6), if on { *crate::theme::ACCENT_SOFT } else { *crate::theme::HOVER });
            }
            paint_signature(ui.painter(), rect.shrink(5.0), s, *TEXT);
            if resp.on_hover_text(T::TipSigPlace.get()).clicked() {
                act(EditAction::SignaturePick(i));
                ui.close();
            }
            if ui.add(Button::new("×").frame(false)).on_hover_text(T::TipSigForget.get()).clicked() {
                act(EditAction::SignatureForget(i));
            }
        });
    }
    ui.separator();
    if ui.button(T::SigDrawNew.get()).clicked() {
        act(EditAction::SignaturePad);
        ui.close();
    }
    if ui.button(T::SigFromImage.get()).clicked() {
        act(EditAction::SignatureImage);
        ui.close();
    }
    if !kept() {
        ui.label(RichText::new(T::SigNotKept.get()).size(crate::theme::CAPTION).color(*TEXT_DIM));
    }
}

/// A small picture of a standard stamp into `rect`.
fn paint_stamp(p: &egui::Painter, rect: egui::Rect, n: StampName) {
    let c = crate::annot_props::color32(n.color());
    p.rect_stroke(rect.shrink(1.0), CornerRadius::same(4), Stroke::new(1.4, c), StrokeKind::Inside);
    p.text(rect.center(), egui::Align2::CENTER_CENTER, label(n).to_uppercase(), FontId::proportional(crate::theme::CAPTION), c);
}

/// The stamp flyout.
pub fn stamp_menu(ui: &mut egui::Ui, current: &StampChoice, act: &mut dyn FnMut(EditAction)) {
    ui.set_min_width(250.0);
    let mut dynamic = matches!(current, StampChoice::Standard { dynamic: true, .. });
    if ui.checkbox(&mut dynamic, T::StampDynamic.get()).on_hover_text(T::TipStampDynamic.get()).changed() {
        let name = match current {
            StampChoice::Standard { name, .. } => *name,
            _ => StampName::Approved,
        };
        act(EditAction::Stamp(StampChoice::Standard { name, dynamic }));
    }
    ui.add_space(2.0);
    let h = crate::toolkit::list_height(ui.ctx(), 0.55, 360.0, 560.0);
    crate::toolkit::scroll(ui, "pdfrust-stamp-gallery", h, |ui| {
        for n in StampName::ALL {
            let on = matches!(current, StampChoice::Standard { name, .. } if *name == n);
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(236.0, 30.0), Sense::click());
            if on || resp.hovered() {
                ui.painter().rect_filled(rect, CornerRadius::same(6), if on { *crate::theme::ACCENT_SOFT } else { *crate::theme::HOVER });
            }
            paint_stamp(ui.painter(), egui::Rect::from_min_size(rect.min + Vec2::new(6.0, 4.0), Vec2::new(224.0, 22.0)), n);
            if resp.clicked() {
                act(EditAction::Stamp(StampChoice::Standard { name: n, dynamic }));
                ui.close();
            }
        }
    });
    ui.separator();
    if ui.add(Button::selectable(matches!(current, StampChoice::Image(_)), T::StampFromImage.get())).clicked() {
        act(EditAction::StampImage);
        ui.close();
    }
    if ui.add(Button::selectable(matches!(current, StampChoice::Pdf(_)), T::StampFromPdf.get())).clicked() {
        act(EditAction::StampPdf);
        ui.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drawn_signature_becomes_a_transparent_png() {
        let ink = SignatureBlob::from_strokes(&[vec![Point::new(0.0, 0.0), Point::new(30.0, 10.0)]], 2.0).unwrap();
        let png = signature_image(&ink, 60).unwrap();
        let SignatureBlob::Ink { aspect, .. } = &ink else { unreachable!() };
        let w = (60.0 * aspect).round() as u32;
        let rgba = crate::previews::decode(&png, (w, 60)).expect("an RGBA PNG of the signature's shape");
        let alpha: Vec<u8> = rgba.chunks(4).map(|p| p[3]).collect();
        assert!(alpha.iter().any(|&a| a == 255), "ink");
        assert!(alpha.iter().filter(|&&a| a == 0).count() > alpha.len() / 2, "transparent around it");
        let img = SignatureBlob::Image(Arc::new(vec![0x89, b'P', b'N', b'G']));
        assert_eq!(signature_image(&img, 60).unwrap(), vec![0x89, b'P', b'N', b'G']);
    }

    #[test]
    fn saved_signatures_round_trip_and_damage_is_left_out() {
        let ink = SignatureBlob::from_strokes(&[vec![Point::new(0.0, 0.0), Point::new(30.0, 10.0)], vec![Point::new(5.0, 8.0), Point::new(9.0, 2.0)]], 2.0).unwrap();
        let list = vec![ink.clone(), ink.clone()];
        let back = decode(&encode(&list));
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].to_bytes(), ink.to_bytes());
        assert!(decode(b"nonsense").is_empty());
        let mut cut = encode(&list);
        cut.truncate(cut.len() - 3);
        assert_eq!(decode(&cut).len(), 1, "the complete one is kept");
        assert!(decode(&encode(&[])).is_empty());
    }

    #[test]
    fn stamps_have_labels_in_both_languages_and_make_operations() {
        for n in StampName::ALL {
            assert!(!label(n).is_empty());
        }
        crate::l10n::set_lang(crate::l10n::Lang::Hr);
        assert_eq!(label(StampName::Approved), "Odobreno");
        let t = StampTime { year: 2026, month: 11, day: 22, hour: 9, minute: 5 };
        let op = stamp_op(&StampChoice::Standard { name: StampName::Draft, dynamic: true }, 0, Point::new(50.0, 50.0), Point::new(50.0, 50.0), 3.0, "Ana", 1.0, &t);
        match op {
            AnnotOp::Stamp(s) => {
                assert_eq!(s.label.as_deref(), Some("Nacrt"));
                assert_eq!(s.sub.as_deref(), Some("Ana, 22.11.2026. 09:05"));
                assert_eq!(s.rect.width(), 0.0, "a click: the stamp's own size");
            }
            other => panic!("{other:?}"),
        }
        crate::l10n::set_lang(crate::l10n::Lang::En);
        let op = stamp_op(&StampChoice::Image(Arc::new(vec![1, 2])), 1, Point::new(0.0, 0.0), Point::new(80.0, 40.0), 3.0, "", 1.0, &t);
        assert!(matches!(op, AnnotOp::Image { page: 1, rect, .. } if rect == Rect::new(0.0, 0.0, 80.0, 40.0)));
        assert!(pad_points(&[vec![], vec![[1.0, 2.0]]]).len() == 1);
    }
}
