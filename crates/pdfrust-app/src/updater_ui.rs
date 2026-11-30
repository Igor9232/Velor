//! The update check's interface: the main menu entry "Check for updates…"
//! (next to "About Velor"), its dialog, the "Updates" part of the
//! settings dialog, and a small notice when an automatic check found a new
//! version. The checks themselves are `updater.rs`.
//!
//! Nothing here makes a request by itself except the automatic check, and
//! that only when the user chose "Automatically" (a few seconds after the
//! start, then every few minutes: `updater::next_auto_check`; not while
//! history is off unless the user allowed that too). The dialog names the host before the first request; the
//! release notes open in the browser only after the usual link
//! confirmation; an installer is saved to Downloads, verified, and run
//! only when the user clicks "Run installer"; a program update (`exe`) is
//! staged in the updates folder, verified, and put in place only when the
//! user clicks "Update and restart" (this program closes as with its close
//! button, so unsaved changes are asked about first).
//!
//! The check and the download run on threads; each wakes the window when
//! it is done ([`set_wake`]: egui runs again even when nothing is touched),
//! and the schedule asks egui for a run when the next check is due.
//!
//! In a build without an update source and key (the repository's default)
//! everything says "Updates are not configured in this build" and the
//! per-frame cost is one constant check.

use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use egui::{Align, Button, CornerRadius, Frame, Id, Layout, Margin, RichText, Sense, Vec2};

use crate::l10n::{texts, Text};
use crate::theme::{ACCENT, DANGER, HOVER, PRESSED, TEXT, TEXT_DIM, TEXT_STRONG};
use crate::updater::{self, AuthFailure, CheckContext, CheckMode, Checked, Downloaded, Failure, Kind, Offer, Version};

texts! { pub enum T {
    MenuCheck = "Check for updates…", "Provjeri ažuriranja…";
    MenuAvailable = "Update available: {0}…", "Dostupno ažuriranje: {0}…";
    Title = "Updates", "Ažuriranja";
    NotConfigured = "Updates are not configured in this build.", "Ažuriranja nisu podešena u ovoj inačici programa.";
    Disabled = "Update checks are switched off in the settings.", "Provjera ažuriranja isključena je u postavkama.";
    AllowOnRequest = "Allow checks on request", "Dopusti provjeru na zahtjev";
    // {0}: a host name.
    AskHost = "Velor will contact {0} and read the signed update information. Nothing about you or your documents is sent.", "Velor će se spojiti na {0} i pročitati potpisane podatke o ažuriranju. Ništa o vama ni o vašim dokumentima ne šalje se.";
    Installed = "Installed version", "Instalirana inačica";
    NewVersion = "New version", "Nova inačica";
    Size = "Download size", "Veličina preuzimanja";
    From = "Downloaded from", "Preuzima se s";
    CheckNow = "Check now", "Provjeri sada";
    CheckAgain = "Check again", "Provjeri ponovno";
    Checking = "Checking for updates…", "Provjeravam ažuriranja…";
    UpToDate = "Velor is up to date ({0}).", "Velor je ažuran ({0}).";
    Available = "Velor {0} is available.", "Dostupan je Velor {0}.";
    ReleaseNotes = "Release notes", "Bilješke o izdanju";
    // {0}: a version; {1}: a Windows version such as 10.0.19041.
    RequiresOs = "Velor {0} requires Windows {1} or later.", "Velor {0} traži Windows {1} ili noviji.";
    NotesOnly = "This copy was installed with another kind of package than this update; get the new version from the release notes.", "Ova je kopija instalirana drugom vrstom paketa nego što je ovo ažuriranje; novu inačicu preuzmite prema bilješkama o izdanju.";
    Portable = "This is a portable copy: get the new version from the release notes.", "Ovo je prijenosna kopija: novu inačicu preuzmite prema bilješkama o izdanju.";
    DownloadNote = "The installer is saved to your Downloads folder and checked before it is offered. Nothing is installed until you run it.", "Instalacijski program sprema se u mapu Preuzimanja i provjerava prije nego što se ponudi. Ništa se ne instalira dok ga ne pokrenete.";
    Download = "Download", "Preuzmi";
    Downloading = "Downloading and checking the installer…", "Preuzimam i provjeravam instalacijski program…";
    // {0}: a file name.
    Downloaded = "The installer was downloaded and verified: {0}", "Instalacijski program je preuzet i provjeren: {0}";
    SignedBy = "Signed by", "Potpisnik";
    RunNote = "Velor does not replace itself: the installer asks to close it.", "Velor ne zamjenjuje sam sebe: instalacijski program traži da ga zatvorite.";
    OpenFolder = "Open folder", "Otvori mapu";
    RunInstaller = "Run installer", "Pokreni instalaciju";
    Close = "Close", "Zatvori";
    ErrFetch = "The update information could not be downloaded. The log has the details.", "Podaci o ažuriranju nisu se mogli preuzeti. Pojedinosti su u zapisniku.";
    ErrVerify = "The update information could not be verified.", "Podaci o ažuriranju nisu se mogli provjeriti.";
    ErrSchema = "The update information is in a newer format than this version reads.", "Podaci o ažuriranju u novijem su obliku nego što ova inačica čita.";
    ErrInvalid = "The update information is not valid.", "Podaci o ažuriranju nisu ispravni.";
    ErrExpired = "The update information is out of date.", "Podaci o ažuriranju su zastarjeli.";
    ErrReplay = "The update information is older than what this computer has already seen.", "Podaci o ažuriranju stariji su od onih koje je ovo računalo već vidjelo.";
    ErrDownload = "The installer could not be downloaded. The log has the details.", "Instalacijski program nije se mogao preuzeti. Pojedinosti su u zapisniku.";
    ErrSize = "The download did not have the announced size; it was discarded.", "Preuzeta datoteka nema najavljenu veličinu; odbačena je.";
    ErrHash = "The download does not match the signed update information; it was discarded.", "Preuzeta datoteka ne odgovara potpisanim podacima o ažuriranju; odbačena je.";
    ErrSave = "The installer could not be saved to the Downloads folder.", "Instalacijski program nije se mogao spremiti u mapu Preuzimanja.";
    // {0}: one of the Auth* reasons.
    ErrAuth = "The installer was deleted and is not offered: {0}.", "Instalacijski program je izbrisan i ne nudi se: {0}.";
    AuthNotSigned = "it is not digitally signed", "nije digitalno potpisan";
    AuthBadDigest = "it was changed after it was signed", "promijenjen je nakon potpisivanja";
    AuthRevoked = "its signing certificate was revoked", "certifikat kojim je potpisan je opozvan";
    AuthExpired = "its signing certificate has expired", "certifikat kojim je potpisan je istekao";
    AuthUntrusted = "its signature is not trusted", "njegovom se potpisu ne vjeruje";
    // {0}: the signer's name.
    AuthWrongPublisher = "it was signed by {0}, not by the expected publisher", "potpisao ga je {0}, a ne očekivani izdavač";
    AuthUnavailable = "signatures cannot be checked on this system", "potpisi se na ovom sustavu ne mogu provjeriti";
    ErrRun = "The installer could not be started.", "Instalacijski program nije se mogao pokrenuti.";
    ErrOpenFolder = "The folder could not be opened.", "Mapa se nije mogla otvoriti.";
    // A program update (kind "exe"): replaced in place.
    DownloadNoteExe = "The new version is downloaded and verified first. Nothing changes until you click \"Update and restart\".", "Nova se inačica najprije preuzima i provjerava. Ništa se ne mijenja dok ne kliknete „Ažuriraj i ponovno pokreni“.";
    DownloadingUpdate = "Downloading and verifying the update…", "Preuzimam i provjeravam ažuriranje…";
    // {0}: a version.
    ReadyExe = "Velor {0} was downloaded and verified.", "Velor {0} je preuzet i provjeren.";
    Verification = "Verification", "Provjera";
    VerifiedByKey = "Verified with update key (SHA-256 + ECDSA P-256)", "Provjereno ključem ažuriranja (SHA-256 + ECDSA P-256)";
    SaveFirst = "Save any open edits before restarting. Velor closes, the new version takes its place and starts.", "Spremite otvorene izmjene prije ponovnog pokretanja. Velor se zatvara, nova inačica zauzima njegovo mjesto i pokreće se.";
    UpdateRestart = "Update and restart", "Ažuriraj i ponovno pokreni";
    ErrApply = "The update could not be started. The log has the details.", "Ažuriranje se nije moglo pokrenuti. Pojedinosti su u zapisniku.";
    ErrNotProgram = "The download is not a Windows x64 program; it was discarded.", "Preuzeta datoteka nije program za Windows x64; odbačena je.";
    // The helper that replaces the program file (message boxes).
    ApplyStillOpen = "Velor is still open. Close it (save your edits first), then click Retry to finish the update, or Cancel to keep the installed version.", "Velor je još otvoren. Zatvorite ga (najprije spremite izmjene) pa kliknite Ponovi da biste dovršili ažuriranje ili Odustani da zadržite instaliranu inačicu.";
    // {0}: the reason.
    ApplyFailed = "Velor could not be updated: {0}\n\nThe installed version was kept.", "Velor se nije mogao ažurirati: {0}\n\nInstalirana inačica je zadržana.";
    // {0}: the reason; {1}: the previous program file's new name; {2}: its name.
    ApplyNotRestored = "Velor could not be updated, and the previous program file could not be put back: {0}\n\nRename {1} to {2} to repair the installation.", "Velor se nije mogao ažurirati, a prethodna datoteka programa nije se mogla vratiti: {0}\n\nPreimenujte {1} u {2} da biste popravili instalaciju.";
    // {0}: the downloaded program's version; {1}: the announced one.
    ApplyWrongVersion = "The downloaded program is version {0}, not {1}; nothing was changed.", "Preuzeti program je inačica {0}, a ne {1}; ništa nije promijenjeno.";
    // {0}: a program file; {1}: the reason.
    ApplyNotStarted = "{0} could not be started: {1}", "{0} nije se mogao pokrenuti: {1}";
    // The notice an automatic check leaves. {0}: a version.
    NoticeTitle = "Velor {0} is available", "Dostupan je Velor {0}";
    NoticeBodyExe = "Download and restart to update in one click.", "Preuzmite i ponovno pokrenite za ažuriranje u jednom kliku.";
    NoticeBodyInstaller = "Download the verified installer, then run it to update.", "Preuzmite provjereni instalacijski program pa ga pokrenite za ažuriranje.";
    NoticeUpdateNow = "Update now", "Ažuriraj sada";
    NoticeDetails = "Details", "Pojedinosti";
    NoticeLater = "Later", "Kasnije";
    // The notice's cross button (screen readers, tooltip).
    NoticeClose = "Close the update notice", "Zatvori obavijest o ažuriranju";
    // Settings.
    SectionUpdates = "Updates", "Ažuriranja";
    CheckLabel = "Check for updates", "Provjera ažuriranja";
    ModeNever = "Never", "Nikad";
    ModeOnRequest = "On request only", "Samo na zahtjev";
    ModeAutomatic = "Automatically", "Automatski";
    AutoHistoryOff = "Also when recent documents are not remembered", "I kad se nedavni dokumenti ne pamte";
    // {0}: a host name.
    ModeHint = "Only {0} is contacted. Automatic checks run on startup and every few minutes; nothing about you or your documents is sent.", "Spaja se samo na {0}. Automatska provjera radi se pri pokretanju i svakih nekoliko minuta; ništa o vama ni o vašim dokumentima ne šalje se.";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

type CheckResult = Result<Checked, Failure>;
type DownloadResult = Result<Downloaded, Failure>;

enum Stage {
    Ask,
    Checking(Receiver<CheckResult>),
    Checked(CheckResult),
    Downloading(Receiver<DownloadResult>, Checked),
    Downloaded(Downloaded),
    DownloadFailed(Failure, Checked),
}

struct State {
    open: bool,
    stage: Stage,
    started: Instant,
    /// An automatic check in flight.
    auto: Option<Receiver<CheckResult>>,
    /// A check (automatic or on request) was started in this run: the next
    /// automatic one waits the whole interval (`updater::next_auto_check`).
    checked_this_run: bool,
    /// The window came to the front since the last look at the schedule
    /// (`window_came_to_front`; a check runs then, `updater::focus_check_due`).
    came_back: bool,
    /// What an automatic check found (the notice; the menu names it).
    notice: Option<Checked>,
    notice_dismissed: bool,
    /// A one-sentence problem of the last click (run, open folder).
    problem: Option<&'static str>,
    /// The release notes address waiting for the link confirmation.
    confirm_url: Option<String>,
}

impl State {
    fn new() -> Self {
        State {
            open: false,
            stage: Stage::Ask,
            started: Instant::now(),
            auto: None,
            checked_this_run: false,
            came_back: false,
            notice: None,
            notice_dismissed: false,
            problem: None,
            confirm_url: None,
        }
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

type Wake = Arc<dyn Fn() + Send + Sync>;

static WAKE: OnceLock<Wake> = OnceLock::new();

/// How a finished check or download gets egui to run again (the app's
/// callback, set once). `ctx.request_repaint()` from a thread alone does
/// not: the app runs egui only when something it shows may have changed
/// (`uicache.rs`), and an idle window waits for an event.
pub fn set_wake(wake: Wake) {
    let _ = WAKE.set(wake);
}

/// A thread's result is waiting: run egui (and so [`poll`]) again.
fn wake(ctx: &egui::Context) {
    ctx.request_repaint();
    if let Some(w) = WAKE.get() {
        w();
    }
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::new))
}

/// The one sentence the interface shows for a failure.
pub fn failure_text(f: &Failure) -> String {
    match f {
        Failure::NotConfigured => T::NotConfigured.get().to_owned(),
        Failure::Fetch { step: 1, .. } | Failure::TooLarge(_) => T::ErrFetch.get().to_owned(),
        Failure::SignatureDoc(_) | Failure::NotVerified { .. } => T::ErrVerify.get().to_owned(),
        Failure::Schema(_) => T::ErrSchema.get().to_owned(),
        Failure::Manifest(_) => T::ErrInvalid.get().to_owned(),
        Failure::Expired { .. } => T::ErrExpired.get().to_owned(),
        Failure::Replayed { .. } => T::ErrReplay.get().to_owned(),
        Failure::Fetch { .. } | Failure::NotHttps => T::ErrDownload.get().to_owned(),
        Failure::Size { .. } => T::ErrSize.get().to_owned(),
        Failure::Hash => T::ErrHash.get().to_owned(),
        Failure::NotProgram => T::ErrNotProgram.get().to_owned(),
        Failure::Save(_) => T::ErrSave.get().to_owned(),
        Failure::Authenticode(a) => {
            let why = match a {
                AuthFailure::NotSigned => T::AuthNotSigned.get().to_owned(),
                AuthFailure::BadDigest => T::AuthBadDigest.get().to_owned(),
                AuthFailure::Revoked => T::AuthRevoked.get().to_owned(),
                AuthFailure::Expired => T::AuthExpired.get().to_owned(),
                AuthFailure::Untrusted(_) => T::AuthUntrusted.get().to_owned(),
                AuthFailure::WrongPublisher { found } => T::AuthWrongPublisher.fill(&[found]),
                AuthFailure::Unavailable => T::AuthUnavailable.get().to_owned(),
            };
            T::ErrAuth.fill(&[&why])
        }
    }
}

fn spawn_check(ctx: &egui::Context) -> Receiver<CheckResult> {
    let (tx, rx) = channel();
    let now = updater::now_unix();
    let prefs = crate::settings::get().updates;
    crate::settings::update(|s| s.updates.last_check = now);
    let ctx = ctx.clone();
    let job = std::thread::Builder::new().name("pdfrust-update-check".into()).spawn(move || {
        let kind = updater::install_kind();
        let cx = CheckContext {
            installed: Version::installed(),
            channel: prefs.channel,
            last_sequence: prefs.last_sequence(prefs.channel),
            now,
            os: updater::os_version(),
            kind,
            // Only these copies take a program update in place.
            in_place: matches!(kind, Kind::Exe | Kind::Zip) && updater::exe_replaceable(),
        };
        let r = updater::check(&crate::net::WinHttp, updater::UPDATE_BASE, updater::UPDATE_KEYS, &cx);
        match &r {
            Ok(c) => log::info!(
                "update check: {} {} (sequence {}, key {}) for {} {}: {:?}",
                c.manifest.channel.code(),
                c.manifest.version,
                c.manifest.sequence,
                c.key_id,
                cx.kind.code(),
                cx.installed,
                c.offer
            ),
            Err(f) => log::warn!("{}", f.log()),
        }
        let _ = tx.send(r);
        wake(&ctx);
    });
    if let Err(e) = job {
        log::warn!("update check: no thread: {e}");
    }
    rx
}

fn spawn_download(ctx: &egui::Context, c: &Checked) -> Receiver<DownloadResult> {
    let (tx, rx) = channel();
    let m = c.manifest.clone();
    let ctx = ctx.clone();
    let job = std::thread::Builder::new().name("pdfrust-update-download".into()).spawn(move || {
        // A program update is staged next to the data; an installer is the
        // user's download.
        let (dir, missing) = if m.kind == Kind::Exe { (updater::staging_dir(), "no updates folder") } else { (updater::downloads_dir(), "no Downloads folder") };
        let r = match dir {
            Some(dir) => updater::download(&crate::net::WinHttp, &m, &dir, &updater::verify_trust, updater::UPDATE_PUBLISHER),
            None => Err(Failure::Save(missing.into())),
        };
        match &r {
            Ok(d) => log::info!(
                "update: {} downloaded and verified ({})",
                d.path.display(),
                d.signer.as_ref().map_or_else(|| "unsigned: verified by the update key and SHA-256".to_owned(), |s| format!("signed by {s}"))
            ),
            Err(f) => log::warn!("{}", f.log()),
        }
        let _ = tx.send(r);
        wake(&ctx);
    });
    if let Err(e) = job {
        log::warn!("update download: no thread: {e}");
    }
    rx
}

/// A verified manifest moves the rollback counter (spec step 5: before
/// anything is downloaded).
fn remember_sequence(r: &CheckResult) {
    if let Ok(c) = r {
        let (ch, seq) = (c.manifest.channel, c.manifest.sequence);
        if seq > crate::settings::get().updates.last_sequence(ch) {
            crate::settings::update(|s| s.updates.raise_sequence(ch, seq));
        }
    }
}

/// The main menu entry (closes the menu when clicked).
pub fn menu(ui: &mut egui::Ui) {
    let label = match with(|s| s.notice.as_ref().map(|c| c.manifest.version)) {
        Some(v) => T::MenuAvailable.fill(&[&v]),
        None => T::MenuCheck.get().to_owned(),
    };
    if crate::ui::menu_item(ui, &label, "", false) {
        open();
    }
}

/// Open the dialog (nothing is requested yet).
pub fn open() {
    with(|s| {
        s.open = true;
        s.problem = None;
        s.confirm_url = None;
        let busy = matches!(s.stage, Stage::Checking(_) | Stage::Downloading(..) | Stage::Downloaded(_));
        if !busy {
            s.stage = match &s.notice {
                Some(c) => Stage::Checked(Ok(c.clone())),
                None => Stage::Ask,
            };
        }
    });
}

/// Each frame: results of the threads, the automatic schedule, the
/// notice and the dialog.
pub fn show(ctx: &egui::Context) {
    if !updater::configured() && !with(|s| s.open) {
        return;
    }
    with(|s| poll(s, ctx));
    if !with(|s| s.open) {
        notice(ctx);
        return;
    }
    dialog(ctx);
}

fn poll(s: &mut State, ctx: &egui::Context) {
    if let Stage::Checking(rx) = &s.stage {
        match rx.try_recv() {
            Ok(r) => {
                remember_sequence(&r);
                if let Ok(c) = &r {
                    s.notice = (c.offer != Offer::UpToDate).then(|| c.clone());
                }
                s.stage = Stage::Checked(r);
            }
            Err(TryRecvError::Disconnected) => s.stage = Stage::Checked(Err(Failure::Fetch { step: 1, detail: "the check stopped".into() })),
            Err(TryRecvError::Empty) => {}
        }
    }
    if let Stage::Downloading(rx, c) = &s.stage {
        match rx.try_recv() {
            Ok(Ok(d)) => s.stage = Stage::Downloaded(d),
            Ok(Err(f)) => s.stage = Stage::DownloadFailed(f, c.clone()),
            Err(TryRecvError::Disconnected) => s.stage = Stage::DownloadFailed(Failure::Fetch { step: 8, detail: "the download stopped".into() }, c.clone()),
            Err(TryRecvError::Empty) => {}
        }
    }
    if let Some(rx) = &s.auto {
        match rx.try_recv() {
            Ok(r) => {
                remember_sequence(&r);
                if let Ok(c) = r {
                    if c.offer != Offer::UpToDate && s.notice.as_ref().is_none_or(|n| n.manifest.version != c.manifest.version) {
                        s.notice = Some(c);
                        s.notice_dismissed = false;
                    }
                }
                s.auto = None;
            }
            Err(TryRecvError::Disconnected) => s.auto = None,
            Err(TryRecvError::Empty) => {}
        }
    }
    // The automatic schedule (a pure function of the settings and the
    // clock), looked at in every egui run: a changed setting takes effect
    // at once.
    let came_back = std::mem::take(&mut s.came_back);
    if !updater::configured() || s.auto.is_some() || matches!(s.stage, Stage::Checking(_)) {
        return;
    }
    let prefs = crate::settings::get().updates;
    let (history_off, uptime, now) = (crate::startup::history_off(), s.started.elapsed(), updater::now_unix());
    // The window came to the front: look now rather than at the next tick.
    let due = if came_back && updater::focus_check_due(&prefs, true, history_off, uptime, now) {
        Some(Duration::ZERO)
    } else {
        updater::next_auto_check(&prefs, true, history_off, uptime, now, s.checked_this_run)
    };
    if arm(ctx, due) {
        log::info!("update: automatic check{}", if came_back { " (the window came to the front)" } else { "" });
        s.checked_this_run = true;
        s.auto = Some(spawn_check(ctx));
    }
}

/// The window got the keyboard focus (the app's window event): the next
/// look at the schedule may start a check at once.
pub fn window_came_to_front() {
    with(|s| s.came_back = true);
}

/// A check due this soon is due now (the timer that wakes the window may
/// fire a little early).
const DUE_SLACK: Duration = Duration::from_millis(100);
/// The longest wait asked of egui at once: then the schedule is looked at
/// again (the wall clock may have jumped: sleep, a clock change). Under
/// `app::EGUI_WAIT_LIMIT`: the app drops longer repaint requests.
const MAX_WAIT: Duration = Duration::from_secs(5 * 60);

/// Whether the automatic check starts now; otherwise, when it is due
/// later, egui is asked for a run then. Every egui run starts with no
/// repaint request, so every run asks again: a run in between (the
/// pointer over the toolbar) must not take the wake-up away, or an idle
/// window would wait for the next input before checking.
fn arm(ctx: &egui::Context, due: Option<Duration>) -> bool {
    match due {
        Some(d) if d <= DUE_SLACK => true,
        Some(d) => {
            ctx.request_repaint_after(d.min(MAX_WAIT));
            false
        }
        None => false,
    }
}

/// What the notice's buttons ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoticeAct {
    None,
    /// "Update now": download (verified as always) and show its progress.
    UpdateNow,
    Details,
    /// "Later" or the close button: not again in this run (the main menu
    /// still names the new version).
    Dismiss,
}

/// The notice's width and inner margin.
const NOTICE_WIDTH: f32 = 340.0;
const NOTICE_MARGIN: i8 = 16;

/// The card an automatic check leaves at the bottom right when it found a
/// new version.
fn notice(ctx: &egui::Context) {
    let Some(c) = with(|s| s.notice.clone().filter(|_| !s.notice_dismissed)) else { return };
    let body = notice_body(&c);
    let can_update = c.offer == Offer::Download;
    let act = egui::Area::new(Id::unique("pdfrust-update-notice"))
        .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -16.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| notice_card(ui, c.manifest.version, &body, can_update))
        .inner;
    match act {
        NoticeAct::None => {}
        NoticeAct::UpdateNow => update_now(ctx),
        NoticeAct::Details => open(),
        NoticeAct::Dismiss => with(|s| s.notice_dismissed = true),
    }
}

/// The notice's line under its title.
fn notice_body(c: &Checked) -> String {
    let m = &c.manifest;
    match c.offer {
        Offer::Download if m.kind == Kind::Exe => T::NoticeBodyExe.get().to_owned(),
        Offer::Download => T::NoticeBodyInstaller.get().to_owned(),
        Offer::RequiresOs => T::RequiresOs.fill(&[&m.version, &m.minimum_os]),
        Offer::NotesOnly if c.installed_kind == Kind::Zip => T::Portable.get().to_owned(),
        Offer::NotesOnly => T::NotesOnly.get().to_owned(),
        // (Never a notice.)
        Offer::UpToDate => String::new(),
    }
}

/// The card: an accent bar at the left, the title and a close button, one
/// line, and the buttons ("Update now" only when the update can be
/// downloaded here).
fn notice_card(ui: &mut egui::Ui, v: Version, body: &str, can_update: bool) -> NoticeAct {
    let mut act = NoticeAct::None;
    let margin = f32::from(NOTICE_MARGIN);
    let card = crate::toolkit::floating_frame(ui.ctx())
        .inner_margin(Margin::same(NOTICE_MARGIN))
        .shadow(ui.ctx().global_style().visuals.window_shadow)
        .show(ui, |ui| {
            ui.set_width(NOTICE_WIDTH - 2.0 * margin);
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if close_button(ui, T::NoticeClose.get()).clicked() {
                        act = NoticeAct::Dismiss;
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let title = RichText::new(T::NoticeTitle.fill(&[&v])).font(crate::theme::semibold(15.0)).color(*TEXT_STRONG);
                        ui.add(egui::Label::new(title).truncate().selectable(false));
                    });
                });
            });
            if !body.is_empty() {
                ui.add(egui::Label::new(RichText::new(body).color(TEXT_DIM)).wrap().selectable(false));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let plain = |t: &str| Button::new(t).corner_radius(CornerRadius::same(crate::theme::RADIUS)).min_size(Vec2::new(0.0, 30.0));
                if can_update {
                    if crate::toolkit::primary(ui, T::NoticeUpdateNow.get()).clicked() {
                        act = NoticeAct::UpdateNow;
                    }
                    if ui.add(plain(T::NoticeDetails.get())).clicked() {
                        act = NoticeAct::Details;
                    }
                } else if crate::toolkit::primary(ui, T::NoticeDetails.get()).clicked() {
                    act = NoticeAct::Details;
                }
                if ui.add(plain(T::NoticeLater.get())).clicked() {
                    act = NoticeAct::Dismiss;
                }
            });
        });
    // The accent bar along the left edge (as a selected menu row has).
    let r = card.response.rect;
    let bar = egui::Rect::from_min_max(egui::pos2(r.left() + 6.5, r.top() + margin), egui::pos2(r.left() + 9.5, r.bottom() - margin));
    ui.painter().rect_filled(bar, CornerRadius::same(2), *ACCENT);
    act
}

/// A small flat button showing a cross, named `name` for screen readers.
fn close_button(ui: &mut egui::Ui, name: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if resp.is_pointer_button_down_on() {
            Some(*PRESSED)
        } else if resp.hovered() {
            Some(*HOVER)
        } else {
            None
        };
        if let Some(bg) = bg {
            ui.painter().rect_filled(rect, CornerRadius::same(crate::theme::RADIUS), bg);
        }
        let color = if resp.hovered() { *TEXT } else { *TEXT_DIM };
        crate::icons::paint(ui.painter(), egui::Rect::from_center_size(rect.center(), Vec2::splat(12.0)), crate::icons::Icon::Close, color);
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    resp.on_hover_text(name)
}

/// "Update now" in the notice: the download starts at once and the dialog
/// shows its progress (then "Update and restart", or "Run installer"). A
/// check or download already under way is only shown.
fn update_now(ctx: &egui::Context) {
    open();
    with(|s| {
        if !matches!(s.stage, Stage::Checked(Ok(_))) {
            return;
        }
        if let Some(c) = s.notice.clone().filter(|c| c.offer == Offer::Download) {
            log::info!("update: download of {} started from the notice", c.manifest.version);
            s.stage = Stage::Downloading(spawn_download(ctx, &c), c);
        }
    });
}

/// The dialog's frame: the one every modal of Velor has.
fn frame(ctx: &egui::Context) -> Frame {
    crate::toolkit::dialog_frame(ctx)
}

thread_local! {
    /// The problem of the last click (`State::problem`), shown just above
    /// the dialog's row of buttons by [`buttons`] (taken once).
    static PROBLEM: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// What a click in the dialog asks for.
enum Act {
    None,
    Close,
    AllowOnRequest,
    Check,
    Download,
    OpenFolder,
    Run,
    /// "Update and restart" (a program update).
    Restart,
    Notes(String),
    ConfirmNotes,
    CancelNotes,
}

fn dialog(ctx: &egui::Context) {
    let r = egui::Modal::new(Id::unique("pdfrust-update-dialog")).frame(frame(ctx)).show(ctx, |ui| {
        ui.set_width(crate::toolkit::dialog_width(ctx, 440.0));
        ui.spacing_mut().item_spacing.y = 6.0;
        with(|s| body(ui, s))
    });
    let act = if r.should_close() {
        if with(|s| s.confirm_url.is_some()) { Act::CancelNotes } else { Act::Close }
    } else {
        r.inner
    };
    match act {
        Act::None => {}
        Act::Close => with(|s| s.open = false),
        Act::AllowOnRequest => {
            crate::settings::update(|s| s.updates.choose(CheckMode::OnRequest));
            with(|s| s.stage = Stage::Ask);
        }
        Act::Check => {
            let rx = spawn_check(ctx);
            with(|s| {
                s.stage = Stage::Checking(rx);
                s.checked_this_run = true;
                s.problem = None;
            });
        }
        Act::Download => {
            with(|s| {
                if let Stage::Checked(Ok(c)) | Stage::DownloadFailed(_, c) = &s.stage {
                    let c = c.clone();
                    s.stage = Stage::Downloading(spawn_download(ctx, &c), c);
                }
            });
        }
        Act::OpenFolder => with(|s| {
            if let Stage::Downloaded(d) = &s.stage {
                let dir = d.path.parent().map(|p| p.to_owned()).unwrap_or_default();
                if let Err(e) = crate::install::reveal(Some(&d.path), &dir) {
                    log::warn!("update: could not open {}: {e}", dir.display());
                    s.problem = Some(T::ErrOpenFolder.get());
                }
            }
        }),
        Act::Run => with(|s| {
            if let Stage::Downloaded(d) = &s.stage {
                match updater::run_installer(d) {
                    Ok(()) => {
                        log::info!("update: started the installer {}", d.path.display());
                        s.open = false;
                    }
                    Err(e) => {
                        log::warn!("update: could not start the installer: {e}");
                        s.problem = Some(T::ErrRun.get());
                    }
                }
            }
        }),
        Act::Restart => with(|s| {
            if let Stage::Downloaded(d) = &s.stage {
                // The settings are on disk before this program ends.
                crate::settings::update(|_| {});
                match updater::start_apply(d) {
                    Ok(()) => {
                        log::info!("update: started {} to put {} in place; closing", d.path.display(), d.version);
                        s.open = false;
                        // As the close button: unsaved changes are asked
                        // about; the helper waits for this program to end.
                        updater::request_close();
                    }
                    Err(e) => {
                        log::warn!("update: could not start the update: {e}");
                        s.problem = Some(T::ErrApply.get());
                    }
                }
            }
        }),
        Act::Notes(url) => with(|s| s.confirm_url = Some(url)),
        Act::ConfirmNotes => {
            if let Some(url) = with(|s| s.confirm_url.take()) {
                if let Err(e) = crate::nav::open_external(&url) {
                    log::warn!("update: could not open the release notes: {e}");
                }
            }
        }
        Act::CancelNotes => with(|s| s.confirm_url = None),
    }
}

fn body(ui: &mut egui::Ui, s: &State) -> Act {
    if let Some(url) = &s.confirm_url {
        // The confirmation every link of the program gets (`nav.rs`).
        title(ui, crate::nav::T::OpenTitle.get());
        para(ui, crate::nav::T::OpenQuestion.get());
        ui.add(egui::Label::new(RichText::new(url).monospace().color(TEXT)).wrap());
        return buttons(ui, Some((crate::nav::T::OpenButton.get(), Act::ConfirmNotes)), None, crate::nav::T::CancelButton.get(), Act::CancelNotes);
    }
    title(ui, T::Title.get());
    let installed = Version::installed();
    if !updater::configured() {
        para(ui, T::NotConfigured.get());
        rows(ui, &[(T::Installed.get(), installed.to_string())]);
        return buttons(ui, None, None, T::Close.get(), Act::Close);
    }
    let host = updater::update_host().unwrap_or_default();
    PROBLEM.with(|p| p.set(s.problem));
    let act = match &s.stage {
        Stage::Ask => {
            if crate::settings::get().updates.mode == CheckMode::Never {
                para(ui, T::Disabled.get());
                buttons(ui, Some((T::AllowOnRequest.get(), Act::AllowOnRequest)), None, T::Close.get(), Act::Close)
            } else {
                para(ui, &T::AskHost.fill(&[&host]));
                rows(ui, &[(T::Installed.get(), installed.to_string())]);
                buttons(ui, Some((T::CheckNow.get(), Act::Check)), None, T::Close.get(), Act::Close)
            }
        }
        Stage::Checking(_) => {
            ui.horizontal(|ui| {
                ui.spinner();
                para(ui, T::Checking.get());
            });
            buttons(ui, None, None, T::Close.get(), Act::Close)
        }
        Stage::Checked(Err(f)) => {
            error(ui, &failure_text(f));
            buttons(ui, Some((T::CheckAgain.get(), Act::Check)), None, T::Close.get(), Act::Close)
        }
        Stage::Checked(Ok(c)) => checked(ui, c, installed),
        Stage::Downloading(_, c) => {
            ui.horizontal(|ui| {
                ui.spinner();
                para(ui, if c.manifest.kind == Kind::Exe { T::DownloadingUpdate.get() } else { T::Downloading.get() });
            });
            buttons(ui, None, None, T::Close.get(), Act::Close)
        }
        Stage::DownloadFailed(f, c) => {
            para(ui, &T::Available.fill(&[&c.manifest.version]));
            error(ui, &failure_text(f));
            let mut act = notes_link(ui, c);
            let b = buttons(ui, None, None, T::Close.get(), Act::Close);
            if !matches!(b, Act::None) {
                act = b;
            }
            act
        }
        Stage::Downloaded(d) => {
            // Who signed it, or that the update key alone vouches for it.
            let verified = match &d.signer {
                Some(s) => (T::SignedBy.get(), s.clone()),
                None => (T::Verification.get(), T::VerifiedByKey.get().to_owned()),
            };
            if d.kind == Kind::Exe {
                para(ui, &T::ReadyExe.fill(&[&d.version]));
                rows(ui, &[(T::Installed.get(), installed.to_string()), (T::NewVersion.get(), d.version.to_string()), verified]);
                para(ui, T::SaveFirst.get());
                buttons(ui, Some((T::UpdateRestart.get(), Act::Restart)), Some((T::OpenFolder.get(), Act::OpenFolder)), T::Close.get(), Act::Close)
            } else {
                let name = d.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                para(ui, &T::Downloaded.fill(&[&name]));
                rows(ui, &[verified]);
                para(ui, T::RunNote.get());
                buttons(ui, Some((T::RunInstaller.get(), Act::Run)), Some((T::OpenFolder.get(), Act::OpenFolder)), T::Close.get(), Act::Close)
            }
        }
    };
    // (Shown above the buttons; here only when no row of buttons came.)
    if let Some(p) = PROBLEM.with(|p| p.take()) {
        error(ui, p);
    }
    act
}

fn checked(ui: &mut egui::Ui, c: &Checked, installed: Version) -> Act {
    let m = &c.manifest;
    let v = m.version;
    let act = match c.offer {
        Offer::UpToDate => {
            para(ui, &T::UpToDate.fill(&[&installed]));
            return buttons(ui, Some((T::CheckAgain.get(), Act::Check)), None, T::Close.get(), Act::Close);
        }
        Offer::RequiresOs => {
            para(ui, &T::RequiresOs.fill(&[&v, &m.minimum_os]));
            notes_link(ui, c)
        }
        Offer::NotesOnly => {
            para(ui, &T::Available.fill(&[&v]));
            para(ui, if c.installed_kind == Kind::Zip { T::Portable.get() } else { T::NotesOnly.get() });
            notes_link(ui, c)
        }
        Offer::Download => {
            para(ui, &T::Available.fill(&[&v]));
            rows(
                ui,
                &[
                    (T::Installed.get(), installed.to_string()),
                    (T::NewVersion.get(), v.to_string()),
                    (T::Size.get(), crate::l10n::bytes(m.size)),
                    (T::From.get(), crate::net::host_of(&m.url).unwrap_or_default()),
                ],
            );
            let act = notes_link(ui, c);
            para(ui, if m.kind == Kind::Exe { T::DownloadNoteExe.get() } else { T::DownloadNote.get() });
            let b = buttons(ui, Some((T::Download.get(), Act::Download)), None, T::Close.get(), Act::Close);
            return if matches!(b, Act::None) { act } else { b };
        }
    };
    let b = buttons(ui, None, None, T::Close.get(), Act::Close);
    if matches!(b, Act::None) {
        act
    } else {
        b
    }
}

/// "Release notes" (only when the manifest has an address).
fn notes_link(ui: &mut egui::Ui, c: &Checked) -> Act {
    let url = &c.manifest.release_notes_url;
    if url.is_empty() {
        return Act::None;
    }
    if ui.link(T::ReleaseNotes.get()).on_hover_text(url.as_str()).clicked() {
        Act::Notes(url.clone())
    } else {
        Act::None
    }
}

/// The dialog's title (also its name for screen readers).
fn title(ui: &mut egui::Ui, t: &str) {
    ui.add(egui::Label::new(RichText::new(t).font(crate::theme::semibold(16.5)).color(*TEXT_STRONG)).selectable(false));
    crate::a11y::dialog_title(ui, t);
    ui.add_space(8.0);
}

fn para(ui: &mut egui::Ui, t: &str) {
    ui.add(egui::Label::new(RichText::new(t).color(TEXT_DIM)).wrap().selectable(false));
}

fn error(ui: &mut egui::Ui, t: &str) {
    ui.add(egui::Label::new(RichText::new(t).color(DANGER)).wrap());
}

fn rows(ui: &mut egui::Ui, rows: &[(&str, String)]) {
    egui::Grid::new(ui.next_auto_id()).num_columns(2).spacing([24.0, 8.0]).show(ui, |ui| {
        for (k, v) in rows {
            ui.add(egui::Label::new(RichText::new(*k).color(TEXT_DIM)).selectable(false));
            ui.add(egui::Label::new(RichText::new(v).color(TEXT)).wrap());
            ui.end_row();
        }
    });
}

/// The row of buttons at the bottom right: an accent-coloured primary, an
/// optional second one and the plain close button.
fn buttons(ui: &mut egui::Ui, primary: Option<(&str, Act)>, second: Option<(&str, Act)>, close: &str, on_close: Act) -> Act {
    // The last click's problem, right above the buttons it is about.
    if let Some(p) = PROBLEM.with(|p| p.take()) {
        ui.add_space(4.0);
        error(ui, p);
    }
    ui.add_space(12.0);
    let plain = |t: &str| Button::new(t).corner_radius(CornerRadius::same(crate::theme::RADIUS)).min_size(Vec2::new(0.0, 30.0));
    ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 32.0), Layout::right_to_left(Align::Center), |ui| {
        if let Some((p, a)) = primary {
            if crate::toolkit::primary(ui, p).clicked() {
                return a;
            }
        }
        if let Some((t, a)) = second {
            if ui.add(plain(t)).clicked() {
                return a;
            }
        }
        if ui.add(plain(close)).clicked() {
            return on_close;
        }
        Act::None
    })
    .inner
}

/// The "Updates" part of the settings dialog (stores its choice at once).
pub fn settings_section(ui: &mut egui::Ui) {
    ui.add_space(10.0);
    ui.add(egui::Label::new(RichText::new(T::SectionUpdates.get().to_uppercase()).size(10.5).color(TEXT_DIM)).selectable(false));
    ui.add_space(2.0);
    let hint = |ui: &mut egui::Ui, t: &str| {
        ui.add(egui::Label::new(RichText::new(t).size(11.5).color(TEXT_DIM)).selectable(false).wrap());
    };
    if !updater::configured() {
        hint(ui, T::NotConfigured.get());
        return;
    }
    let p = crate::settings::get().updates;
    egui::Grid::new("settings-updates").num_columns(2).min_col_width(150.0).spacing([16.0, 8.0]).show(ui, |ui| {
        ui.add(egui::Label::new(RichText::new(T::CheckLabel.get()).color(TEXT)).selectable(false));
        let modes = [(CheckMode::Never, T::ModeNever.get()), (CheckMode::OnRequest, T::ModeOnRequest.get()), (CheckMode::Automatic, T::ModeAutomatic.get())];
        if let Some(m) = crate::motion::segmented_pill(ui, "pdfrust-settings-update-mode", p.mode, &modes) {
            crate::settings::update(|s| s.updates.choose(m));
        }
        ui.end_row();
    });
    if p.mode == CheckMode::Automatic {
        let mut b = p.auto_when_history_off;
        if ui.checkbox(&mut b, T::AutoHistoryOff.get()).changed() {
            crate::settings::update(|s| s.updates.auto_when_history_off = b);
        }
    }
    hint(ui, &T::ModeHint.fill(&[&updater::update_host().unwrap_or_default()]));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::l10n::Lang;

    #[test]
    fn every_failure_has_one_sentence_in_both_languages() {
        let all = [
            Failure::NotConfigured,
            Failure::Fetch { step: 1, detail: "x".into() },
            Failure::Fetch { step: 8, detail: "x".into() },
            Failure::TooLarge("manifest"),
            Failure::SignatureDoc("x".into()),
            Failure::NotVerified { seen: vec![], retired: vec![] },
            Failure::Schema(2),
            Failure::Manifest("x".into()),
            Failure::Expired { expires: 0 },
            Failure::Replayed { sequence: 1, last: 2 },
            Failure::NotHttps,
            Failure::Size { expected: 1, got: 2 },
            Failure::Hash,
            Failure::NotProgram,
            Failure::Save("x".into()),
            Failure::Authenticode(AuthFailure::NotSigned),
            Failure::Authenticode(AuthFailure::BadDigest),
            Failure::Authenticode(AuthFailure::Revoked),
            Failure::Authenticode(AuthFailure::Expired),
            Failure::Authenticode(AuthFailure::Unavailable),
            Failure::Authenticode(AuthFailure::WrongPublisher { found: "Evil Ltd".into() }),
            Failure::Authenticode(AuthFailure::Untrusted(-1)),
        ];
        for lang in [Lang::En, Lang::Hr] {
            crate::l10n::set_lang(lang);
            for f in &all {
                let t = failure_text(f);
                assert!(!t.is_empty() && !t.contains('{'), "{f:?}: {t}");
                // Never the raw detail.
                assert!(!t.contains("x\u{0}") && !t.contains("step"), "{t}");
            }
        }
        crate::l10n::set_lang(Lang::En);
        assert!(failure_text(&Failure::Authenticode(AuthFailure::WrongPublisher { found: "Evil Ltd".into() })).contains("Evil Ltd"));
        assert_eq!(failure_text(&Failure::NotConfigured), "Updates are not configured in this build.");
        // The honest line for an update that only the update key vouches for.
        assert_eq!(T::VerifiedByKey.get(), "Verified with update key (SHA-256 + ECDSA P-256)");
        assert_eq!(T::UpdateRestart.get(), "Update and restart");
        crate::l10n::set_lang(Lang::Hr);
        assert_eq!(T::VerifiedByKey.get(), "Provjereno ključem ažuriranja (SHA-256 + ECDSA P-256)");
        assert_eq!(T::UpdateRestart.get(), "Ažuriraj i ponovno pokreni");
        assert_eq!(T::SaveFirst.get().split('.').next(), Some("Spremite otvorene izmjene prije ponovnog pokretanja"));
        crate::l10n::set_lang(Lang::En);
    }

    /// The regression of 0.1.0: the start-up check was asked for once, and
    /// any egui run before it was due (the pointer over the toolbar) took
    /// the wake-up away, so an idle window never checked. Every run asks
    /// again; the app wakes the window when egui's delay runs out
    /// (`app.rs`: `egui_repaint_at`, `new_events`).
    #[test]
    fn every_egui_run_asks_again_for_the_due_check() {
        let ctx = egui::Context::default();
        let run = |due: Option<Duration>| {
            let now = std::cell::Cell::new(false);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| now.set(arm(ui.ctx(), due)));
            out.textures_delta.clear();
            (now.get(), out.viewport_output.get(&egui::ViewportId::ROOT).map_or(Duration::MAX, |v| v.repaint_delay))
        };
        // (egui's first runs ask for more by themselves.)
        for _ in 0..5 {
            if run(None) == (false, Duration::MAX) {
                break;
            }
        }
        assert_eq!(run(None), (false, Duration::MAX), "nothing scheduled: an idle window stays idle");
        let secs = Duration::from_secs;
        assert_eq!(run(Some(secs(4))), (false, secs(4)));
        assert_eq!(run(Some(secs(3))), (false, secs(3)), "a run in between asks again");
        // A long wait is asked for in parts, each under the hour the app honours.
        assert_eq!(run(Some(secs(6 * 3600))), (false, MAX_WAIT));
        assert!(MAX_WAIT < crate::app::EGUI_WAIT_LIMIT);
        // Due (or a timer a hair early): the check starts, no wait.
        assert_eq!(run(Some(Duration::ZERO)), (true, Duration::MAX));
        assert_eq!(run(Some(Duration::from_millis(40))), (true, Duration::MAX));
    }

    /// The notice's buttons, in both languages: "Update now" only for an
    /// update that downloads here; every button, the cross too, has a name.
    #[test]
    fn every_notice_button_has_a_name() {
        use egui::accesskit::Role as R;
        for lang in [Lang::En, Lang::Hr] {
            crate::l10n::set_lang(lang);
            for can_update in [true, false] {
                let ctx = egui::Context::default();
                crate::theme::setup(&ctx);
                ctx.enable_accesskit();
                let mut buttons = Vec::new();
                let mut act = NoticeAct::None;
                for _ in 0..3 {
                    let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1100.0, 800.0))), ..Default::default() };
                    let mut out = ctx.run_ui(raw, |ui| {
                        act = egui::Area::new(Id::unique("notice-test")).show(ui.ctx(), |ui| notice_card(ui, Version(0, 2, 0), T::NoticeBodyExe.get(), can_update)).inner;
                    });
                    out.textures_delta.clear();
                    let update = out.platform_output.accesskit_update.expect("AccessKit is on: a tree comes with every run");
                    buttons = update.nodes.iter().filter(|(_, n)| matches!(n.role(), R::Button | R::DefaultButton)).map(|(_, n)| n.label().unwrap_or_default().trim().to_owned()).collect();
                }
                assert_eq!(act, NoticeAct::None, "drawing it clicks nothing");
                assert!(!buttons.iter().any(String::is_empty), "{lang:?}: a button without a name: {buttons:?}");
                let mut want = vec![T::NoticeDetails.get(), T::NoticeLater.get(), T::NoticeClose.get()];
                if can_update {
                    want.push(T::NoticeUpdateNow.get());
                }
                for w in &want {
                    assert!(buttons.iter().any(|b| b == w), "{lang:?}, update {can_update}: no {w:?} in {buttons:?}");
                }
                assert_eq!(buttons.len(), want.len(), "{lang:?}: {buttons:?}");
            }
        }
        assert_eq!(T::NoticeTitle.fill(&[&Version(0, 2, 0)]), "Dostupan je Velor 0.2.0");
        assert_eq!((T::NoticeUpdateNow.get(), T::NoticeLater.get()), ("Ažuriraj sada", "Kasnije"));
        crate::l10n::set_lang(Lang::En);
        assert_eq!(T::NoticeTitle.fill(&[&Version(0, 2, 0)]), "Velor 0.2.0 is available");
    }
}
