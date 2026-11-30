//! Fixups from the print-production panel: convert RGB to CMYK, spot
//! colours to process, overprint black text, remove white overprint, add
//! crop and bleed marks. Each writes a new file ("<name>-fixed.pdf" by
//! default) through the app's write flow (`toolkit::WriteFlow`: notices
//! about encrypted and signed files, keeping the protection, progress,
//! the report), with `pdfrust_edit::fixups` doing the writing and
//! `pdfrust_scene::prepress` making the new content of every page, form,
//! pattern and annotation appearance ([`AppFixer`]).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pdfrust_edit::fixups::{FixupReport, Fixer, NewResource, PageOverlay, ResourceDict, StreamFix, StreamKind, StreamResources};
use pdfrust_scene::Document;
use pdfrust_scene::prepress::{fix_content, marks_overlay, BoxKind, ColorConverter, FixupContext, Fixups, MarkOptions, OutputProfile, ProofIntent, ResourceAdd};

/// One of the fixups the panel offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FixKind {
    #[default]
    RgbToCmyk,
    SpotToProcess,
    BlackOverprint,
    WhiteOverprint,
    Marks,
}

impl FixKind {
    pub const ALL: [FixKind; 5] = [FixKind::RgbToCmyk, FixKind::SpotToProcess, FixKind::BlackOverprint, FixKind::WhiteOverprint, FixKind::Marks];

    pub fn fixups(self) -> Fixups {
        Fixups {
            rgb_to_cmyk: self == FixKind::RgbToCmyk,
            spot_to_process: self == FixKind::SpotToProcess,
            black_text_overprint: self == FixKind::BlackOverprint,
            remove_white_overprint: self == FixKind::WhiteOverprint,
        }
    }

    /// Whether colours are converted (a profile and intent matter).
    pub fn converts(self) -> bool {
        matches!(self, FixKind::RgbToCmyk | FixKind::SpotToProcess)
    }
}

/// The colorant of Separation colour space resource `key`.
pub fn colorant_of(cs: &ResourceDict<'_>, key: &str) -> Option<String> {
    use hayro::hayro_syntax::object::{Array, Name};
    let a = cs.get::<Array<'_>>(key.as_bytes())?;
    let mut it = a.flex_iter();
    if it.next::<Name<'_>>()?.as_str() != "Separation" {
        return None;
    }
    Some(it.next::<Name<'_>>()?.as_str().to_owned())
}

fn resources(r: Vec<ResourceAdd>) -> Vec<NewResource> {
    r.into_iter().map(|a| NewResource { category: a.category.to_owned(), name: a.name, object: a.object }).collect()
}

fn rect(r: pdfrust_core::kurbo::Rect) -> [f64; 4] {
    [r.x0, r.y0, r.x1, r.y1]
}

/// Makes the new content of the streams `pdfrust_edit::fixups` reaches.
pub struct AppFixer {
    pub fixes: Fixups,
    pub conv: ColorConverter,
    /// Spot to process: only these colorants (`None`: every spot).
    pub spots: Option<Vec<String>>,
    /// Printer's marks, from the boxes of this document's pages.
    pub marks: Option<(MarkOptions, Arc<Document>)>,
}

impl Fixer for AppFixer {
    fn fix(&self, _kind: StreamKind, _page: usize, content: &[u8], res: &StreamResources<'_>) -> Option<StreamFix> {
        if self.fixes == Fixups::default() {
            return None;
        }
        let mut ctx = FixupContext::from_resources(&res.color_spaces, &res.ext_g_states);
        if let Some(keep) = &self.spots {
            ctx.spots.retain(|name, _| colorant_of(&res.color_spaces, name).is_some_and(|c| keep.contains(&c)));
        }
        let r = fix_content(content, &ctx, self.fixes, &self.conv);
        (r.changes > 0).then(|| StreamFix { content: r.content, resources: resources(r.resources), changes: r.changes })
    }

    fn overlay(&self, page: usize) -> Option<PageOverlay> {
        let (o, doc) = self.marks.as_ref()?;
        let boxes = doc.page_boxes(page)?;
        let r = marks_overlay(&boxes, o);
        Some(PageOverlay {
            content: r.content,
            resources: resources(r.resources),
            changes: r.changes,
            media_box: r.media_box.map(rect),
            trim_box: Some(rect(boxes.get(BoxKind::Trim).pdf)),
            bleed_box: Some(rect(boxes.get(BoxKind::Bleed).pdf)),
        })
    }
}

/// The default name of the fixed copy of `src`.
pub fn fixed_name(src: &Path) -> String {
    let stem = src.file_stem().map_or_else(|| "document".into(), |s| s.to_string_lossy().into_owned());
    format!("{stem}-fixed.pdf")
}

/// What a fixup run is given (made on the interface thread, cheap).
#[derive(Clone)]
pub struct Plan {
    pub kind: FixKind,
    pub src: PathBuf,
    pub doc: Arc<Document>,
    /// Convert through this profile (`None`: the output intent, else the
    /// generic formula).
    pub profile: Option<OutputProfile>,
    pub intent: ProofIntent,
    pub bpc: bool,
    pub spots: Option<Vec<String>>,
    pub marks: MarkOptions,
}

impl Plan {
    /// The fixer (built on the writing thread: a profile conversion makes
    /// colour transforms).
    pub fn fixer(&self) -> AppFixer {
        let conv = if !self.kind.converts() {
            ColorConverter::generic()
        } else {
            match &self.profile {
                Some(p) => ColorConverter::from_profile(p, self.intent, self.bpc && self.intent == ProofIntent::RelativeColorimetric),
                None => ColorConverter::for_document(&self.doc, self.intent),
            }
        };
        AppFixer {
            fixes: self.kind.fixups(),
            conv,
            spots: self.spots.clone().filter(|_| self.kind == FixKind::SpotToProcess),
            marks: (self.kind == FixKind::Marks).then(|| (self.marks, self.doc.clone())),
        }
    }

    /// The write flow's job: open the file as the flow says, apply.
    pub fn job(self, report: Arc<Mutex<Option<FixupReport>>>) -> crate::toolkit::JobOut {
        Arc::new(move |out, opts, output, progress| {
            let doc = pdfrust_edit::Doc::open_with(&self.src, opts.password.as_deref()).map_err(pdfrust_edit::ProcessError::Edit)?;
            let fixer = self.fixer();
            let r = pdfrust_edit::fixups::apply_fixups(doc, out, opts, output, &fixer, progress)?;
            let done = crate::toolkit::Done::of(&r.outcome);
            *report.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
            Ok(done)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_core::kurbo::{Point, Rect};
    use pdfrust_scene::prepress::SepCache;

    fn page_with_two_spots() -> Vec<u8> {
        let tint = |c: &str| format!("<< /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [{c}] /N 1 >>");
        let content = "/A cs 1 scn 0 0 50 100 re f /B cs 1 scn 50 0 50 100 re f";
        let res = format!(
            "/ColorSpace << /A [/Separation /Gold /DeviceCMYK {}] /B [/Separation /Silver /DeviceCMYK {}] >>",
            tint("0 0.2 1 0"),
            tint("0 0 0 0.3")
        );
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << {res} >> /Contents 4 0 R >>"),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    fn plates(d: &Arc<Document>) -> (Vec<String>, pdfrust_scene::prepress::Separations) {
        let req = pdfrust_scene::prepress::SepRequest { page: 0, region: Rect::new(0.0, 0.0, 100.0, 100.0), scale: 1.0, max_pixels: 1 << 16 };
        let s = d.separations(&req, &mut SepCache::new(), &|| false).unwrap();
        let names = s.plates.iter().zip(&s.planes).filter(|(p, pl)| p.process.is_none() && pl.iter().any(|v| *v > 0)).map(|(p, _)| p.name.clone()).collect();
        (names, s)
    }

    /// Spot to process for the chosen spot only: Gold becomes CMYK (its
    /// alternate), Silver stays a spot plate; the file opens again.
    #[test]
    fn chosen_spots_become_process_colour() {
        let dir = std::env::temp_dir().join(format!("pdfrust-app-fixups-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("spots.pdf");
        std::fs::write(&src, page_with_two_spots()).unwrap();
        let doc = Document::open(&src).unwrap();
        let (before, _) = plates(&doc);
        assert_eq!(before, vec!["Gold".to_owned(), "Silver".to_owned()]);
        let plan = Plan {
            kind: FixKind::SpotToProcess,
            src: src.clone(),
            doc: doc.clone(),
            profile: None,
            intent: ProofIntent::RelativeColorimetric,
            bpc: true,
            spots: Some(vec!["Gold".into()]),
            marks: MarkOptions::default(),
        };
        let report = Arc::new(Mutex::new(None));
        let job = plan.job(report.clone());
        let out = dir.join(fixed_name(&src));
        assert!(out.ends_with("spots-fixed.pdf"));
        let done = job(&out, &pdfrust_edit::Options::default(), &pdfrust_edit::Output::default(), &pdfrust_edit::Progress::new()).unwrap();
        assert_eq!(done.files, vec![out.clone()]);
        let r = report.lock().unwrap().clone().unwrap();
        assert!(r.changes >= 2 && r.pages_changed == 1, "{r:?}");
        let fixed = Document::from_bytes(Arc::new(std::fs::read(&out).unwrap())).unwrap();
        let (after, s) = plates(&fixed);
        assert_eq!(after, vec!["Silver".to_owned()]);
        // Gold's alternate: 20 % magenta, 100 % yellow.
        let v = s.values_at(Point::new(25.0, 50.0)).unwrap();
        assert!((v[1] - 0.2).abs() < 0.02 && v[2] > 0.98 && v[0] < 0.01, "{v:?}");
        drop(doc);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn kinds_map_to_fixups() {
        assert!(FixKind::RgbToCmyk.fixups().rgb_to_cmyk && FixKind::RgbToCmyk.converts());
        assert_eq!(FixKind::Marks.fixups(), Fixups::default());
        assert!(!FixKind::BlackOverprint.converts());
        assert_eq!(fixed_name(Path::new(r"C:\a\Brochure.pdf")), "Brochure-fixed.pdf");
    }
}
