//! XFA forms (`/AcroForm /XFA`). There is no XFA layout engine here.
//!
//! * Static XFA with an AcroForm fallback (the usual LiveCycle "static"
//!   form): the AcroForm fields are filled as always. So that readers that
//!   prefer the XFA data do not show stale values, the session either
//!   writes the values into the XFA `datasets` packet
//!   ([`XfaSaveMode::UpdateDatasets`]) or removes `/XFA`
//!   ([`XfaSaveMode::Remove`]); [`XfaSaveMode::Keep`] (the default) leaves
//!   the XFA as it is.
//! * Dynamic XFA (no AcroForm fields, or `NeedsRendering`): reported as
//!   unsupported ([`XfaError::Dynamic`]).

use crate::form::FieldKind;
use crate::obj::{Id, Obj};
use crate::session::EditSession;
use crate::xml::{self, Element};

/// What happens to an XFA form's own data when the AcroForm values change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum XfaSaveMode {
    /// Leave the XFA packets alone.
    #[default]
    Keep,
    /// Write the AcroForm values into the `datasets` packet (matched by
    /// field name), now and after every value change.
    UpdateDatasets,
    /// Remove `/XFA` (and the catalog's `NeedsRendering`): readers then use
    /// the AcroForm.
    Remove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XfaKind {
    /// No XFA.
    None,
    /// XFA with AcroForm fields to fall back on.
    Static,
    /// XFA only (the reader would have to lay the form out).
    Dynamic,
}

#[derive(Debug, Clone, PartialEq)]
pub struct XfaInfo {
    pub kind: XfaKind,
    /// The packet names (`template`, `datasets`, ...).
    pub packets: Vec<String>,
    /// The catalog's `NeedsRendering`.
    pub needs_rendering: bool,
    pub acroform_fields: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum XfaError {
    /// The document has no XFA.
    NotXfa,
    /// Dynamic XFA: the form exists only as XFA and needs an XFA layout
    /// engine, which this reader does not have.
    Dynamic { reason: String },
    /// No `datasets` packet (or no `xfa:data` in it).
    NoDatasets,
    /// The XFA could not be read.
    Malformed(String),
    /// The document's permissions do not allow filling in the form.
    NotPermitted(String),
}

impl std::fmt::Display for XfaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            XfaError::NotXfa => write!(f, "the document has no XFA form"),
            XfaError::Dynamic { reason } => write!(f, "this is a dynamic XFA form ({reason}); dynamic XFA forms are not supported"),
            XfaError::NoDatasets => write!(f, "the XFA form has no data packet"),
            XfaError::Malformed(m) => write!(f, "the XFA form cannot be read: {m}"),
            XfaError::NotPermitted(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for XfaError {}

/// Where the datasets XML is: its own stream (`/XFA` array), or inside the
/// single XFA stream.
struct Datasets {
    stream: Id,
}

impl EditSession {
    fn xfa_entry(&self) -> Option<Obj> {
        let (_, _, af) = self.acro_form()?;
        self.val(&af, "XFA")
    }

    fn xfa_packets(&self) -> Vec<(String, Option<Id>)> {
        match self.xfa_entry() {
            Some(Obj::Array(a)) => a
                .chunks(2)
                .filter_map(|c| {
                    let name = match self.resolve(&c[0])? {
                        Obj::Str(s) => String::from_utf8_lossy(&s).into_owned(),
                        _ => return None,
                    };
                    Some((name, c.get(1).and_then(Obj::as_ref_id)))
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Whether the document has an XFA form, and which kind.
    pub fn xfa_info(&self) -> XfaInfo {
        let entry = self.xfa_entry();
        let needs_rendering = self.get_dict(self.trailer.root).is_some_and(|c| matches!(self.val(&c, "NeedsRendering"), Some(Obj::Bool(true))));
        let acroform_fields = self.has_form();
        let packets = match &entry {
            Some(Obj::Array(_)) => self.xfa_packets().into_iter().map(|(n, _)| n).collect(),
            Some(_) => vec!["xdp".into()],
            None => Vec::new(),
        };
        let kind = match entry {
            None => XfaKind::None,
            Some(_) if needs_rendering || !acroform_fields => XfaKind::Dynamic,
            Some(_) => XfaKind::Static,
        };
        XfaInfo { kind, packets, needs_rendering, acroform_fields }
    }

    /// `Ok` unless the form is dynamic XFA (then the typed error says why).
    pub fn check_xfa_supported(&self) -> Result<(), XfaError> {
        let info = self.xfa_info();
        match info.kind {
            XfaKind::Dynamic => Err(XfaError::Dynamic {
                reason: if info.needs_rendering { "NeedsRendering is set".into() } else { "it has no AcroForm fields".into() },
            }),
            _ => Ok(()),
        }
    }

    pub fn xfa_save_mode(&mut self) -> XfaSaveMode {
        self.settings_mut().xfa
    }

    /// Choose what happens to the XFA data (see [`XfaSaveMode`]); applied
    /// at once (`UpdateDatasets` writes the current values, not counted as
    /// a change of the user's; `Remove` removes `/XFA`).
    pub fn set_xfa_save_mode(&mut self, mode: XfaSaveMode) -> Result<(), XfaError> {
        if mode != XfaSaveMode::Keep {
            match self.xfa_info().kind {
                XfaKind::None => return Err(XfaError::NotXfa),
                XfaKind::Dynamic => self.check_xfa_supported()?,
                XfaKind::Static => {}
            }
        }
        self.settings_mut().xfa = mode;
        match mode {
            XfaSaveMode::Keep => Ok(()),
            XfaSaveMode::Remove => self.remove_xfa(),
            XfaSaveMode::UpdateDatasets => {
                let was = self.quiet;
                self.quiet = true;
                let r = self.update_xfa_datasets().map(|_| ());
                self.quiet = was;
                r
            }
        }
    }

    /// Remove `/XFA` from the form (and `NeedsRendering` from the catalog).
    pub fn remove_xfa(&mut self) -> Result<(), XfaError> {
        self.check_fill().map_err(XfaError::NotPermitted)?;
        let (id, indirect, mut af) = self.acro_form().ok_or(XfaError::NotXfa)?;
        if af.remove("XFA").is_none() {
            return Err(XfaError::NotXfa);
        }
        if indirect {
            self.put(id, Obj::Dict(af));
            if let Some(mut c) = self.get_dict(self.trailer.root) {
                if c.remove("NeedsRendering").is_some() {
                    self.put(self.trailer.root, Obj::Dict(c));
                }
            }
        } else if let Some(mut c) = self.get_dict(id) {
            c.set("AcroForm", Obj::Dict(af));
            c.remove("NeedsRendering");
            self.put(id, Obj::Dict(c));
        }
        Ok(())
    }

    fn find_datasets(&self) -> Result<Datasets, XfaError> {
        match self.xfa_entry() {
            None => Err(XfaError::NotXfa),
            Some(Obj::Array(_)) => {
                let id = self.xfa_packets().into_iter().find(|(n, _)| n == "datasets").and_then(|(_, id)| id).ok_or(XfaError::NoDatasets)?;
                Ok(Datasets { stream: id })
            }
            Some(_) => {
                let (_, _, af) = self.acro_form().ok_or(XfaError::NotXfa)?;
                let id = af.get("XFA").and_then(Obj::as_ref_id).ok_or_else(|| XfaError::Malformed("/XFA is not a stream".into()))?;
                Ok(Datasets { stream: id })
            }
        }
    }

    /// The XFA `datasets` packet's XML (for inspection and tests).
    pub fn xfa_datasets_xml(&self) -> Result<String, XfaError> {
        let ds = self.find_datasets()?;
        let data = self.fm_stream_data(ds.stream).ok_or_else(|| XfaError::Malformed("the packet cannot be decoded".into()))?;
        xml::decode_bytes(&data).map_err(|e| XfaError::Malformed(e.to_string()))
    }

    /// Write every AcroForm field's value into the XFA data, matched by
    /// name (`form1[0].Page1[0].Name[0]` -> `form1/Page1/Name`, skipping
    /// subforms that have no data group). Returns the number of values
    /// written.
    pub fn update_xfa_datasets(&mut self) -> Result<usize, XfaError> {
        self.check_fill().map_err(XfaError::NotPermitted)?;
        self.check_xfa_supported()?;
        let ds = self.find_datasets()?;
        let text = self.xfa_datasets_xml()?;
        let mut doc = xml::parse(&text).map_err(|e| XfaError::Malformed(e.to_string()))?;
        let fields = self.forms().fields.clone();
        let mut n = 0;
        {
            let data = find_local_mut(&mut doc.root, &["datasets", "data"]).ok_or(XfaError::NoDatasets)?;
            for f in &fields {
                if matches!(f.kind, FieldKind::PushButton | FieldKind::Signature) {
                    continue;
                }
                let segs = name_segments(&f.name);
                let Some(el) = find_path(data, &segs) else { continue };
                if el.has_element_children() {
                    continue;
                }
                let value = xfa_value(f);
                if el.text() != value {
                    el.set_text(&value);
                }
                n += 1;
            }
        }
        let out = xml::write_document(&doc);
        let mut dict = self.fm_stream_dict(ds.stream).unwrap_or_default();
        for k in ["Filter", "DecodeParms", "Length", "DL"] {
            dict.remove(k);
        }
        let stream = crate::font::flate_stream(dict, out.as_bytes());
        if self.quiet {
            self.put_quiet(ds.stream, stream);
        } else {
            self.put(ds.stream, stream);
        }
        Ok(n)
    }

    /// After a value change: keep the XFA data up to date when asked.
    pub(crate) fn xfa_after_change(&mut self) {
        let mode = self.forms.as_ref().map(|f| f.settings.xfa).unwrap_or_default();
        if mode == XfaSaveMode::UpdateDatasets {
            if let Err(e) = self.update_xfa_datasets() {
                log::warn!("XFA data not updated: {e}");
            }
        }
    }
}

/// A field's value as XFA data: text, the export value of a check box or
/// radio button (`0` when a check box whose "on" value is `1` is off), the
/// selected values of a list on lines of their own.
fn xfa_value(f: &crate::form::Field) -> String {
    match f.kind {
        FieldKind::CheckBox | FieldKind::Radio => {
            if f.value == "Off" || f.value.is_empty() {
                let on: Vec<String> = (0..f.widgets.len()).filter_map(|w| f.export_value(w)).collect();
                if f.kind == FieldKind::CheckBox && on.iter().all(|v| v == "1") && !on.is_empty() {
                    "0".into()
                } else {
                    String::new()
                }
            } else {
                (0..f.widgets.len())
                    .find(|&w| f.widgets[w].on_state.as_deref() == Some(f.value.as_bytes()))
                    .and_then(|w| f.export_value(w))
                    .unwrap_or_else(|| f.value.clone())
            }
        }
        FieldKind::List if f.values.len() > 1 => f.values.join("\n"),
        _ => f.value.clone(),
    }
}

/// `a[0].b[2].c` -> [("a", 0), ("b", 2), ("c", 0)].
fn name_segments(name: &str) -> Vec<(String, usize)> {
    name.split('.')
        .filter(|s| !s.is_empty())
        .map(|s| match s.find('[') {
            Some(k) if s.ends_with(']') => (s[..k].to_owned(), s[k + 1..s.len() - 1].parse().unwrap_or(0)),
            _ => (s.to_owned(), 0),
        })
        .collect()
}

/// The element reached from `e` by the local names `path` (each the first
/// such child, searching below `e` for the first).
fn find_local_mut<'a>(e: &'a mut Element, path: &[&str]) -> Option<&'a mut Element> {
    if path.is_empty() {
        return Some(e);
    }
    if e.local() == path[0] {
        return find_local_mut(e, &path[1..]);
    }
    // Depth-first search for the first step.
    fn search<'a>(e: &'a mut Element, name: &str) -> Option<&'a mut Element> {
        if e.local() == name {
            return Some(e);
        }
        for c in e.elements_mut() {
            if let Some(f) = search(c, name) {
                return Some(f);
            }
        }
        None
    }
    let first = search(e, path[0])?;
    let mut cur = first;
    for step in &path[1..] {
        cur = cur.elements_mut().find(|c| c.local() == *step)?;
    }
    Some(cur)
}

/// The data element for a field's name segments below `data`: each segment
/// is the n-th child with that name; a segment without a data group (an
/// unnamed or unbound subform) is skipped.
fn find_path<'a>(data: &'a mut Element, segs: &[(String, usize)]) -> Option<&'a mut Element> {
    fn exists(e: &Element, segs: &[(String, usize)], depth: usize) -> bool {
        if segs.is_empty() {
            return true;
        }
        if depth > 64 {
            return false;
        }
        let (name, idx) = &segs[0];
        let found = e.elements().filter(|c| c.name == *name || c.local() == name).nth(*idx);
        if let Some(c) = found {
            if exists(c, &segs[1..], depth + 1) {
                return true;
            }
        }
        // Skip this segment (no data group for it).
        segs.len() > 1 && exists(e, &segs[1..], depth + 1)
    }
    fn walk<'a>(e: &'a mut Element, segs: &[(String, usize)]) -> Option<&'a mut Element> {
        if segs.is_empty() {
            return Some(e);
        }
        let (name, idx) = segs[0].clone();
        let take = e.elements().filter(|c| c.name == name || c.local() == name).nth(idx).is_some_and(|c| exists(c, &segs[1..], 0));
        if take {
            let c = e.elements_mut().filter(|c| c.name == name || c.local() == name).nth(idx)?;
            return walk(c, &segs[1..]);
        }
        if segs.len() > 1 {
            return walk(e, &segs[1..]);
        }
        None
    }
    if !exists(data, segs, 0) {
        return None;
    }
    walk(data, segs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_paths() {
        assert_eq!(name_segments("form1[0].Page1[0].Name[2]"), vec![("form1".into(), 0), ("Page1".into(), 0), ("Name".into(), 2)]);
        let mut d = xml::parse("<xfa:data><form1><Name>a</Name><Sub><City>b</City></Sub></form1></xfa:data>").unwrap().root;
        // Page1 has no data group: skipped.
        let e = find_path(&mut d, &name_segments("form1[0].Page1[0].Name[0]")).unwrap();
        assert_eq!(e.text(), "a");
        let e = find_path(&mut d, &name_segments("form1[0].Page1[0].Sub[0].City[0]")).unwrap();
        assert_eq!(e.text(), "b");
        assert!(find_path(&mut d, &name_segments("form1[0].Missing[0]")).is_none());
    }
}
