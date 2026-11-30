//! Every text the installer, the "default app" help and the About dialog
//! show, in one place, in English and Croatian (see `l10n`). `{0}`, `{1}`
//! mark values filled in by [`fill`]. Each text is a key of table `T`
//! (`text::INSTALL_TITLE.get()`); the command-line help stays English.

#[allow(unused_imports)]
pub use keys::T::{self, *};

/// Replaces `{0}`, `{1}`, ... in `template` with `values`.
pub fn fill(template: &str, values: &[&str]) -> String {
    let mut out = template.to_owned();
    for (i, v) in values.iter().enumerate() {
        out = out.replace(&format!("{{{i}}}"), v);
    }
    out
}

#[allow(non_camel_case_types)]
mod keys {
    crate::l10n::texts! { pub enum T {
        // Main menu.
        MENU_INSTALL = "Install Velor…", "Instaliraj Velor…";
        MENU_DEFAULT_APP = "Make default PDF app…", "Postavi kao zadanu aplikaciju za PDF…";
        MENU_ABOUT = "About Velor", "O Veloru";

        // Buttons.
        CLOSE = "Close", "Zatvori";
        CANCEL = "Cancel", "Odustani";
        OPEN_SETTINGS = "Open Settings", "Otvori Postavke";
        OPEN_LOG_FOLDER = "Open log folder", "Otvori mapu zapisnika";

        // Install dialog.
        INSTALL_TITLE = "Install Velor", "Instalacija Velora";
        INSTALL_INTRO = "Velor is installed for your user account only; no administrator rights are needed.",
            "Velor se instalira samo za vaš korisnički račun; administratorska prava nisu potrebna.";
        INSTALL_CLOSES = "The installed Velor is open; it is closed first.", "Instalirani Velor je otvoren; najprije će se zatvoriti.";
        INSTALL_SHELL_EXT_NOTE = "Off unless you choose it: for your account Velor then takes over the thumbnails and the preview pane of .pdf files from the app that has them now (for example Microsoft Edge). Uninstalling Velor gives them back to that app, unless another app has taken them over since.",
            "Isključeno ako to ne odaberete: Velor tada za vaš račun preuzima minijature i okno pretpregleda datoteka .pdf od aplikacije koja ih sada ima (primjerice Microsoft Edge). Deinstalacija Velora vraća ih toj aplikaciji, osim ako ih je u međuvremenu preuzela neka druga aplikacija.";
        INSTALL_WORKING = "Installing…", "Instaliranje…";
        INSTALL_FAILED_TITLE = "Velor could not be installed", "Velor nije moguće instalirati";
        INSTALLER_STOPPED = "the installer stopped", "instalacijski program se zaustavio";
        INSTALLED_NO_DLL = "The thumbnails and previews in File Explorer were not set up: {0} is not next to the program that was installed.",
            "Minijature i pretpregled u Eksploreru za datoteke nisu postavljeni: datoteka {0} ne nalazi se uz program koji je instaliran.";

        // The first-run Setup wizard (a copy that is not installed, started
        // without a document) and what it shares with the Install dialog.
        LANGUAGE = "Language", "Jezik";
        SETUP_TITLE = "Welcome to Velor", "Dobrodošli u Velor";
        SETUP_INTRO = "A fast PDF reader. Install it to open PDF files straight from File Explorer, or start reading right away.",
            "Brzi čitač PDF-a. Instalirajte ga da biste PDF datoteke otvarali izravno iz Eksplorera za datoteke ili odmah počnite čitati.";
        SETUP_GETS = "Installing adds", "Instalacija dodaje";
        SETUP_OPEN_WITH = "Velor under Open with… for PDF files, and in Settings > Default apps",
            "Velor pod „Otvori pomoću…“ za PDF datoteke i u Postavke > Zadane aplikacije";
        SETUP_START_MENU = "A Start menu entry, and one in Settings > Apps to remove it again",
            "Stavku u izborniku Start i u Postavke > Aplikacije, odakle ga možete ukloniti";
        SETUP_NO_ADMIN = "For your account only: no administrator rights needed",
            "Samo za vaš korisnički račun: administratorska prava nisu potrebna";
        SETUP_FOLDER = "Installs to", "Instalira se u";
        SETUP_REPLACES = "Replaces installed version {0}", "Zamjenjuje instaliranu inačicu {0}";
        SETUP_INSTALL = "Install Velor", "Instaliraj Velor";
        SETUP_UPDATE = "Update installation", "Ažuriraj instalaciju";
        SETUP_PORTABLE = "Run without installing", "Pokreni bez instalacije";
        SETUP_LATER = "Not now? Install Velor… stays in the main menu.", "Ne sada? „Instaliraj Velor…“ ostaje u glavnom izborniku.";
        SETUP_DESKTOP = "Desktop shortcut", "Prečac na radnoj površini";
        SETUP_SHELL_EXT = "PDF thumbnails and preview pane in File Explorer", "Minijature i okno pretpregleda PDF-ova u Eksploreru za datoteke";
        SETUP_SHELL_EXT_HINT = "Takes them over from the app that has them now (for example Microsoft Edge); uninstalling gives them back.",
            "Preuzima ih od aplikacije koja ih sada ima (primjerice Microsoft Edge); deinstalacija ih vraća.";
        SETUP_UPDATES = "Check for updates automatically", "Automatski provjeravaj ažuriranja";
        SETUP_UPDATES_HINT = "Only {0} is contacted on startup and every few minutes; nothing about you or your documents is sent.",
            "Spaja se samo na {0} pri pokretanju i svakih nekoliko minuta; ništa o vama ni o vašim dokumentima ne šalje se.";
        SETUP_DONE_TITLE = "Velor {0} is installed", "Velor {0} je instaliran";
        SETUP_DONE_UPDATED = "Velor is updated to {0}", "Velor je ažuriran na inačicu {0}";
        SETUP_DONE_BODY = "PDF files now offer Velor under Open with…, and it is in the Start menu. To open PDF files with a double-click, make it your default PDF app.",
            "PDF datoteke sada nude Velor pod „Otvori pomoću…“, a nalazi se i u izborniku Start. Da bi se PDF datoteke otvarale dvoklikom, postavite ga kao zadani PDF čitač.";
        SETUP_MAKE_DEFAULT = "Make default PDF app…", "Postavi kao zadani PDF čitač…";
        SETUP_LAUNCH = "Launch installed Velor", "Pokreni instalirani Velor";
        SETUP_LAUNCH_HINT = "Starts the installed copy and closes this one.", "Pokreće instaliranu kopiju i zatvara ovu.";
        SETUP_CONTINUE = "Continue here", "Nastavi ovdje";
        SETUP_TRY_AGAIN = "Try again", "Pokušaj ponovno";
        LAUNCH_FAILED = "The installed Velor could not be started: {0}", "Instalirani Velor nije moguće pokrenuti: {0}";

        // Default app.
        DEFAULT_TITLE = "Make Velor your default PDF app", "Postavite Velor kao zadanu aplikaciju za PDF";
        DEFAULT_WHY = "Windows lets only you choose default apps, so Velor opens the Settings page for it.",
            "Zadane aplikacije u sustavu Windows možete odabrati samo vi, pa Velor otvara odgovarajuću stranicu u Postavkama.";
        DEFAULT_HOW = "There, click the box under .pdf, choose Velor and click Set default.",
            "Ondje kliknite okvir ispod .pdf, odaberite Velor i kliknite Postavi zadano.";
        DEFAULT_NOT_INSTALLED = "Install Velor first: Windows offers only installed apps as defaults.",
            "Najprije instalirajte Velor: Windows kao zadane nudi samo instalirane aplikacije.";
        DEFAULT_FAILED = "Settings could not be opened: {0}", "Postavke nije moguće otvoriti: {0}";

        // About.
        ABOUT_TITLE = "About Velor", "O Veloru";
        ABOUT_VERSION = "Version", "Verzija";
        ABOUT_BUILD = "Build", "Izgradnja";
        ABOUT_GPU = "Graphics card", "Grafička kartica";
        ABOUT_API = "Graphics API", "Grafičko sučelje";
        ABOUT_DRIVER = "Driver", "Upravljački program";
        ABOUT_PROGRAM = "Program", "Program";
        ABOUT_LOG = "Log file", "Datoteka zapisnika";
        ABOUT_NO_LOG = "None in this run", "Nema je u ovom pokretanju";
        ABOUT_NO_GPU = "Not set up yet", "Još nije postavljena";
        ABOUT_NOTICES = "Open-source licenses", "Licence otvorenog koda";
        ABOUT_EULA = "License (GNU AGPL 3.0)", "Licenca (GNU AGPL 3.0)";

        // The texts About shows in full (`legal.rs`).
        NOTICES_TITLE = "Open-source licenses", "Licence otvorenog koda";
        NOTICES_INTRO = "Velor includes open-source software. Each component is used under its own license, given here in full.",
            "Velor sadrži softver otvorenog koda. Svaka se komponenta koristi pod vlastitom licencom, čiji je puni tekst naveden ovdje.";
        EULA_TITLE = "Velor license", "Licenca za Velor";
        EULA_INTRO = "Velor is free software under the GNU Affero General Public License 3.0.", "Velor je slobodni softver pod licencom GNU Affero General Public License 3.0.";
        BACK = "Back", "Natrag";
        OPEN_AS_TEXT = "Open as text file", "Otvori kao tekstnu datoteku";
        OPEN_TEXT_FAILED = "The text could not be opened: {0}", "Tekst nije moguće otvoriti: {0}";

        // What Windows shows: the file type, the app's description in
        // Settings > Default apps, the Start menu shortcut's tooltip.
        TYPE_NAME = "PDF Document", "PDF dokument";
        DESCRIPTION = "A fast PDF reader that draws pages on the graphics card.", "Brzi čitač PDF-a koji stranice iscrtava na grafičkoj kartici.";
        SHORTCUT_DESCRIPTION = "Read PDF documents", "Čitanje PDF dokumenata";

        // Message boxes of `--install` / `--uninstall`.
        MB_CLOSE_TO_UPDATE = "Velor is open. To replace the installed copy it has to be closed.\n\nClose Velor now and continue?",
            "Velor je otvoren. Da bi se instalirana kopija mogla zamijeniti, program se mora zatvoriti.\n\nZatvoriti Velor sada i nastaviti?";
        MB_CLOSE_TO_UNINSTALL = "Velor is open. Close it now and remove Velor?", "Velor je otvoren. Zatvoriti ga sada i ukloniti Velor?";
        MB_INSTALLED = "Velor {0} is installed. You find it in the Start menu, and PDF files offer it under Open with.\n\n\
             Windows lets only you choose the default PDF app: in the Settings page that opens, click the box under .pdf, \
             choose Velor and click Set default.\n\nOpen that Settings page now?",
            "Velor {0} je instaliran. Pronaći ćete ga u izborniku Start, a PDF datoteke nude ga pod Otvori pomoću.\n\n\
             Zadanu aplikaciju za PDF u sustavu Windows možete odabrati samo vi: na stranici Postavki koja će se otvoriti kliknite okvir ispod .pdf, \
             odaberite Velor i kliknite Postavi zadano.\n\nOtvoriti tu stranicu Postavki sada?";
        MB_INSTALL_FAILED = "Velor could not be installed.\n\n{0}", "Velor nije moguće instalirati.\n\n{0}";
        MB_NOT_INSTALLED = "Velor is not installed for this user.", "Velor nije instaliran za ovog korisnika.";
        MB_UNINSTALL_ASK = "Velor will be removed from this computer.\n\n\
             Also delete its data (page previews, the list of recent documents and the log) in\n{0}?\n\n\
             Yes: remove Velor and its data.\nNo: remove Velor, keep the data.\nCancel: change nothing.",
            "Velor će biti uklonjen s ovog računala.\n\n\
             Izbrisati i njegove podatke (preglede stranica, popis nedavnih dokumenata i zapisnik) u mapi\n{0}?\n\n\
             Da: ukloni Velor i njegove podatke.\nNe: ukloni Velor, a podatke zadrži.\nOdustani: ne mijenjaj ništa.";
        MB_UNINSTALL_CONFIRM = "Remove Velor from this computer?", "Ukloniti Velor s ovog računala?";
        MB_UNINSTALLED = "Velor has been removed.", "Velor je uklonjen.";
        MB_UNINSTALLED_LEFT = "Velor has been removed, except for these files, which are in use:\n\n{0}",
            "Velor je uklonjen, osim ovih datoteka koje su u upotrebi:\n\n{0}";
        MB_UNINSTALL_FAILED = "Velor could not be removed completely.\n\n{0}", "Velor nije moguće potpuno ukloniti.\n\n{0}";

        // Errors (shown inside the messages above).
        ERR_NO_FOLDERS = "Windows did not report the user's program and Start menu folders.",
            "Windows nije javio korisnikove mape za programe i izbornik Start.";
        ERR_COPY = "The program could not be copied to {0}: {1}", "Program nije moguće kopirati u {0}: {1}";
        ERR_SHORTCUT = "The shortcut {0} could not be created: {1}", "Prečac {0} nije moguće stvoriti: {1}";
        ERR_REGISTRY = "The registry entry {0} could not be written: {1}", "Unos registra {0} nije moguće zapisati: {1}";
        ERR_REGISTRY_REMOVE = "The registry entry {0} could not be removed: {1}", "Unos registra {0} nije moguće ukloniti: {1}";
        ERR_ONLY_WINDOWS = "Installing is only available on Windows.", "Instalacija je dostupna samo u sustavu Windows.";
    } }
}

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

// Command line (developer-facing, English only).
pub const USAGE: &str = "\
usage: Velor --install [--desktop-shortcut] [--shell-extension | --no-shell-extension] [--quiet]
       Velor --uninstall [--remove-data | --keep-data] [--quiet]

  --install            install for this user into %LOCALAPPDATA%\\Programs\\Velor:
                       Start menu shortcut, \"Open with\" for .pdf, an entry in
                       Settings > Apps (no administrator rights needed)
  --desktop-shortcut   also put a shortcut on the desktop
  --shell-extension    also show PDF thumbnails and previews in File Explorer
                       (pdfrust_shell.dll next to the program; takes the .pdf
                       thumbnail and preview slots over from the app that has
                       them, which gets them back on uninstall)
  --no-shell-extension remove it again (an update keeps the earlier choice)
  --uninstall          remove everything --install created
  --remove-data        with --uninstall: also delete previews, recent list, log
  --keep-data          with --uninstall: keep them (the default with --quiet)
  --quiet              no dialogs; the result is the exit code
";

#[cfg(test)]
mod tests {
    use crate::l10n::Text;

    #[test]
    fn fill_replaces_numbered_marks() {
        assert_eq!(super::fill("a {0} b {1} {0}", &["x", "y"]), "a x b y x");
        assert_eq!(super::fill(super::SETUP_REPLACES.get(), &["0.1.0"]), "Replaces installed version 0.1.0");
        crate::l10n::set_lang(crate::l10n::Lang::Hr);
        assert_eq!(super::fill(super::SETUP_REPLACES.get(), &["0.1.0"]), "Zamjenjuje instaliranu inačicu 0.1.0");
        crate::l10n::set_lang(crate::l10n::Lang::En);
    }

    /// The Setup wizard's texts in both languages, as the user switches
    /// between them in the wizard itself.
    #[test]
    fn setup_texts_follow_the_language() {
        use crate::l10n::Lang;
        super::check_texts();
        crate::l10n::set_lang(Lang::Hr);
        assert_eq!(super::SETUP_TITLE.get(), "Dobrodošli u Velor");
        assert_eq!(super::fill(super::SETUP_REPLACES.get(), &["0.2.0"]), "Zamjenjuje instaliranu inačicu 0.2.0");
        assert!(super::SETUP_OPEN_WITH.get().contains("„Otvori pomoću…“"));
        assert_eq!(super::SETUP_PORTABLE.get(), "Pokreni bez instalacije");
        crate::l10n::set_lang(Lang::En);
        assert_eq!(super::SETUP_TITLE.get(), "Welcome to Velor");
        assert_eq!(super::SETUP_UPDATE.get(), "Update installation");
        assert!(super::SETUP_DONE_BODY.get().contains("Open with…"));
    }
}
