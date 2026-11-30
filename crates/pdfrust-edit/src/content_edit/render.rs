//! Applying edits: each content stream with changed objects is
//! interpreted (`interp.rs`), the changed objects' operators are replaced
//! (or moved, wrapped with their graphics state) and every other operator
//! is copied byte for byte. Streams of forms with changed objects become
//! new forms for that one use; resources no longer used are dropped.

use std::collections::BTreeMap;

use pdfrust_annot::fonts::TextFont;
use rustc_hash::{FxHashMap, FxHashSet};

use super::fonts::{self, Fonts, Piece};
use super::interp::{self, quad_box, scale_x, Colour, Gs, Item, Line, Seq, Space, Stream};
use super::{Edit, Fail, Kind, Note, ObjectId, OrderStep, Refusal, TextPlan};
use crate::content::{self, Op};
use crate::redact::model::{Dict, Model, Obj};
use crate::redact::{apply_m, invert, mul, IDENTITY, M, R};
use crate::Progress;

/// What happens to one object.
#[derive(Debug, Clone, Default)]
struct Change {
    edits: Vec<usize>,
    delete: bool,
    transform: Option<M>,
    fill: Option<[f32; 3]>,
    stroke: Option<[f32; 3]>,
    text: Option<(String, bool)>,
    image: Option<Vec<u8>>,
    order: i32,
    /// A new name for the XObject it draws (a rewritten form).
    do_name: Option<Vec<u8>>,
    /// A line of a paragraph whose text another line's edit replaces.
    vacate: bool,
}

/// One piece of the new stream.
enum Out {
    Orig(usize),
    New(Op),
}

fn refused(e: usize) -> impl Fn(Refusal) -> Fail {
    move |r| Fail::Refused(e, r)
}

/// Apply every edit (by page); the notes and the pages changed.
pub(crate) fn apply_all(m: &mut Model<'_>, edits: &[Edit], progress: &Progress) -> Result<(Vec<Note>, Vec<usize>), Fail> {
    let mut by_page: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, e) in edits.iter().enumerate() {
        by_page.entry(e.page()).or_default().push(i);
    }
    let total = by_page.len();
    progress.set(0, total);
    let refs = super::ref_counts(m);
    let mut notes = Vec::new();
    let mut fonts = Fonts::new();
    let mut seq = Seq::default();
    let mut pages = Vec::new();
    for (k, (page, list)) in by_page.iter().enumerate() {
        if progress.is_cancelled() {
            return Err(Fail::Cancelled);
        }
        page_edit(m, &mut fonts, &mut seq, *page, list, edits, &refs, &mut notes)?;
        pages.push(*page);
        progress.set(k + 1, total);
    }
    Ok((notes, pages))
}

#[allow(clippy::too_many_arguments)]
fn page_edit<'a>(
    m: &mut Model<'a>,
    fonts: &mut Fonts<'a>,
    seq: &mut Seq,
    page: usize,
    list: &[usize],
    edits: &[Edit],
    refs: &FxHashMap<u32, usize>,
    notes: &mut Vec<Note>,
) -> Result<(), Fail> {
    let first = list[0];
    let s = interp::page_stream(m, fonts, seq, page).map_err(refused(first))?;
    let mut changes: Vec<(Vec<u32>, usize)> = Vec::new();
    let mut adds: Vec<usize> = Vec::new();
    for &e in list {
        match edits[e].id() {
            Some(id) => changes.push((id.0.clone(), e)),
            None => adds.push(e),
        }
    }
    let mut ctx = Ctx { page, edits, refs, notes, mcids: FxHashSet::default(), dropped: Vec::new() };
    let Some((data, res)) = process(m, fonts, seq, &mut ctx, s, &changes, &adds, 1, 0)? else { return Ok(()) };
    // Structure elements holding edited text lose replacement texts that
    // no longer match.
    let pid = m.pages[page];
    if !ctx.mcids.is_empty() && drop_struct_actual_text(m, pid, &ctx.mcids) {
        for e in ctx.dropped_or_first(first) {
            ctx.notes.push(Note::ActualTextDropped { edit: e });
        }
    }
    let cid = m.add_flate_stream(Dict::new(), &data);
    let pd = m.dict_mut(pid).expect("page");
    pd.set(b"Contents", Obj::Ref(cid));
    pd.set(b"Resources", Obj::Dict(res));
    for k in [&b"Thumb"[..], b"PieceInfo", b"LastModified"] {
        pd.remove(k);
    }
    Ok(())
}

struct Ctx<'c> {
    page: usize,
    edits: &'c [Edit],
    refs: &'c FxHashMap<u32, usize>,
    notes: &'c mut Vec<Note>,
    /// MCIDs (of the page's content) whose text changed.
    mcids: FxHashSet<i64>,
    /// Edits that changed text in marked content with an MCID.
    dropped: Vec<usize>,
}

impl Ctx<'_> {
    fn dropped_or_first(&self, first: usize) -> Vec<usize> {
        if self.dropped.is_empty() {
            vec![first]
        } else {
            let mut v = self.dropped.clone();
            v.dedup();
            v
        }
    }
}

/// Rewrite stream `s` with `changes` (id paths below it) and `adds`; the
/// new data and resources, or `None` when nothing changes.
#[allow(clippy::too_many_arguments)]
fn process<'a>(
    m: &mut Model<'a>,
    fonts: &mut Fonts<'a>,
    seq: &mut Seq,
    ctx: &mut Ctx<'_>,
    s: Stream,
    changes: &[(Vec<u32>, usize)],
    adds: &[usize],
    uses: usize,
    depth: usize,
) -> Result<Option<(Vec<u8>, Dict)>, Fail> {
    if changes.is_empty() && adds.is_empty() {
        return Ok(None);
    }
    let first = changes.first().map(|c| c.1).or(adds.first().copied()).unwrap_or(0);
    if s.truncated {
        return Err(Fail::Refused(first, Refusal::Unreadable));
    }
    if !adds.is_empty() && s.unbalanced {
        return Err(Fail::Refused(adds[0], Refusal::Unbalanced));
    }
    let mut res = s.res.clone();
    let mut local: BTreeMap<usize, Change> = BTreeMap::new();
    let mut candidates: Vec<(&'static [u8], Vec<u8>)> = Vec::new();
    let find = |op: u32, e: usize| -> Result<usize, Fail> {
        s.items.iter().position(|it| it.first == op as usize).ok_or(Fail::Refused(e, Refusal::NotFound))
    };
    // Changes inside forms first: each form with changes becomes a copy.
    let mut nested: BTreeMap<u32, Vec<(Vec<u32>, usize)>> = BTreeMap::new();
    for (path, e) in changes {
        if path.len() > 1 {
            nested.entry(path[0]).or_default().push((path[1..].to_vec(), *e));
        }
    }
    for (op, sub) in nested {
        let e = sub[0].1;
        let idx = find(op, e)?;
        let it = &s.items[idx];
        if it.kind != Kind::Form {
            return Err(Fail::Refused(e, Refusal::NotFound));
        }
        if depth + 1 >= interp::MAX_DEPTH {
            return Err(Fail::Refused(e, Refusal::TooDeep));
        }
        let fs = interp::form_stream(m, fonts, seq, &s, it).map_err(refused(e))?;
        let form_uses = interp::form_uses(&s, it, ctx.refs);
        let Some((fdata, fres)) = process(m, fonts, seq, ctx, fs, &sub, &[], form_uses, depth + 1)? else { continue };
        let (old_name, fid) = it.xobj.clone().expect("form");
        let d = m.dict(fid).cloned().unwrap_or_default();
        let mut nd = Dict::new();
        for (k, v) in &d.0 {
            if matches!(
                k.as_slice(),
                b"Length" | b"Filter" | b"DecodeParms" | b"F" | b"FFilter" | b"FDecodeParms" | b"DL" | b"Resources" | b"Metadata" | b"PieceInfo" | b"LastModified"
            ) {
                continue;
            }
            nd.0.push((k.clone(), v.clone()));
        }
        nd.set(b"Resources", Obj::Dict(fres));
        let nid = m.add_flate_stream(nd, &fdata);
        let name = add_resource(m, &mut res, b"XObject", b"CEX", Obj::Ref(nid));
        let c = local.entry(idx).or_default();
        c.do_name = Some(name);
        c.edits.extend(sub.iter().map(|x| x.1));
        candidates.push((b"XObject", old_name));
    }
    // This stream's own changes.
    for (path, e) in changes.iter().filter(|c| c.0.len() == 1) {
        let idx = find(path[0], *e)?;
        let c = local.entry(idx).or_default();
        c.edits.push(*e);
        match &ctx.edits[*e] {
            Edit::Delete { .. } => c.delete = true,
            Edit::Transform { matrix, .. } => {
                c.transform = Some(match c.transform {
                    Some(t) => mul(&t, matrix),
                    None => *matrix,
                })
            }
            Edit::Order { step, .. } => c.order += if *step == OrderStep::Forward { 1 } else { -1 },
            Edit::SetColor { fill, stroke, .. } => {
                if fill.is_some() {
                    c.fill = *fill;
                }
                if stroke.is_some() {
                    c.stroke = *stroke;
                }
            }
            Edit::ReplaceText { text, paragraph, .. } => c.text = Some((text.clone(), *paragraph)),
            Edit::ReplaceImage { data, .. } => c.image = Some(data.clone()),
            Edit::AddText { .. } | Edit::AddImage { .. } => {}
        }
    }
    // Paragraphs: the text goes to the first line, the others are emptied.
    let paras = interp::paragraphs(&s, uses > 1);
    let para_text: Vec<(usize, usize)> = local.iter().filter(|(_, c)| matches!(c.text, Some((_, true))) && !c.delete).map(|(i, c)| (*i, c.edits[0])).collect();
    for (idx, e) in para_text {
        let Some(p) = paras.iter().position(|p| p.lines.contains(&idx)) else { return Err(Fail::Refused(e, Refusal::NotParagraph)) };
        let head = paras[p].lines[0];
        if head != idx {
            let c = local.remove(&idx).expect("change");
            if local.get(&head).is_some_and(|h| h.text.is_some() || h.delete) {
                return Err(Fail::Refused(e, Refusal::Conflict));
            }
            let h = local.entry(head).or_default();
            h.text = c.text;
            h.edits.extend(c.edits);
            h.transform = h.transform.or(c.transform);
            h.fill = h.fill.or(c.fill);
            h.stroke = h.stroke.or(c.stroke);
        }
        for &l in &paras[p].lines[1..] {
            let c = local.entry(l).or_default();
            if c.text.is_some() || c.transform.is_some() || c.order != 0 || c.fill.is_some() || c.stroke.is_some() {
                return Err(Fail::Refused(e, Refusal::Conflict));
            }
            c.vacate = true;
            c.edits.push(e);
        }
    }
    // Objects reordered past ones reordered too: refused.
    let mut out_replace: FxHashMap<usize, (usize, Vec<Op>)> = FxHashMap::default();
    let mut before: FxHashMap<usize, Vec<Op>> = FxHashMap::default();
    let mut after: FxHashMap<usize, Vec<Op>> = FxHashMap::default();
    let mut patch: FxHashMap<usize, Op> = FxHashMap::default();
    let moved: FxHashSet<usize> = local.iter().filter(|(_, c)| c.order != 0 && !c.delete).map(|(i, _)| *i).collect();
    let para_of = |idx: usize| paras.iter().find(|p| p.lines.contains(&idx));
    for (&idx, c) in &local {
        let e = c.edits[0];
        let it = &s.items[idx];
        let can = interp::abilities(&s, it, para_of(idx));
        if c.delete || c.vacate {
            if c.delete {
                can.delete.clone().map_err(refused(e))?;
            }
            let ops = vacate(it).map_err(refused(e))?;
            out_replace.insert(it.first, (it.last, ops));
            used_names(it, &s, &mut candidates);
            if it.line.is_some() {
                note_text_change(&s, it, None, ctx, &mut patch, e);
            }
            continue;
        }
        // A cropped picture (or drawing) alone in its group with its crop:
        // the group moves whole, the crop with it (see `own_group`).
        let group = if c.transform.is_some() && c.order == 0 && !s.unbalanced { own_group(&s, idx) } else { None };
        if let Some(u) = &c.transform {
            can.transform.clone().map_err(refused(e))?;
            if invert(u).is_none() || invert(&it.gs.ctm).is_none() {
                return Err(Fail::Refused(e, Refusal::Degenerate));
            }
            match &group {
                Some(g) => clip_fits_group(it, u, g).map_err(refused(e))?,
                None => clip_fits(it, u).map_err(refused(e))?,
            }
        }
        if c.fill.is_some() || c.stroke.is_some() {
            can.recolor.clone().map_err(refused(e))?;
        }
        if c.order != 0 {
            can.reorder.clone().map_err(refused(e))?;
        }
        if c.image.is_some() {
            can.replace_image.clone().map_err(refused(e))?;
        }
        if let Some((_, para)) = &c.text {
            if *para { can.reflow.clone() } else { can.edit_text.clone() }.map_err(refused(e))?;
        }
        // The object's own drawing.
        let mut body: Vec<Op> = Vec::new();
        let mut new_xobj: Option<Vec<u8>> = c.do_name.clone();
        if let Some(data) = &c.image {
            let (nid, w, h) = super::images::new_image(m, data).map_err(refused(e))?;
            if let Some((_, old)) = &it.xobj {
                if let Some(oc) = m.dict(*old).and_then(|d| d.get(b"OC")).cloned() {
                    if let Some(d) = m.dict_mut(nid) {
                        d.set(b"OC", oc);
                    }
                }
            }
            if let Some(im) = &it.image {
                let (a, b) = (f64::from(im.width.max(1)) / f64::from(im.height.max(1)), f64::from(w.max(1)) / f64::from(h.max(1)));
                if (a / b - 1.0).abs() > 0.01 {
                    ctx.notes.push(Note::AspectChanged { edit: e });
                }
            }
            let name = add_resource(m, &mut res, b"XObject", b"CEIm", Obj::Ref(nid));
            if let Some((old, _)) = &it.xobj {
                candidates.push((b"XObject", old.clone()));
            }
            new_xobj = Some(name);
        }
        let text = it.line.as_ref().map(|l| (l, &it.gs));
        let c_text = it.gs.ctm;
        let ct = c.transform.map(|u| conj(&c_text, &u));
        match text {
            None if group.is_some() => {
                // The whole group, its crop included, under the change:
                // `q <change in the group's space> cm  q … crop … object Q  Q`.
                let (g, u) = (group.as_ref().expect("checked"), c.transform.expect("a group only with a change"));
                body.push(Op::new(b"q", Vec::new()));
                body.push(cm(&conj(&g.ctm, &u)));
                for i in g.start..=g.end {
                    if i == it.first {
                        if let Some(f) = c.fill {
                            if !it.fills {
                                return Err(Fail::Refused(e, Refusal::WrongKind));
                            }
                            body.extend(colour_ops(f, &it.gs.fill, false).map_err(refused(e))?);
                        }
                        if let Some(st) = c.stroke {
                            if !it.strokes {
                                return Err(Fail::Refused(e, Refusal::WrongKind));
                            }
                            body.extend(colour_ops(st, &it.gs.stroke, true).map_err(refused(e))?);
                        }
                    }
                    let op = &s.ops[i];
                    match (&new_xobj, op.op.as_slice()) {
                        (Some(n), b"Do") | (Some(n), b"BI") if (it.first..=it.last).contains(&i) => body.push(Op::new(b"Do", vec![Obj::Name(n.clone())])),
                        _ => body.push(op.clone()),
                    }
                }
                body.push(Op::new(b"Q", Vec::new()));
            }
            None => {
                for i in it.first..=it.last {
                    let op = &s.ops[i];
                    match (&new_xobj, op.op.as_slice()) {
                        (Some(n), b"Do") | (Some(n), b"BI") => body.push(Op::new(b"Do", vec![Obj::Name(n.clone())])),
                        _ => body.push(op.clone()),
                    }
                }
                let wrap = ct.is_some() || c.fill.is_some() || c.stroke.is_some();
                if wrap {
                    let mut w = vec![Op::new(b"q", Vec::new())];
                    if let Some(f) = c.fill {
                        if !it.fills {
                            return Err(Fail::Refused(e, Refusal::WrongKind));
                        }
                        w.extend(colour_ops(f, &it.gs.fill, false).map_err(refused(e))?);
                    }
                    if let Some(st) = c.stroke {
                        if !it.strokes {
                            return Err(Fail::Refused(e, Refusal::WrongKind));
                        }
                        w.extend(colour_ops(st, &it.gs.stroke, true).map_err(refused(e))?);
                    }
                    if let Some(x) = ct {
                        w.push(cm(&x));
                    }
                    w.extend(body);
                    w.push(Op::new(b"Q", Vec::new()));
                    body = w;
                }
            }
            Some((l, g)) => {
                let cur: (f64, f64, f64);
                let mut tb = Vec::new();
                if let Some(f) = c.fill {
                    tb.extend(colour_ops(f, &g.fill, false).map_err(refused(e))?);
                }
                if let Some(st) = c.stroke {
                    tb.extend(colour_ops(st, &g.stroke, true).map_err(refused(e))?);
                }
                // In place with a new matrix, or at a new place: the text
                // position before the line first.
                if ct.is_some() || c.order != 0 {
                    tb.extend(start_ops(l, g, ct.as_ref()).map_err(refused(e))?);
                }
                match &c.text {
                    Some((t, para)) => {
                        let plan = plan(m, fonts, &s, idx, t, *para, uses).map_err(refused(e))?;
                        let (shows, after) = text_ops(m, &mut res, it, l, &plan, ct.as_ref()).map_err(refused(e))?;
                        tb.extend(shows);
                        cur = after;
                        if let Some(sub) = &plan.substitute {
                            ctx.notes.push(Note::FontSubstituted { edit: e, font: sub.1.clone() });
                        }
                        if plan.overflow {
                            ctx.notes.push(Note::Overflow { edit: e });
                        }
                        let full: String = plan.lines.iter().map(|x| x.0.clone()).collect::<Vec<_>>().join(" ");
                        let lines: Vec<usize> = match &plan.para {
                            Some(p) => p.lines.clone(),
                            None => vec![idx],
                        };
                        for &li in &lines {
                            note_text_change(&s, &s.items[li], if li == idx { Some((&full, &lines)) } else { None }, ctx, &mut patch, e);
                        }
                        if let Some(n) = l.font_name.clone() {
                            candidates.push((b"Font", n));
                        }
                    }
                    None => {
                        for i in it.first..=it.last {
                            let op = &s.ops[i];
                            match (&ct, op.op.as_slice()) {
                                (Some(x), b"Tm") if op.operands.len() == 6 => {
                                    let t = [op.num(0), op.num(1), op.num(2), op.num(3), op.num(4), op.num(5)];
                                    tb.push(matrix_op(b"Tm", &mul(&t, x)));
                                }
                                _ => tb.push(op.clone()),
                            }
                        }
                        cur = (l.end_tc, l.end_tw, l.end_tl);
                    }
                }
                if c.fill.is_some() {
                    tb.extend(restore_colour(&g.fill, false).map_err(refused(e))?);
                }
                if c.stroke.is_some() {
                    tb.extend(restore_colour(&g.stroke, true).map_err(refused(e))?);
                }
                if c.order == 0 {
                    // The text position after the line as it was.
                    let changed = ct.is_some() || c.text.is_some();
                    if changed {
                        tb.extend(restore_end(l, g, cur, true).map_err(refused(e))?);
                    }
                }
                body = tb;
            }
        }
        if c.order == 0 {
            let unchanged_body = c.transform.is_none() && c.fill.is_none() && c.stroke.is_none() && c.text.is_none() && c.image.is_none();
            if unchanged_body {
                // Only the form it draws was rewritten.
                if let Some(n) = &c.do_name {
                    patch.insert(it.first, Op::new(b"Do", vec![Obj::Name(n.clone())]));
                }
            } else if let Some(g) = &group {
                out_replace.insert(g.start, (g.end, body));
            } else {
                out_replace.insert(it.first, (it.last, body));
            }
            continue;
        }
        // Reordered.
        let (pos, after_op, state, mc_p) = order_target(&s, idx, c.order, &moved).map_err(refused(e))?;
        let (open, close) = replicate(&s, &state, &mc_p, it).map_err(refused(e))?;
        let mut ins = open;
        ins.push(Op::new(b"q", Vec::new()));
        ins.extend(close.1);
        if let Some(l) = &it.line {
            ins.push(Op::new(b"BT", Vec::new()));
            ins.extend(text_state(&it.gs).map_err(refused(e))?);
            let _ = l;
            ins.extend(body);
            ins.push(Op::new(b"ET", Vec::new()));
        } else {
            ins.extend(body);
        }
        ins.push(Op::new(b"Q", Vec::new()));
        for _ in 0..close.0 {
            ins.push(Op::new(b"EMC", Vec::new()));
        }
        if after_op {
            after.entry(pos).or_default().extend(ins);
        } else {
            before.entry(pos).or_default().extend(ins);
        }
        let ops = vacate(it).map_err(refused(e))?;
        out_replace.insert(it.first, (it.last, ops));
    }
    // New content at the end of the page.
    let mut tail: Vec<Op> = Vec::new();
    for &e in adds {
        tail.extend(addition(m, &mut res, ctx.page, &ctx.edits[e]).map_err(refused(e))?);
    }
    // The new sequence.
    let mut seqv: Vec<Out> = Vec::new();
    let mut i = 0;
    while i < s.ops.len() {
        if let Some(b) = before.remove(&i) {
            seqv.extend(b.into_iter().map(Out::New));
        }
        let mut end = i;
        if let Some((last, ops)) = out_replace.remove(&i) {
            seqv.extend(ops.into_iter().map(Out::New));
            end = last;
        } else if let Some(op) = patch.remove(&i) {
            seqv.push(Out::New(op));
        } else {
            seqv.push(Out::Orig(i));
        }
        for k in i..=end {
            if let Some(a) = after.remove(&k) {
                seqv.extend(a.into_iter().map(Out::New));
            }
        }
        i = end + 1;
    }
    // Resources no longer named go.
    prune(m, &s, &seqv, &tail, &mut res, &candidates);
    let mut data = Vec::with_capacity(s.data.len() + 256);
    let wrap = !tail.is_empty();
    if wrap {
        data.extend_from_slice(b"q\n");
    }
    for p in &seqv {
        match p {
            Out::Orig(i) => {
                let (a, b) = s.spans[*i];
                data.extend_from_slice(&s.data[a..b]);
                data.push(b'\n');
            }
            Out::New(op) => content::write(std::slice::from_ref(op), &mut data),
        }
    }
    if wrap {
        for _ in 0..s.end_depth {
            data.extend_from_slice(b"Q\n");
        }
        data.extend_from_slice(b"Q\n");
        content::write(&tail, &mut data);
    }
    Ok(Some((data, res)))
}

// ------------------------------------------------------------- helpers

/// `ctm · u · ctm⁻¹`: the change `u` (user space) in the space of `ctm`.
fn conj(ctm: &M, u: &M) -> M {
    let inv = invert(ctm).unwrap_or(IDENTITY);
    mul(&mul(ctm, u), &inv)
}

fn matrix_op(op: &[u8], x: &M) -> Op {
    Op::new(op, x.iter().map(|v| Obj::Real(*v)).collect())
}

fn cm(x: &M) -> Op {
    matrix_op(b"cm", x)
}

fn nums(op: &[u8], v: &[f64]) -> Op {
    Op::new(op, v.iter().map(|x| Obj::Real(*x)).collect())
}

/// Put `value` into category `cat` of `res` under a new name (copies of
/// the dictionaries: shared ones are not changed).
pub(crate) fn add_resource(m: &Model<'_>, res: &mut Dict, cat: &[u8], prefix: &[u8], value: Obj) -> Vec<u8> {
    let mut sub = res.get(cat).and_then(|o| m.resolve_dict(o)).cloned().unwrap_or_default();
    let mut i = 1;
    let name = loop {
        let mut n = prefix.to_vec();
        n.extend_from_slice(i.to_string().as_bytes());
        if !sub.contains(&n) {
            break n;
        }
        i += 1;
    };
    sub.set(&name, value);
    res.set(cat, Obj::Dict(sub));
    name
}

/// The resource names an object's operators use (candidates to drop).
fn used_names(it: &Item, s: &Stream, out: &mut Vec<(&'static [u8], Vec<u8>)>) {
    for op in &s.ops[it.first..=it.last] {
        match op.op.as_slice() {
            b"Do" => {
                if let Some(n) = op.last_name() {
                    out.push((b"XObject", n.to_vec()));
                }
            }
            b"sh" => {
                if let Some(n) = op.last_name() {
                    out.push((b"Shading", n.to_vec()));
                }
            }
            _ => {}
        }
    }
    if let Some(n) = it.line.as_ref().and_then(|l| l.font_name.clone()) {
        out.push((b"Font", n));
    }
}

fn names_of(o: &Obj, out: &mut FxHashSet<Vec<u8>>) {
    match o {
        Obj::Name(n) => {
            out.insert(n.clone());
        }
        Obj::Arr(a) => a.iter().for_each(|x| names_of(x, out)),
        Obj::Dict(d) => d.0.iter().for_each(|(_, v)| names_of(v, out)),
        _ => {}
    }
}

fn op_names(op: &Op, out: &mut FxHashSet<Vec<u8>>) {
    op.operands.iter().for_each(|o| names_of(o, out));
    if let Some(img) = &op.inline {
        img.dict.0.iter().for_each(|(_, v)| names_of(v, out));
    }
}

/// Drop the resources in `candidates` that nothing names any more (also
/// not a form without resources of its own drawn here).
fn prune(m: &Model<'_>, s: &Stream, seqv: &[Out], tail: &[Op], res: &mut Dict, candidates: &[(&'static [u8], Vec<u8>)]) {
    if candidates.is_empty() {
        return;
    }
    let mut used: FxHashSet<Vec<u8>> = FxHashSet::default();
    let mut dos: Vec<Vec<u8>> = Vec::new();
    let mut visit = |op: &Op, used: &mut FxHashSet<Vec<u8>>| {
        op_names(op, used);
        if op.is(b"Do") {
            if let Some(n) = op.last_name() {
                dos.push(n.to_vec());
            }
        }
    };
    for p in seqv {
        match p {
            Out::Orig(i) => visit(&s.ops[*i], &mut used),
            Out::New(op) => visit(op, &mut used),
        }
    }
    for op in tail {
        visit(op, &mut used);
    }
    // Forms drawn here that use these resources themselves.
    for n in dos {
        let Some(id) = interp::lookup(m, res, b"XObject", &n).and_then(|o| o.as_ref_id()) else { continue };
        if m.dict(id).is_some_and(|d| d.name(b"Subtype") == Some(b"Form") && !d.contains(b"Resources")) {
            if let Some(data) = m.decoded(id) {
                for op in content::parse(&data).ops {
                    op_names(&op, &mut used);
                }
            } else {
                return;
            }
        }
    }
    for (cat, name) in candidates {
        if used.contains(name) {
            continue;
        }
        if let Some(mut sub) = res.get(cat).and_then(|o| m.resolve_dict(o)).cloned() {
            if sub.remove(name).is_some() {
                res.set(cat, Obj::Dict(sub));
            }
        }
    }
}

/// Colour operators for `rgb` in the family of `c` (gray, RGB, CMYK).
fn colour_ops(rgb: [f32; 3], c: &Colour, stroke: bool) -> Result<Vec<Op>, Refusal> {
    let [r, g, b] = rgb.map(|v| f64::from(v.clamp(0.0, 1.0)));
    let (op, v): (&[u8], Vec<f64>) = match c.space {
        Space::Pattern => return Err(Refusal::Pattern),
        Space::Gray => (if stroke { b"G" } else { b"g" }, vec![0.299 * r + 0.587 * g + 0.114 * b]),
        Space::Cmyk => {
            let k = 1.0 - r.max(g).max(b);
            let f = |x: f64| if k >= 1.0 { 0.0 } else { (1.0 - x - k) / (1.0 - k) };
            (if stroke { b"K" } else { b"k" }, vec![f(r), f(g), f(b), k])
        }
        Space::Rgb | Space::Other(_) => (if stroke { b"RG" } else { b"rg" }, vec![r, g, b]),
    };
    Ok(vec![nums(op, &v)])
}

/// The operators that set colour `c` again (in the stream it was set in).
fn restore_colour(c: &Colour, stroke: bool) -> Result<Vec<Op>, Refusal> {
    if c.ops.is_empty() {
        return Ok(vec![nums(if stroke { b"G" } else { b"g" }, &[0.0])]);
    }
    Ok(c.ops.clone())
}

/// A drawing (not text) alone in a `q … Q` group together with clipping
/// paths of its own, as a cropped picture is written (Word and most other
/// writers: `q <cm> <rect> W n <cm> /Im Do Q`). Moving only the object
/// would leave its crop behind; moving the group moves both, and shows
/// exactly what was shown before, somewhere else.
pub(crate) struct OwnGroup {
    /// The group's `q` and `Q`.
    pub start: usize,
    pub end: usize,
    /// How many of the object's clips (the last ones) the group sets.
    pub clips: usize,
    /// The matrix in effect at the group's `q`.
    pub ctm: M,
}

pub(crate) fn own_group(s: &Stream, idx: usize) -> Option<OwnGroup> {
    let it = &s.items[idx];
    if it.line.is_some() || it.bt.is_some() {
        return None;
    }
    // The `q` that opens the group the object is in, and its `Q`.
    let mut depth = 0usize;
    let mut start = None;
    for i in (0..it.first).rev() {
        match s.ops[i].op.as_slice() {
            b"Q" => depth += 1,
            b"q" if depth == 0 => {
                start = Some(i);
                break;
            }
            b"q" => depth -= 1,
            _ => {}
        }
    }
    let start = start?;
    let mut depth = 0usize;
    let mut end = None;
    for i in it.last + 1..s.ops.len() {
        match s.ops[i].op.as_slice() {
            b"q" => depth += 1,
            b"Q" if depth == 0 => {
                end = Some(i);
                break;
            }
            b"Q" => depth -= 1,
            _ => {}
        }
    }
    let end = end?;
    // Nothing else is drawn in it, and no text object or marked content
    // crosses its edges.
    if s.items.iter().enumerate().any(|(j, o)| j != idx && o.last >= start && o.first <= end) {
        return None;
    }
    if s.bts.iter().any(|b| b.begin <= end && b.end.unwrap_or(usize::MAX) >= start) {
        return None;
    }
    // A marked-content sequence either lies inside the group or encloses
    // it; one that starts inside and ends outside (or the other way) would
    // be cut by the group's new `q … Q`.
    let inside = |i: usize| i > start && i < end;
    if s.mcs.iter().any(|m| inside(m.begin) != m.end.is_some_and(inside)) {
        return None;
    }
    // The clips and matrices the group sets before the object (its own
    // level: nested `q … Q` before it leave nothing behind).
    let (mut clips, mut inner, mut d) = (0usize, IDENTITY, 0usize);
    for i in start + 1..it.first {
        let op = &s.ops[i];
        match op.op.as_slice() {
            b"q" => d += 1,
            b"Q" => d = d.saturating_sub(1),
            b"W" | b"W*" if d == 0 => clips += 1,
            b"cm" if d == 0 && op.operands.len() == 6 => {
                let m = [op.num(0), op.num(1), op.num(2), op.num(3), op.num(4), op.num(5)];
                inner = mul(&m, &inner);
            }
            _ => {}
        }
    }
    if clips == 0 || clips > it.gs.clips.len() {
        return None;
    }
    let ctm = mul(&invert(&inner)?, &it.gs.ctm);
    Some(OwnGroup { start, end, clips, ctm })
}

/// [`clip_fits`] for an object moved with its own crop ([`own_group`]):
/// what shows (the object within its crop) must fit the clips around the
/// group, before and after `u`.
fn clip_fits_group(it: &Item, u: &M, g: &OwnGroup) -> Result<(), Refusal> {
    let mut shown = quad_box(&it.quad);
    let n = it.gs.clips.len();
    for c in &it.gs.clips[n - g.clips..] {
        let r = c.rect.unwrap_or(c.bbox);
        shown = R { x0: shown.x0.max(r.x0), y0: shown.y0.max(r.y0), x1: shown.x1.min(r.x1), y1: shown.y1.min(r.y1) };
    }
    if shown.is_empty() {
        // Nothing of it shows: moving it changes nothing anyone sees, but
        // there is no sensible place to check either.
        return Err(Refusal::Degenerate);
    }
    let moved = shown.map(u);
    for c in &it.gs.clips[..n - g.clips] {
        match c.rect {
            Some(r) => {
                let r = r.grow(0.5);
                if !(shown.inside(&r) && moved.inside(&r)) {
                    return Err(Refusal::Clipped);
                }
            }
            None => return Err(Refusal::NonRectClip),
        }
    }
    Ok(())
}

/// The object fits the clipping paths it is drawn in, before and after
/// `u`.
fn clip_fits(it: &Item, u: &M) -> Result<(), Refusal> {
    if it.gs.clips.is_empty() {
        return Ok(());
    }
    let old = quad_box(&it.quad);
    let new = quad_box(&it.quad.map(|(x, y)| apply_m(u, x, y)));
    if old.is_empty() || new.is_empty() {
        return Err(Refusal::Degenerate);
    }
    for c in &it.gs.clips {
        match c.rect {
            Some(r) => {
                let g = r.grow(0.5);
                if !(old.inside(&g) && new.inside(&g)) {
                    return Err(Refusal::Clipped);
                }
            }
            None => return Err(Refusal::NonRectClip),
        }
    }
    Ok(())
}

/// A `TJ` that moves the text matrix `off` (text space) from the line
/// matrix.
fn offset_op(off: (f64, f64), g: &Gs, vertical: bool) -> Result<Option<Op>, Refusal> {
    if off.0.abs() < 1e-9 && off.1.abs() < 1e-9 {
        return Ok(None);
    }
    let n = if vertical {
        if g.fs == 0.0 {
            return Err(Refusal::NoTextSize);
        }
        -off.1 * 1000.0 / g.fs
    } else {
        if g.fs * g.th == 0.0 {
            return Err(Refusal::NoTextSize);
        }
        -off.0 * 1000.0 / (g.fs * g.th)
    };
    Ok(Some(Op::new(b"TJ", vec![Obj::Arr(vec![Obj::Real(n)])])))
}

/// Set the text position the line had before its first operator, changed
/// by `ct` (in the text object's space).
fn start_ops(l: &Line, g: &Gs, ct: Option<&M>) -> Result<Vec<Op>, Refusal> {
    let mut v = Vec::new();
    let tlm = match ct {
        Some(x) => mul(&l.before.tlm, x),
        None => l.before.tlm,
    };
    v.push(matrix_op(b"Tm", &tlm));
    if l.before.off != (0.0, 0.0) && !l.before.known {
        return Err(Refusal::FontUnreadable);
    }
    if let Some(o) = offset_op(l.before.off, g, l.vertical)? {
        v.push(o);
    }
    Ok(v)
}

/// After a line was changed or removed: the text position (as far as what
/// follows needs it) and the spacings (from `cur`) as they were after it.
fn restore_end(l: &Line, g: &Gs, cur: (f64, f64, f64), _changed: bool) -> Result<Vec<Op>, Refusal> {
    let mut v = Vec::new();
    if l.needs_tm || l.needs_tlm {
        v.push(matrix_op(b"Tm", &l.end.tlm));
    }
    if l.needs_tm {
        if l.end.off != (0.0, 0.0) && !l.end.known {
            return Err(Refusal::FontUnreadable);
        }
        if let Some(o) = offset_op(l.end.off, g, l.vertical)? {
            v.push(o);
        }
    }
    if cur.0 != l.end_tc {
        v.push(nums(b"Tc", &[l.end_tc]));
    }
    if cur.1 != l.end_tw {
        v.push(nums(b"Tw", &[l.end_tw]));
    }
    if cur.2 != l.end_tl {
        v.push(nums(b"TL", &[l.end_tl]));
    }
    Ok(v)
}

/// The operators that replace an object that goes (for text: the text
/// position and spacings after it set again).
fn vacate(it: &Item) -> Result<Vec<Op>, Refusal> {
    match &it.line {
        None => Ok(Vec::new()),
        Some(l) => restore_end(l, &it.gs, (l.before_tc, l.before_tw, l.before_tl), true),
    }
}

/// The text state of `g` (for text drawn in a new text object).
fn text_state(g: &Gs) -> Result<Vec<Op>, Refusal> {
    let name = match &g.font {
        Some((Some(n), _)) => n.clone(),
        Some((None, _)) => return Err(Refusal::FontFromGState),
        None => return Err(Refusal::FontUnreadable),
    };
    Ok(vec![
        Op::new(b"Tf", vec![Obj::Name(name), Obj::Real(g.fs)]),
        nums(b"Tc", &[g.tc]),
        nums(b"Tw", &[g.tw]),
        nums(b"Tz", &[g.th * 100.0]),
        nums(b"TL", &[g.tl]),
        Op::new(b"Tr", vec![Obj::Int(g.tr)]),
        nums(b"Ts", &[g.rise]),
    ])
}

// ------------------------------------------------------------- reorder

/// Where object `idx` goes when moved `steps` (forward positive) past the
/// objects it overlaps: the operator index, whether after it (else
/// before), the graphics state there and the marked content there.
fn order_target(s: &Stream, idx: usize, steps: i32, moved: &FxHashSet<usize>) -> Result<(usize, bool, Gs, Vec<usize>), Refusal> {
    let it = &s.items[idx];
    let a = it.bbox.grow(0.01);
    let overlaps = |o: &Item| !o.bbox.is_empty() && o.bbox.touches(&a);
    let target = if steps > 0 {
        s.items.iter().enumerate().skip(idx + 1).filter(|(_, o)| overlaps(o)).nth(steps as usize - 1)
    } else {
        s.items.iter().enumerate().take(idx).rev().filter(|(_, o)| overlaps(o)).nth((-steps) as usize - 1)
    };
    let Some((bi, b)) = target else { return Err(Refusal::NothingToPass) };
    if moved.contains(&bi) {
        return Err(Refusal::Conflict);
    }
    if b.clips_too {
        return Err(Refusal::StateDiffers);
    }
    let mc_at = |pos: Option<usize>| -> Vec<usize> {
        let Some(pos) = pos else { return Vec::new() };
        let mut v: Vec<usize> = (0..s.mcs.len()).filter(|&k| s.mcs[k].begin <= pos && s.mcs[k].end.is_none_or(|e| e > pos)).collect();
        v.sort_by_key(|&k| s.mcs[k].begin);
        v
    };
    if steps > 0 {
        match b.bt {
            Some(bt) => {
                let span = &s.bts[bt];
                let end = span.end.ok_or(Refusal::StateDiffers)?;
                let g = span.gs_after.clone().ok_or(Refusal::StateDiffers)?;
                Ok((end, true, g, mc_at(Some(end))))
            }
            None => Ok((b.last, true, b.gs.clone(), mc_at(Some(b.last)))),
        }
    } else {
        match b.bt {
            Some(bt) => {
                let span = &s.bts[bt];
                let g = span.gs_before.clone();
                Ok((span.begin, false, g, mc_at(span.begin.checked_sub(1))))
            }
            None => Ok((b.first, false, b.gs.clone(), mc_at(b.first.checked_sub(1)))),
        }
    }
}

/// Operators that turn the state `p` (with marked content `mc_p`) into the
/// state of `it`: marked content to open (outside `q`), and inside `q`
/// the ExtGStates, clips, matrix, line style and colours; the number of
/// marked-content sequences opened.
#[allow(clippy::type_complexity)]
fn replicate(s: &Stream, p: &Gs, mc_p: &[usize], it: &Item) -> Result<(Vec<Op>, (usize, Vec<Op>)), Refusal> {
    let a = &it.gs;
    let mut open = Vec::new();
    if mc_p != it.mcs.as_slice() {
        if !it.mcs.starts_with(mc_p) {
            return Err(Refusal::StateDiffers);
        }
        for &k in &it.mcs[mc_p.len()..] {
            let mc = &s.mcs[k];
            if mc.mcid.is_some() || mc.actual_text {
                return Err(Refusal::StateDiffers);
            }
            open.push(s.ops[mc.begin].clone());
        }
    }
    let opened = open.len();
    if !a.gs.starts_with(&p.gs) {
        return Err(Refusal::StateDiffers);
    }
    let mut v = Vec::new();
    for n in &a.gs[p.gs.len()..] {
        v.push(Op::new(b"gs", vec![Obj::Name(n.clone())]));
    }
    let pc: Vec<usize> = p.clips.iter().map(|c| c.seq).collect();
    let ac: Vec<usize> = a.clips.iter().map(|c| c.seq).collect();
    if !ac.starts_with(&pc) {
        return Err(Refusal::StateDiffers);
    }
    let mut cur = p.ctm;
    for c in &a.clips[pc.len()..] {
        let x = mul(&c.ctm, &invert(&cur).ok_or(Refusal::Degenerate)?);
        v.push(cm(&x));
        cur = c.ctm;
        v.extend(c.path.iter().cloned());
        v.push(c.op.clone());
        v.push(Op::new(b"n", Vec::new()));
    }
    let x = mul(&a.ctm, &invert(&cur).ok_or(Refusal::Degenerate)?);
    v.push(cm(&x));
    v.push(nums(b"w", &[a.lw]));
    v.push(Op::new(b"J", vec![Obj::Int(a.cap as i64)]));
    v.push(Op::new(b"j", vec![Obj::Int(a.join as i64)]));
    v.push(nums(b"M", &[a.miter]));
    match &a.dash {
        Some((arr, ph)) => v.push(Op::new(b"d", vec![arr.clone(), ph.clone()])),
        None => v.push(Op::new(b"d", vec![Obj::Arr(Vec::new()), Obj::Int(0)])),
    }
    match (&a.ri, &p.ri) {
        (Some(r), _) => v.push(r.clone()),
        (None, Some(_)) => v.push(Op::new(b"ri", vec![Obj::name(b"RelativeColorimetric")])),
        _ => {}
    }
    match (&a.flat, &p.flat) {
        (Some(f), _) => v.push(f.clone()),
        (None, Some(_)) => return Err(Refusal::StateDiffers),
        _ => {}
    }
    v.extend(restore_colour(&a.fill, false)?);
    v.extend(restore_colour(&a.stroke, true)?);
    Ok((open, (opened, v)))
}

// ---------------------------------------------------------------- text

/// A planned text edit.
pub(crate) struct Planned {
    /// Each new line: its text, its show operator, its width (text space).
    pub lines: Vec<(String, Op, f64)>,
    /// A substitute font and its name for the report.
    pub substitute: Option<(TextFont, String)>,
    pub overflow: bool,
    pub para: Option<ParaPlan>,
}

pub(crate) struct ParaPlan {
    pub lines: Vec<usize>,
    pub lead_text: f64,
}

/// Plan new text `text` for line `idx` (or its paragraph).
fn plan<'a>(m: &Model<'a>, fonts: &mut Fonts<'a>, s: &Stream, idx: usize, text: &str, paragraph: bool, uses: usize) -> Result<Planned, Refusal> {
    let it = &s.items[idx];
    let l = it.line.as_ref().ok_or(Refusal::WrongKind)?;
    let paras = interp::paragraphs(s, uses > 1);
    let para = paras.iter().find(|p| p.lines.contains(&idx));
    let can = interp::abilities(s, it, para);
    if paragraph {
        can.reflow.clone()?;
    } else {
        can.edit_text.clone()?;
    }
    let text = pdfrust_annot::fonts::nfc(text);
    if text.trim().is_empty() {
        return Err(Refusal::EmptyText);
    }
    let g = &it.gs;
    let enc = l.font_id.and_then(|id| fonts.get(m, id).map(|_| id)).and_then(|id| fonts.encoder(id));
    let all: String = text.chars().filter(|c| *c != '\n').collect();
    let same = enc.as_ref().filter(|e| e.covers(&all)).cloned();
    let fd = l.font.clone();
    let substitute = if same.is_none() {
        if l.vertical {
            return Err(Refusal::VerticalText);
        }
        let style = fd.as_deref().map(fonts::substitute_style).unwrap_or_default();
        let tf = TextFont::for_texts(&[&all], style);
        if !tf.shows_all(&all) {
            let missing: String = all.chars().filter(|c| !tf.can_show(*c)).collect();
            return Err(Refusal::NoGlyphs(missing));
        }
        let name = fonts::style_name(style, tf.kind() == pdfrust_annot::fonts::FontKind::Embedded);
        Some((tf, name))
    } else {
        None
    };
    let gap = l.space_gap.unwrap_or(250.0);
    let (tc, tw) = if paragraph { (0.0, 0.0) } else { (l.start_tc, l.start_tw) };
    // Width (text space) and show operator of one line of text.
    let shape = |t: &str| -> (Op, f64) {
        match (&same, &substitute) {
            (Some(e), _) => {
                let pieces = e.encode(t).unwrap_or_default();
                let mut arr: Vec<Obj> = Vec::new();
                let mut w = 0.0;
                let mut gaps = false;
                for p in pieces {
                    match p {
                        Piece::Code(b, adv) => {
                            let ws = if b == [32] { tw } else { 0.0 };
                            w += (adv / 1000.0 * g.fs + tc + ws) * if l.vertical { 1.0 } else { g.th };
                            match arr.last_mut() {
                                Some(Obj::Str(s)) => s.extend_from_slice(&b),
                                _ => arr.push(Obj::Str(b)),
                            }
                        }
                        Piece::Gap => {
                            gaps = true;
                            w += gap / 1000.0 * g.fs * g.th;
                            arr.push(Obj::Real(-gap));
                        }
                    }
                }
                let op = if !gaps && arr.len() == 1 { Op::new(b"Tj", arr) } else { Op::new(b"TJ", vec![Obj::Arr(arr)]) };
                (op, w.abs())
            }
            (None, Some((tf, _))) => {
                let shown = tf.encode(t);
                let mut w = 0.0;
                for c in t.chars() {
                    let ws = if c == ' ' && tf.code_bytes() == 1 { tw } else { 0.0 };
                    w += (tf.measure(&c.to_string()) / 1000.0 * g.fs + tc + ws) * g.th;
                }
                (Op::new(b"Tj", vec![Obj::Str(shown.bytes)]), w)
            }
            _ => (Op::new(b"Tj", vec![Obj::Str(Vec::new())]), 0.0),
        }
    };
    let em = g.fs.abs().max(1e-9);
    if !paragraph {
        let one: String = text.replace('\n', " ");
        let (op, w) = shape(&one);
        let room = interp::room(s, idx);
        let overflow = w > room + 0.01 * em;
        return Ok(Planned { lines: vec![(one, op, w)], substitute, overflow, para: None });
    }
    let p = para.ok_or(Refusal::NotParagraph)?;
    let width = p.width_text;
    let mut lines: Vec<(String, Op, f64)> = Vec::new();
    let mut overflow = false;
    for block in text.split('\n') {
        let mut cur = String::new();
        for word in block.split_whitespace() {
            let trial = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
            if cur.is_empty() || shape(&trial).1 <= width + 0.01 * em {
                cur = trial;
            } else {
                let (op, w) = shape(&cur);
                lines.push((std::mem::take(&mut cur), op, w));
                cur = word.to_string();
            }
        }
        let (op, w) = shape(&cur);
        if w > width + 0.01 * em {
            overflow = true;
        }
        lines.push((cur, op, w));
    }
    for l2 in &lines {
        if l2.2 > width + 0.01 * em {
            overflow = true;
        }
    }
    if lines.len() > p.lines.len() && !room_below(s, p, lines.len()) {
        overflow = true;
    }
    Ok(Planned { lines, substitute, overflow, para: Some(ParaPlan { lines: p.lines.clone(), lead_text: p.lead_text }) })
}

/// Whether `n` lines of paragraph `p` fit above whatever is below it (and
/// the page's edge).
fn room_below(s: &Stream, p: &interp::Para, n: usize) -> bool {
    let first = s.items[p.lines[0]].line.as_ref().expect("line");
    let Some(inv) = invert(&first.frame) else { return false };
    let last_y = -(p.lines.len() as f64 - 1.0) * p.lead_text + first.y0;
    let new_y = -(n as f64 - 1.0) * p.lead_text + first.y0;
    let mut limit = f64::NEG_INFINITY;
    let mut a = R::empty();
    for (x, y) in [(s.area.x0, s.area.y0), (s.area.x1, s.area.y0), (s.area.x1, s.area.y1), (s.area.x0, s.area.y1)] {
        let (u, v) = apply_m(&inv, x, y);
        a.add(u, v);
    }
    limit = limit.max(a.y0);
    for (k, o) in s.items.iter().enumerate() {
        if p.lines.contains(&k) || o.bbox.is_empty() {
            continue;
        }
        let mut r = R::empty();
        for (x, y) in o.quad {
            let (u, v) = apply_m(&inv, x, y);
            r.add(u, v);
        }
        if r.x1 < 0.0 || r.x0 > p.width_text || r.y1 > last_y + 0.01 {
            continue;
        }
        limit = limit.max(r.y1);
    }
    new_y >= limit - 0.01
}

/// [`super::plan_text`].
pub(crate) fn plan_text(m: &Model<'_>, page: usize, id: &ObjectId, text: &str, paragraph: bool) -> Result<TextPlan, Refusal> {
    let mut fonts = Fonts::new();
    let mut seq = Seq::default();
    let (mut streams, idx) = interp::resolve(m, &mut fonts, &mut seq, page, id)?;
    let s = streams.pop().expect("stream");
    let uses = if streams.is_empty() {
        1
    } else {
        let refs = super::ref_counts(m);
        let parent = streams.last().expect("parent");
        let op = id.0[id.0.len() - 2] as usize;
        parent.items.iter().find(|it| it.first == op).map_or(1, |it| interp::form_uses(parent, it, &refs))
    };
    let p = plan(m, &mut fonts, &s, idx, text, paragraph, uses)?;
    Ok(TextPlan { lines: p.lines.into_iter().map(|l| l.0).collect(), substitute: p.substitute.map(|s| s.1), overflow: p.overflow })
}

/// The operators showing planned text in place of line `l` (from the
/// state before its first operator, the line's text position already set
/// when `ct`), and the spacings after them.
fn text_ops(m: &mut Model<'_>, res: &mut Dict, it: &Item, l: &Line, p: &Planned, ct: Option<&M>) -> Result<(Vec<Op>, (f64, f64, f64)), Refusal> {
    let g = &it.gs;
    let mut v = Vec::new();
    let mut cur = (l.before_tc, l.before_tw, l.before_tl);
    let first = &it.first;
    let _ = first;
    let font_back = match &p.substitute {
        Some((tf, _)) => {
            let orig = match &g.font {
                Some((Some(n), _)) => n.clone(),
                _ => return Err(Refusal::FontFromGState),
            };
            let id = fonts::font_object(m, tf);
            let name = add_resource(m, res, b"Font", b"CEF", Obj::Ref(id));
            Some((name, orig))
        }
        None => None,
    };
    match &p.para {
        None => {
            // The first operator's own moves and spacings (' and ").
            if l.start.tlm != l.before.tlm || l.start_tc != l.before_tc || l.start_tw != l.before_tw {
                if l.start_tw != l.before_tw {
                    v.push(nums(b"Tw", &[l.start_tw]));
                }
                if l.start_tc != l.before_tc {
                    v.push(nums(b"Tc", &[l.start_tc]));
                }
                cur.0 = l.start_tc;
                cur.1 = l.start_tw;
                if l.start.tlm != l.before.tlm {
                    v.push(Op::new(b"T*", Vec::new()));
                }
            }
            if let Some((n, _)) = &font_back {
                v.push(Op::new(b"Tf", vec![Obj::Name(n.clone()), Obj::Real(g.fs)]));
            }
            v.push(p.lines[0].1.clone());
        }
        Some(pp) => {
            if let Some((n, _)) = &font_back {
                v.push(Op::new(b"Tf", vec![Obj::Name(n.clone()), Obj::Real(g.fs)]));
            }
            for (k, line) in p.lines.iter().enumerate() {
                let t = mul(&[1.0, 0.0, 0.0, 1.0, 0.0, -(k as f64) * pp.lead_text], &l.start.tm);
                let t = match ct {
                    Some(x) => mul(&t, x),
                    None => t,
                };
                v.push(matrix_op(b"Tm", &t));
                v.push(line.1.clone());
            }
        }
    }
    if let Some((_, orig)) = font_back {
        v.push(Op::new(b"Tf", vec![Obj::Name(orig), Obj::Real(g.fs)]));
    }
    Ok((v, cur))
}

/// Marked content around changed text: an /ActualText that holds exactly
/// the changed text gets `new` (`Some((text, lines))`: the new text and
/// every line it replaces), any other goes. MCIDs are kept; they are
/// noted for the structure tree.
fn note_text_change(s: &Stream, it: &Item, new: Option<(&String, &Vec<usize>)>, ctx: &mut Ctx<'_>, patch: &mut FxHashMap<usize, Op>, e: usize) {
    for &k in &it.mcs {
        let mc = &s.mcs[k];
        if let Some(id) = mc.mcid {
            if ctx.mcids.insert(id) || !ctx.dropped.contains(&e) {
                ctx.dropped.push(e);
            }
        }
        if !mc.actual_text {
            continue;
        }
        let end = mc.end.unwrap_or(s.ops.len());
        let shows_in: Vec<usize> = s.shows.iter().copied().filter(|&i| i > mc.begin && i < end).collect();
        let exact = new.is_some_and(|(_, lines)| {
            let mine: usize = lines
                .iter()
                .map(|&li| {
                    let o = &s.items[li];
                    shows_in.iter().filter(|&&i| i >= o.first && i <= o.last).count()
                })
                .sum();
            mine == shows_in.len()
        });
        let Some(mut props) = mc.props.clone() else { continue };
        if exact {
            let (t, _) = new.expect("text");
            props.set(b"ActualText", Obj::Str(crate::writer::extras::text_bytes(t)));
        } else {
            props.remove(b"ActualText");
            ctx.notes.push(Note::ActualTextDropped { edit: e });
        }
        let mut op = s.ops[mc.begin].clone();
        if op.operands.len() >= 2 {
            op.operands[1] = Obj::Dict(props);
            patch.insert(mc.begin, op);
        }
    }
}

/// Remove /ActualText of the structure elements of page `pid` holding
/// marked content `mcids`; whether any was removed.
fn drop_struct_actual_text(m: &mut Model<'_>, pid: u32, mcids: &FxHashSet<i64>) -> bool {
    let Some(root) = m.catalog().get(b"StructTreeRoot").cloned() else { return false };
    let mut hit: Vec<u32> = Vec::new();
    let mut seen: FxHashSet<u32> = FxHashSet::default();
    #[allow(clippy::too_many_arguments)]
    fn walk(m: &Model<'_>, o: &Obj, pg: Option<u32>, pid: u32, mcids: &FxHashSet<i64>, path: &mut Vec<u32>, hit: &mut Vec<u32>, seen: &mut FxHashSet<u32>, depth: u32) {
        if depth > 256 {
            return;
        }
        let mine = |pg: Option<u32>, id: i64| pg == Some(pid) && mcids.contains(&id);
        match o {
            Obj::Int(id) => {
                if mine(pg, *id) {
                    hit.extend(path.iter().copied());
                }
            }
            Obj::Arr(a) => a.iter().for_each(|k| walk(m, k, pg, pid, mcids, path, hit, seen, depth + 1)),
            Obj::Dict(d) => {
                let pg = d.get(b"Pg").and_then(Obj::as_ref_id).or(pg);
                if let Some(id) = d.get(b"MCID").and_then(Obj::as_f64) {
                    if mine(pg, id as i64) {
                        hit.extend(path.iter().copied());
                    }
                } else if let Some(k) = d.get(b"K") {
                    walk(m, k, pg, pid, mcids, path, hit, seen, depth + 1);
                }
            }
            Obj::Ref(r) => {
                if !seen.insert(*r) {
                    return;
                }
                let Some(d) = m.dict(*r) else { return };
                if !(d.contains(b"S") || d.name(b"Type") == Some(b"StructTreeRoot")) {
                    return;
                }
                let pg = d.get(b"Pg").and_then(Obj::as_ref_id).or(pg);
                path.push(*r);
                if let Some(k) = d.get(b"K").cloned() {
                    walk(m, &k, pg, pid, mcids, path, hit, seen, depth + 1);
                }
                path.pop();
            }
            _ => {}
        }
    }
    walk(m, &root, None, pid, mcids, &mut Vec::new(), &mut hit, &mut seen, 0);
    let mut any = false;
    for id in hit {
        if let Some(d) = m.dict_mut(id) {
            any |= d.remove(b"ActualText").is_some();
        }
    }
    any
}

// ------------------------------------------------------------ additions

/// The operators of new text or a new image at the end of page `page`.
fn addition(m: &mut Model<'_>, res: &mut Dict, page: usize, e: &Edit) -> Result<Vec<Op>, Refusal> {
    let t = interp::to_shown(m, page);
    let inv = invert(&t).ok_or(Refusal::Degenerate)?;
    match e {
        Edit::AddText { at, text, size, color, style, .. } => {
            let text = pdfrust_annot::fonts::nfc(text);
            let lines: Vec<&str> = text.split('\n').collect();
            if text.trim().is_empty() {
                return Err(Refusal::EmptyText);
            }
            if *size <= 0.0 || !size.is_finite() {
                return Err(Refusal::NoTextSize);
            }
            let tf = TextFont::for_texts(&lines, *style);
            for l in &lines {
                if !tf.shows_all(l) {
                    let missing: String = l.chars().filter(|c| !tf.can_show(*c)).collect();
                    return Err(Refusal::NoGlyphs(missing));
                }
            }
            let id = fonts::font_object(m, &tf);
            let name = add_resource(m, res, b"Font", b"CEF", Obj::Ref(id));
            let (sx, sy) = apply_m(&t, at[0], at[1]);
            let mut v = vec![Op::new(b"q", Vec::new()), Op::new(b"BT", Vec::new()), Op::new(b"Tf", vec![Obj::Name(name), Obj::Real(*size)])];
            v.push(nums(b"rg", &color.map(|c| f64::from(c.clamp(0.0, 1.0)))));
            for (k, l) in lines.iter().enumerate() {
                let tm = mul(&[1.0, 0.0, 0.0, -1.0, sx, sy + k as f64 * size * 1.2], &inv);
                v.push(matrix_op(b"Tm", &tm));
                v.push(Op::new(b"Tj", vec![Obj::Str(tf.encode(l).bytes)]));
            }
            v.push(Op::new(b"ET", Vec::new()));
            v.push(Op::new(b"Q", Vec::new()));
            Ok(v)
        }
        Edit::AddImage { rect, data, .. } => {
            let (id, _, _) = super::images::new_image(m, data)?;
            let name = add_resource(m, res, b"XObject", b"CEIm", Obj::Ref(id));
            let mut r = R::empty();
            for (x, y) in [(rect[0], rect[1]), (rect[2], rect[3])] {
                let (a, b) = apply_m(&t, x, y);
                r.add(a, b);
            }
            if r.x1 - r.x0 <= 0.0 || r.y1 - r.y0 <= 0.0 {
                return Err(Refusal::Degenerate);
            }
            let place = mul(&[r.x1 - r.x0, 0.0, 0.0, -(r.y1 - r.y0), r.x0, r.y1], &inv);
            Ok(vec![Op::new(b"q", Vec::new()), cm(&place), Op::new(b"Do", vec![Obj::Name(name)]), Op::new(b"Q", Vec::new())])
        }
        _ => Ok(Vec::new()),
    }
}

#[allow(dead_code)]
fn width_user(l: &Line, w: f64) -> f64 {
    w * scale_x(&l.frame)
}
