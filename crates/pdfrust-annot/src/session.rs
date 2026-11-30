//! The edit session: the objects changed or added so far, the document as
//! they make it (for display), and the incremental update that saves them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hayro_syntax::object::{Object, ObjectIdentifier};
use pdfrust_core::kurbo::{Affine, Point, Rect};
use pdfrust_scene::Document;

use crate::crypto::{perm, Security};
use crate::form::Forms;
use crate::incr::{self, Trailer};
use crate::obj::{from_object, ident, write_indirect, Dict, Id, Obj};
use crate::source::EditedSource;

/// Where a page is and how its own space (points, y down, after `/Rotate`
/// and the crop box, `/UserUnit` applied, as the reader shows it) relates
/// to PDF user space.
#[derive(Debug, Clone, Copy)]
pub struct PageGeo {
    pub id: Id,
    /// User space -> page space (includes the `/UserUnit` scale, as
    /// `pdfrust_scene`'s page transform does).
    pub to_page: Affine,
    /// The shown page in page space (points, `/UserUnit` applied).
    pub size: (f64, f64),
    /// `/UserUnit` (1 unless a sensible positive number): page-space
    /// points per user space unit.
    pub unit: f64,
}

impl PageGeo {
    /// The geometry of `page`, consistent with `pdfrust_scene::Document`'s
    /// page space (`Document::page_size`, its page transform).
    pub fn of(id: Id, page: &hayro_syntax::page::Page<'_>) -> Self {
        let uu = page.user_unit() as f64;
        let unit = if uu.is_finite() && uu > 0.0 { uu } else { 1.0 };
        let c = page.initial_transform(true).as_coeffs();
        let (w, h) = page.render_dimensions();
        PageGeo { id, to_page: Affine::scale(unit) * Affine::new(c), size: (w as f64 * unit, h as f64 * unit), unit }
    }

    /// A length in page space (points) as user space units.
    pub fn to_user_len(&self, len: f64) -> f64 {
        len / self.unit
    }

    pub fn to_user(&self, p: Point) -> Point {
        self.to_page.inverse() * p
    }

    pub fn user_rect_to_page(&self, r: [f64; 4]) -> Rect {
        self.to_page.transform_rect_bbox(Rect::new(r[0], r[1], r[2], r[3]))
    }
}

/// The result of [`EditSession::apply`]: what the display needs.
pub struct Applied {
    /// The document with all changes so far; for the render engine.
    pub source: Arc<EditedSource>,
    /// Pages that look different since the previous `apply`.
    pub pages: Vec<usize>,
}

pub struct EditSession {
    pub(crate) base: Arc<Document>,
    pub(crate) trailer: Trailer,
    /// Changed and new objects: number -> (generation, object).
    pub(crate) store: BTreeMap<u32, (i32, Obj)>,
    next: u32,
    pub(crate) pages: Vec<PageGeo>,
    /// Pages whose rendering may differ from the file's.
    changed: BTreeSet<usize>,
    /// Pages changed since the last `apply`.
    pending: BTreeSet<usize>,
    pub(crate) author: String,
    pub(crate) forms: Option<Forms>,
    /// Counter for unique annotation names (`/NM`).
    pub(crate) seq: u64,
    /// Changes since the session started (or was last saved).
    edits: u64,
    /// The document's security handler (encrypted documents): new and
    /// changed objects are encrypted with it when written.
    security: Option<Security>,
    /// The first number of the objects this session adds.
    first_new: u32,
    /// Changes made now are not the user's (see [`EditSession::put_quiet`]).
    pub(crate) quiet: bool,
    /// The password the document was opened with (encrypted documents).
    password: Vec<u8>,
}

/// What an encrypted document allows (its `/P`; everything when opened
/// with the owner password, or when it is not encrypted).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Permissions {
    pub encrypted: bool,
    /// Opened with the owner password.
    pub owner: bool,
    /// Add and change annotations (bit 6).
    pub annotate: bool,
    /// Fill in form fields (bit 6, or bit 9).
    pub fill_forms: bool,
    /// Change the document otherwise (bit 4).
    pub modify: bool,
    pub print: bool,
    pub copy: bool,
}

/// Digital signatures of a document, for a warning before it is changed: an
/// incremental update keeps the signed bytes, but a certification
/// (`DocMDP`) may forbid the change, and readers show changes after a
/// signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Signatures {
    /// Signature fields that are signed: their `/V` is a signature
    /// dictionary (`/Type /Sig` or `/DocTimeStamp`, or no `/Type`, with
    /// `/Contents`).
    pub count: usize,
    /// `SignaturesExist` in the form's `/SigFlags`. Only a hint: writers
    /// set it for forms whose signature fields are all still empty, so it
    /// does not make [`Signatures::is_signed`] true.
    pub flagged: bool,
    /// The certification's permission level (`/Perms /DocMDP`): 1 no
    /// changes, 2 form filling and signing, 3 also annotations.
    pub doc_mdp: Option<u8>,
}

impl Signatures {
    /// Some signature field holds a signature, or the document is
    /// certified. An empty signature field (even with `SignaturesExist` in
    /// `/SigFlags`) is not a signature.
    pub fn is_signed(&self) -> bool {
        self.count > 0 || self.doc_mdp.is_some()
    }

    /// The raw `/AcroForm /SigFlags` bit 1 (`SignaturesExist`).
    pub fn signatures_exist_flag(&self) -> bool {
        self.flagged
    }

    /// Whether the certification allows adding or changing annotations.
    pub fn allows_annotations(&self) -> bool {
        self.doc_mdp.is_none_or(|p| p >= 3)
    }

    /// Whether the certification allows filling in form fields.
    pub fn allows_form_filling(&self) -> bool {
        self.doc_mdp.is_none_or(|p| p >= 2)
    }
}

/// The name annotations are signed with: the Windows user name.
pub fn user_name() -> String {
    std::env::var("PDFRUST_AUTHOR")
        .or_else(|_| std::env::var("USERNAME"))
        .or_else(|_| std::env::var("USER"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "User".into())
}

impl EditSession {
    /// Start editing `doc` (the file as opened). Fails for documents that
    /// cannot take an incremental update (damaged cross-reference data, an
    /// encryption that is not supported or needs a password); the message
    /// says why. An encrypted document is edited with the empty password
    /// (documents with only an owner password); see
    /// [`EditSession::new_with_password`].
    pub fn new(doc: Arc<Document>) -> Result<Self, String> {
        Self::new_with_password(doc, b"")
    }

    /// [`EditSession::new`] for an encrypted document opened with
    /// `password` (its user or owner password): changes are encrypted with
    /// the document's key; `/P` decides what may be changed (everything
    /// with the owner password).
    pub fn new_with_password(doc: Arc<Document>, password: &[u8]) -> Result<Self, String> {
        let pdf = doc.pdf();
        let data = pdf.data().as_ref();
        let trailer = incr::read_trailer(data).map_err(|e| format!("Changes to this document cannot be saved: {e}."))?;
        let security = if trailer.encrypted || pdf.xref().is_encrypted() {
            let dict = match &trailer.encrypt {
                Some(Obj::Dict(d)) => Some(d.clone()),
                Some(Obj::Ref(n, g)) => incr::read_raw_dict(data, (*n, *g)),
                _ => None,
            }
            .ok_or("This document is encrypted, and its encryption dictionary cannot be read; changes to it cannot be saved.")?;
            let id0 = trailer.id.as_ref().map(|(a, _)| a.clone()).unwrap_or_default();
            let sec = Security::new(&dict, &id0, password)
                .map_err(|e| format!("This document is encrypted and {e}; changes to it cannot be saved."))?;
            if !sec.allows(perm::ANNOTATE) && !sec.allows_form_filling() {
                return Err("This document is encrypted, and its permissions do not allow adding comments or filling in forms (only its owner password does).".into());
            }
            Some(sec)
        } else {
            None
        };
        let mut pages = Vec::with_capacity(pdf.pages().len());
        for (i, p) in pdf.pages().iter().enumerate() {
            let id = p.raw().obj_id().map(|o| (o.obj_number, o.gen_number)).ok_or_else(|| {
                format!("Page {} of this document is not an indirect object; it cannot be edited.", i + 1)
            })?;
            pages.push(PageGeo::of(id, p));
        }
        // New objects go above every number any section of the file lists
        // and every /Size it states (a file may be wrong about /Size, a
        // hybrid file's stream may list more than its table), and above any
        // object the reader found otherwise (a repaired file).
        let mut next = trailer.next_free.max(1);
        for _ in 0..4096 {
            let taken = (0..4).any(|g| pdf.xref().get::<Object<'_>>(ObjectIdentifier::new(next, g)).is_some());
            if !taken {
                break;
            }
            next += 1;
        }
        Ok(Self {
            base: doc,
            trailer,
            store: BTreeMap::new(),
            next,
            pages,
            changed: BTreeSet::new(),
            pending: BTreeSet::new(),
            author: user_name(),
            forms: None,
            seq: 0,
            edits: 0,
            security,
            first_new: next,
            quiet: false,
            password: password.to_vec(),
        })
    }

    /// What the document allows to be changed.
    pub fn permissions(&self) -> Permissions {
        match &self.security {
            None => Permissions {
                encrypted: false,
                owner: true,
                annotate: true,
                fill_forms: true,
                modify: true,
                print: true,
                copy: true,
            },
            Some(s) => Permissions {
                encrypted: true,
                owner: s.owner,
                annotate: s.allows(perm::ANNOTATE),
                fill_forms: s.allows_form_filling(),
                modify: s.allows(perm::MODIFY),
                print: s.allows(perm::PRINT),
                copy: s.allows(perm::COPY),
            },
        }
    }

    pub(crate) fn check_annotate(&self) -> Result<(), String> {
        if self.permissions().annotate {
            Ok(())
        } else {
            Err("the document's permissions do not allow adding or changing comments".into())
        }
    }

    pub(crate) fn check_fill(&self) -> Result<(), String> {
        if self.permissions().fill_forms {
            Ok(())
        } else {
            Err("the document's permissions do not allow filling in its form".into())
        }
    }

    /// The document's digital signatures (see [`Signatures`]): show a
    /// warning before the first change when [`Signatures::is_signed`].
    pub fn signatures(&self) -> Signatures {
        let mut s = Signatures::default();
        let Some(catalog) = self.get_dict(self.trailer.root) else { return s };
        // Certification: /Perms /DocMDP -> signature -> /Reference [<< /TransformMethod /DocMDP /TransformParams << /P n >> >>].
        if let Some(Obj::Dict(perms)) = catalog.get("Perms").and_then(|p| self.resolve(p)) {
            if let Some(Obj::Dict(sig)) = perms.get("DocMDP").and_then(|d| self.resolve(d)) {
                let mut level = 2u8;
                if let Some(Obj::Array(refs)) = sig.get("Reference").and_then(|r| self.resolve(r)) {
                    for r in refs {
                        let Some(Obj::Dict(r)) = self.resolve(&r) else { continue };
                        if r.name("TransformMethod") != Some(b"DocMDP") {
                            continue;
                        }
                        if let Some(Obj::Dict(tp)) = r.get("TransformParams").and_then(|t| self.resolve(t)) {
                            if let Some(p) = tp.get("P").and_then(|p| self.resolve(p)).and_then(|p| p.as_f64()) {
                                level = (p as i64).clamp(1, 3) as u8;
                            }
                        }
                    }
                }
                s.doc_mdp = Some(level);
            }
        }
        if let Some(Obj::Dict(af)) = catalog.get("AcroForm").and_then(|a| self.resolve(a)) {
            let flags = af.get("SigFlags").and_then(|f| self.resolve(f)).and_then(|f| f.as_f64()).unwrap_or(0.0) as u32;
            s.flagged = flags & 1 != 0;
        }
        let forms;
        let fields = match &self.forms {
            Some(f) => &f.fields,
            None => {
                forms = self.read_forms();
                &forms.fields
            }
        };
        s.count = fields.iter().filter(|f| f.kind == crate::form::FieldKind::Signature && f.signed && self.holds_signature(f.id)).count();
        s
    }

    /// Whether field `id`'s value (`/V`, inherited through `/Parent`) is a
    /// signature dictionary: `/Contents`, and `/Type` (optional) `/Sig` or
    /// `/DocTimeStamp`.
    fn holds_signature(&self, id: Id) -> bool {
        let mut cur = self.get_dict(id);
        for _ in 0..32 {
            let Some(d) = cur else { return false };
            if let Some(v) = d.get("V") {
                let Some(Obj::Dict(v)) = self.resolve(v) else { return false };
                let type_ok = match v.get("Type").and_then(|t| self.resolve(t)) {
                    None => true,
                    Some(Obj::Name(n)) => n == b"Sig" || n == b"DocTimeStamp",
                    Some(_) => false,
                };
                return type_ok && matches!(v.get("Contents").and_then(|c| self.resolve(c)), Some(Obj::Str(_)));
            }
            cur = d.get("Parent").and_then(|p| p.as_ref_id()).and_then(|p| self.get_dict(p));
        }
        false
    }

    /// Whether the document is digitally signed or certified.
    pub fn is_signed(&self) -> bool {
        self.signatures().is_signed()
    }

    /// The certification level (`/DocMDP` `/P`: 1, 2 or 3), if certified.
    pub fn doc_mdp(&self) -> Option<u8> {
        self.signatures().doc_mdp
    }

    /// The document as opened (without the changes).
    pub fn base(&self) -> &Arc<Document> {
        &self.base
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn page(&self, index: usize) -> Option<&PageGeo> {
        self.pages.get(index)
    }

    /// Whether anything was changed (since the start or the last save).
    pub fn is_dirty(&self) -> bool {
        self.edits > 0
    }

    /// Changes made so far (for a quick "did anything happen" check).
    pub fn edit_count(&self) -> u64 {
        self.edits
    }

    pub fn author(&self) -> &str {
        &self.author
    }

    /// Sign what is added from now on (annotations, replies, states) with
    /// `name` (the application's author setting); a blank name is ignored.
    pub fn set_author(&mut self, name: &str) {
        if !name.trim().is_empty() {
            self.author = name.trim().to_owned();
        }
    }

    // ------------------------------------------------------------ objects

    /// An object as it is now (changed or from the file).
    pub fn get(&self, id: Id) -> Option<Obj> {
        if let Some((g, o)) = self.store.get(&id.0) {
            return (*g == id.1).then(|| o.clone());
        }
        let o = self.base.pdf().xref().get::<Object<'_>>(ident(id))?;
        Some(from_object(o, 0))
    }

    pub fn get_dict(&self, id: Id) -> Option<Dict> {
        match self.get(id)? {
            Obj::Dict(d) => Some(d),
            _ => None,
        }
    }

    /// `o`, or the object it refers to.
    pub fn resolve(&self, o: &Obj) -> Option<Obj> {
        match o {
            Obj::Ref(n, g) => self.get((*n, *g)),
            o => Some(o.clone()),
        }
    }

    pub(crate) fn put(&mut self, id: Id, o: Obj) {
        self.store.insert(id.0, (id.1, o));
        if !self.quiet {
            self.edits += 1;
        }
    }

    /// [`EditSession::put`] without counting it as a change of the user's
    /// (appearances made for a document that asks for them).
    pub(crate) fn put_quiet(&mut self, id: Id, o: Obj) {
        self.store.insert(id.0, (id.1, o));
    }

    pub(crate) fn add_quiet(&mut self, o: Obj) -> Id {
        let id = self.alloc();
        self.put_quiet(id, o);
        id
    }

    /// Forget `id` and the new objects only it led to (references from it,
    /// followed while they are objects this session added), so that what is
    /// deleted or replaced before a save is not written. Objects of the
    /// file are never touched; `keep` is not removed either.
    pub(crate) fn drop_new_tree(&mut self, id: Id, keep: Option<Id>) {
        let mut todo = vec![id];
        let mut seen = BTreeSet::new();
        while let Some(i) = todo.pop() {
            if !seen.insert(i.0) || !self.is_new(i) {
                continue;
            }
            let Some((g, o)) = self.store.get(&i.0) else { continue };
            if *g != i.1 {
                continue;
            }
            refs_of(o, &mut todo);
            if Some(i) != keep {
                self.store.remove(&i.0);
            }
        }
    }

    /// Whether `id` is an object this session added (not one of the file).
    pub(crate) fn is_new(&self, id: Id) -> bool {
        id.0 >= self.first_new && self.store.contains_key(&id.0)
    }

    pub(crate) fn alloc(&mut self) -> Id {
        let id = (self.next, 0);
        self.next += 1;
        id
    }

    pub(crate) fn add(&mut self, o: Obj) -> Id {
        let id = self.alloc();
        self.put(id, o);
        id
    }

    /// Note that `page` looks different now.
    pub(crate) fn touch(&mut self, page: usize) {
        self.changed.insert(page);
        self.pending.insert(page);
    }

    /// The entries of the page's `/Annots` (references or direct dicts).
    pub fn page_annots(&self, page: usize) -> Vec<Obj> {
        let Some(geo) = self.pages.get(page) else { return Vec::new() };
        let Some(dict) = self.get_dict(geo.id) else { return Vec::new() };
        match dict.get("Annots").and_then(|a| self.resolve(a)) {
            Some(Obj::Array(a)) => a,
            _ => Vec::new(),
        }
    }

    /// Replace the page's `/Annots` (in the array object it refers to, if
    /// it is one, else in the page dictionary).
    pub(crate) fn set_page_annots(&mut self, page: usize, annots: Vec<Obj>) {
        let Some(geo) = self.pages.get(page).copied() else { return };
        let Some(mut dict) = self.get_dict(geo.id) else { return };
        if let Some(Obj::Ref(n, g)) = dict.get("Annots") {
            let id = (*n, *g);
            if matches!(self.get(id), Some(Obj::Array(_))) {
                self.put(id, Obj::Array(annots));
                self.touch(page);
                return;
            }
        }
        dict.set("Annots", Obj::Array(annots));
        self.put(geo.id, Obj::Dict(dict));
        self.touch(page);
    }

    // ------------------------------------------------------------ display

    /// The objects as they are written: encrypted for an encrypted document
    /// (also for display: the reader decrypts the overlay like the file).
    fn written(&self, objects: Vec<(Id, Obj)>) -> Vec<(Id, Obj)> {
        match &self.security {
            None => objects,
            Some(s) => objects.into_iter().map(|(id, o)| (id, s.encrypt_obj(id, &o))).collect(),
        }
    }

    /// The overlay (serialized changed objects and their offsets).
    fn overlay(&self) -> (Vec<u8>, Vec<(ObjectIdentifier, usize)>) {
        let mut data = Vec::new();
        let mut index = Vec::with_capacity(self.store.len());
        let objects = self.written(self.store.iter().map(|(&n, (g, o))| ((n, *g), o.clone())).collect());
        for (id, o) in &objects {
            index.push((ObjectIdentifier::new(id.0, id.1), data.len()));
            write_indirect(&mut data, *id, o);
        }
        (data, index)
    }

    /// The document with every change so far, and the pages that changed
    /// since the last call (to be drawn again).
    pub fn apply(&mut self) -> Result<Applied, String> {
        let edited = self.edited_document()?;
        let pages: Vec<usize> = std::mem::take(&mut self.pending).into_iter().collect();
        let source = EditedSource::new(self.base.clone(), edited, &self.changed);
        Ok(Applied { source, pages })
    }

    /// The document with every change so far.
    pub fn edited_document(&self) -> Result<Arc<Document>, String> {
        if self.security.is_some() {
            // hayro-syntax refuses overlays on encrypted files (it assumes
            // they hold plain objects; ours are encrypted like the file's):
            // read the file with the update appended instead. Slower (the
            // caches are not shared), but right.
            let mut bytes = self.base.pdf().data().as_ref().to_vec();
            bytes.extend_from_slice(&self.update_bytes());
            let pw = String::from_utf8_lossy(&self.password).into_owned();
            return Document::from_bytes_with_password(Arc::new(bytes), &pw).map_err(|e| e.to_string());
        }
        let (data, index) = self.overlay();
        self.base.with_overlay(data, index).map_err(|e| e.to_string())
    }

    // --------------------------------------------------------------- save

    /// The bytes to append to the file to save the changes.
    pub fn update_bytes(&self) -> Vec<u8> {
        let mut objects: Vec<(Id, Obj)> = self.store.iter().map(|(&n, (g, o))| ((n, *g), o.clone())).collect();
        // A form that asks readers to make appearances (/NeedAppearances)
        // stops asking once every widget has one.
        if let Some((id, o)) = self.need_appearances_cleared() {
            match objects.iter_mut().find(|(i, _)| *i == id) {
                Some(slot) => slot.1 = o,
                None => objects.push((id, o)),
            }
        }
        let objects = self.written(objects);
        let refs: Vec<(Id, &Obj)> = objects.iter().map(|(id, o)| (*id, o)).collect();
        incr::build_update(self.base.pdf().data().as_ref(), &self.trailer, &refs, self.next)
    }

    /// Write the file with the changes appended to the temporary file for
    /// `target` (see [`incr::write_temp`]); `target` itself is not touched.
    pub fn write_temp(&self, target: &Path) -> std::io::Result<PathBuf> {
        let update = self.update_bytes();
        incr::write_temp(target, self.base.pdf().data().as_ref(), &update)
    }

    /// The changed objects, without the document (to keep them while the
    /// file is replaced, see [`EditSession::rebase`]).
    pub fn into_changes(self) -> Changes {
        let settings = self.current_settings();
        Changes { store: self.store, next: self.next, changed: self.changed, seq: self.seq, edits: self.edits, first_new: self.first_new, settings }
    }

    /// Continue a session on `doc`, the same file opened again (after a
    /// save that failed, for instance).
    pub fn rebase(doc: Arc<Document>, changes: Changes) -> Result<Self, String> {
        Self::rebase_with_password(doc, changes, b"")
    }

    /// [`EditSession::rebase`] for an encrypted document opened with
    /// `password`.
    pub fn rebase_with_password(doc: Arc<Document>, changes: Changes, password: &[u8]) -> Result<Self, String> {
        let mut s = Self::new_with_password(doc, password)?;
        s.first_new = s.first_new.min(changes.first_new);
        s.store = changes.store;
        s.next = s.next.max(changes.next);
        s.pending = changes.changed.clone();
        s.changed = changes.changed;
        s.seq = changes.seq;
        s.edits = changes.edits;
        if let Some(settings) = changes.settings {
            // Only the values: what they did is among the changes.
            *s.settings_mut() = settings;
        }
        Ok(s)
    }

    /// Pages with changes.
    pub fn changed_pages(&self) -> impl Iterator<Item = usize> + '_ {
        self.changed.iter().copied()
    }

    /// Number of changed or new objects.
    pub fn object_count(&self) -> usize {
        self.store.len()
    }

    pub(crate) fn page_count_check(&self, page: usize) -> Result<&PageGeo, String> {
        self.pages.get(page).ok_or_else(|| format!("page {page} is out of range"))
    }
}

/// The references in `o`.
pub(crate) fn refs_of(o: &Obj, out: &mut Vec<Id>) {
    match o {
        Obj::Ref(n, g) => out.push((*n, *g)),
        Obj::Array(a) => a.iter().for_each(|v| refs_of(v, out)),
        Obj::Dict(d) | Obj::Stream(d, _) => d.0.iter().for_each(|(_, v)| refs_of(v, out)),
        _ => {}
    }
}

/// The changes of a session, detached from its document.
pub struct Changes {
    store: BTreeMap<u32, (i32, Obj)>,
    next: u32,
    first_new: u32,
    changed: BTreeSet<usize>,
    seq: u64,
    edits: u64,
    /// The form settings (their effects are in `store` already).
    settings: Option<crate::form::FormSettings>,
}
