//! The Document Properties dialog (main menu, Ctrl+D), read-only, in tabs:
//! Description, Advanced, Custom (information keys the standard does not
//! define), Security and Fonts (read on a background thread when the tab
//! is first shown). Standards a file claims (PDF/A, PDF/X, PDF/UA) are
//! shown as claims: nothing here verifies them. Built on
//! `Document::document_info` (`docextras.rs`) and the encryption facts of
//! `docinfo.rs`.

use std::path::Path;

use egui::{Id, RichText};
use pdfrust_scene::{DocumentInfo, FontEntry, FontList, InfoValue, PdfDate};

use crate::docextras::{DocExtras, T};
use crate::l10n::Text;
use crate::theme::{TEXT, TEXT_DIM, WARN};
use crate::ui::UiInput;
use crate::viewport::Viewport;

/// Fonts listed at most.
const MAX_FONTS: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Description,
    Advanced,
    Custom,
    Security,
    Fonts,
}

/// A date as the interface shows it: "2024-03-01 12:00" ("1.3.2024. 12:00"
/// in Croatian), with its zone when the file gives one.
pub fn date_text(d: &PdfDate) -> String {
    let mut s = crate::l10n::date_in(crate::l10n::lang(), d.year as i32, d.month as u32, d.day as u32);
    if d.hour != 0 || d.minute != 0 || d.second != 0 || d.utc_offset_minutes.is_some() {
        s.push_str(&format!(" {:02}:{:02}", d.hour, d.minute));
    }
    match d.utc_offset_minutes {
        Some(0) => s.push_str(" UTC"),
        Some(o) => s.push_str(&format!(" UTC{}{:02}:{:02}", if o < 0 { '-' } else { '+' }, o.abs() / 60, o.abs() % 60)),
        None => {}
    }
    s
}

fn value_text(v: &InfoValue) -> String {
    match v {
        InfoValue::Date(d) => date_text(d),
        InfoValue::Bool(b) => crate::docinfo::yes_no(*b).to_owned(),
        other => other.to_string(),
    }
}

type Rows = Vec<(String, String)>;

fn push(rows: &mut Rows, k: &str, v: Option<String>) {
    if let Some(v) = v.filter(|v| !v.trim().is_empty()) {
        rows.push((k.to_owned(), v));
    }
}

/// The Description tab.
pub fn description_rows(info: &DocumentInfo) -> Rows {
    let mut r = Rows::new();
    push(&mut r, T::PropTitle.get(), info.title());
    push(&mut r, T::PropAuthor.get(), info.author());
    push(&mut r, T::PropSubject.get(), info.subject());
    push(&mut r, T::PropKeywords.get(), info.keywords());
    push(&mut r, T::PropCreated.get(), info.created().map(|d| date_text(&d)));
    push(&mut r, T::PropModified.get(), info.modified().map(|d| date_text(&d)));
    push(&mut r, T::PropApplication.get(), info.creator());
    push(&mut r, T::PropProducer.get(), info.producer());
    r
}

/// The standards the file claims to follow.
pub fn claims(info: &DocumentInfo) -> Option<String> {
    let list: Vec<&str> = [&info.pdfa, &info.pdfx, &info.pdfua].into_iter().flatten().map(String::as_str).collect();
    (!list.is_empty()).then(|| T::Claims.fill(&[&list.join(", ")]))
}

/// The Custom tab: information keys the standard does not define.
pub fn custom_rows(info: &DocumentInfo) -> Rows {
    info.info.iter().filter(|e| !e.standard).map(|e| (e.key.clone(), value_text(&e.value))).collect()
}

/// The Security tab.
pub fn security_rows(info: &DocumentInfo, props: &crate::docinfo::DocProps) -> Rows {
    let mut r = Rows::new();
    let s = &props.security;
    r.push((crate::docinfo::T::PropEncryption.get().to_owned(), s.encryption_text().to_owned()));
    if let Some(e) = &info.encryption {
        let mut method = e.cipher.clone();
        if !e.filter.is_empty() && e.filter != "Standard" {
            method = format!("{method} ({})", e.filter);
        }
        r.push((T::PropMethod.get().to_owned(), method));
        if let Some(rev) = e.r {
            r.push((T::PropRevision.get().to_owned(), rev.to_string()));
        }
        r.push((T::PropMetadataEncrypted.get().to_owned(), crate::docinfo::yes_no(e.encrypt_metadata).to_owned()));
    }
    r.push((crate::docinfo::T::PropPermissions.get().to_owned(), s.summary()));
    if let Some(p) = info.encryption.as_ref().and_then(|e| e.permissions) {
        if s.owner != Some(true) {
            if p.print && !p.print_high_quality {
                r.push((T::PropPrintQuality.get().to_owned(), T::LowQualityOnly.get().to_owned()));
            }
            r.push((T::PropAccessibility.get().to_owned(), crate::docinfo::yes_no(p.extract_for_accessibility).to_owned()));
        }
    }
    r
}

/// One font as a row: name, type, embedded / subset, encoding.
pub fn font_row(f: &FontEntry) -> [String; 4] {
    let kind = match &f.cid_subtype {
        Some(c) => format!("{} ({c})", f.subtype),
        None => f.subtype.clone(),
    };
    let embedded = match (f.embedded, f.subset) {
        (true, true) => T::EmbeddedSubset.get(),
        (true, false) => T::Embedded.get(),
        (false, _) => T::NotEmbeddedFont.get(),
    };
    [f.name.clone(), kind, embedded.to_owned(), f.encoding.clone().unwrap_or_else(|| T::BuiltIn.get().to_owned())]
}

/// Everything as text ("Copy all").
pub fn all_text(sections: &[(&str, Rows)], fonts: Option<&FontList>) -> String {
    let mut out = String::new();
    for (title, rows) in sections {
        if rows.is_empty() {
            continue;
        }
        out.push_str(&format!("[{title}]\n"));
        for (k, v) in rows {
            out.push_str(&format!("{k}: {}\n", v.replace('\n', "; ")));
        }
        out.push('\n');
    }
    if let Some(f) = fonts {
        out.push_str(&format!("[{}]\n", T::TabFonts.get()));
        for e in &f.fonts {
            out.push_str(&font_row(e).join("\t"));
            out.push('\n');
        }
        if !f.complete {
            out.push_str(T::FontsIncomplete.get());
            out.push('\n');
        }
    }
    out.trim_end().to_owned()
}

/// The Advanced tab.
fn advanced_rows(inp: &UiInput, vp: &Viewport, info: Option<&DocumentInfo>) -> Rows {
    let x: &DocExtras = inp.extras;
    let mut r = Rows::new();
    let props = &inp.info;
    let version = info.map(|i| i.version.clone()).filter(|v| !v.is_empty()).unwrap_or_else(|| props.version.clone());
    push(&mut r, crate::docinfo::T::PropVersion.get(), Some(version));
    r.push((crate::l10n::common::T::PropPages.get().to_owned(), vp.page_count().to_string()));
    if let (Some(p), Some(layout)) = (vp.current_page(), vp.layout()) {
        let rect = layout.page_rect(p);
        let mm = |pt: f64| pt * 25.4 / 72.0;
        // The page as it is, not as the view turns it.
        let (w, h) = if inp.rotation % 180 == 90 { (rect.height(), rect.width()) } else { (rect.width(), rect.height()) };
        r.push((
            crate::l10n::common::T::PropPageSize.get().to_owned(),
            T::PageSizeValue.fill(&[&format!("{:.0}", mm(w)), &format!("{:.0}", mm(h)), &x.page_label(p)]),
        ));
        if let Some(u) = inp.page_unit.filter(|u| (u - 1.0).abs() > 1e-6) {
            r.push((crate::docinfo::T::PropUserUnit.get().to_owned(), crate::docinfo::T::UserUnitValue.fill(&[&crate::l10n::num(u, 3)])));
        }
    }
    if let Some(d) = inp.doc {
        let size = d.bytes.or(info.map(|i| i.file_size).filter(|s| *s > 0));
        push(&mut r, crate::l10n::common::T::PropSize.get(), size.map(crate::l10n::bytes));
        r.push((T::PropLocation.get().to_owned(), d.path.display().to_string()));
    }
    // Fast Web View as readers tell it (`docinfo::fast_web_view`: the
    // linearization's /L is the file's length), not only the dictionary.
    let linearized = props.linearized;
    let tagged = info.map_or(props.tagged, |i| i.tagged);
    r.push((crate::docinfo::T::PropLinearized.get().to_owned(), crate::docinfo::yes_no(linearized).to_owned()));
    let mut tag_text = crate::docinfo::yes_no(tagged).to_owned();
    if info.is_some_and(|i| i.suspects) {
        tag_text.push_str(&format!(" ({})", T::TagsSuspect.get()));
    }
    r.push((crate::docinfo::T::PropTagged.get().to_owned(), tag_text));
    if let Some(i) = info {
        push(&mut r, T::PropLanguage.get(), i.lang.clone());
        push(&mut r, T::PropStandards.get(), claims(i));
        if i.has_form {
            r.push((T::PropForm.get().to_owned(), crate::docinfo::yes_no(true).to_owned()));
        }
        if i.has_javascript {
            r.push((T::PropScripts.get().to_owned(), T::ScriptsNotRun.get().to_owned()));
        }
    }
    if x.labels().is_some() {
        r.push((T::PropLabels.get().to_owned(), crate::docinfo::yes_no(true).to_owned()));
    }
    r.push((crate::l10n::common::T::PropZoom.get().to_owned(), crate::l10n::percent(vp.zoom_relative() * 100.0)));
    if inp.rotation != 0 {
        r.push((crate::l10n::common::T::PropRotation.get().to_owned(), crate::l10n::common::T::PropRotationValue.fill(&[&inp.rotation])));
    }
    if let Some(v) = crate::signatures::properties_value(inp.signatures) {
        r.push((crate::signatures::properties_label().to_owned(), v));
    }
    r
}

/// Open the folder of `path` with the file selected (the user's own file;
/// nothing of the document is run).
fn show_in_folder(path: &Path) {
    #[cfg(windows)]
    let r = std::process::Command::new("explorer.exe").arg(format!("/select,{}", path.display())).spawn();
    #[cfg(not(windows))]
    let r = std::process::Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" })
        .arg(path.parent().unwrap_or(path))
        .spawn();
    if let Err(e) = r {
        log::warn!("could not show {} in its folder: {e}", path.display());
    }
}

fn grid(ui: &mut egui::Ui, id: &str, rows: &Rows) {
    egui::Grid::new(id).num_columns(2).spacing([20.0, 7.0]).min_col_width(110.0).show(ui, |ui| {
        for (k, v) in rows {
            ui.add(egui::Label::new(RichText::new(k).color(TEXT_DIM)).selectable(false));
            ui.add(egui::Label::new(RichText::new(v).color(TEXT)).wrap());
            ui.end_row();
        }
    });
}

/// The dialog's body (the title and the Close button are `ui.rs`'s).
pub fn show(ui: &mut egui::Ui, inp: &UiInput, vp: &Viewport) {
    let x = inp.extras;
    ui.set_width(crate::toolkit::dialog_width(ui.ctx(), 540.0));
    let id = Id::unique("pdfrust-properties-tab");
    let mut tab: Tab = ui.ctx().data(|d| d.get_temp(id)).unwrap_or_default();
    let info = x.info();
    let custom = info.map(custom_rows).unwrap_or_default();
    if tab == Tab::Custom && custom.is_empty() {
        tab = Tab::Description;
    }
    {
        let mut tabs = vec![(Tab::Description, T::TabDescription.get()), (Tab::Advanced, T::TabAdvanced.get())];
        if !custom.is_empty() {
            tabs.push((Tab::Custom, T::TabCustom.get()));
        }
        tabs.push((Tab::Security, T::TabSecurity.get()));
        tabs.push((Tab::Fonts, T::TabFonts.get()));
        if let Some(t) = crate::motion::segmented_pill(ui, "pdfrust-properties-tabs", tab, &tabs) {
            tab = t;
        }
    }
    ui.ctx().data_mut(|d| d.insert_temp(id, tab));
    ui.add_space(6.0);
    let max_h = (ui.ctx().content_rect().height() - 220.0).clamp(160.0, 520.0);
    let description = info.map(description_rows).unwrap_or_default();
    egui::ScrollArea::vertical().max_height(max_h).min_scrolled_height(max_h.min(260.0)).auto_shrink([false, true]).show(ui, |ui| {
        ui.set_width(ui.available_width());
        match tab {
            Tab::Description => {
                if info.is_none() {
                    ui.add(egui::Label::new(RichText::new(T::Reading.get()).color(TEXT_DIM)));
                } else if description.is_empty() {
                    ui.add(egui::Label::new(RichText::new(T::NoDescription.get()).color(TEXT_DIM)));
                } else {
                    grid(ui, "props-description", &description);
                }
            }
            Tab::Advanced => {
                grid(ui, "props-advanced", &advanced_rows(inp, vp, info));
                if let Some(d) = inp.doc {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button(T::ShowInFolder.get()).clicked() {
                            show_in_folder(&d.path);
                        }
                        // PDF/A and PDF/X: the claimed standard (or another)
                        // checked in the standards dialog (`pdfa_dialog.rs`).
                        let check = crate::pdfa_dialog::text::T::CheckButton.get();
                        if ui.button(check).on_hover_text(crate::pdfa_dialog::text::T::CheckTip.get()).clicked() {
                            crate::pagetools::request(crate::pagetools::Tool::Standards(crate::pdfa_dialog::Mode::Check));
                            ui.ctx().request_repaint();
                        }
                    });
                }
            }
            Tab::Custom => grid(ui, "props-custom", &custom),
            Tab::Security => grid(ui, "props-security", &security_rows(info.unwrap_or(&DocumentInfo::default()), &inp.info)),
            Tab::Fonts => fonts_tab(ui, x),
        }
    });
    ui.add_space(8.0);
    if ui.button(T::CopyAll.get()).on_hover_text(T::CopyAllTip.get()).clicked() {
        let sections = [
            (T::TabDescription.get(), description),
            (T::TabAdvanced.get(), advanced_rows(inp, vp, info)),
            (T::TabCustom.get(), custom),
            (T::TabSecurity.get(), security_rows(info.unwrap_or(&DocumentInfo::default()), &inp.info)),
        ];
        ui.ctx().copy_text(all_text(&sections, x.fonts.get()));
    }
}

fn fonts_tab(ui: &mut egui::Ui, x: &DocExtras) {
    let Some(list) = x.fonts.get() else {
        if x.fonts.not_asked() {
            x.want_fonts();
            ui.ctx().request_repaint();
        }
        let text = if matches!(x.fonts, crate::docextras::Lazy::Failed) { T::FontsFailed.get() } else { T::ReadingFonts.get() };
        ui.add(egui::Label::new(RichText::new(text).color(TEXT_DIM)));
        return;
    };
    if !list.complete {
        ui.add(egui::Label::new(RichText::new(T::FontsIncomplete.get()).color(*WARN)).wrap());
        ui.add_space(4.0);
    }
    if list.fonts.is_empty() {
        ui.add(egui::Label::new(RichText::new(T::NoFonts.get()).color(TEXT_DIM)));
        return;
    }
    egui::Grid::new("props-fonts").num_columns(4).spacing([14.0, 6.0]).striped(true).show(ui, |ui| {
        for h in [T::FontName.get(), T::FontType.get(), T::FontEmbedding.get(), T::FontEncoding.get()] {
            ui.add(egui::Label::new(RichText::new(h).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false));
        }
        ui.end_row();
        for f in list.fonts.iter().take(MAX_FONTS) {
            let [name, kind, emb, enc] = font_row(f);
            ui.add(egui::Label::new(RichText::new(name).color(TEXT)).truncate());
            ui.add(egui::Label::new(RichText::new(kind).color(TEXT_DIM)));
            ui.add(egui::Label::new(RichText::new(emb).color(TEXT_DIM)));
            ui.add(egui::Label::new(RichText::new(enc).color(TEXT_DIM)).truncate());
            ui.end_row();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_scene::InfoEntry;

    #[test]
    fn dates_read_naturally_in_both_languages() {
        let d = PdfDate { year: 2024, month: 3, day: 1, hour: 12, minute: 5, second: 0, utc_offset_minutes: Some(60) };
        assert_eq!(date_text(&d), "2024-03-01 12:05 UTC+01:00");
        let midnight = PdfDate { hour: 0, minute: 0, utc_offset_minutes: None, ..d };
        assert_eq!(date_text(&midnight), "2024-03-01");
        crate::l10n::set_lang(crate::l10n::Lang::Hr);
        assert_eq!(date_text(&midnight), "01.03.2024.");
        crate::l10n::set_lang(crate::l10n::Lang::En);
    }

    #[test]
    fn rows_come_from_the_information() {
        let info = DocumentInfo {
            info: vec![
                InfoEntry { key: "Title".into(), value: InfoValue::Text("Report".into()), standard: true },
                InfoEntry { key: "Department".into(), value: InfoValue::Text("Sales".into()), standard: false },
                InfoEntry { key: "Approved".into(), value: InfoValue::Bool(true), standard: false },
            ],
            pdfa: Some("PDF/A-3B".into()),
            ..Default::default()
        };
        let d = description_rows(&info);
        assert_eq!(d, vec![("Title".to_owned(), "Report".to_owned())]);
        assert_eq!(custom_rows(&info), vec![("Department".to_owned(), "Sales".to_owned()), ("Approved".to_owned(), "Yes".to_owned())]);
        assert_eq!(claims(&info).as_deref(), Some("Claims PDF/A-3B (not verified)"));
        let text = all_text(&[("Description", d)], None);
        assert_eq!(text, "[Description]\nTitle: Report");
        let s = security_rows(&info, &crate::docinfo::DocProps::default());
        assert_eq!(s[0].1, "None");
    }

    #[test]
    fn fonts_read_naturally() {
        let f = FontEntry {
            name: "Inter".into(),
            subtype: "Type0".into(),
            cid_subtype: Some("CIDFontType2".into()),
            embedded: true,
            subset: true,
            encoding: Some("Identity-H".into()),
            to_unicode: true,
            first_page: 0,
            pages: 3,
        };
        assert_eq!(font_row(&f), ["Inter", "Type0 (CIDFontType2)", "Embedded subset", "Identity-H"].map(String::from));
    }
}
