//! What a click on a link or an outline entry does, from its typed actions
//! (`pdfrust_scene::Action`): a place in this document, an address (asked
//! first, `nav.rs`), another PDF next to this one (asked first), an
//! embedded PDF, one of the reader's own commands (named actions), or
//! nothing but a notice (programs, scripts, forms: never run). Pure
//! decisions here; `app/extras.rs` carries them out.

use std::path::{Path, PathBuf};

use egui::Color32;
use pdfrust_scene::{Action, AttachmentId, DestView, OutlineItem, OutlineNode, RemoteDest, Target};

use crate::docextras::T;
use crate::l10n::Text;

/// Characters of a script shown in the notice.
const SCRIPT_EXCERPT: usize = 200;

/// One of the reader's commands a named action maps to.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    NextPage,
    PrevPage,
    FirstPage,
    LastPage,
    /// The page a `Named` action says it leads to.
    Page(usize),
    Back,
    Forward,
    /// Open the print dialog (nothing is printed without the user).
    Print,
    Find,
    /// Put the focus into the page field.
    GoToPage,
}

/// Why something a link asks for is not done.
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    /// Launch a program or open a file with another program.
    Launch(String),
    /// Run a script (an excerpt of it).
    Script(String),
    /// Another file that is not a PDF next to this document.
    UnsafeFile(String),
    /// A destination that does not exist.
    Missing,
    /// An action the reader does not perform (its kind).
    Unsupported(String),
}

/// What following a link or an outline entry does.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    GoTo(DestView),
    /// An address (resolved against the document's base).
    Uri(String),
    /// Another PDF, relative to this document's folder (asked first).
    Remote { path: PathBuf, dest: Option<RemoteDest> },
    /// A PDF embedded in this document (opened as a new tab).
    Embedded { id: AttachmentId, name: String, dest: Option<RemoteDest> },
    Command(Command),
    Refused(Refusal),
    Nothing,
}

/// The file a `GoToR` link names, if it is a PDF in this document's folder
/// or below it: relative, no drive or server, `..` not leaving the folder.
pub fn resolve_remote(doc_dir: &Path, name: &str) -> Result<PathBuf, Refusal> {
    let refuse = || Refusal::UnsafeFile(name.to_owned());
    let n = name.trim().replace('\\', "/");
    if n.is_empty() || n.starts_with('/') || n.chars().nth(1) == Some(':') || n.contains(':') || n.chars().any(|c| c.is_control()) {
        return Err(refuse());
    }
    let mut parts: Vec<&str> = Vec::new();
    for p in n.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(refuse());
                }
            }
            other => parts.push(other),
        }
    }
    let Some(last) = parts.last() else { return Err(refuse()) };
    if !last.to_ascii_lowercase().ends_with(".pdf") {
        return Err(refuse());
    }
    Ok(parts.iter().fold(doc_dir.to_path_buf(), |p, c| p.join(c)))
}

fn command(name: &str, page: Option<usize>) -> Option<Command> {
    Some(match name {
        "NextPage" => Command::NextPage,
        "PrevPage" => Command::PrevPage,
        "FirstPage" => Command::FirstPage,
        "LastPage" => Command::LastPage,
        "GoBack" | "GoBackDoc" => Command::Back,
        "GoForward" | "GoForwardDoc" => Command::Forward,
        "Print" | "PrintDialog" => Command::Print,
        "Find" | "FindAgain" => Command::Find,
        "GoToPage" => Command::GoToPage,
        _ => return page.map(Command::Page),
    })
}

/// What one action does.
fn step(a: &Action, doc_dir: Option<&Path>) -> Step {
    match a {
        Action::GoTo { view: Some(v), .. } => Step::GoTo(*v),
        Action::GoTo { view: None, .. } => Step::Refused(Refusal::Missing),
        Action::Uri { uri, .. } => Step::Uri(uri.clone()),
        Action::GoToR { file, dest, .. } => match (file, doc_dir) {
            (Some(f), Some(dir)) if !f.is_url => match resolve_remote(dir, &f.name) {
                Ok(path) => Step::Remote { path, dest: dest.clone() },
                Err(r) => Step::Refused(r),
            },
            (Some(f), _) => Step::Refused(Refusal::UnsafeFile(f.name.clone())),
            (None, _) => Step::Refused(Refusal::Missing),
        },
        Action::GoToE { file, dest, target, .. } => {
            let first = target.as_ref().filter(|t| !t.to_parent);
            let id = first.and_then(|t| t.attachment).or_else(|| file.as_ref().and_then(|f| f.embedded));
            let name = first
                .and_then(|t| t.name.clone())
                .or_else(|| file.as_ref().map(|f| f.name.clone()))
                .unwrap_or_else(|| "embedded.pdf".to_owned());
            match id {
                // A target further down (an embedded file of the embedded
                // file) is not followed: its first document is opened.
                Some(id) => Step::Embedded { id, name, dest: dest.clone() },
                None => Step::Refused(Refusal::Unsupported("GoToE".into())),
            }
        }
        Action::Launch { file, windows, .. } => {
            let what = windows.as_ref().map(|w| w.file.clone()).or_else(|| file.as_ref().map(|f| f.name.clone())).unwrap_or_default();
            Step::Refused(Refusal::Launch(what))
        }
        Action::JavaScript { script } => {
            let mut s: String = script.chars().take(SCRIPT_EXCERPT).collect();
            if script.chars().count() > SCRIPT_EXCERPT {
                s.push('…');
            }
            Step::Refused(Refusal::Script(s))
        }
        Action::Named { name, page } => match command(name, *page) {
            Some(c) => Step::Command(c),
            None => Step::Refused(Refusal::Unsupported(name.clone())),
        },
        Action::SubmitForm { .. } => Step::Refused(Refusal::Unsupported("SubmitForm".into())),
        Action::ResetForm => Step::Refused(Refusal::Unsupported("ResetForm".into())),
        Action::ImportData => Step::Refused(Refusal::Unsupported("ImportData".into())),
        Action::Hide => Step::Refused(Refusal::Unsupported("Hide".into())),
        Action::SetOcgState => Step::Refused(Refusal::Unsupported("SetOCGState".into())),
        Action::Other(k) => Step::Refused(Refusal::Unsupported(if k.is_empty() { "?".into() } else { k.clone() })),
        #[allow(unreachable_patterns)]
        _ => Step::Refused(Refusal::Unsupported("?".into())),
    }
}

/// What following `actions` (a chain, in order) does: the first one that
/// leads somewhere; if none does, why the first one is refused.
pub fn plan(actions: &[Action], doc_dir: Option<&Path>) -> Step {
    let mut refused = None;
    for a in actions {
        match step(a, doc_dir) {
            Step::Refused(r) => {
                refused.get_or_insert(r);
            }
            Step::Nothing => {}
            s => return s,
        }
    }
    refused.map_or(Step::Nothing, Step::Refused)
}

/// The tooltip of a link: where it leads, in words (`label` names a page).
pub fn describe(actions: &[Action], doc_dir: Option<&Path>, label: &dyn Fn(usize) -> String) -> Option<String> {
    Some(match plan(actions, doc_dir) {
        Step::GoTo(v) => T::TipGoToPage.fill(&[&label(v.dest.page)]),
        Step::Uri(u) => u,
        Step::Remote { path, .. } => T::TipOpenFile.fill(&[&path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())]),
        Step::Embedded { name, .. } => T::TipOpenEmbedded.fill(&[&name]),
        Step::Command(c) => command_text(&c, label),
        Step::Refused(Refusal::Launch(f)) => T::TipLaunch.fill(&[&f]),
        Step::Refused(Refusal::Script(_)) => T::TipScript.get().to_owned(),
        Step::Refused(Refusal::UnsafeFile(f)) => T::TipOpenFile.fill(&[&f]),
        Step::Refused(Refusal::Missing) => T::TipMissing.get().to_owned(),
        Step::Refused(Refusal::Unsupported(k)) => T::TipUnsupported.fill(&[&k]),
        Step::Nothing => return None,
    })
}

pub fn command_text(c: &Command, label: &dyn Fn(usize) -> String) -> String {
    match c {
        Command::NextPage => T::CmdNext.get().into(),
        Command::PrevPage => T::CmdPrev.get().into(),
        Command::FirstPage => T::CmdFirst.get().into(),
        Command::LastPage => T::CmdLast.get().into(),
        Command::Page(p) => T::TipGoToPage.fill(&[&label(*p)]),
        Command::Back => T::CmdBack.get().into(),
        Command::Forward => T::CmdForward.get().into(),
        Command::Print => T::CmdPrint.get().into(),
        Command::Find => T::CmdFind.get().into(),
        Command::GoToPage => T::CmdGoToPage.get().into(),
    }
}

/// The notice for a refused action: body and detail.
pub fn refusal_text(r: &Refusal) -> (String, Option<String>) {
    match r {
        Refusal::Launch(f) => (T::RefusedLaunch.get().into(), (!f.is_empty()).then(|| f.clone())),
        Refusal::Script(s) => (T::RefusedScript.get().into(), (!s.trim().is_empty()).then(|| s.clone())),
        Refusal::UnsafeFile(f) => (T::RefusedFile.get().into(), Some(f.clone())),
        Refusal::Missing => (T::RefusedMissing.get().into(), None),
        Refusal::Unsupported(k) => (T::RefusedUnsupported.fill(&[k]), None),
    }
}

// ----------------------------------------------------------------- outline

/// How an outline entry is drawn (`/C`, `/F`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RowStyle {
    pub color: Option<[f32; 3]>,
    pub bold: bool,
    pub italic: bool,
}

/// The simple target of an entry (for the current-page highlight and as
/// a fallback): its first place, address or kind.
fn target_of(actions: &[Action]) -> Option<Target> {
    match actions.first()? {
        Action::GoTo { view: Some(v), .. } => Some(Target::Dest(v.dest)),
        Action::GoTo { view: None, .. } => None,
        Action::Uri { uri, .. } => Some(Target::Uri(uri.clone())),
        Action::GoToR { .. } | Action::GoToE { .. } => Some(Target::Action("file".into())),
        Action::Launch { .. } => Some(Target::Action("launch".into())),
        Action::JavaScript { .. } => Some(Target::Action("javascript".into())),
        _ => Some(Target::Action("action".into())),
    }
}

/// The outline as items (for `nav::flatten`) and, in the same pre-order,
/// each entry's style and actions.
pub fn outline_items(nodes: &[OutlineNode]) -> (Vec<OutlineItem>, Vec<(RowStyle, Vec<Action>)>) {
    fn walk(nodes: &[OutlineNode], extra: &mut Vec<(RowStyle, Vec<Action>)>) -> Vec<OutlineItem> {
        nodes
            .iter()
            .map(|n| {
                extra.push((RowStyle { color: n.color, bold: n.bold, italic: n.italic }, n.actions.clone()));
                let children = walk(&n.children, extra);
                OutlineItem { title: n.title.clone(), target: target_of(&n.actions), open: n.open, children }
            })
            .collect()
    }
    let mut extra = Vec::new();
    let items = walk(nodes, &mut extra);
    (items, extra)
}

fn luminance(c: Color32) -> f64 {
    let ch = |v: u8| {
        let s = v as f64 / 255.0;
        if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
}

fn contrast(a: Color32, b: Color32) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// An entry's colour as shown on `bg`: moved towards `text` (the normal
/// text colour) until it is readable (contrast 3:1 at least).
pub fn readable(rgb: [f32; 3], bg: Color32, text: Color32) -> Color32 {
    let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut c = Color32::from_rgb(to8(rgb[0]), to8(rgb[1]), to8(rgb[2]));
    for _ in 0..10 {
        if contrast(c, bg) >= 3.0 {
            break;
        }
        let mix = |a: u8, b: u8| ((a as u16 * 3 + b as u16 * 2) / 5) as u8;
        c = Color32::from_rgb(mix(c.r(), text.r()), mix(c.g(), text.g()), mix(c.b(), text.b()));
    }
    c
}

/// The typed actions of the link drawn at `rect` (the topmost one, as
/// `nav.rs` picks it).
pub fn info_at<'a>(infos: &'a [pdfrust_scene::LinkInfo], rect: &[f32; 4]) -> Option<&'a pdfrust_scene::LinkInfo> {
    infos.iter().rev().find(|l| l.rect.iter().zip(rect).all(|(a, b)| (a - b).abs() < 0.01))
}


#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_scene::{Dest, FileSpec, ViewFit};

    #[test]
    fn other_files_only_next_to_the_document() {
        let dir = Path::new("C:/docs/report");
        assert_eq!(resolve_remote(dir, "annex.pdf"), Ok(dir.join("annex.pdf")));
        assert_eq!(resolve_remote(dir, "sub\\b.PDF"), Ok(dir.join("sub").join("b.PDF")));
        assert_eq!(resolve_remote(dir, "sub/../c.pdf"), Ok(dir.join("c.pdf")));
        for bad in ["../other/x.pdf", "/C/Windows/x.pdf", "C:\\x.pdf", "\\\\server\\share\\x.pdf", "evil.exe", "x.pdf.lnk", "", "a/..", "a\u{0}.pdf"] {
            assert!(resolve_remote(dir, bad).is_err(), "{bad:?} is refused");
        }
    }

    #[test]
    fn chains_lead_to_their_first_place_and_never_run_anything() {
        let view = DestView { dest: Dest { page: 4, at: None, has_x: false }, fit: ViewFit::Fit };
        let js = Action::JavaScript { script: "app.alert(1)".into() };
        assert_eq!(plan(&[js.clone(), Action::GoTo { view: Some(view), name: None }], None), Step::GoTo(view));
        assert_eq!(plan(&[js.clone()], None), Step::Refused(Refusal::Script("app.alert(1)".into())));
        let launch = Action::Launch { file: Some(FileSpec { name: "calc.exe".into(), ..Default::default() }), windows: None, new_window: None };
        assert_eq!(plan(&[launch], None), Step::Refused(Refusal::Launch("calc.exe".into())));
        assert_eq!(plan(&[Action::Named { name: "NextPage".into(), page: Some(3) }], None), Step::Command(Command::NextPage));
        assert_eq!(plan(&[Action::Named { name: "Custom".into(), page: Some(3) }], None), Step::Command(Command::Page(3)));
        assert_eq!(plan(&[Action::Named { name: "Quit".into(), page: None }], None), Step::Refused(Refusal::Unsupported("Quit".into())));
        let remote = Action::GoToR { file: Some(FileSpec { name: "b.pdf".into(), ..Default::default() }), dest: None, new_window: None };
        assert_eq!(plan(&[remote.clone()], Some(Path::new("C:/d"))), Step::Remote { path: Path::new("C:/d").join("b.pdf"), dest: None });
        assert!(matches!(plan(&[remote], None), Step::Refused(Refusal::UnsafeFile(_))), "no folder: refused");
        assert_eq!(plan(&[], None), Step::Nothing);
        let label = |p: usize| format!("{}", p + 1);
        assert_eq!(describe(&[Action::GoTo { view: Some(view), name: None }], None, &label).as_deref(), Some("Go to page 5"));
        assert_eq!(describe(&[js], None, &label).as_deref(), Some("Runs a script (not allowed)"));
    }

    #[test]
    fn outline_entries_keep_their_style_in_order() {
        let node = |t: &str, children: Vec<OutlineNode>, bold: bool| OutlineNode {
            title: t.into(),
            actions: vec![],
            open: true,
            color: Some([1.0, 0.0, 0.0]),
            italic: false,
            bold,
            children,
        };
        let (items, extra) = outline_items(&[node("A", vec![node("A1", vec![], true)], false), node("B", vec![], false)]);
        let (rows, _) = crate::nav::flatten(&items);
        assert_eq!(rows.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["A", "A1", "B"]);
        assert_eq!(extra.iter().map(|e| e.0.bold).collect::<Vec<_>>(), [false, true, false]);
    }

    #[test]
    fn colours_stay_readable() {
        let dark = Color32::from_rgb(30, 30, 32);
        let light = Color32::from_rgb(250, 250, 250);
        let c = readable([0.0, 0.0, 0.1], dark, Color32::from_rgb(230, 230, 230));
        assert!(contrast(c, dark) >= 3.0, "{c:?}");
        let y = readable([1.0, 1.0, 0.0], light, Color32::from_rgb(20, 20, 20));
        assert!(contrast(y, light) >= 3.0, "{y:?}");
        // Readable already: kept.
        assert_eq!(readable([0.8, 0.1, 0.1], light, Color32::BLACK), Color32::from_rgb(204, 26, 26));
    }
}
