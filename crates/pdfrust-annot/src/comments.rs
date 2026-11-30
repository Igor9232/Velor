//! Comments: a popup for every markup annotation, comment text (`/Contents`
//! with a rich-text `/RC`), threaded replies (`/IRT`, `/RT /R`), review and
//! marked states per author (`/StateModel /Review`, `/Marked`), and the
//! comment list a panel shows (per page, sorted, with replies and states),
//! with filters.

use pdfrust_core::kurbo::{Point, Rect};

use crate::draw::Pen;
use crate::incr::pdf_date_now;
use crate::model::{rect_user, Annotation, Built, Subtype};
use crate::obj::{Dict, Id, Obj};
use crate::session::{EditSession, PageGeo};

/// State models (12.5.6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StateModel {
    /// `Accepted`, `Rejected`, `Cancelled`, `Completed`, `None`.
    Review,
    /// `Marked`, `Unmarked`.
    Marked,
}

impl StateModel {
    pub fn name(self) -> &'static str {
        match self {
            StateModel::Review => "Review",
            StateModel::Marked => "Marked",
        }
    }

    pub fn states(self) -> &'static [&'static str] {
        match self {
            StateModel::Review => &["Accepted", "Rejected", "Cancelled", "Completed", "None"],
            StateModel::Marked => &["Marked", "Unmarked"],
        }
    }

    fn of(s: &str) -> Option<StateModel> {
        match s {
            "Review" => Some(StateModel::Review),
            "Marked" => Some(StateModel::Marked),
            _ => None,
        }
    }
}

/// A state set by an author.
#[derive(Debug, Clone, PartialEq)]
pub struct CommentState {
    pub id: Id,
    pub author: String,
    pub model: StateModel,
    pub state: String,
    pub modified: String,
}

/// A comment as the comment panel shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Comment {
    pub id: Id,
    pub page: usize,
    pub subtype: Subtype,
    pub subtype_name: String,
    pub intent: Option<String>,
    pub author: String,
    pub subject: String,
    pub contents: String,
    pub rich_text: Option<String>,
    /// `/M` as written, and as Unix time (for sorting) when it parses.
    pub modified: String,
    pub modified_unix: Option<i64>,
    pub color: Option<[f32; 3]>,
    /// Where to jump to (page space).
    pub rect: Rect,
    /// The latest state of each author and model.
    pub states: Vec<CommentState>,
    /// Replies, oldest first, each with its own replies.
    pub replies: Vec<Comment>,
    /// Annotations grouped with this one (`/RT /Group`, e.g. the strike-out
    /// of a replacement).
    pub group: Vec<Id>,
}

impl Comment {
    /// The latest review state (any author).
    pub fn review_state(&self) -> Option<&str> {
        self.states
            .iter()
            .filter(|s| s.model == StateModel::Review)
            .max_by_key(|s| crate::comments::parse_pdf_date(&s.modified).unwrap_or(i64::MIN))
            .map(|s| s.state.as_str())
    }

    /// Marked by `author`.
    pub fn is_marked_by(&self, author: &str) -> bool {
        self.states.iter().any(|s| s.model == StateModel::Marked && s.author == author && s.state == "Marked")
    }

    /// Replies counted through the whole thread.
    pub fn reply_count(&self) -> usize {
        self.replies.iter().map(|r| 1 + r.reply_count()).sum()
    }
}

/// Order of the comment list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CommentSort {
    /// Page, then top to bottom, left to right.
    #[default]
    Position,
    /// Newest first.
    Date,
    Author,
    Type,
}

/// Which comments to show; empty lists and text match everything.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CommentFilter {
    pub authors: Vec<String>,
    pub types: Vec<Subtype>,
    /// Review states (`None` matches comments without one too).
    pub states: Vec<String>,
    /// Text in the contents, author or subject (of the comment or a reply),
    /// case-insensitive.
    pub text: String,
}

impl CommentFilter {
    pub fn matches(&self, c: &Comment) -> bool {
        if !self.authors.is_empty() && !self.authors.iter().any(|a| *a == c.author) {
            return false;
        }
        if !self.types.is_empty() && !self.types.contains(&c.subtype) {
            return false;
        }
        if !self.states.is_empty() {
            let st = c.review_state().unwrap_or("None");
            if !self.states.iter().any(|s| s == st) {
                return false;
            }
        }
        if !self.text.trim().is_empty() {
            let needle = self.text.to_lowercase();
            fn has(c: &Comment, n: &str) -> bool {
                c.contents.to_lowercase().contains(n)
                    || c.author.to_lowercase().contains(n)
                    || c.subject.to_lowercase().contains(n)
                    || c.replies.iter().any(|r| has(r, n))
            }
            if !has(c, &needle) {
                return false;
            }
        }
        true
    }
}

/// The comments that match `f`.
pub fn filter_comments(list: &[Comment], f: &CommentFilter) -> Vec<Comment> {
    list.iter().filter(|c| f.matches(c)).cloned().collect()
}

/// Sort a comment list.
pub fn sort_comments(list: &mut [Comment], by: CommentSort) {
    match by {
        CommentSort::Position => list.sort_by(|a, b| {
            a.page.cmp(&b.page).then(a.rect.y0.total_cmp(&b.rect.y0)).then(a.rect.x0.total_cmp(&b.rect.x0))
        }),
        CommentSort::Date => list.sort_by(|a, b| b.modified_unix.unwrap_or(i64::MIN).cmp(&a.modified_unix.unwrap_or(i64::MIN))),
        CommentSort::Author => list.sort_by(|a, b| a.author.to_lowercase().cmp(&b.author.to_lowercase()).then(a.page.cmp(&b.page))),
        CommentSort::Type => list.sort_by(|a, b| a.subtype_name.cmp(&b.subtype_name).then(a.page.cmp(&b.page))),
    }
}

/// The authors of a comment list (for a filter menu), sorted, unique.
pub fn comment_authors(list: &[Comment]) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    fn walk(c: &Comment, v: &mut Vec<String>) {
        if !v.contains(&c.author) {
            v.push(c.author.clone());
        }
        c.replies.iter().for_each(|r| walk(r, v));
    }
    list.iter().for_each(|c| walk(c, &mut v));
    v.sort_by_key(|a| a.to_lowercase());
    v
}

/// A PDF date (`D:YYYYMMDDHHmmSSOHH'mm`) as Unix time.
pub fn parse_pdf_date(s: &str) -> Option<i64> {
    let s = s.trim().trim_start_matches("D:");
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() < 4 {
        return None;
    }
    let num = |a: usize, b: usize, d: i64| digits.get(a..b).and_then(|x| x.parse::<i64>().ok()).unwrap_or(d);
    let (y, mo, d, h, mi, se) = (num(0, 4, 1970), num(4, 6, 1), num(6, 8, 1), num(8, 10, 0), num(10, 12, 0), num(12, 14, 0));
    let rest = &s[digits.len()..];
    let mut offset = 0i64;
    if let Some(sign) = rest.chars().next().filter(|c| *c == '+' || *c == '-') {
        let tz: String = rest[1..].chars().filter(|c| c.is_ascii_digit()).collect();
        let oh = tz.get(0..2).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
        let om = tz.get(2..4).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
        offset = (oh * 60 + om) * 60 * if sign == '-' { -1 } else { 1 };
    }
    // Days from civil (Howard Hinnant).
    let (yy, mm) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * mm + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + se - offset)
}

impl EditSession {
    /// The popup of annotation `id` (added, closed, when it has none).
    pub fn ensure_popup(&mut self, page: usize, id: Id) -> Result<Id, String> {
        self.check_annotate()?;
        let d = self.get_dict(id).ok_or("the annotation is missing")?;
        if let Some(p) = d.get("Popup").and_then(Obj::as_ref_id) {
            if self.get_dict(p).is_some() {
                return Ok(p);
            }
        }
        let a = self.annotation(page, id).ok_or("the annotation is missing")?;
        self.add_popup(page, id, Point::new(a.rect.x1 + 4.0, a.rect.y0))
    }

    /// Set the comment of annotation `id`: its `/Contents` and a rich-text
    /// version (`/RC`); a markup annotation gets a popup to show it.
    pub fn set_comment(&mut self, page: usize, id: Id, text: &str) -> Result<(), String> {
        self.check_annotate()?;
        let a = self.annotation(page, id).ok_or("the annotation is missing")?;
        if matches!(a.subtype, Subtype::FreeText) || a.caption || a.measure.is_some() {
            // Its text is what it shows: drawn again.
            return self.edit_annotation(page, id, &crate::model::AnnotEdit::Contents(text.into()));
        }
        let mut d = self.get_dict(id).ok_or("the annotation is missing")?;
        let text = crate::font::nfc(text);
        d.set("Contents", Obj::text(&text));
        let style = crate::model::TextStyle { size: 10.0, ..Default::default() };
        d.set("RC", Obj::text(&crate::freetext::rich_text(&text, &style, 10.0)));
        d.set("M", Obj::text(&pdf_date_now()));
        self.put(id, Obj::Dict(d));
        self.touch(page);
        if a.subtype.is_markup() && a.subtype != Subtype::FreeText && a.popup.is_none() && !text.is_empty() {
            self.ensure_popup(page, id)?;
        }
        Ok(())
    }

    /// A hidden-on-page text annotation in reply to (or with the state of)
    /// `parent`.
    fn reply_base(&mut self, page: usize, parent: Id) -> Result<Dict, String> {
        let geo = *self.page_count_check(page)?;
        let pa = self.annotation(page, parent).ok_or("the annotation replied to is missing")?;
        let corner = geo.to_user(Point::new(pa.rect.x0, pa.rect.y0));
        let s = geo.to_user_len(20.0);
        let r = Rect::new(corner.x, corner.y - s, corner.x + s, corner.y);
        let mut d = self.annot_base(page, "Text", r, pa.color.unwrap_or([1.0, 0.86, 0.2]));
        d.set("IRT", Obj::reference(parent));
        d.set("Name", Obj::name("Comment"));
        d.set("Open", Obj::Bool(false));
        d.set("F", Obj::Int(crate::annot::flags::PRINT | crate::annot::flags::NO_ZOOM | crate::annot::flags::NO_ROTATE));
        Ok(d)
    }

    /// An empty appearance (replies and states are not drawn on the page).
    fn insert_undrawn(&mut self, page: usize, mut d: Dict) -> Id {
        let r = match d.get("Rect") {
            Some(Obj::Array(a)) if a.len() == 4 => {
                let v: Vec<f64> = a.iter().filter_map(Obj::as_f64).collect();
                Rect::new(v[0], v[1], v[2], v[3])
            }
            _ => Rect::new(0.0, 0.0, 1.0, 1.0),
        };
        let ap = crate::annot::form_xobject(Rect::new(0.0, 0.0, r.width().max(1.0), r.height().max(1.0)), None, Dict::new(), String::new());
        let ap_id = self.add(ap);
        d.set("AP", Obj::Dict(Dict::new().with("N", Obj::reference(ap_id))));
        let id = self.add(Obj::Dict(d));
        let mut annots = self.page_annots(page);
        annots.push(Obj::reference(id));
        self.set_page_annots(page, annots);
        id
    }

    /// A reply to annotation `parent` (a comment or another reply).
    pub fn add_reply(&mut self, page: usize, parent: Id, text: &str) -> Result<Id, String> {
        self.check_annotate()?;
        let mut d = self.reply_base(page, parent)?;
        let text = crate::font::nfc(text);
        d.set("RT", Obj::name("R"));
        d.set("Contents", Obj::text(&text));
        let style = crate::model::TextStyle { size: 10.0, ..Default::default() };
        d.set("RC", Obj::text(&crate::freetext::rich_text(&text, &style, 10.0)));
        Ok(self.insert_undrawn(page, d))
    }

    /// Set this session's author's state of `parent` in `model` (replacing
    /// the state they set before). The state annotation's id.
    pub fn set_review_state(&mut self, page: usize, parent: Id, model: StateModel, state: &str) -> Result<Id, String> {
        self.check_annotate()?;
        if !model.states().contains(&state) {
            return Err(format!("{state} is not a state of the {} model", model.name()));
        }
        let author = self.author.clone();
        let contents = format!("{state} set by {author}");
        // The author's earlier state in this model: changed in place.
        for a in self.list_annotations(page) {
            if a.in_reply_to == Some(parent) && a.state_model.as_deref() == Some(model.name()) && a.author == author {
                let mut d = self.get_dict(a.id).ok_or("the state is missing")?;
                d.set("State", Obj::text(state));
                d.set("Contents", Obj::text(&contents));
                d.set("M", Obj::text(&pdf_date_now()));
                self.put(a.id, Obj::Dict(d));
                self.touch(page);
                return Ok(a.id);
            }
        }
        let mut d = self.reply_base(page, parent)?;
        d.set("StateModel", Obj::text(model.name()));
        d.set("State", Obj::text(state));
        d.set("Contents", Obj::text(&contents));
        // Hidden, as states are: shown in the comment list only.
        d.set(
            "F",
            Obj::Int(crate::annot::flags::HIDDEN | crate::annot::flags::PRINT | crate::annot::flags::NO_ZOOM | crate::annot::flags::NO_ROTATE),
        );
        Ok(self.insert_undrawn(page, d))
    }

    /// The comments of `page` (markup annotations that are not replies),
    /// top to bottom, each with its replies and states.
    pub fn comments(&self, page: usize) -> Vec<Comment> {
        let all = self.list_annotations(page);
        let to_comment = |a: &Annotation| Comment {
            id: a.id,
            page,
            subtype: a.subtype,
            subtype_name: a.subtype_name.clone(),
            intent: a.intent.clone(),
            author: a.author.clone(),
            subject: a.subject.clone(),
            contents: a.contents.clone(),
            rich_text: a.rich_text.clone(),
            modified: a.modified.clone(),
            modified_unix: parse_pdf_date(&a.modified),
            color: a.color,
            rect: a.rect,
            states: Vec::new(),
            replies: Vec::new(),
            group: Vec::new(),
        };
        fn build(id: Id, all: &[Annotation], to: &dyn Fn(&Annotation) -> Comment, depth: u32) -> Option<Comment> {
            let a = all.iter().find(|a| a.id == id)?;
            let mut c = to(a);
            if depth > 64 {
                return Some(c);
            }
            let mut replies: Vec<Comment> = Vec::new();
            let mut states: Vec<CommentState> = Vec::new();
            for r in all.iter().filter(|r| r.in_reply_to == Some(id)) {
                if let Some(model) = r.state_model.as_deref().and_then(StateModel::of) {
                    let st = CommentState { id: r.id, author: r.author.clone(), model, state: r.state.clone().unwrap_or_default(), modified: r.modified.clone() };
                    // The latest per author and model.
                    match states.iter_mut().find(|s| s.author == st.author && s.model == st.model) {
                        Some(s) if parse_pdf_date(&s.modified) <= parse_pdf_date(&st.modified) => *s = st,
                        Some(_) => {}
                        None => states.push(st),
                    }
                } else if r.reply_type.as_deref() == Some("Group") {
                    c.group.push(r.id);
                } else if let Some(rc) = build(r.id, all, to, depth + 1) {
                    replies.push(rc);
                }
            }
            replies.sort_by_key(|r| r.modified_unix.unwrap_or(i64::MIN));
            c.replies = replies;
            c.states = states;
            Some(c)
        }
        let mut out: Vec<Comment> = all
            .iter()
            .filter(|a| a.subtype.is_markup() && a.in_reply_to.is_none())
            .filter_map(|a| build(a.id, &all, &to_comment, 0))
            .collect();
        sort_comments(&mut out, CommentSort::Position);
        out
    }

    /// The comments of every page.
    pub fn all_comments(&self) -> Vec<Comment> {
        (0..self.page_count()).flat_map(|p| self.comments(p)).collect()
    }
}

/// A note's icon (in a 20 x 20 box), drawn in its colour.
pub(crate) fn ap_note(a: &Annotation, geo: &PageGeo) -> Result<Built, String> {
    let color = a.color.unwrap_or([1.0, 0.86, 0.2]);
    let mut p = Pen::new();
    p.rgb(color, false).raw("0.25 0.25 0.25 RG 0.8 w 1 j\n");
    match a.icon.as_deref().unwrap_or("Comment") {
        "Note" | "NewParagraph" | "Paragraph" | "Insert" => {
            // A sheet with a folded corner and lines.
            p.raw("3 1.5 m 13 1.5 l 17 5.5 l 17 18.5 l 3 18.5 l h B\n13 1.5 m 13 5.5 l 17 5.5 l S\n");
            p.raw("0.2 0.2 0.2 RG 1 w 1 J\n5.5 15 m 14.5 15 l S\n5.5 12 m 14.5 12 l S\n5.5 9 m 11 9 l S\n");
        }
        "Key" => {
            p.raw("6.5 13 m 6.5 15.5 8.5 17.5 11 17.5 c 13.5 17.5 15.5 15.5 15.5 13 c 15.5 10.5 13.5 8.5 11 8.5 c 8.5 8.5 6.5 10.5 6.5 13 c h B\n");
            p.raw("8.5 9.5 m 3 3 l 3 1.5 l 5.5 1.5 l 5.5 3.5 l 7 3.5 l 7 5 l 9.5 7 l S\n");
        }
        "Help" => {
            p.raw("1.5 10 m 1.5 14.7 5.3 18.5 10 18.5 c 14.7 18.5 18.5 14.7 18.5 10 c 18.5 5.3 14.7 1.5 10 1.5 c 5.3 1.5 1.5 5.3 1.5 10 c h B\n");
            p.raw("0.2 0.2 0.2 RG 1.6 w 1 J\n7 13 m 7 15 8.5 16 10 16 c 11.5 16 13 15 13 13.3 c 13 11 10 11 10 8.5 c S\n10 5 m 10 5.2 l S\n");
        }
        _ => {
            // A speech bubble with three lines of "text".
            p.raw("1.5 18.5 m 18.5 18.5 l 18.5 6 l 9 6 l 4.5 1.5 l 4.5 6 l 1.5 6 l h B\n");
            p.raw("0.2 0.2 0.2 RG 1.1 w 1 J\n4.5 14.5 m 15.5 14.5 l S\n4.5 11.5 m 15.5 11.5 l S\n4.5 8.8 m 11.5 8.8 l S\n");
        }
    }
    let rect = rect_user(geo, a);
    Ok(Built::new(p.s, Rect::new(0.0, 0.0, 20.0, 20.0), rect, a.opacity))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_dates_parse_with_offsets() {
        assert_eq!(parse_pdf_date("D:19700101000000Z"), Some(0));
        assert_eq!(parse_pdf_date("D:19700101010000+01'00'"), Some(0));
        assert_eq!(parse_pdf_date("D:20261122130500Z"), Some(1_795_352_700));
        assert!(parse_pdf_date("garbage").is_none());
    }
}
