//! Form calculations, formatting, keystroke checks and validation without
//! a JavaScript engine: the field's `/AA` scripts (`K` keystroke, `F`
//! format, `V` validate, `C` calculate) are recognized by `script.rs` and
//! run natively. `/AcroForm /CO` gives the calculation order. After any
//! value change the calculations run again; the formatted value is what a
//! widget shows, while `/V` keeps the raw value. Scripts that are not
//! recognized are reported per field and leave it alone.

use crate::form::{Field, FieldKind};
use crate::obj::{Dict, Id, Obj};
use crate::script::{self, Formatted, Script};
use crate::session::EditSession;

/// The trigger of a field script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// `K`: when the value is typed (checked here when it is committed).
    Keystroke,
    /// `F`: how the value is shown.
    Format,
    /// `V`: whether a committed value is accepted.
    Validate,
    /// `C`: the value computed from other fields.
    Calculate,
}

impl Trigger {
    fn key(self) -> &'static str {
        match self {
            Trigger::Keystroke => "K",
            Trigger::Format => "F",
            Trigger::Validate => "V",
            Trigger::Calculate => "C",
        }
    }

    const ALL: [Trigger; 4] = [Trigger::Keystroke, Trigger::Format, Trigger::Validate, Trigger::Calculate];
}

/// The recognized scripts of a field.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FieldScripts {
    pub keystroke: Option<Script>,
    pub format: Option<Script>,
    pub validate: Option<Script>,
    pub calculate: Option<Script>,
    /// Scripts that are not recognized: (trigger, source, why).
    pub unsupported: Vec<(Trigger, String, String)>,
}

impl FieldScripts {
    fn slot(&mut self, t: Trigger) -> &mut Option<Script> {
        match t {
            Trigger::Keystroke => &mut self.keystroke,
            Trigger::Format => &mut self.format,
            Trigger::Validate => &mut self.validate,
            Trigger::Calculate => &mut self.calculate,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.keystroke.is_none() && self.format.is_none() && self.validate.is_none() && self.calculate.is_none() && self.unsupported.is_empty()
    }
}

/// A script of a field that is not run (not one of the recognized kinds).
#[derive(Debug, Clone, PartialEq)]
pub struct UnsupportedScript {
    pub field: usize,
    pub name: String,
    pub trigger: Trigger,
    pub source: String,
    pub reason: String,
}

/// What [`EditSession::recalculate`] did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CalcReport {
    /// Fields whose value changed.
    pub changed: Vec<usize>,
    /// Calculations that could not run (a field they read is missing, say).
    pub failed: Vec<(usize, String)>,
}

/// Calculation passes are limited (a calculation order is one pass; more
/// only to let values that depend on later ones settle).
const MAX_PASSES: usize = 3;

impl EditSession {
    /// The JavaScript of action `o` (`/S /JavaScript`), or why there is
    /// none to run (another action type).
    fn action_js(&self, o: &Obj) -> Result<String, String> {
        let Some(Obj::Dict(a)) = self.resolve(o) else { return Err("the action is not a dictionary".into()) };
        match self.val_name(&a, "S").as_deref() {
            Some(b"JavaScript") => {}
            Some(other) => return Err(format!("/{} action", String::from_utf8_lossy(other))),
            None => return Err("an action without a type".into()),
        }
        a.get("JS").and_then(|js| self.fm_text_or_stream(js)).ok_or_else(|| "the script cannot be read".into())
    }

    /// The additional actions of a field (its own `/AA`, or that of its only
    /// widget when that is a separate object).
    fn field_aa(&self, f: &Field) -> Option<Dict> {
        let own = self.get_dict(f.id).and_then(|d| match self.val(&d, "AA") {
            Some(Obj::Dict(aa)) => Some(aa),
            _ => None,
        });
        own.or_else(|| {
            let w = f.widgets.first().filter(|w| w.id != f.id)?;
            match self.val(&self.get_dict(w.id)?, "AA") {
                Some(Obj::Dict(aa)) => Some(aa),
                _ => None,
            }
        })
    }

    fn read_scripts(&self, f: &Field) -> FieldScripts {
        let mut s = FieldScripts::default();
        let Some(aa) = self.field_aa(f) else { return s };
        for t in Trigger::ALL {
            let Some(a) = aa.get(t.key()) else { continue };
            match self.action_js(a) {
                Ok(js) => match script::parse(&js) {
                    Ok(Script::Empty) => {}
                    Ok(sc) => {
                        let fits = matches!(
                            (t, &sc),
                            (Trigger::Calculate, Script::SimpleCalculate { .. } | Script::Calculate(_))
                                | (
                                    Trigger::Format,
                                    Script::NumberFormat(_) | Script::PercentFormat { .. } | Script::DateFormat(_) | Script::SpecialFormat(_)
                                )
                                | (
                                    Trigger::Keystroke,
                                    Script::NumberKeystroke(_)
                                        | Script::PercentKeystroke { .. }
                                        | Script::DateKeystroke(_)
                                        | Script::SpecialKeystroke(_)
                                        | Script::SpecialMask(_)
                                )
                                | (Trigger::Validate, Script::RangeValidate { .. })
                        );
                        if fits {
                            *s.slot(t) = Some(sc);
                        } else {
                            s.unsupported.push((t, js.clone(), "the script does not belong to this trigger".into()));
                        }
                    }
                    Err(why) => s.unsupported.push((t, js, why)),
                },
                Err(why) => s.unsupported.push((t, String::new(), why)),
            }
        }
        s
    }

    fn ensure_scripts(&mut self) {
        if self.forms().scripts.is_some() {
            return;
        }
        let fields = self.forms().fields.clone();
        let scripts: Vec<FieldScripts> = fields.iter().map(|f| self.read_scripts(f)).collect();
        if let Some(forms) = &mut self.forms {
            forms.scripts = Some(scripts);
        }
    }

    fn scripts_of(&mut self, field: usize) -> FieldScripts {
        self.ensure_scripts();
        self.forms.as_ref().and_then(|f| f.scripts.as_ref()).and_then(|s| s.get(field).cloned()).unwrap_or_default()
    }

    /// The recognized scripts of `field`.
    pub fn field_scripts(&mut self, field: usize) -> FieldScripts {
        self.scripts_of(field)
    }

    /// Every field script that is not run, for a notice ("this form has
    /// scripts that are not supported").
    pub fn unsupported_scripts(&mut self) -> Vec<UnsupportedScript> {
        self.ensure_scripts();
        let forms = self.forms.as_ref().unwrap();
        let mut out = Vec::new();
        for (i, s) in forms.scripts.as_ref().unwrap().iter().enumerate() {
            for (t, src, why) in &s.unsupported {
                out.push(UnsupportedScript { field: i, name: forms.fields[i].name.clone(), trigger: *t, source: src.clone(), reason: why.clone() });
            }
        }
        out
    }

    /// Turn the calculations after value changes on or off (on by default).
    pub fn set_calculations_enabled(&mut self, on: bool) {
        self.settings_mut().calculate = on;
    }

    pub fn calculations_enabled(&mut self) -> bool {
        self.settings_mut().calculate
    }

    /// The fields with a recognized calculation, in the order they are
    /// computed: `/AcroForm /CO` first, then the others in field order.
    pub fn calculation_order(&mut self) -> Vec<usize> {
        self.ensure_scripts();
        let mut order = Vec::new();
        let ids: Vec<Id> = self.forms().fields.iter().map(|f| f.id).collect();
        if let Some((_, _, af)) = self.acro_form() {
            if let Some(Obj::Array(co)) = self.val(&af, "CO") {
                for r in co {
                    if let Some(id) = r.as_ref_id() {
                        if let Some(i) = ids.iter().position(|x| *x == id) {
                            if !order.contains(&i) {
                                order.push(i);
                            }
                        }
                    }
                }
            }
        }
        let scripts = self.forms.as_ref().unwrap().scripts.as_ref().unwrap();
        order.retain(|&i| scripts[i].calculate.is_some());
        for (i, s) in scripts.iter().enumerate() {
            if s.calculate.is_some() && !order.contains(&i) {
                order.push(i);
            }
        }
        order
    }

    /// The raw values of the field `name` and, when it is a parent field,
    /// of the terminal fields below it (as `getField(name).getArray()`).
    fn values_named(&self, name: &str) -> Option<Vec<String>> {
        let forms = self.forms.as_ref()?;
        let prefix = format!("{name}.");
        let v: Vec<String> = forms
            .fields
            .iter()
            .filter(|f| f.name == name || f.name.starts_with(&prefix))
            .map(|f| if matches!(f.kind, FieldKind::CheckBox | FieldKind::Radio) { checked_value(f) } else { f.value.clone() })
            .collect();
        (!v.is_empty()).then_some(v)
    }

    /// The value calculation `script` gives `field` now.
    fn calculated(&self, field: usize, sc: &Script) -> Result<String, String> {
        let forms = self.forms.as_ref().ok_or("no form")?;
        let own = forms.fields[field].value.clone();
        match sc {
            Script::SimpleCalculate { op, fields } => {
                let mut vals = Vec::new();
                for n in fields {
                    // A field that does not exist stops the calculation (as
                    // getField returning null would).
                    vals.extend(self.values_named(n).ok_or_else(|| format!("there is no field \"{n}\""))?);
                }
                Ok(script::js_number(script::simple_calculate(*op, &vals)))
            }
            Script::Calculate(p) => {
                let get = |n: &str| self.values_named(n).map(|v| v.into_iter().next().unwrap_or_default());
                script::eval(p, &get, &own).map(|v| v.to_text()).map_err(|e| e.0)
            }
            _ => Err("not a calculation".into()),
        }
    }

    /// Run the form's calculations (in [`EditSession::calculation_order`])
    /// and write the values that changed, with their appearances.
    pub fn recalculate(&mut self) -> CalcReport {
        let mut report = CalcReport::default();
        if self.check_fill().is_err() {
            return report;
        }
        let order = self.calculation_order();
        if order.is_empty() {
            return report;
        }
        for _ in 0..MAX_PASSES {
            let mut any = false;
            for &fi in &order {
                let Some(sc) = self.scripts_of(fi).calculate else { continue };
                let kind = self.forms().fields[fi].kind;
                match self.calculated(fi, &sc) {
                    Ok(v) => {
                        let ok = match kind {
                            FieldKind::Text | FieldKind::Combo | FieldKind::List => self.write_field_values(fi, &[&v]),
                            _ => Err("only text and choice fields are calculated".into()),
                        };
                        match ok {
                            Ok(true) => {
                                any = true;
                                if !report.changed.contains(&fi) {
                                    report.changed.push(fi);
                                }
                            }
                            Ok(false) => {}
                            Err(e) => {
                                if !report.failed.iter().any(|(f, _)| *f == fi) {
                                    report.failed.push((fi, e));
                                }
                            }
                        }
                    }
                    Err(e) => {
                        if !report.failed.iter().any(|(f, _)| *f == fi) {
                            report.failed.push((fi, e));
                        }
                    }
                }
            }
            if !any {
                break;
            }
        }
        report
    }

    /// What follows every value change: the calculations (when on) and the
    /// XFA data (when it is kept up to date).
    pub(crate) fn after_value_change(&mut self, _field: usize) {
        if self.settings_mut().calculate {
            self.recalculate();
        }
        self.xfa_after_change();
    }

    /// How the field shows its value now: the format script applied, or
    /// the value itself.
    pub fn formatted_value(&mut self, field: usize) -> String {
        let Some(f) = self.forms().fields.get(field).cloned() else { return String::new() };
        match self.formatted_display(&f) {
            Some(x) => x.text,
            None if f.kind == FieldKind::Combo => f.display_of(&f.value),
            None => f.value,
        }
    }

    /// The text a recognized format script (`/AA /F`) makes of the field's
    /// value; `None` without one.
    pub(crate) fn formatted_display(&mut self, f: &Field) -> Option<Formatted> {
        let fi = self.forms().fields.iter().position(|x| x.id == f.id)?;
        let sc = self.scripts_of(fi).format?;
        let raw = f.value.as_str();
        let plain = |t: String| Some(Formatted { text: t, red: false });
        match &sc {
            Script::NumberFormat(st) => Some(script::format_number(raw, st)),
            Script::PercentFormat { decimals, sep } => Some(script::format_percent(raw, *decimals, *sep)),
            Script::DateFormat(fmt) => {
                if raw.trim().is_empty() {
                    return plain(String::new());
                }
                // A value that is not a date is not shown (as Acrobat does).
                plain(script::parse_date(raw, fmt).map(|d| script::format_date(&d, fmt)).unwrap_or_default())
            }
            Script::SpecialFormat(k) => plain(script::format_special(raw, *k)),
            _ => None,
        }
    }

    /// Check `value` for `field` as committing it would (the keystroke and
    /// validation scripts, `MaxLen`, `DoNotScroll`): the value to store, or
    /// why it is refused. Nothing is changed.
    pub fn check_field_value(&mut self, field: usize, value: &str) -> Result<String, String> {
        self.commit_value(field, value)
    }

    pub(crate) fn commit_value(&mut self, field: usize, value: &str) -> Result<String, String> {
        let f = self.forms().fields.get(field).cloned().ok_or("no such field")?;
        let sc = self.scripts_of(field);
        let label = f.tooltip.clone().unwrap_or_else(|| f.name.clone());
        let mismatch = || format!("The value entered does not match the format of the field [ {label} ]");
        let mut v = crate::font::nfc(value);
        if let Some(k) = &sc.keystroke {
            match k {
                Script::NumberKeystroke(st) => {
                    if !script::number_ok(&v, st.sep) {
                        return Err(mismatch());
                    }
                    v = v.trim().to_owned();
                }
                Script::PercentKeystroke { sep, .. } => {
                    let t = v.trim().trim_end_matches('%').trim().to_owned();
                    if !script::number_ok(&t, *sep) {
                        return Err(mismatch());
                    }
                    v = t;
                }
                Script::DateKeystroke(fmt) => {
                    if !v.trim().is_empty() && script::parse_date(&v, fmt).is_none() {
                        return Err(format!("Invalid date/time: please ensure that the date/time exists. Field [ {label} ] should match format {fmt}"));
                    }
                    v = v.trim().to_owned();
                }
                Script::SpecialKeystroke(kind) => {
                    if !script::special_ok(&v, *kind) {
                        return Err(mismatch());
                    }
                    v = v.trim().to_owned();
                }
                Script::SpecialMask(mask) => match script::mask_value(&v, mask) {
                    Some(m) => v = m,
                    None => return Err(mismatch()),
                },
                _ => {}
            }
        }
        if let Some(Script::RangeValidate { min, max }) = &sc.validate {
            if let Some(n) = script::make_number(&v) {
                let low = min.is_some_and(|m| n < m);
                let high = max.is_some_and(|m| n > m);
                if low || high {
                    let fmt = |x: f64| script::js_number(x);
                    return Err(match (min, max) {
                        (Some(a), Some(b)) => format!("Invalid value: must be greater than or equal to {} and less than or equal to {}.", fmt(*a), fmt(*b)),
                        (Some(a), None) => format!("Invalid value: must be greater than or equal to {}.", fmt(*a)),
                        (None, Some(b)) => format!("Invalid value: must be less than or equal to {}.", fmt(*b)),
                        _ => unreachable!(),
                    });
                }
            }
        }
        self.check_limits(&f, &v)?;
        Ok(v)
    }
}

/// A check box's or radio button's value for a calculation: its export
/// value when on, `Off` when off (as `field.value`).
fn checked_value(f: &Field) -> String {
    if f.value == "Off" || f.value.is_empty() {
        return "Off".into();
    }
    (0..f.widgets.len())
        .find(|&w| f.widgets[w].on_state.as_deref() == Some(f.value.as_bytes()))
        .and_then(|w| f.export_value(w))
        .unwrap_or_else(|| f.value.clone())
}
