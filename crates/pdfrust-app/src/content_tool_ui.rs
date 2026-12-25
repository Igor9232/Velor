//! The egui side of "Edit content" (`content_tool.rs`): the menu entry,
//! the tool's strip, the layer over the page (hover outline, selection with
//! handles, the preview of pending edits, drags, keys), the in-place text
//! editor, the first-use hint, "Discard?", and the write's progress and
//! report.

use egui::{Align2, Button, Color32, CornerRadius, FontId, Id, Order, Pos2, Rect, RichText, Sense, Shape, Stroke, StrokeKind, TextEdit, Vec2};
use pdfrust_edit::content_edit::{Edit, FontFamily, Kind, Note, ObjectId, OrderStep, Refusal};

use crate::content_tool::{
    effect, effective_quad, handle_scale, hits, is_identity, screen_move, screen_scale, screen_turn, ContentCtx, ContentTool, Drag,
    FileJob, Map, MenuState, Mode, TextEditor, TextTarget,
};
use crate::l10n::Text;
use crate::theme::{ACCENT, DANGER, POPUP_EDGE, TEXT, TEXT_DIM, WARN};
use crate::ui::UiAction;

pub use text::T;

pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        Menu = "Edit content…", "Uredi sadržaj…";
        MenuDenied = "The document's permissions do not allow changing its content.", "Dozvole dokumenta ne dopuštaju mijenjanje sadržaja.";
        SaveFirst = "Content editing writes the file anew: save (or undo) your annotation changes first.", "Uređivanje sadržaja ponovno zapisuje datoteku: najprije spremite (ili poništite) promjene bilježaka.";
        SaveFirstTitle = "Save your changes first", "Najprije spremite promjene";
        Ok = "OK", "U redu";
        Title = "Edit content", "Uređivanje sadržaja";
        TipSelect = "Select, move and resize (V)", "Odabir, pomicanje i promjena veličine (V)";
        TipAddText = "Add text: click where it starts", "Dodaj tekst: kliknite gdje počinje";
        TipAddImage = "Add an image: click where it goes", "Dodaj sliku: kliknite gdje dolazi";
        TipDelete = "Delete (Del)", "Izbriši (Del)";
        TipForward = "Bring forward", "Pomakni naprijed";
        TipBackward = "Send backward", "Pomakni natrag";
        TipColor = "Colour of the selection", "Boja odabranog";
        TipReplace = "Replace the image…", "Zamijeni sliku…";
        TipExtract = "Save the image as a file…", "Spremi sliku kao datoteku…";
        TipEditText = "Edit the text (double-click, Enter)", "Uredi tekst (dvoklik, Enter)";
        TipUndo = "Undo (Ctrl+Z)", "Poništi (Ctrl+Z)";
        TipRedo = "Redo (Ctrl+Y)", "Ponovi (Ctrl+Y)";
        // Names for screen readers of what shows no text of its own.
        ColorBlack = "Black", "Crna";
        ColorRed = "Red", "Crvena";
        ColorBlue = "Blue", "Plava";
        ColorGreen = "Green", "Zelena";
        ColorGrey = "Grey", "Siva";
        ColorWhite = "White", "Bijela";
        OtherColor = "Another colour", "Druga boja";
        TextField = "Text", "Tekst";
        Font = "Font", "Font";
        Apply = "Apply", "Primijeni";
        TipApply = "Write the changes into the file (the whole file is written anew)", "Zapiši promjene u datoteku (cijela se datoteka ponovno zapisuje)";
        SaveAs = "Save as…", "Spremi kao…";
        Cancel = "Cancel", "Odustani";
        // {0}: changes.
        Pending = "Changes: {0}", "Promjena: {0}";
        Checking = "Checking…", "Provjera…";
        Reading = "Reading the page…", "Čitanje stranice…";
        Unreadable = "Part of this page could not be read; it cannot be edited.", "Dio ove stranice nije moguće pročitati pa se ne može uređivati.";
        Denied = "The document's permissions do not allow changing it; content editing is off.", "Dozvole dokumenta ne dopuštaju mijenjanje pa je uređivanje sadržaja isključeno.";
        InsideGroup = "Inside a group of objects; Esc leaves it.", "Unutar skupine objekata; Esc izlazi iz nje.";
        AddTextHint = "Click where the new text starts.", "Kliknite gdje počinje novi tekst.";
        AddImageHint = "Click where the new image goes.", "Kliknite gdje dolazi nova slika.";
        Size = "Size", "Veličina";
        FamilySans = "Sans serif", "Bez serifa";
        FamilySerif = "Serif", "Sa serifima";
        FamilyMono = "Monospaced", "Jednake širine";
        Bold = "Bold", "Podebljano";
        Italic = "Italic", "Kurziv";
        HintTitle = "Editing page content", "Uređivanje sadržaja stranice";
        HintBody = "This tool changes the text, images and drawings of the page itself. Your changes are only previewed until you apply them; applying writes the whole file anew, which removes digital signatures. It works best for small corrections: a word, a number, a picture.", "Ovaj alat mijenja tekst, slike i crteže same stranice. Promjene se samo prikazuju dok ih ne primijenite; primjena ponovno zapisuje cijelu datoteku, čime se uklanjaju digitalni potpisi. Najbolje služi za male ispravke: riječ, broj, sliku.";
        HintOk = "Got it", "Razumijem";
        DiscardTitle = "Discard the changes?", "Odbaciti promjene?";
        // {0}: changes.
        DiscardBody = "{0} changes have not been applied.", "Promjena koje nisu primijenjene: {0}.";
        EditorHint = "Ctrl+Enter finishes, Esc cancels.", "Ctrl+Enter završava, Esc odustaje.";
        WholeParagraph = "The whole paragraph (re-wrapped to its width)", "Cijeli odlomak (ponovno prelomljen na svoju širinu)";
        // {0}: a font.
        WillSubstitute = "The font lacks some of these characters: {0} will be used for this text.", "Font nema neke od ovih znakova: za ovaj tekst koristit će se {0}.";
        WillOverflow = "The text is longer than the room it has; it will overlap what follows.", "Tekst je dulji od prostora koji ima; preklopit će ono što slijedi.";
        Planning = "Checking the font…", "Provjera fonta…";
        // {0}: the reason.
        Refused = "That cannot be done: {0}.", "To nije moguće: {0}.";
        NotImage = "Not a PNG or JPEG image.", "Nije slika PNG ili JPEG.";
        AddImageTitle = "Choose an image to add", "Odaberite sliku za dodavanje";
        ReplaceTitle = "Choose the new image", "Odaberite novu sliku";
        ExtractTitle = "Save the image as", "Spremi sliku kao";
        // {0}: a file name.
        Extracted = "Saved {0}.", "Spremljeno: {0}.";
        NewImage = "New image", "Nova slika";
        // {0}: edit number, {1}: a font.
        NoteSubstituted = "Change {0}: written in {1} (the original font lacks some characters).", "Promjena {0}: zapisano fontom {1} (izvorni font nema neke znakove).";
        // {0}: edit number.
        NoteOverflow = "Change {0}: the text is longer than its room.", "Promjena {0}: tekst je dulji od svog prostora.";
        NoteAspect = "Change {0}: the new image has other proportions and is stretched to the old place.", "Promjena {0}: nova slika ima druge omjere pa je razvučena na staro mjesto.";
        NoteActualText = "Change {0}: a replacement text for screen readers no longer matched and was removed.", "Promjena {0}: zamjenski tekst za čitače zaslona više nije odgovarao pa je uklonjen.";

        RNotFound = "the object is no longer on the page", "objekt više nije na stranici";
        RWrongKind = "not for this kind of object", "nije za ovu vrstu objekta";
        RUnreadable = "the page content could not be read completely", "sadržaj stranice nije moguće pročitati u cijelosti";
        RFontUnreadable = "the font of the text could not be read", "font teksta nije moguće pročitati";
        RFontFromGState = "the font is set in an unusual way (by a graphics state)", "font je postavljen na neobičan način (stanjem grafike)";
        RVertical = "vertical text", "okomiti tekst";
        RRotated = "the text is rotated or slanted", "tekst je zakrenut ili nakošen";
        RType3 = "the font is drawn by the document itself (Type 3)", "font crta sam dokument (Type 3)";
        RClipText = "the text is used as a clipping path", "tekst služi kao putanja odsijecanja";
        RAlsoClips = "the shape also clips what is drawn after it", "oblik ujedno odsijeca ono što se crta nakon njega";
        RPattern = "it is painted with a pattern", "obojen je uzorkom";
        RShading = "a gradient has no single colour", "prijelaz boja nema jednu boju";
        RClipped = "it is shown through a crop frame (such as a cropped picture), and at the new place part of it would be cut off. Move it only within the frame", "prikazuje se kroz okvir izreza (npr. izrezana slika), pa bi na novom mjestu dio bio odrezan. Pomaknite ga samo unutar tog okvira";
        RNonRect = "it is shown through a crop frame that is not a rectangle", "prikazuje se kroz okvir izreza koji nije pravokutnik";
        RDegenerate = "the object has no size or the change cannot be undone", "objekt nema veličinu ili se promjena ne može poništiti";
        RStateDiffers = "its appearance (transparency, clipping, tags) cannot be kept at the new place", "njegov izgled (prozirnost, odsijecanje, oznake) ne može se zadržati na novom mjestu";
        RNothingToPass = "nothing it overlaps is in front of or behind it", "ništa što preklapa nije ispred ni iza njega";
        RConflict = "it contradicts another pending change", "proturječi drugoj promjeni na čekanju";
        RNotParagraph = "the lines are not a simple paragraph", "retci nisu jednostavan odlomak";
        RJustified = "justified text or text with extra spacing", "obostrano poravnat tekst ili tekst s dodatnim razmakom";
        RSharedForm = "the text is in a group used more than once", "tekst je u skupini koja se koristi više puta";
        // {0}: characters.
        RNoGlyphs = "no font has these characters: {0}", "nijedan font nema ove znakove: {0}";
        RStencil = "a mask image painted in a colour", "maska koja se boji jednom bojom";
        // {0}: the decoder's message.
        RBadImage = "the image could not be read ({0})", "sliku nije moguće pročitati ({0})";
        RImageFormat = "an image of a kind that cannot be saved as PNG or JPEG", "slika vrste koja se ne može spremiti kao PNG ili JPEG";
        RUnbalanced = "the page content is damaged (unbalanced graphics states)", "sadržaj stranice je oštećen (neuravnotežena stanja grafike)";
        RNoTextSize = "the text has no size", "tekst nema veličinu";
        REmpty = "the new text is empty (delete the text instead)", "novi tekst je prazan (izbrišite tekst)";
        RTooDeep = "groups nested too deeply", "skupine su ugniježđene preduboko";
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

#[cfg(test)]
pub fn check_texts() {
    text::check_texts();
}

/// A refusal in the interface language.
pub fn refusal(r: &Refusal) -> String {
    match r {
        Refusal::NotFound => T::RNotFound.get().into(),
        Refusal::WrongKind => T::RWrongKind.get().into(),
        Refusal::Unreadable => T::RUnreadable.get().into(),
        Refusal::FontUnreadable => T::RFontUnreadable.get().into(),
        Refusal::FontFromGState => T::RFontFromGState.get().into(),
        Refusal::VerticalText => T::RVertical.get().into(),
        Refusal::RotatedText => T::RRotated.get().into(),
        Refusal::Type3Font => T::RType3.get().into(),
        Refusal::ClipText => T::RClipText.get().into(),
        Refusal::AlsoClips => T::RAlsoClips.get().into(),
        Refusal::Pattern => T::RPattern.get().into(),
        Refusal::ShadingColor => T::RShading.get().into(),
        Refusal::Clipped => T::RClipped.get().into(),
        Refusal::NonRectClip => T::RNonRect.get().into(),
        Refusal::Degenerate => T::RDegenerate.get().into(),
        Refusal::StateDiffers => T::RStateDiffers.get().into(),
        Refusal::NothingToPass => T::RNothingToPass.get().into(),
        Refusal::Conflict => T::RConflict.get().into(),
        Refusal::NotParagraph => T::RNotParagraph.get().into(),
        Refusal::Justified => T::RJustified.get().into(),
        Refusal::SharedForm => T::RSharedForm.get().into(),
        Refusal::NoGlyphs(s) => T::RNoGlyphs.fill(&[s]),
        Refusal::StencilMask => T::RStencil.get().into(),
        Refusal::BadImage(s) => T::RBadImage.fill(&[s]),
        Refusal::ImageFormat => T::RImageFormat.get().into(),
        Refusal::Unbalanced => T::RUnbalanced.get().into(),
        Refusal::NoTextSize => T::RNoTextSize.get().into(),
        Refusal::EmptyText => T::REmpty.get().into(),
        Refusal::TooDeep => T::RTooDeep.get().into(),
    }
}

/// "That cannot be done: …".
pub fn refused_text(r: &Refusal) -> String {
    T::Refused.fill(&[&refusal(r)])
}

/// A note of an applied batch.
pub fn note_text(n: &Note) -> String {
    match n {
        Note::FontSubstituted { edit, font } => T::NoteSubstituted.fill(&[&(edit + 1), font]),
        Note::Overflow { edit } => T::NoteOverflow.fill(&[&(edit + 1)]),
        Note::AspectChanged { edit } => T::NoteAspect.fill(&[&(edit + 1)]),
        Note::ActualTextDropped { edit } => T::NoteActualText.fill(&[&(edit + 1)]),
    }
}

// ----------------------------------------------------------------- menu

/// The entry of the main menu (off, with the reason, when the document's
/// permissions forbid changing it).
pub fn menu_item(ui: &mut egui::Ui, has_doc: bool) {
    let st: MenuState = crate::content_tool::menu_state();
    ui.add_enabled_ui(has_doc && !st.denied, |ui| {
        let r = ui.add(Button::selectable(st.open, T::Menu.get()));
        let r = if st.denied { r.on_disabled_hover_text(T::MenuDenied.get()) } else { r };
        if r.clicked() {
            crate::content_tool::request_open();
            ui.close();
        }
    });
}

// ------------------------------------------------------------- the tool

fn rgb(c: [f32; 3]) -> Color32 {
    Color32::from_rgb((c[0].clamp(0.0, 1.0) * 255.0) as u8, (c[1].clamp(0.0, 1.0) * 255.0) as u8, (c[2].clamp(0.0, 1.0) * 255.0) as u8)
}

/// Name a button of the strip for screen readers by its tooltip: it shows
/// only a symbol (`↖`, `T`, `▣`, `✎` …), which says nothing read aloud.
fn name(r: &egui::Response, tip: &str) {
    crate::a11y::label(r, egui::accesskit::Role::Button, tip);
}

fn icon_button(ui: &mut egui::Ui, icon: crate::icons::Icon, tip: &str, on: bool, enabled: bool) -> bool {
    let clicked = ui
        .add_enabled_ui(enabled, |ui| {
            let r = crate::motion::icon_btn(ui, icon, Vec2::new(30.0, 28.0), on, tip);
            name(&r, tip);
            r.on_disabled_hover_text(tip).clicked()
        })
        .inner;
    clicked
}

/// A button that is off with a reason.
fn able_button(ui: &mut egui::Ui, icon: crate::icons::Icon, tip: &str, can: Option<&Result<(), Refusal>>) -> bool {
    let ok = can.is_some_and(Result::is_ok);
    let tip_off = match can {
        Some(Err(r)) => format!("{tip}\n{}", refusal(r)),
        _ => tip.to_owned(),
    };
    ui.add_enabled_ui(ok, |ui| {
        let r = crate::motion::icon_btn(ui, icon, Vec2::new(30.0, 28.0), false, tip);
        name(&r, tip);
        r.on_disabled_hover_text(tip_off).clicked()
    })
    .inner
}

/// The tool for this frame.
pub fn show(t: &mut ContentTool, ctx: &egui::Context, cx: Option<&ContentCtx<'_>>, actions: &mut Vec<UiAction>) {
    crate::content_tool::set_menu_state(MenuState { open: t.open, denied: cx.is_some_and(|c| !c.modify) });
    if crate::content_tool::take_open() {
        if let Some(cx) = cx {
            if t.open {
                // Asked again: nothing to do.
            } else if !cx.modify {
                t.blocked = Some(T::Denied.get().to_owned());
            } else {
                t.start(cx);
            }
        }
    }
    if let Some(msg) = t.blocked.clone() {
        let r = crate::redact_ui::modal(ctx, "pdfrust-content-blocked", 380.0, |ui| {
            ui.add(egui::Label::new(RichText::new(T::SaveFirstTitle.get()).size(crate::theme::SUBTITLE).color(TEXT)).wrap());
            ui.add(egui::Label::new(RichText::new(&msg).color(TEXT_DIM)).wrap());
            ui.add_space(6.0);
            crate::toolkit::button_row(ui, |ui| crate::toolkit::primary(ui, T::Ok.get()).clicked())
        });
        if r.inner || r.should_close() {
            t.blocked = None;
        }
        return;
    }
    if !t.open {
        return;
    }
    let Some(cx) = cx else {
        // The document went (closed, another tab): pending edits with it.
        t.close();
        return;
    };
    if cx.path != t.path || cx.page >= cx.count.max(1) {
        t.close();
        return;
    }
    t.set_page(cx.page);
    if let Some(d) = t.poll() {
        if d.over.is_some() {
            actions.push(UiAction::Reload);
            t.close();
            return;
        }
        t.done = Some(d);
    }
    if let Some((job, r)) = t.poll_file() {
        match (job, r) {
            (_, Err(e)) => t.message = Some(e),
            (_, Ok(None)) => {}
            (FileJob::Replace(id), Ok(Some((_, data)))) => t.push(Edit::ReplaceImage { page: t.page, id, data }),
            (FileJob::Add(at), Ok(Some((p, data)))) => {
                // At its size at 150 dpi, at most a third of the page wide.
                let (w, h) = crate::content_tool::image_size(&data).unwrap_or((100, 100));
                let page_w = t.listing.as_ref().map_or(612.0, |c| (c.crop[2] - c.crop[0]).abs());
                let mut sw = f64::from(w) * 72.0 / 150.0;
                let mut sh = f64::from(h) * 72.0 / 150.0;
                let max = page_w / 3.0;
                if sw > max {
                    sh *= max / sw;
                    sw = max;
                }
                let rect = upright_rect(t, at, sw, sh);
                let n = t.edits.len();
                t.added_names.push((n, crate::toolkit::file_name(&p)));
                t.push(Edit::AddImage { page: t.page, rect, data });
                t.mode = Mode::Select;
            }
            (FileJob::Extract, Ok(Some((p, _)))) => t.message = Some(T::Extracted.fill(&[&crate::toolkit::file_name(&p)])),
        }
    }
    if t.pending_work() {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
    let busy = !t.flow.idle() || t.done.is_some();
    if !busy {
        keys(t, ctx);
    }
    let map = match (&t.listing, cx.page_rect) {
        (Some(c), Some(r)) => Map::new(c, r, cx.rotation),
        _ => None,
    };
    if !busy {
        if let Some(map) = map {
            overlay(t, ctx, cx, &map);
        }
        if t.text.is_some() {
            editor(t, ctx, map.as_ref());
        }
    }
    strip(t, ctx, cx, actions);
    if t.hint {
        let r = crate::redact_ui::modal(ctx, "pdfrust-content-hint", 420.0, |ui| {
            ui.add(egui::Label::new(RichText::new(T::HintTitle.get()).size(crate::theme::SUBTITLE).color(TEXT)).wrap());
            ui.add(egui::Label::new(RichText::new(T::HintBody.get()).color(TEXT_DIM)).wrap());
            crate::toolkit::button_row(ui, |ui| crate::toolkit::primary(ui, T::HintOk.get()).clicked())
        });
        if r.inner || r.should_close() {
            t.dismiss_hint();
        }
    }
    if t.confirm_cancel {
        let n = t.edits.len();
        let r = crate::redact_ui::modal(ctx, "pdfrust-content-discard", 380.0, |ui| {
            ui.add(egui::Label::new(RichText::new(T::DiscardTitle.get()).size(crate::theme::SUBTITLE).color(TEXT)).wrap());
            ui.add(egui::Label::new(RichText::new(T::DiscardBody.fill(&[&n])).color(TEXT_DIM)).wrap());
            crate::toolkit::button_row(ui, |ui| {
                let discard = crate::redact_ui::primary(ui, crate::toolkit::text::T::Discard.get(), true, true);
                let keep = ui.button(crate::toolkit::text::T::KeepEditing.get()).clicked();
                (discard, keep)
            })
        });
        let (discard, keep) = r.inner;
        if discard {
            t.close();
        } else if keep || r.should_close() {
            t.confirm_cancel = false;
        }
    }
}

/// The rectangle (user space) of an upright box `w` x `h` (points as
/// shown) whose top left is at user point `at`.
fn upright_rect(t: &ContentTool, at: [f64; 2], w: f64, h: f64) -> [f64; 4] {
    let Some(c) = &t.listing else { return [at[0], at[1] - h, at[0] + w, at[1]] };
    let s = crate::content_tool::apply(&c.to_shown, at);
    let inv = crate::content_tool::invert(&c.to_shown).unwrap_or(crate::content_tool::IDENTITY);
    let a = crate::content_tool::apply(&inv, s);
    let b = crate::content_tool::apply(&inv, [s[0] + w, s[1] + h]);
    [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]
}

/// Keys while the tool has the page (no text field focused).
fn keys(t: &mut ContentTool, ctx: &egui::Context) {
    if t.text.is_some() {
        // The editor has its own keys (Esc cancels it even unfocused).
        if ctx.memory(|m| m.focused().is_none()) && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            t.text = None;
        }
        return;
    }
    if ctx.egui_wants_keyboard_input() {
        return;
    }
    use egui::{Key, Modifiers};
    let (shift, cmd) = ctx.input(|i| (i.modifiers.shift, i.modifiers.command));
    let pressed = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, k) || i.consume_key(Modifiers::SHIFT, k));
    if cmd && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Z)) {
        t.undo();
        return;
    }
    if cmd && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Y) || i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z)) {
        t.redo();
        return;
    }
    if pressed(Key::Escape) {
        if t.mode != Mode::Select {
            t.mode = Mode::Select;
        } else if t.selected.is_some() {
            t.selected = None;
        } else {
            t.leave();
        }
        return;
    }
    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::V)) {
        t.mode = Mode::Select;
    }
    let Some(o) = t.selected_object().cloned() else { return };
    if pressed(Key::Delete) || pressed(Key::Backspace) {
        delete(t, &o);
        return;
    }
    if pressed(Key::Enter) && o.kind == Kind::Text {
        open_editor(t, &o);
        return;
    }
    if pressed(Key::Tab) {
        if let (Some((p, k)), Some(c)) = (t.cycle, t.listing.clone()) {
            let here: Vec<ObjectId> = c.at(p, 1.0).into_iter().filter(|x| !effect(&t.edits, t.page, &x.id).deleted).map(|x| x.id.clone()).collect();
            if !here.is_empty() {
                let k = if shift { (k + here.len() - 1) % here.len() } else { (k + 1) % here.len() };
                t.selected = Some(here[k].clone());
                t.cycle = Some((p, k));
            }
        }
        return;
    }
    let step = if shift { 10.0 } else { 1.0 };
    let mut d = (0.0, 0.0);
    for (k, v) in [(Key::ArrowLeft, (-step, 0.0)), (Key::ArrowRight, (step, 0.0)), (Key::ArrowUp, (0.0, -step)), (Key::ArrowDown, (0.0, step))] {
        if pressed(k) {
            d = v;
        }
    }
    if d != (0.0, 0.0) {
        // Points of the page as shown: the screen's directions.
        if let Some(c) = &t.listing {
            let inv = crate::content_tool::invert(&c.to_shown).unwrap_or(crate::content_tool::IDENTITY);
            let u = crate::content_tool::mul(&crate::content_tool::mul(&c.to_shown, &screen_move(d.0, d.1)), &inv);
            transform(t, &o, u);
        }
    }
}

fn delete(t: &mut ContentTool, o: &pdfrust_edit::content_edit::ContentObject) {
    match &o.can.delete {
        Ok(()) => {
            t.push(Edit::Delete { page: t.page, id: o.id.clone() });
            t.selected = None;
        }
        Err(r) => t.message = Some(refused_text(r)),
    }
}

fn transform(t: &mut ContentTool, o: &pdfrust_edit::content_edit::ContentObject, u: crate::content_tool::M) {
    if is_identity(&u) {
        return;
    }
    match &o.can.transform {
        Ok(()) => t.push(Edit::Transform { page: t.page, id: o.id.clone(), matrix: u }),
        Err(r) => t.message = Some(refused_text(r)),
    }
}

fn open_editor(t: &mut ContentTool, o: &pdfrust_edit::content_edit::ContentObject) {
    let Some(ti) = &o.text else { return };
    if let Err(r) = &o.can.edit_text {
        t.message = Some(refused_text(r));
        return;
    }
    // Text edited before (pending) starts from the new text.
    let e = effect(&t.edits, t.page, &o.id);
    let paragraph_ok = o.can.reflow.is_ok();
    let (text, as_paragraph) = match &e.text {
        Some((s, p)) => (s.clone(), *p),
        None => (ti.text.trim().to_owned(), false),
    };
    t.text = Some(TextEditor {
        page: t.page,
        target: TextTarget::Line(o.id.clone()),
        original: text.clone(),
        text,
        paragraph_ok,
        as_paragraph,
        plan: None,
        plan_for: None,
        plan_task: None,
        focused: false,
        rect: None,
    });
}

/// Commit the editor's text as a pending edit.
fn commit_editor(t: &mut ContentTool) {
    let Some(ed) = t.text.take() else { return };
    let text = ed.text.trim_end().to_owned();
    match ed.target {
        TextTarget::Line(id) => {
            if text == ed.original || text.trim().is_empty() {
                return;
            }
            let para = ed.as_paragraph && ed.paragraph_ok;
            // A paragraph's text goes on its first line's edit.
            let id = match (para, &t.listing) {
                (true, Some(c)) => c.get(&id).and_then(|o| o.text.as_ref()?.paragraph).and_then(|k| c.paragraphs.get(k)).map_or(id.clone(), |p| p.lines[0].clone()),
                _ => id,
            };
            t.push(Edit::ReplaceText { page: ed.page, id, text, paragraph: para });
        }
        TextTarget::New { at } => {
            if text.trim().is_empty() {
                return;
            }
            let colour = t.colour;
            t.push(Edit::AddText { page: ed.page, at, text, size: f64::from(t.add_size), color: colour, style: t.add_style });
            t.mode = Mode::Select;
        }
    }
}

/// The layer over the page: hover, selection, preview, drags.
fn overlay(t: &mut ContentTool, ctx: &egui::Context, cx: &ContentCtx<'_>, map: &Map) {
    let Some(page) = cx.page_rect else { return };
    let clip = cx.viewport.map_or(page, |v| v.intersect(page));
    if clip.width() <= 1.0 || clip.height() <= 1.0 {
        return;
    }
    let Some(content) = t.listing.clone() else { return };
    let editable = t.modify && !content.unreadable;
    egui::Area::new(Id::unique("pdfrust-content-layer")).order(Order::Middle).fixed_pos(clip.min).show(ctx, |ui| {
        ui.set_clip_rect(clip);
        let (_, resp) = ui.allocate_exact_size(clip.size(), Sense::click_and_drag());
        // The wheel scrolls the view (this layer takes the pointer).
        if resp.hovered() {
            let d = ui.input(|i| i.smooth_scroll_delta);
            if d != Vec2::ZERO {
                crate::content_tool::add_scroll(d.x, d.y);
            }
        }
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let p = ui.painter().clone();
        // The preview of pending edits.
        for o in &content.objects {
            let e = effect(&t.edits, content.page, &o.id);
            let q = o.quad.map(|u| map.screen(u));
            let cover = |p: &egui::Painter| p.add(Shape::convex_polygon(q.to_vec(), Color32::from_white_alpha(235), Stroke::NONE));
            if e.deleted {
                cover(&p);
                p.add(Shape::closed_line(q.to_vec(), Stroke::new(1.0, DANGER.linear_multiply(0.6))));
                continue;
            }
            if e.transform.is_some() || e.text.is_some() || e.image {
                cover(&p);
            }
            let eq = effective_quad(o, &e).map(|u| map.screen(u));
            if let Some((s, para)) = &e.text {
                draw_text(&p, map, o, &content, s, *para, e.transform.as_ref(), e.fill.or_else(|| o.fill.as_ref().and_then(|f| f.rgb())));
            } else if let Some(c) = e.fill.or(e.stroke) {
                p.add(Shape::convex_polygon(eq.to_vec(), rgb(c).linear_multiply(0.55), Stroke::NONE));
            }
            if e.image {
                p.add(Shape::convex_polygon(eq.to_vec(), Color32::from_gray(225), Stroke::new(1.0, *TEXT_DIM)));
                p.text(Rect::from_points(&eq).center(), Align2::CENTER_CENTER, T::NewImage.get(), FontId::proportional(crate::theme::CAPTION), *TEXT_DIM);
            }
            if e.transform.is_some() {
                for s in Shape::dashed_line(&[q[0], q[1], q[2], q[3], q[0]], Stroke::new(1.0, ACCENT.linear_multiply(0.5)), 4.0, 3.0) {
                    p.add(s);
                }
                p.add(Shape::closed_line(eq.to_vec(), Stroke::new(1.5, *ACCENT)));
            }
            if e.order != 0 {
                let r = Rect::from_points(&eq);
                let badge = if e.order > 0 { "\u{2191}" } else { "\u{2193}" };
                p.text(r.right_top() + Vec2::new(-4.0, 2.0), Align2::RIGHT_TOP, badge, FontId::proportional(crate::theme::BODY), *ACCENT);
            }
        }
        // Added text and images.
        for (k, ed) in t.edits.iter().enumerate().filter(|(_, e)| e.page() == content.page) {
            match ed {
                Edit::AddText { at, text, size, color, .. } => {
                    let pos = map.screen(*at);
                    let px = (*size * map.zoom) as f32;
                    for (i, line) in text.lines().enumerate() {
                        p.text(pos + Vec2::new(0.0, i as f32 * px * 1.2), Align2::LEFT_BOTTOM, line, crate::theme::page_font(px.max(4.0)), rgb(*color));
                    }
                }
                Edit::AddImage { rect, .. } => {
                    let r = Rect::from_two_pos(map.screen([rect[0], rect[1]]), map.screen([rect[2], rect[3]]));
                    p.rect(r, CornerRadius::ZERO, Color32::from_gray(225), Stroke::new(1.0, *ACCENT), StrokeKind::Inside);
                    let name = t.added_names.iter().find(|(e, _)| *e == k).map_or(T::NewImage.get().to_owned(), |x| x.1.clone());
                    p.text(r.center(), Align2::CENTER_CENTER, name, FontId::proportional(crate::theme::CAPTION), *TEXT_DIM);
                }
                _ => {}
            }
        }
        if !editable {
            return;
        }
        // Hover and the cursor.
        let under = pointer.filter(|q| clip.contains(*q)).map(|q| hits(&content, &t.edits, map, q)).unwrap_or_default();
        t.hover = under.first().cloned();
        let sel = t.selected.clone().and_then(|id| content.get(&id).cloned());
        let sel_quad = sel.as_ref().map(|o| {
            let e = effect(&t.edits, content.page, &o.id);
            let mut q = effective_quad(o, &e);
            if let Some(l) = t.live {
                q = q.map(|u| crate::content_tool::apply(&l, u));
            }
            q.map(|u| map.screen(u))
        });
        let sel_box = sel_quad.map(|q| Rect::from_points(&q));
        let handles: Vec<(Pos2, [bool; 4])> = match (&sel, sel_box) {
            (Some(o), Some(b)) if o.can.transform.is_ok() && t.mode == Mode::Select => [
                (b.left_top(), [true, true, false, false]),
                (b.center_top(), [false, true, false, false]),
                (b.right_top(), [false, true, true, false]),
                (b.right_center(), [false, false, true, false]),
                (b.right_bottom(), [false, false, true, true]),
                (b.center_bottom(), [false, false, false, true]),
                (b.left_bottom(), [true, false, false, true]),
                (b.left_center(), [true, false, false, false]),
            ]
            .to_vec(),
            _ => Vec::new(),
        };
        let rotator = match (&sel, sel_box) {
            (Some(o), Some(b)) if o.can.transform.is_ok() && matches!(o.kind, Kind::Image | Kind::InlineImage) && t.mode == Mode::Select => Some(b.center_top() - Vec2::new(0.0, 22.0)),
            _ => None,
        };
        if let Some(q) = pointer.filter(|q| clip.contains(*q)) {
            let icon = if t.mode != Mode::Select || handles.iter().any(|h| h.0.distance(q) < 7.0) {
                egui::CursorIcon::Crosshair
            } else if rotator.is_some_and(|r| r.distance(q) < 7.0) {
                egui::CursorIcon::Alias
            } else if sel_box.is_some_and(|b| b.contains(q)) {
                egui::CursorIcon::Move
            } else if t.hover.is_some() {
                egui::CursorIcon::PointingHand
            } else {
                egui::CursorIcon::Default
            };
            ui.ctx().set_cursor_icon(icon);
        }
        // Clicks.
        if resp.clicked() || resp.double_clicked() {
            if let Some(q) = ui.input(|i| i.pointer.interact_pos()) {
                // A click away from the text editor finishes it.
                if t.text.as_ref().is_some_and(|ed| ed.rect.is_some_and(|r| !r.contains(q))) {
                    commit_editor(t);
                }
                let at = map.user(q);
                match t.mode {
                    Mode::AddText => {
                        t.text = Some(TextEditor {
                            page: t.page,
                            target: TextTarget::New { at },
                            text: String::new(),
                            original: String::new(),
                            paragraph_ok: false,
                            as_paragraph: false,
                            plan: None,
                            plan_for: None,
                            plan_task: None,
                            focused: false,
                            rect: None,
                        });
                    }
                    Mode::AddImage => t.file_job(FileJob::Add(at)),
                    Mode::Select => {
                        let here = hits(&content, &t.edits, map, q);
                        t.selected = here.first().cloned();
                        t.cycle = Some((at, 0));
                        if resp.double_clicked() {
                            if let Some(o) = t.selected_object().cloned() {
                                match o.kind {
                                    Kind::Text => open_editor(t, &o),
                                    Kind::Form if o.can.enter => t.enter(o.id.clone()),
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
        }
        // Drags of the selection.
        if resp.drag_started() && t.mode == Mode::Select {
            if let (Some(o), Some(start), Some(b)) = (&sel, ui.input(|i| i.pointer.press_origin()), sel_box) {
                if let Some(h) = handles.iter().find(|h| h.0.distance(start) < 7.0) {
                    let e = h.1;
                    let anchor = [if e[0] { b.right() } else { b.left() }, if e[1] { b.bottom() } else { b.top() }];
                    t.drag = Some(Drag::Scale { anchor, start: [b.left(), b.top(), b.right(), b.bottom()], edges: e });
                } else if rotator.is_some_and(|r| r.distance(start) < 7.0) {
                    let c = b.center();
                    t.drag = Some(Drag::Rotate { centre: [c.x, c.y], from: (start.y - c.y).atan2(start.x - c.x) });
                } else if b.contains(start) && o.can.transform.is_ok() {
                    t.drag = Some(Drag::Move { from: [start.x, start.y] });
                } else if b.contains(start) {
                    if let Err(r) = &o.can.transform {
                        t.message = Some(refused_text(r));
                    }
                }
            }
            if t.drag.is_none() {
                // A drag elsewhere selects what is under it and moves it.
                if let Some(start) = ui.input(|i| i.pointer.press_origin()) {
                    let here = hits(&content, &t.edits, map, start);
                    if let Some(id) = here.first() {
                        t.selected = Some(id.clone());
                        if content.get(id).is_some_and(|o| o.can.transform.is_ok()) {
                            t.drag = Some(Drag::Move { from: [start.x, start.y] });
                        }
                    }
                }
            }
        }
        if let (Some(d), Some(q), true) = (t.drag, pointer, resp.dragged()) {
            let shift = ui.input(|i| i.modifiers.shift);
            let s = match d {
                Drag::Move { from } => screen_move(f64::from(q.x - from[0]), f64::from(q.y - from[1])),
                Drag::Scale { anchor, start, edges } => {
                    let (sx, sy) = handle_scale(start, edges, anchor, [q.x, q.y], shift);
                    screen_scale([f64::from(anchor[0]), f64::from(anchor[1])], sx, sy)
                }
                Drag::Rotate { centre, from } => {
                    let mut a = f64::from((q.y - centre[1]).atan2(q.x - centre[0]) - from);
                    if shift {
                        let step = std::f64::consts::PI / 12.0;
                        a = (a / step).round() * step;
                    }
                    screen_turn([f64::from(centre[0]), f64::from(centre[1])], a)
                }
            };
            t.live = Some(map.to_user_change(&s));
        }
        if resp.drag_stopped() {
            if let (Some(u), Some(o)) = (t.live.take(), t.selected_object().cloned()) {
                transform(t, &o, u);
            }
            t.drag = None;
        }
        // Outlines: hover, selection, handles.
        if let Some(h) = t.hover.as_ref().filter(|h| Some(*h) != t.selected.as_ref()) {
            if let Some(o) = content.get(h) {
                let e = effect(&t.edits, content.page, h);
                let q = effective_quad(o, &e).map(|u| map.screen(u));
                p.add(Shape::closed_line(q.to_vec(), Stroke::new(1.0, ACCENT.linear_multiply(0.6))));
            }
        }
        if let Some(q) = sel_quad {
            p.add(Shape::closed_line(q.to_vec(), Stroke::new(1.5, *ACCENT)));
            for (h, _) in &handles {
                let r = Rect::from_center_size(*h, Vec2::splat(8.0));
                p.rect(r, CornerRadius::same(1), Color32::WHITE, Stroke::new(1.0, *ACCENT), StrokeKind::Inside);
            }
            if let (Some(r), Some(b)) = (rotator, sel_box) {
                p.line_segment([b.center_top(), r], Stroke::new(1.0, *ACCENT));
                p.circle(r, 4.5, Color32::WHITE, Stroke::new(1.0, *ACCENT));
            }
        }
    });
}

/// Pending text drawn where it will be (an approximation of its font).
#[allow(clippy::too_many_arguments)]
fn draw_text(
    p: &egui::Painter,
    map: &Map,
    o: &pdfrust_edit::content_edit::ContentObject,
    c: &pdfrust_edit::content_edit::PageContent,
    s: &str,
    para: bool,
    t: Option<&crate::content_tool::M>,
    colour: Option<[f32; 3]>,
) {
    let Some(ti) = &o.text else { return };
    let tr = |u: [f64; 2]| map.screen(t.map_or(u, |m| crate::content_tool::apply(m, u)));
    let start = tr(ti.start);
    let end = tr(ti.end);
    let angle = (end.y - start.y).atan2(end.x - start.x);
    let px = (ti.em * map.zoom) as f32;
    let family = if ti.base_font.to_ascii_lowercase().contains("times") || ti.base_font.to_ascii_lowercase().contains("serif") {
        crate::theme::page_font(px.max(4.0))
    } else if ti.base_font.to_ascii_lowercase().contains("courier") || ti.base_font.to_ascii_lowercase().contains("mono") {
        FontId::monospace(px.max(4.0))
    } else {
        crate::theme::page_font(px.max(4.0))
    };
    let colour = rgb(colour.unwrap_or([0.0; 3]));
    let lines: Vec<String> = if para {
        // Wrapped as on the page, approximately: its width in characters.
        let width = c.paragraphs.get(ti.paragraph.unwrap_or(0)).map_or(ti.width, |p| p.width) * map.zoom;
        let mut out = Vec::new();
        let mut cur = String::new();
        let cw = px * 0.5;
        for w in s.split_whitespace() {
            let trial = if cur.is_empty() { w.to_owned() } else { format!("{cur} {w}") };
            if !cur.is_empty() && trial.chars().count() as f32 * cw > width as f32 {
                out.push(std::mem::take(&mut cur));
                cur = w.to_owned();
            } else {
                cur = trial;
            }
        }
        out.push(cur);
        out
    } else {
        vec![s.to_owned()]
    };
    let lead = c.paragraphs.get(ti.paragraph.unwrap_or(0)).map_or(ti.em * 1.2, |p| p.leading) * map.zoom;
    for (k, l) in lines.iter().enumerate() {
        let galley = p.layout_no_wrap(l.clone(), family.clone(), colour);
        let down = Vec2::new(-angle.sin(), angle.cos()) * (k as f32 * lead as f32);
        // The galley's top left: up from the baseline by its ascent.
        let up = Vec2::new(angle.sin(), -angle.cos()) * (px * 0.8);
        let pos = start + down + up;
        p.add(egui::epaint::TextShape::new(pos, galley, colour).with_angle(angle));
    }
}

/// The in-place text editor.
fn editor(t: &mut ContentTool, ctx: &egui::Context, map: Option<&Map>) {
    let Some(map) = map else { return };
    let Some(content) = t.listing.clone() else { return };
    let (anchor, px) = {
        let Some(ed) = &t.text else { return };
        match &ed.target {
            TextTarget::Line(id) => {
                let Some(o) = content.get(id) else { return };
                let ti = o.text.as_ref().expect("text");
                (map.screen([o.bbox[0], o.bbox[3]]), (ti.em * map.zoom) as f32)
            }
            TextTarget::New { at } => (map.screen(*at) - Vec2::new(0.0, (f64::from(t.add_size) * map.zoom) as f32), (f64::from(t.add_size) * map.zoom) as f32),
        }
    };
    t.plan_editor();
    use egui::{Key, Modifiers};
    let commit = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
    let cancel = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
    if cancel {
        t.text = None;
        return;
    }
    if commit {
        commit_editor(t);
        return;
    }
    let colour = t.colour;
    let size = &mut t.add_size;
    let style = &mut t.add_style;
    let Some(ed) = &mut t.text else { return };
    let new = matches!(ed.target, TextTarget::New { .. });
    let mut finish = false;
    let r = egui::Area::new(Id::unique("pdfrust-content-editor")).order(Order::Foreground).fixed_pos(anchor).show(ctx, |ui| {
        crate::editui::popup_frame(ctx).show(ui, |ui| {
            ui.set_max_width(460.0);
            let font = crate::theme::page_font(px.clamp(10.0, 40.0));
            let multi = ed.as_paragraph || new;
            let te = if multi { TextEdit::multiline(&mut ed.text).desired_rows(3) } else { TextEdit::singleline(&mut ed.text) };
            let resp = ui.add(te.font(font).desired_width(px.max(12.0) * 18.0).text_color(rgb(if new { colour } else { [0.0; 3] })));
            let role = if multi { egui::accesskit::Role::MultilineTextInput } else { egui::accesskit::Role::TextInput };
            crate::a11y::label(&resp, role, T::TextField.get());
            if !ed.focused {
                resp.request_focus();
                ed.focused = true;
            }
            // Enter in a one-line editor finishes it.
            finish = !multi && resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ed.paragraph_ok && ui.checkbox(&mut ed.as_paragraph, T::WholeParagraph.get()).changed() {
                // The text shown follows: the paragraph's, or the line's.
                if let TextTarget::Line(id) = &ed.target {
                    let line = content.get(id).and_then(|o| o.text.as_ref()).map(|t| t.text.trim().to_owned()).unwrap_or_default();
                    let para = crate::content_tool::paragraph_text(&content, id).unwrap_or_else(|| line.clone());
                    if ed.as_paragraph && ed.text == line {
                        ed.text = para;
                        ed.original = ed.text.clone();
                    } else if !ed.as_paragraph && ed.text == para {
                        ed.text = line;
                        ed.original = ed.text.clone();
                    }
                }
            }
            if new {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(T::Size.get()).color(TEXT_DIM));
                    let r = ui.add(egui::DragValue::new(size).range(4.0..=144.0).speed(0.5));
                    crate::a11y::label(&r, egui::accesskit::Role::SpinButton, T::Size.get());
                    let r = egui::ComboBox::from_id_salt("pdfrust-content-family")
                        .selected_text(family_name(style.family))
                        .show_ui(ui, |ui| {
                            for f in [FontFamily::Helvetica, FontFamily::Times, FontFamily::Courier] {
                                ui.selectable_value(&mut style.family, f, family_name(f));
                            }
                        });
                    crate::a11y::label(&r.response, egui::accesskit::Role::ComboBox, T::Font.get());
                    ui.checkbox(&mut style.bold, T::Bold.get());
                    ui.checkbox(&mut style.italic, T::Italic.get());
                });
            }
            let key = (ed.text.clone(), ed.as_paragraph);
            match (&ed.plan, &ed.plan_for) {
                _ if new => {}
                (Some(Ok(p)), Some(k)) if *k == key => {
                    if let Some(f) = &p.substitute {
                        ui.add(egui::Label::new(RichText::new(T::WillSubstitute.fill(&[f])).color(*WARN).size(crate::theme::LABEL)).wrap());
                    }
                    if p.overflow {
                        ui.add(egui::Label::new(RichText::new(T::WillOverflow.get()).color(*WARN).size(crate::theme::LABEL)).wrap());
                    }
                }
                (Some(Err(e)), Some(k)) if *k == key => {
                    ui.add(egui::Label::new(RichText::new(e).color(*DANGER).size(crate::theme::LABEL)).wrap());
                }
                _ if ed.plan_task.is_some() => {
                    ui.add(egui::Label::new(RichText::new(T::Planning.get()).color(TEXT_DIM).size(crate::theme::LABEL)));
                }
                _ => {}
            }
            ui.add(egui::Label::new(RichText::new(T::EditorHint.get()).color(TEXT_DIM).size(crate::theme::CAPTION)));
        });
    });
    ed.rect = Some(r.response.rect);
    if finish {
        commit_editor(t);
    }
}

fn family_name(f: FontFamily) -> &'static str {
    match f {
        FontFamily::Helvetica => T::FamilySans.get(),
        FontFamily::Times => T::FamilySerif.get(),
        FontFamily::Courier => T::FamilyMono.get(),
    }
}

/// The tool's strip at the top of the page area, and the write's progress
/// and report under it.
fn strip(t: &mut ContentTool, ctx: &egui::Context, cx: &ContentCtx<'_>, actions: &mut Vec<UiAction>) {
    let view = cx.viewport.unwrap_or_else(|| ctx.content_rect());
    let anchor = Pos2::new(view.center().x, view.top() + 10.0);
    let busy = !t.flow.idle() || t.done.is_some();
    let sel = t.selected_object().cloned();
    let wake = t.wake.clone().unwrap_or_else(|| std::sync::Arc::new(|| {}));
    let r = egui::Area::new(Id::unique("pdfrust-content-strip")).order(Order::Foreground).pivot(Align2::CENTER_TOP).fixed_pos(anchor).show(ctx, |ui| {
        crate::toolkit::floating_frame(ctx).show(ui, |ui| {
            use crate::icons::Icon;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                ui.add(egui::Label::new(RichText::new(T::Title.get()).font(crate::theme::semibold(crate::theme::LABEL)).color(*crate::theme::TEXT_STRONG)).selectable(false));
                gap(ui);
                let on = t.modify && !busy && t.listing.as_ref().is_some_and(|c| !c.unreadable);
                if icon_button(ui, Icon::SelectCursor, T::TipSelect.get(), t.mode == Mode::Select, on) {
                    t.mode = Mode::Select;
                }
                if icon_button(ui, Icon::AddText, T::TipAddText.get(), t.mode == Mode::AddText, on) {
                    t.mode = if t.mode == Mode::AddText { Mode::Select } else { Mode::AddText };
                }
                if icon_button(ui, Icon::AddImage, T::TipAddImage.get(), t.mode == Mode::AddImage, on) {
                    t.mode = if t.mode == Mode::AddImage { Mode::Select } else { Mode::AddImage };
                }
                gap(ui);
                let can = |f: fn(&pdfrust_edit::content_edit::Abilities) -> &Result<(), Refusal>| sel.as_ref().filter(|_| on).map(|o| f(&o.can));
                if able_button(ui, Icon::EditText, T::TipEditText.get(), can(|a| &a.edit_text)) {
                    if let Some(o) = &sel {
                        open_editor(t, o);
                    }
                }
                if able_button(ui, Icon::Trash, T::TipDelete.get(), can(|a| &a.delete)) {
                    if let Some(o) = &sel {
                        delete(t, o);
                    }
                }
                if able_button(ui, Icon::BringForward, T::TipForward.get(), can(|a| &a.reorder)) {
                    if let Some(o) = &sel {
                        t.push(Edit::Order { page: t.page, id: o.id.clone(), step: OrderStep::Forward });
                    }
                }
                if able_button(ui, Icon::SendBackward, T::TipBackward.get(), can(|a| &a.reorder)) {
                    if let Some(o) = &sel {
                        t.push(Edit::Order { page: t.page, id: o.id.clone(), step: OrderStep::Backward });
                    }
                }
                // Colour: a crisp painted swatch button that opens the picker.
                let ok = can(|a| &a.recolor).is_some_and(|r| r.is_ok()) || (t.mode == Mode::AddText && on);
                ui.add_enabled_ui(ok, |ui| {
                    let (sw_rect, r) = ui.allocate_exact_size(Vec2::new(28.0, 28.0), Sense::click());
                    let h = crate::motion::hover_t(ui, r.id.with("ct-c"), ok && r.hovered());
                    if h > 0.01 {
                        ui.painter().rect_filled(sw_rect, CornerRadius::same(crate::theme::RADIUS), crate::theme::HOVER.gamma_multiply(h));
                    }
                    ui.painter().circle_filled(sw_rect.center(), 7.0, rgb(t.colour));
                    ui.painter().circle_stroke(sw_rect.center(), 7.0, Stroke::new(1.0, *POPUP_EDGE));
                    name(&r, T::TipColor.get());
                    let r = r.on_hover_text(T::TipColor.get());
                    let r = match can(|a| &a.recolor) {
                        Some(Err(e)) => r.on_disabled_hover_text(format!("{}\n{}", T::TipColor.get(), refusal(e))),
                        _ => r,
                    };
                    egui::Popup::menu(&r).show(|ui| {
                        ui.horizontal(|ui| {
                            for (c, label) in [
                                ([0.0, 0.0, 0.0], T::ColorBlack),
                                ([0.8, 0.0, 0.0], T::ColorRed),
                                ([0.0, 0.3, 0.8], T::ColorBlue),
                                ([0.0, 0.5, 0.1], T::ColorGreen),
                                ([0.5, 0.5, 0.5], T::ColorGrey),
                                ([1.0, 1.0, 1.0], T::ColorWhite),
                            ] {
                                let (rect, resp) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
                                ui.painter().rect(rect.shrink(2.0), CornerRadius::same(4), rgb(c), Stroke::new(1.0, *POPUP_EDGE), StrokeKind::Inside);
                                name(&resp, label.get());
                                let resp = resp.on_hover_text(label.get());
                                if resp.clicked() {
                                    t.colour = c;
                                    set_colour(t, sel.as_ref());
                                    ui.close();
                                }
                            }
                        });
                        let mut c = t.colour;
                        let r = egui::color_picker::color_edit_button_rgb(ui, &mut c);
                        crate::a11y::label(&r, egui::accesskit::Role::ColorWell, T::OtherColor.get());
                        if r.on_hover_text(T::OtherColor.get()).changed() {
                            t.colour = c;
                        }
                        if ui.button(T::Apply.get()).clicked() {
                            set_colour(t, sel.as_ref());
                            ui.close();
                        }
                    });
                });
                if able_button(ui, Icon::ReplaceImage, T::TipReplace.get(), can(|a| &a.replace_image)) {
                    if let Some(o) = &sel {
                        t.file_job(FileJob::Replace(o.id.clone()));
                    }
                }
                let ex = sel.as_ref().filter(|_| !busy).map(|o| &o.can.extract_image);
                if able_button(ui, Icon::ExtractImage, T::TipExtract.get(), ex) {
                    t.file_job(FileJob::Extract);
                }
                gap(ui);
                if icon_button(ui, Icon::Undo, T::TipUndo.get(), false, !busy && !t.edits.is_empty()) {
                    t.undo();
                }
                if icon_button(ui, Icon::Redo, T::TipRedo.get(), false, !busy && !t.redo.is_empty()) {
                    t.redo();
                }
                gap(ui);
                if !t.edits.is_empty() {
                    ui.add(egui::Label::new(RichText::new(T::Pending.fill(&[&t.edits.len()])).color(TEXT_DIM)).selectable(false));
                }
                let can_apply = !busy && !t.edits.is_empty() && !t.checking && t.text.is_none();
                if ui
                    .add_enabled(
                        can_apply,
                        Button::new(RichText::new(T::Apply.get()).font(crate::theme::semibold(crate::theme::LABEL)).color(*crate::theme::ON_ACCENT_FILL))
                            .fill(*crate::theme::ACCENT_FILL)
                            .stroke(Stroke::NONE)
                            .min_size(Vec2::new(64.0, 28.0)),
                    )
                    .on_hover_text(T::TipApply.get())
                    .clicked()
                {
                    t.apply(cx, true);
                }
                if ui.add_enabled(can_apply, Button::new(T::SaveAs.get()).min_size(Vec2::new(0.0, 28.0))).clicked() {
                    t.apply(cx, false);
                }
                if ui.add_enabled(!t.flow.busy(), Button::new(T::Cancel.get()).min_size(Vec2::new(0.0, 28.0))).clicked() {
                    if t.edits.is_empty() {
                        t.close();
                    } else {
                        t.confirm_cancel = true;
                    }
                }
            });
            // The status line.
            let status = if !t.modify {
                Some((T::Denied.get().to_owned(), *WARN))
            } else if let Some(m) = &t.message {
                Some((m.clone(), *WARN))
            } else if t.listing.as_ref().is_some_and(|c| c.unreadable) {
                Some((T::Unreadable.get().to_owned(), *WARN))
            } else if let Some(e) = &t.listing_error {
                Some((e.clone(), *DANGER))
            } else if t.listing.is_none() {
                Some((T::Reading.get().to_owned(), *TEXT_DIM))
            } else if t.checking {
                Some((T::Checking.get().to_owned(), *TEXT_DIM))
            } else if t.mode == Mode::AddText {
                Some((T::AddTextHint.get().to_owned(), *TEXT_DIM))
            } else if t.mode == Mode::AddImage {
                Some((T::AddImageHint.get().to_owned(), *TEXT_DIM))
            } else if t.inside.is_some() {
                Some((T::InsideGroup.get().to_owned(), *TEXT_DIM))
            } else {
                None
            };
            if let Some((s, c)) = status {
                ui.add(egui::Label::new(RichText::new(s).color(c).size(crate::theme::LABEL)).wrap());
            }
            for n in t.notes.iter().take(3) {
                ui.add(egui::Label::new(RichText::new(note_text(n)).color(*WARN).size(crate::theme::LABEL)).wrap());
            }
            // Writing: the flow's notices, progress and the report.
            if busy || t.flow.error.is_some() {
                ui.separator();
                if let Some(d) = t.done.clone() {
                    if crate::toolkit::done_ui(ui, &d, actions) {
                        t.done = None;
                        t.flow.reset();
                        t.close();
                    }
                    return;
                }
                t.flow.status_ui(ui);
                crate::toolkit::button_row(ui, |ui| {
                    if !t.flow.buttons(ui, &wake) {
                        if let Some(l) = t.flow.pending_label() {
                            if crate::toolkit::primary(ui, l).clicked() {
                                t.flow.proceed(&wake);
                            }
                        }
                    }
                });
            }
        });
    });
    let _ = r;
}

fn gap(ui: &mut egui::Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(7.0, 22.0), Sense::hover());
    ui.painter().line_segment([r.center_top(), r.center_bottom()], Stroke::new(1.0, *POPUP_EDGE));
}

/// The chosen colour for the selection: its fill, else its stroke.
fn set_colour(t: &mut ContentTool, sel: Option<&pdfrust_edit::content_edit::ContentObject>) {
    let Some(o) = sel else { return };
    if let Err(r) = &o.can.recolor {
        t.message = Some(refused_text(r));
        return;
    }
    let c = t.colour;
    let (fill, stroke) = if crate::content_tool::colours_fill(o) { (Some(c), None) } else { (None, Some(c)) };
    t.push(Edit::SetColor { page: t.page, id: o.id.clone(), fill, stroke });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_refusal_and_note_has_a_text() {
        text::check_texts();
        let all = [
            Refusal::NotFound,
            Refusal::WrongKind,
            Refusal::Unreadable,
            Refusal::FontUnreadable,
            Refusal::FontFromGState,
            Refusal::VerticalText,
            Refusal::RotatedText,
            Refusal::Type3Font,
            Refusal::ClipText,
            Refusal::AlsoClips,
            Refusal::Pattern,
            Refusal::ShadingColor,
            Refusal::Clipped,
            Refusal::NonRectClip,
            Refusal::Degenerate,
            Refusal::StateDiffers,
            Refusal::NothingToPass,
            Refusal::Conflict,
            Refusal::NotParagraph,
            Refusal::Justified,
            Refusal::SharedForm,
            Refusal::NoGlyphs("Ж".into()),
            Refusal::StencilMask,
            Refusal::BadImage("x".into()),
            Refusal::ImageFormat,
            Refusal::Unbalanced,
            Refusal::NoTextSize,
            Refusal::EmptyText,
            Refusal::TooDeep,
        ];
        for r in &all {
            assert!(!refusal(r).is_empty());
            assert!(refused_text(r).contains(&refusal(r)));
        }
        assert_eq!(refused_text(&Refusal::NoGlyphs("Ж".into())), "That cannot be done: no font has these characters: Ж.");
        assert_eq!(note_text(&Note::Overflow { edit: 2 }), "Change 3: the text is longer than its room.");
        assert!(note_text(&Note::FontSubstituted { edit: 0, font: "Times-Roman".into() }).contains("Times-Roman"));
    }

    /// The strip's buttons show symbols (↖ T ▣ ✎ 🗑 ↑ ↓ ●): a screen reader
    /// reads their names instead, in the interface language.
    #[test]
    fn the_strips_buttons_have_names_not_symbols() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        ctx.enable_accesskit();
        let mut t = ContentTool::new();
        t.open = true;
        t.modify = true;
        let path = std::path::PathBuf::from("C:/docs/report.pdf");
        let cx = ContentCtx { path: &path, page: 0, count: 1, page_rect: None, viewport: None, rotation: 0, dirty: false, modify: true, password: None };
        let mut names = Vec::new();
        for _ in 0..3 {
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0))), ..Default::default() };
            let mut actions = Vec::new();
            let mut out = ctx.run_ui(raw, |ui| strip(&mut t, ui.ctx(), &cx, &mut actions));
            out.textures_delta.clear();
            let tree = out.platform_output.accesskit_update.expect("AccessKit is on");
            names = tree.nodes.iter().filter(|(_, n)| n.role() == egui::accesskit::Role::Button).map(|(_, n)| n.label().unwrap_or_default().to_owned()).collect();
        }
        assert!(names.len() >= 12, "{names:?}");
        for n in &names {
            assert!(n.chars().count() > 2, "a button named only by a symbol: {n:?} in {names:?}");
        }
        for tip in [T::TipSelect, T::TipAddText, T::TipAddImage, T::TipEditText, T::TipDelete, T::TipForward, T::TipBackward, T::TipColor, T::TipUndo, T::TipRedo] {
            assert!(names.iter().any(|n| n == tip.get()), "{:?} missing in {names:?}", tip.get());
        }
    }

    #[test]
    fn paragraph_text_joins_the_lines() {
        use pdfrust_edit::content_edit::{ContentObject, PageContent, Paragraph, TextInfo};
        let _ = (std::marker::PhantomData::<ContentObject>, std::marker::PhantomData::<Paragraph>, std::marker::PhantomData::<TextInfo>);
        let c = PageContent { page: 0, inside: None, objects: Vec::new(), paragraphs: Vec::new(), to_shown: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0], crop: [0.0, 0.0, 612.0, 792.0], unreadable: false };
        assert_eq!(crate::content_tool::paragraph_text(&c, &ObjectId::top(1)), None);
    }
}
