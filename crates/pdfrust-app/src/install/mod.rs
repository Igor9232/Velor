//! Installing Velor for the current user, without administrator rights and
//! without a separate installer: the program installs itself.
//!
//! * `Velor.exe --install` (or the first-run Setup wizard a copy that is
//!   not installed shows when started without a document, or "Install
//!   Velor…" in the main menu, shown when the program runs from somewhere
//!   else, e.g. Downloads; see `dialogs.rs`) copies the
//!   program to `%LOCALAPPDATA%\Programs\Velor\Velor.exe` (with the
//!   third-party notices and the license next to it, see `legal.rs`), creates the
//!   Start menu shortcut (and, if asked, one on the desktop), registers the
//!   program for `.pdf` below `HKCU\Software\Classes` (ProgID
//!   `Velor.Document`, "Open with", `Applications\Velor.exe`,
//!   `RegisteredApplications` + capabilities for Settings > Default apps)
//!   and an entry in Settings > Apps > Installed apps, then tells Explorer
//!   that file associations changed. Installing over an installation
//!   replaces the program (a copy that is open is asked to close first; a
//!   running program file is renamed aside if it does not close).
//! * Windows 10/11 do not let a program make itself the default PDF app;
//!   "Make default PDF app…" opens the Settings page for the app
//!   (`ms-settings:defaultapps?registeredAppUser=Velor`) and says what to
//!   click there.
//! * `Velor.exe --uninstall` (what Settings > Apps runs) removes all of
//!   that again, and the data folder (previews, recent list, log) only when
//!   the user agrees. A running program file cannot be deleted plainly:
//!   when the program being removed is the one running, it deletes its own
//!   file in place (the data stream renamed to an alternate stream, which
//!   the running image keeps, then the file marked for deletion with POSIX
//!   semantics: see `win::delete_running`) and removes the folder; no
//!   helper process, no `cmd.exe`. Only if that fails it copies itself to
//!   `%TEMP%` and starts that copy with `--uninstall-finish <pid>`; the
//!   copy waits for this process to end, deletes the program file and the
//!   folder, and then itself in the same way. Asking Windows to delete at
//!   the next restart (`MoveFileExW`) is only the last resort, as it needs
//!   administrator rights.
//!
//! * The Explorer shell extension (`pdfrust_shell.dll`: PDF thumbnails and
//!   the preview pane, see `shellext.rs`) is an opt-in install option, off
//!   by default: registering it takes the `.pdf` thumbnail and preview
//!   slots of the user's account over from the program that has them (for
//!   example Microsoft Edge). Their previous values are kept below the
//!   uninstall key and put back on uninstall while the slots still point at
//!   Velor. The choice is remembered (`ShellExtension` in the uninstall
//!   key), so an update keeps it; uninstalling always removes the
//!   extension's entries, and its DLL last (it may be loaded by
//!   `prevhost.exe` or the thumbnail host: deleted in place as a running
//!   program file is).
//!
//! Tests never touch the real locations: with `PDFRUST_INSTALL_TEST_ROOT`
//! set, the program folder, the Start menu, the desktop, the data folder
//! and `%TEMP%` are folders below that root, and every registry key goes
//! below `HKCU\Software\PDFRUST-InstallTest\<name>` instead of
//! `HKCU\Software` (`<name>`: `PDFRUST_INSTALL_TEST_KEY`, else derived from
//! the root). Explorer is not notified and Settings is not opened then.
//!
//! Nothing here runs unless asked for: the command line is looked at once
//! for the three options, the menu computes what it shows only when it is
//! opened, and the start looks at the install folder only when the Setup
//! wizard could open (an interactive start without a document, the wizard
//! not answered before).

pub mod about;
pub mod dialogs;
pub mod legal;
pub mod shellext;
pub mod text;
#[cfg(windows)]
mod win;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::l10n::Text;
use text::fill;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The installed program file. Cargo builds `pdfrust.exe` (the binary
/// target keeps its internal name); the installed copy is `Velor.exe`.
const EXE_NAME: &str = "Velor.exe";
const LNK_NAME: &str = "Velor.lnk";
/// The same ProgID the shell extension's registration uses.
const PROG_ID: &str = shellext::PROG_ID;
/// The name under `RegisteredApplications` (what `registeredAppUser=` takes).
const APP_NAME: &str = "Velor";
const PUBLISHER: &str = "Velor";
const SETTINGS_URI: &str = "ms-settings:defaultapps?registeredAppUser=Velor";
const SETTINGS_URI_FALLBACK: &str = "ms-settings:defaultapps";

pub const TEST_ROOT_VAR: &str = "PDFRUST_INSTALL_TEST_ROOT";
pub const TEST_KEY_VAR: &str = "PDFRUST_INSTALL_TEST_KEY";
/// Parent of the test registry keys, below `HKEY_CURRENT_USER`.
pub const TEST_KEY_PARENT: &str = r"Software\PDFRUST-InstallTest";

/// Where an installation goes.
#[derive(Debug, Clone)]
pub struct Layout {
    /// Program folder.
    pub dir: PathBuf,
    /// The user's Start menu `Programs` folder.
    pub start_menu: PathBuf,
    pub desktop: PathBuf,
    /// The per-user data folder (previews, recent list, log).
    pub data: Option<PathBuf>,
    /// Where the helper that finishes an uninstall is copied to.
    pub temp: PathBuf,
    /// Prefix of every registry path, below `HKEY_CURRENT_USER`: empty for
    /// the real keys, `Software\PDFRUST-InstallTest\<name>\` for tests.
    pub reg: String,
    pub test: bool,
}

impl Layout {
    /// The test layout if `PDFRUST_INSTALL_TEST_ROOT` is set, else the real one.
    pub fn current() -> Result<Layout, String> {
        match std::env::var_os(TEST_ROOT_VAR).filter(|v| !v.is_empty()) {
            Some(root) => {
                let root = PathBuf::from(root);
                let key = std::env::var(TEST_KEY_VAR).ok().filter(|k| !k.is_empty()).unwrap_or_else(|| key_for(&root));
                Ok(Layout::test(&root, &key))
            }
            None => Layout::real(),
        }
    }

    /// Everything below `root` and `HKCU\Software\PDFRUST-InstallTest\<key>`.
    pub fn test(root: &Path, key: &str) -> Layout {
        Layout {
            dir: root.join("Programs").join("Velor"),
            start_menu: root.join("StartMenu").join("Programs"),
            desktop: root.join("Desktop"),
            data: Some(root.join("LocalAppData").join(crate::previews::DATA_FOLDER)),
            temp: root.join("Temp"),
            reg: format!(r"{TEST_KEY_PARENT}\{key}\"),
            test: true,
        }
    }

    #[cfg(windows)]
    fn real() -> Result<Layout, String> {
        // Unit tests build their own layouts; reaching this would mean
        // touching the machine's real installation.
        #[cfg(test)]
        panic!("tests must not use the real install locations");
        #[allow(unreachable_code)]
        {
            let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
            let programs = win::known_folder(win::FOLDER_USER_PROGRAMS).or_else(|| env("LOCALAPPDATA").map(|d| d.join("Programs")));
            let start_menu = win::known_folder(win::FOLDER_START_MENU_PROGRAMS)
                .or_else(|| env("APPDATA").map(|d| d.join(r"Microsoft\Windows\Start Menu\Programs")));
            let desktop = win::known_folder(win::FOLDER_DESKTOP).or_else(|| env("USERPROFILE").map(|d| d.join("Desktop")));
            let (Some(programs), Some(start_menu), Some(desktop)) = (programs, start_menu, desktop) else {
                return Err(text::ERR_NO_FOLDERS.get().to_owned());
            };
            // The folder `startup.rs`, `previews.rs` and `recent.rs` use.
            let data = env("PDFRUST_CACHE_DIR").or_else(|| env("LOCALAPPDATA").map(|d| d.join(crate::previews::DATA_FOLDER)));
            Ok(Layout {
                dir: programs.join("Velor"),
                start_menu,
                desktop,
                data,
                temp: std::env::temp_dir(),
                reg: String::new(),
                test: false,
            })
        }
    }

    #[cfg(not(windows))]
    fn real() -> Result<Layout, String> {
        Err(text::ERR_ONLY_WINDOWS.get().to_owned())
    }

    pub fn exe(&self) -> PathBuf {
        self.dir.join(EXE_NAME)
    }

    pub fn start_menu_shortcut(&self) -> PathBuf {
        self.start_menu.join(LNK_NAME)
    }

    pub fn desktop_shortcut(&self) -> PathBuf {
        self.desktop.join(LNK_NAME)
    }

    /// Registry path `rel` (written as below `HKCU`) in this layout.
    fn key(&self, rel: &str) -> String {
        format!("{}{rel}", self.reg)
    }

    fn classes(&self, rel: &str) -> String {
        self.key(&format!(r"Software\Classes\{rel}"))
    }

    fn capabilities(&self) -> String {
        self.key(r"Software\Velor\Capabilities")
    }

    pub fn uninstall_key(&self) -> String {
        self.key(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Velor")
    }
}

/// A registry key name for a test root: a hash of its path.
fn key_for(root: &Path) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in root.to_string_lossy().to_lowercase().bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    format!("t{h:016x}")
}

/// One registry value the installer writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegValue {
    pub key: String,
    pub name: &'static str,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Str(String),
    Dword(u32),
    /// Empty `REG_NONE` (an `OpenWithProgids` entry).
    None,
}

/// Every value an installation of `exe` (`size_kb` large) consists of.
pub fn registry_values(l: &Layout, exe: &Path, size_kb: u32) -> Vec<RegValue> {
    let exe_s = exe.display().to_string();
    let open = format!("\"{exe_s}\" \"%1\"");
    // Quoted: a folder name with a comma would otherwise end the path there.
    let icon = format!("\"{exe_s}\",0");
    let s = |v: &str| Value::Str(v.to_owned());
    let prog = l.classes(PROG_ID);
    let app = l.classes(&format!(r"Applications\{EXE_NAME}"));
    let caps = l.capabilities();
    let un = l.uninstall_key();
    let v = |key: &str, name: &'static str, value: Value| RegValue { key: key.to_owned(), name, value };
    vec![
        // The document type Velor opens.
        v(&prog, "", s(text::TYPE_NAME.get())),
        v(&prog, "FriendlyTypeName", s(text::TYPE_NAME.get())),
        // Documents of this type go to the Jump List of the program's
        // windows (they have this explicit AppUserModelID).
        v(&prog, "AppUserModelID", s(crate::startup::APP_USER_MODEL_ID)),
        v(&format!(r"{prog}\DefaultIcon"), "", s(&icon)),
        v(&format!(r"{prog}\shell"), "", s("open")),
        v(&format!(r"{prog}\shell\open"), "FriendlyAppName", s(APP_NAME)),
        v(&format!(r"{prog}\shell\open\command"), "", s(&open)),
        // "Open with" for .pdf.
        v(&l.classes(r".pdf\OpenWithProgids"), PROG_ID, Value::None),
        // The program itself.
        v(&app, "FriendlyAppName", s(APP_NAME)),
        v(&format!(r"{app}\DefaultIcon"), "", s(&icon)),
        v(&format!(r"{app}\shell\open\command"), "", s(&open)),
        v(&format!(r"{app}\SupportedTypes"), ".pdf", s("")),
        // Settings > Default apps.
        v(&caps, "ApplicationName", s(APP_NAME)),
        v(&caps, "ApplicationDescription", s(text::DESCRIPTION.get())),
        v(&caps, "ApplicationIcon", s(&icon)),
        v(&format!(r"{caps}\FileAssociations"), ".pdf", s(PROG_ID)),
        v(&l.key(r"Software\RegisteredApplications"), APP_NAME, s(&caps)),
        // Settings > Apps > Installed apps.
        v(&un, "DisplayName", s(APP_NAME)),
        v(&un, "DisplayIcon", s(&icon)),
        v(&un, "DisplayVersion", s(VERSION)),
        v(&un, "Publisher", s(PUBLISHER)),
        v(&un, "InstallLocation", s(&l.dir.display().to_string())),
        v(&un, "UninstallString", s(&format!("\"{exe_s}\" --uninstall"))),
        v(&un, "QuietUninstallString", s(&format!("\"{exe_s}\" --uninstall --quiet"))),
        v(&un, "InstallDate", s(&today())),
        v(&un, "EstimatedSize", Value::Dword(size_kb)),
        v(&un, "NoModify", Value::Dword(1)),
        v(&un, "NoRepair", Value::Dword(1)),
    ]
}

/// Keys that belong to Velor alone (removed whole).
fn owned_keys(l: &Layout) -> [String; 4] {
    [l.classes(PROG_ID), l.classes(&format!(r"Applications\{EXE_NAME}")), l.capabilities(), l.uninstall_key()]
}

/// Values Velor adds to keys other programs use too (only the value goes).
fn shared_values(l: &Layout) -> [(String, &'static str); 2] {
    [(l.classes(r".pdf\OpenWithProgids"), PROG_ID), (l.key(r"Software\RegisteredApplications"), APP_NAME)]
}

/// Keys removed after uninstalling when nothing else is left in them.
fn prune_keys(l: &Layout) -> [String; 3] {
    [l.classes(r".pdf\OpenWithProgids"), l.classes(".pdf"), l.key(r"Software\Velor")]
}

/// `YYYYMMDD` of today (UTC), the format `InstallDate` takes.
fn today() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    format!("{y:04}{m:02}{d:02}")
}

/// Days since 1970-01-01 to a calendar date (H. Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// What is installed in a layout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// The program file is there.
    pub program: bool,
    /// Registered for Settings > Default apps.
    pub registered: bool,
    /// Version from the uninstall entry.
    pub version: Option<String>,
    /// The Explorer shell extension was chosen (remembered for updates).
    pub shell_extension: bool,
}

impl Status {
    pub fn installed(&self) -> bool {
        self.program || self.registered || self.version.is_some()
    }
}

/// Whether the program running now is the installed one.
pub fn running_from(l: &Layout) -> bool {
    let Ok(me) = std::env::current_exe() else { return false };
    same_file(&me, &l.exe())
}

fn same_file(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
    path_key(&canon(a)) == path_key(&canon(b))
}

fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.trim_end_matches('\\').to_lowercase()
}

/// Files in the program folder that belong to Velor: the program and the
/// copies an update leaves while the old one still runs.
fn is_program_file(name: &str) -> bool {
    name.get(..EXE_NAME.len()).is_some_and(|p| p.eq_ignore_ascii_case(EXE_NAME))
}

/// Copies `source` into `dir` as the program; `true` when it replaced one.
/// A program file that is running cannot be deleted but can be renamed:
/// it is moved aside to `Velor.exe.old-<n>` and removed next time.
fn copy_program(source: &Path, dir: &Path) -> Result<bool, String> {
    let target = dir.join(EXE_NAME);
    let err = |e: std::io::Error| fill(text::ERR_COPY.get(), &[&target.display().to_string(), &e.to_string()]);
    std::fs::create_dir_all(dir).map_err(err)?;
    let existed = target.exists();
    // Leftovers of earlier updates.
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if is_program_file(&name) && !name.eq_ignore_ascii_case(EXE_NAME) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    if existed && same_file(source, &target) {
        return Ok(true);
    }
    let new = dir.join(format!("{EXE_NAME}.new"));
    if let Err(e) = std::fs::copy(source, &new) {
        let _ = std::fs::remove_file(&new);
        return Err(err(e));
    }
    replace_program(&new, &target, dir).map_err(err)?;
    Ok(existed)
}

/// Puts the complete copy `new` in the place of `target`, so that at every
/// moment one whole program is there: an atomic replace (`MoveFileExW` with
/// `MOVEFILE_REPLACE_EXISTING`, what `fs::rename` does); for a running
/// program, which cannot be replaced, the old file is renamed aside first
/// and put back if the new one cannot take its place.
fn replace_program(new: &Path, target: &Path, dir: &Path) -> std::io::Result<()> {
    replace_file(new, target, dir, EXE_NAME)
}

/// [`replace_program`] for any file `name` of the program folder (a loaded
/// DLL can be renamed but not replaced either).
fn replace_file(new: &Path, target: &Path, dir: &Path, name: &str) -> std::io::Result<()> {
    let first = match std::fs::rename(new, target) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    if !target.exists() {
        let _ = std::fs::remove_file(new);
        return Err(first);
    }
    let aside = (0..1000).map(|i| dir.join(format!("{name}.old-{i}"))).find(|p| !p.exists()).unwrap_or_else(|| dir.join(format!("{name}.old")));
    if let Err(e) = std::fs::rename(target, &aside) {
        let _ = std::fs::remove_file(new);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(new, target) {
        // Roll back: the old program goes back where it was.
        if std::fs::rename(&aside, target).is_err() {
            log::error!("could not put {} back as {}", aside.display(), target.display());
        }
        let _ = std::fs::remove_file(new);
        return Err(e);
    }
    Ok(())
}

/// What [`install`] does.
#[derive(Debug, Clone)]
pub struct Options {
    /// The program file to install (normally the running one); the shell
    /// extension's DLL is taken from its folder.
    pub source: PathBuf,
    pub desktop_shortcut: bool,
    /// Register the Explorer shell extension (thumbnails, preview pane);
    /// `None`: as the installation being updated has it (off for a new
    /// one).
    pub shell_extension: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct Installed {
    pub exe: PathBuf,
    /// An installation was replaced.
    pub updated: bool,
    pub shell_extension: ShellExt,
}

/// What became of the Explorer shell extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellExt {
    Off,
    Registered,
    /// Asked for, but this DLL (next to the program being installed) is
    /// not there: nothing was registered.
    NoDll(PathBuf),
}

/// The uninstall key's value remembering the shell extension choice.
const SHELL_EXT_VALUE: &str = "ShellExtension";
/// Below the uninstall key: the `.pdf` `ShellEx` slots' values before
/// Velor took them (value name: the slot's path below `HKCU`).
const SAVED_SHELLEX: &str = "SavedShellEx";

/// Files of the shell extension in the program folder: the DLL and the
/// copies an update leaves while the old one is loaded.
fn is_shell_file(name: &str) -> bool {
    name.to_lowercase().starts_with(shellext::DLL_NAME)
}

/// Running copies of the installed program (other than this process).
pub fn running_copies(l: &Layout) -> Vec<u32> {
    #[cfg(windows)]
    {
        win::processes_running(&l.exe())
    }
    #[cfg(not(windows))]
    {
        let _ = l;
        Vec::new()
    }
}

/// Asks the running copies `pids` to close (as their window's close button
/// would) and waits up to `timeout`; `true` when all have ended.
pub fn close_copies(pids: &[u32], timeout: Duration) -> bool {
    #[cfg(windows)]
    {
        win::close_processes(pids, timeout)
    }
    #[cfg(not(windows))]
    {
        let _ = (pids, timeout);
        true
    }
}

#[cfg(windows)]
fn reg_err(key: &str, e: std::io::Error) -> String {
    fill(text::ERR_REGISTRY.get(), &[&format!(r"HKEY_CURRENT_USER\{key}"), &e.to_string()])
}

#[cfg(windows)]
fn to_win(v: &Value) -> win::Value {
    match v {
        Value::Str(s) => win::Value::Str(s.clone()),
        Value::Dword(d) => win::Value::Dword(*d),
        Value::None => win::Value::None,
    }
}

/// Installs into `l`.
#[cfg(windows)]
pub fn install(l: &Layout, o: &Options) -> Result<Installed, String> {
    let chose_before = shell_choice(l);
    let updated = copy_program(&o.source, &l.dir)?;
    let exe = l.exe();
    // The third-party notices and the license next to the program, from the
    // copies compiled into it (not worth failing the installation over).
    if let Err(e) = legal::write_files(&l.dir) {
        log::warn!("the license texts were not written to {}: {e}", l.dir.display());
    }

    let shortcut = win::Shortcut {
        target: exe.clone(),
        arguments: String::new(),
        working_dir: l.dir.clone(),
        description: text::SHORTCUT_DESCRIPTION.get().to_owned(),
        icon: exe.clone(),
        icon_index: 0,
    };
    let mut links = vec![l.start_menu_shortcut()];
    // A desktop shortcut an earlier install made is written again too
    // (with the current AppUserModelID), when asked for or still ours.
    if o.desktop_shortcut || points_at(&l.desktop_shortcut(), &exe) {
        links.push(l.desktop_shortcut());
    }
    for lnk in links {
        let err = |e: std::io::Error| fill(text::ERR_SHORTCUT.get(), &[&lnk.display().to_string(), &e.to_string()]);
        if let Some(parent) = lnk.parent() {
            std::fs::create_dir_all(parent).map_err(err)?;
        }
        win::write_shortcut(&lnk, &shortcut).map_err(err)?;
    }

    let size_kb = std::fs::metadata(&exe).map_or(0, |m| m.len().div_ceil(1024)).min(u32::MAX as u64) as u32;
    for rv in registry_values(l, &exe, size_kb) {
        let k = win::create_key(&rv.key).map_err(|e| reg_err(&rv.key, e))?;
        k.set(rv.name, &to_win(&rv.value)).map_err(|e| reg_err(&rv.key, e))?;
    }

    let want = o.shell_extension.unwrap_or(chose_before);
    let shell_extension = if want {
        let from = o.source.parent().unwrap_or(Path::new("."));
        match copy_shell_dll(from, &l.dir)? {
            Some(dll) => {
                register_shell(l, &dll)?;
                ShellExt::Registered
            }
            None => {
                let missing = from.join(shellext::DLL_NAME);
                log::warn!("shell extension: {} is not there; not registered", missing.display());
                ShellExt::NoDll(missing)
            }
        }
    } else {
        // Turned off on an update: what an earlier install registered goes.
        if shell_registered(l) {
            unregister_shell(l)?;
            delete_shell_dll(l);
        }
        ShellExt::Off
    };
    let un = l.uninstall_key();
    win::create_key(&un)
        .and_then(|k| k.set(SHELL_EXT_VALUE, &win::Value::Dword(u32::from(want))))
        .map_err(|e| reg_err(&un, e))?;

    if !l.test {
        // Also what makes Explorer pick up the shell extension's handlers.
        win::notify_associations_changed();
    }
    log::info!("installed {} into {}", VERSION, l.dir.display());
    Ok(Installed { exe, updated, shell_extension })
}

/// Whether shortcut `lnk` exists and starts `exe`.
#[cfg(windows)]
fn points_at(lnk: &Path, exe: &Path) -> bool {
    lnk.is_file() && win::read_shortcut(lnk).is_ok_and(|s| same_file(&s.target, exe))
}

/// The remembered shell extension choice of the installation in `l`.
#[cfg(windows)]
fn shell_choice(l: &Layout) -> bool {
    let v = win::open_key(&l.uninstall_key()).ok().flatten().and_then(|k| k.get(SHELL_EXT_VALUE).ok().flatten());
    matches!(v, Some(win::Value::Dword(1)))
}

/// Whether the shell extension's classes are registered in `l`.
#[cfg(windows)]
fn shell_registered(l: &Layout) -> bool {
    win::open_key(&l.classes(&format!(r"CLSID\{}", shellext::THUMBNAIL_CLSID))).ok().flatten().is_some()
}

/// Copies `pdfrust_shell.dll` from `from` into `dir` (a loaded one is
/// renamed aside, as a running program is); its path there, or `None` when
/// neither `from` nor `dir` has it.
fn copy_shell_dll(from: &Path, dir: &Path) -> Result<Option<PathBuf>, String> {
    let (src, target) = (from.join(shellext::DLL_NAME), dir.join(shellext::DLL_NAME));
    let err = |e: std::io::Error| fill(text::ERR_COPY.get(), &[&target.display().to_string(), &e.to_string()]);
    // Leftovers of earlier updates.
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if is_shell_file(&name) && !name.eq_ignore_ascii_case(shellext::DLL_NAME) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    if !src.is_file() {
        // Updating from a program without the DLL next to it: the
        // installed DLL, if any, stays in use.
        return Ok(target.is_file().then_some(target));
    }
    if target.exists() && same_file(&src, &target) {
        return Ok(Some(target));
    }
    std::fs::create_dir_all(dir).map_err(err)?;
    let new = dir.join(format!("{}.new", shellext::DLL_NAME));
    if let Err(e) = std::fs::copy(&src, &new) {
        let _ = std::fs::remove_file(&new);
        return Err(err(e));
    }
    replace_file(&new, &target, dir, shellext::DLL_NAME).map_err(err)?;
    Ok(Some(target))
}

/// Writes the shell extension's registry entries for `dll`. A `.pdf`
/// `ShellEx` slot that points at another class keeps its value below the
/// uninstall key first (once: an update does not save Velor's own).
#[cfg(windows)]
fn register_shell(l: &Layout, dll: &Path) -> Result<(), String> {
    let saved = format!(r"{}\{SAVED_SHELLEX}", l.uninstall_key());
    for e in shellext::entries(dll) {
        let key = l.key(&e.key);
        let (value, ours) = match &e.data {
            shellext::RegData::Sz(s) => (win::Value::Str(s.clone()), s.clone()),
            shellext::RegData::ExpandSz(s) => (win::Value::ExpandStr(s.clone()), s.clone()),
        };
        if e.name.is_none() && e.key.contains(r"\ShellEx\{") {
            let prev = win::open_key(&key).map_err(|x| reg_err(&key, x))?.and_then(|k| k.get("").ok().flatten());
            if let Some(win::Value::Str(prev) | win::Value::ExpandStr(prev)) = prev {
                if !prev.trim().is_empty() && !prev.trim().eq_ignore_ascii_case(&ours) {
                    let sk = win::create_key(&saved).map_err(|x| reg_err(&saved, x))?;
                    if sk.get(&e.key).ok().flatten().is_none() {
                        sk.set(&e.key, &win::Value::Str(prev)).map_err(|x| reg_err(&saved, x))?;
                    }
                }
            }
        }
        let k = win::create_key(&key).map_err(|x| reg_err(&key, x))?;
        k.set(e.name.as_deref().unwrap_or(""), &value).map_err(|x| reg_err(&key, x))?;
    }
    Ok(())
}

/// Removes the shell extension's registry entries (whatever installed
/// them; missing ones are fine), putting back the `.pdf` slots' saved
/// values where the slots still pointed at Velor.
#[cfg(windows)]
fn unregister_shell(l: &Layout) -> Result<(), String> {
    let rm_err = |key: &str, e: std::io::Error| fill(text::ERR_REGISTRY_REMOVE.get(), &[&format!(r"HKEY_CURRENT_USER\{key}"), &e.to_string()]);
    let saved_key = format!(r"{}\{SAVED_SHELLEX}", l.uninstall_key());
    let saved = win::open_key(&saved_key).map_err(|e| rm_err(&saved_key, e))?;
    for r in shellext::removal() {
        match r {
            shellext::RegKey::Tree(rel) => {
                let key = l.key(&rel);
                win::delete_tree(&key).map_err(|e| rm_err(&key, e))?;
            }
            shellext::RegKey::TreeIfDefault { key: rel, expected } => {
                let key = l.key(&rel);
                let current = win::open_key(&key).map_err(|e| rm_err(&key, e))?.and_then(|k| k.get("").ok().flatten());
                let ours = matches!(&current, Some(win::Value::Str(v) | win::Value::ExpandStr(v)) if v.trim().eq_ignore_ascii_case(&expected));
                if !ours {
                    continue;
                }
                win::delete_tree(&key).map_err(|e| rm_err(&key, e))?;
                let prev = saved.as_ref().and_then(|s| s.get(&rel).ok().flatten());
                if let Some(win::Value::Str(prev)) = prev {
                    let k = win::create_key(&key).map_err(|e| reg_err(&key, e))?;
                    k.set("", &win::Value::Str(prev)).map_err(|e| reg_err(&key, e))?;
                }
            }
            shellext::RegKey::Value { key: rel, name } => {
                let key = l.key(&rel);
                if let Some(k) = win::open_key(&key).map_err(|e| rm_err(&key, e))? {
                    k.delete_value(&name).map_err(|e| rm_err(&key, e))?;
                }
            }
        }
    }
    drop(saved);
    win::delete_tree(&saved_key).map_err(|e| rm_err(&saved_key, e))?;
    for rel in [r"Software\Classes\.pdf\ShellEx", r"Software\Classes\SystemFileAssociations\.pdf\ShellEx", r"Software\Classes\SystemFileAssociations\.pdf"] {
        let key = l.key(rel);
        win::delete_if_empty(&key).map_err(|e| rm_err(&key, e))?;
    }
    Ok(())
}

/// Deletes the shell extension's DLL (and the copies updates left) from
/// the program folder; one that is loaded is deleted in place as a
/// running program file is. The files that stay.
#[cfg(windows)]
fn delete_shell_dll(l: &Layout) -> Vec<PathBuf> {
    let mut left = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&l.dir) {
        for e in rd.flatten() {
            if !is_shell_file(&e.file_name().to_string_lossy()) {
                continue;
            }
            let p = e.path();
            if std::fs::remove_file(&p).is_err() && win::delete_running(&p).is_err() && p.exists() {
                left.push(p);
            }
        }
    }
    left
}

#[cfg(not(windows))]
pub fn install(_l: &Layout, _o: &Options) -> Result<Installed, String> {
    Err(text::ERR_ONLY_WINDOWS.get().to_owned())
}

/// What is installed in `l`.
pub fn status(l: &Layout) -> Status {
    let program = l.exe().is_file();
    #[cfg(windows)]
    {
        let registered = win::open_key(&l.key(r"Software\RegisteredApplications"))
            .ok()
            .flatten()
            .and_then(|k| k.get(APP_NAME).ok().flatten())
            .is_some();
        let version = win::open_key(&l.uninstall_key()).ok().flatten().and_then(|k| match k.get("DisplayVersion") {
            Ok(Some(win::Value::Str(v))) => Some(v),
            _ => None,
        });
        let shell_extension = shell_choice(l);
        Status { program, registered, version, shell_extension }
    }
    #[cfg(not(windows))]
    {
        Status { program, ..Default::default() }
    }
}

/// What [`uninstall`] could not do itself.
#[derive(Debug, Clone, Default)]
pub struct Removed {
    /// The running program file, which a helper has to delete after this
    /// process ends (see [`finish_later`]).
    pub running_exe: Option<PathBuf>,
    /// Files that could not be deleted (in use).
    pub left: Vec<PathBuf>,
}

/// Removes the installation in `l` and, if `remove_data`, the data folder.
#[cfg(windows)]
pub fn uninstall(l: &Layout, remove_data: bool) -> Result<Removed, String> {
    let mut out = Removed::default();
    for lnk in [l.start_menu_shortcut(), l.desktop_shortcut()] {
        if std::fs::remove_file(&lnk).is_err() && lnk.exists() {
            out.left.push(lnk);
        }
    }

    let rm_err = |key: &str, e: std::io::Error| fill(text::ERR_REGISTRY_REMOVE.get(), &[&format!(r"HKEY_CURRENT_USER\{key}"), &e.to_string()]);
    // The shell extension first, however it was installed (its saved
    // `.pdf` slot values live in the uninstall key, which goes next).
    unregister_shell(l)?;
    for key in owned_keys(l) {
        win::delete_tree(&key).map_err(|e| rm_err(&key, e))?;
    }
    for (key, name) in shared_values(l) {
        if let Some(k) = win::open_key(&key).map_err(|e| rm_err(&key, e))? {
            k.delete_value(name).map_err(|e| rm_err(&key, e))?;
        }
    }
    for key in prune_keys(l) {
        win::delete_if_empty(&key).map_err(|e| rm_err(&key, e))?;
    }

    if remove_data {
        if let Some(d) = &l.data {
            remove_data_dir(d);
        }
    }

    let me = std::env::current_exe().ok();
    if let Ok(rd) = std::fs::read_dir(&l.dir) {
        for e in rd.flatten() {
            let (path, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
            if !is_program_file(&name) && !legal::is_legal_file(&name) {
                continue;
            }
            if me.as_deref().is_some_and(|m| same_file(m, &path)) {
                out.running_exe = Some(path);
            } else if std::fs::remove_file(&path).is_err() {
                out.left.push(path);
            }
        }
    }
    if !l.test {
        win::notify_associations_changed();
    }
    // The shell extension's DLL last: Explorer has been told its handlers
    // are gone, but `prevhost.exe` or the thumbnail host may still have it
    // loaded (then it is deleted in place, as a running program is).
    out.left.extend(delete_shell_dll(l));
    // Only when empty: files someone else put there stay.
    let _ = std::fs::remove_dir(&l.dir);
    Ok(out)
}

#[cfg(not(windows))]
pub fn uninstall(_l: &Layout, _remove_data: bool) -> Result<Removed, String> {
    Err(text::ERR_ONLY_WINDOWS.get().to_owned())
}

/// Deletes the per-user data. The usual folder (`...\Velor`) goes whole;
/// a folder chosen with `PDFRUST_CACHE_DIR` loses only Velor's files.
fn remove_data_dir(d: &Path) {
    if d.file_name().is_some_and(|n| n.eq_ignore_ascii_case(crate::previews::DATA_FOLDER)) {
        let _ = std::fs::remove_dir_all(d);
        return;
    }
    for f in ["previews", "shaders"] {
        let _ = std::fs::remove_dir_all(d.join(f));
    }
    for f in ["recent.txt", "backend.txt", "starting.txt", "settings.txt"] {
        let _ = std::fs::remove_file(d.join(f));
    }
    // The logs and crash dumps of earlier starts too.
    if let Ok(rd) = std::fs::read_dir(d) {
        for e in rd.flatten() {
            if is_data_file(&e.file_name().to_string_lossy()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let _ = std::fs::remove_dir(d);
}

/// `pdfrust.log`, `pdfrust.2.log`, `pdfrust-crash.dmp`, `pdfrust-crash.1.dmp`
/// (see `startup.rs`), and the temporary files of the settings and the
/// recent list.
fn is_data_file(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let numbered = |stem: &str, ext: &str| {
        n.strip_prefix(stem).and_then(|r| r.strip_suffix(ext)).is_some_and(|mid| mid.is_empty() || mid.strip_prefix('.').is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())))
    };
    numbered("pdfrust", ".log") || numbered("pdfrust-crash", ".dmp") || ((n.starts_with("recent.tmp") || n.starts_with("settings.tmp")) && n.len() < 32)
}

/// The running program `exe` is to be deleted: at once, in place (its data
/// stream renamed aside, then the file deleted, see `win::delete_running`),
/// and the folder with it. Only if that fails: a copy of it in `%TEMP%`
/// waits for this process to end, deletes the files, and then itself in
/// the same way.
#[cfg(windows)]
pub fn finish_later(l: &Layout, exe: &Path) -> Result<(), String> {
    let _ = std::fs::create_dir_all(&l.temp);
    // Out of the folder that goes.
    let _ = std::env::set_current_dir(&l.temp);
    match win::delete_running(exe) {
        Ok(()) => {
            // (Empty now, unless the file system deletes only at exit.)
            let _ = std::fs::remove_dir(&l.dir);
            return Ok(());
        }
        Err(e) => log::warn!("could not delete the running {} in place: {e}", exe.display()),
    }
    let pid = std::process::id().to_string();
    let helper = l.temp.join(format!("pdfrust-uninstall-{pid}.exe"));
    let r = std::fs::copy(exe, &helper).map_err(|e| e.to_string()).and_then(|_| {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new(&helper)
            .args(["--uninstall-finish", &pid])
            .current_dir(&l.temp)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    });
    match r {
        Ok(_) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&helper);
            // Last resort (works for administrators only).
            win::delete_at_reboot(exe);
            win::delete_at_reboot(&l.dir);
            Err(e)
        }
    }
}

/// The helper's part (`--uninstall-finish <pid>`): wait for process `pid`,
/// then delete the program folder's Velor files and the folder.
#[cfg(windows)]
fn finish(pid: u32) -> i32 {
    let Ok(l) = Layout::current() else { return 1 };
    // Only the copy `finish_later` made does this (the option is internal;
    // started any other way it must not delete anything).
    let helper = std::env::current_exe().ok().filter(|me| {
        let name = me.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        name.starts_with("pdfrust-uninstall-") && me.parent().is_some_and(|d| same_file(d, &l.temp))
    });
    if helper.is_none() {
        return 64;
    }
    win::wait_for_exit(pid, Duration::from_secs(600));
    for _ in 0..80 {
        if let Ok(rd) = std::fs::read_dir(&l.dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if is_program_file(&name) || is_shell_file(&name) || legal::is_legal_file(&name) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        let _ = std::fs::remove_dir(&l.dir);
        if !l.exe().exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let done = !l.exe().exists();
    if !done {
        win::delete_at_reboot(&l.exe());
    }
    // This copy deletes its own file the same way (no other process).
    if let Ok(me) = std::env::current_exe() {
        if win::delete_running(&me).is_err() {
            win::delete_at_reboot(&me);
        }
    }
    if done {
        0
    } else {
        1
    }
}

/// Whether installing the program file `source` can set up the Explorer
/// shell extension: its DLL is next to `source`, or already in the program
/// folder (an update then keeps using that one, see `copy_shell_dll`).
pub fn shell_dll_available(l: &Layout, source: &Path) -> bool {
    source.parent().is_some_and(|d| d.join(shellext::DLL_NAME).is_file()) || l.dir.join(shellext::DLL_NAME).is_file()
}

/// Starts the installed program `exe` without a document, in its own
/// folder and without this process's console (the Setup wizard's "Launch
/// installed Velor"; this copy closes next).
pub fn launch(exe: &Path) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let dir = exe.parent().unwrap_or(Path::new("."));
    Command::new(exe)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Opens the Settings page where the user makes Velor the default PDF app.
pub fn open_default_apps(l: &Layout) -> Result<(), String> {
    if l.test {
        println!("(test) would open {SETTINGS_URI}");
        return Ok(());
    }
    #[cfg(windows)]
    {
        win::shell_open(SETTINGS_URI, None).or_else(|_| win::shell_open(SETTINGS_URI_FALLBACK, None)).map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        Err(text::ERR_ONLY_WINDOWS.get().to_owned())
    }
}

/// Shows `file` selected in an Explorer window (or the folder `dir`).
pub fn reveal(file: Option<&Path>, dir: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        match file.filter(|f| f.exists()) {
            Some(f) => win::shell_open("explorer.exe", Some(&format!("/select,\"{}\"", f.display()))),
            None => win::shell_open(&dir.display().to_string(), None),
        }
        .map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = (file, dir);
        Err(text::ERR_ONLY_WINDOWS.get().to_owned())
    }
}

// --------------------------------------------------------------- command line

/// Handles `--install`, `--uninstall` and `--uninstall-finish`; `None` when
/// the command line has none of them (a normal start).
pub fn command_line() -> Option<i32> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let is = |a: &OsString, s: &str| a.to_str() == Some(s);
    let mode = args.iter().find(|a| is(a, "--install") || is(a, "--uninstall") || is(a, "--uninstall-finish"))?;
    let mode = mode.to_str().unwrap_or_default().to_owned();
    // Message boxes and what Windows shows (file type, description) in the
    // interface language: the setting, else the Windows display language.
    crate::settings::init(true, None, None);
    Some(run(&mode, &args))
}

fn run(mode: &str, args: &[OsString]) -> i32 {
    if mode == "--uninstall-finish" {
        let pid = args.iter().skip_while(|a| a.to_str() != Some(mode)).nth(1).and_then(|p| p.to_str()?.parse().ok());
        #[cfg(windows)]
        return pid.map_or(64, finish);
        #[cfg(not(windows))]
        return pid.map_or(64, |_: u32| 1);
    }
    let (mut quiet, mut desktop, mut data, mut shell) = (false, false, None, None);
    for a in args {
        match a.to_str() {
            Some("--install") | Some("--uninstall") => {}
            Some("--quiet") => quiet = true,
            Some("--desktop-shortcut") if mode == "--install" => desktop = true,
            Some("--shell-extension") if mode == "--install" => shell = Some(true),
            Some("--no-shell-extension") if mode == "--install" => shell = Some(false),
            Some("--remove-data") if mode == "--uninstall" => data = Some(true),
            Some("--keep-data") if mode == "--uninstall" => data = Some(false),
            Some("-h") | Some("--help") => {
                print!("{}", text::USAGE);
                return 0;
            }
            _ => {
                eprintln!("error: unexpected argument {a:?}\n\n{}", text::USAGE);
                return 64;
            }
        }
    }
    let layout = match Layout::current() {
        Ok(l) => l,
        Err(e) => {
            report(quiet, &e, true);
            return 1;
        }
    };
    if mode == "--install" {
        cli_install(&layout, quiet, desktop, shell)
    } else {
        cli_uninstall(&layout, quiet, data)
    }
}

/// A message: a box when not `quiet`, standard error / output always.
fn report(quiet: bool, text: &str, error: bool) {
    if error {
        eprintln!("{text}");
    } else {
        println!("{text}");
    }
    #[cfg(windows)]
    if !quiet {
        win::message(text, win::Buttons::Ok, if error { win::Icon::Error } else { win::Icon::Info });
    }
    #[cfg(not(windows))]
    let _ = quiet;
}

#[cfg(windows)]
fn ask(text: &str, buttons: win::Buttons) -> win::Answer {
    win::message(text, buttons, win::Icon::Question)
}

#[cfg(windows)]
fn cli_install(l: &Layout, quiet: bool, desktop: bool, shell_extension: Option<bool>) -> i32 {
    let source = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            report(quiet, &fill(text::MB_INSTALL_FAILED.get(), &[&e.to_string()]), true);
            return 1;
        }
    };
    let running = running_copies(l);
    if !running.is_empty() {
        if !quiet && win::message(text::MB_CLOSE_TO_UPDATE.get(), win::Buttons::OkCancel, win::Icon::Warning) != win::Answer::Ok {
            return 2;
        }
        // (If one does not close, its file is renamed aside.)
        close_copies(&running, Duration::from_secs(10));
    }
    match install(l, &Options { source, desktop_shortcut: desktop, shell_extension }) {
        Ok(i) => {
            println!("{} {}", if i.updated { "updated" } else { "installed" }, i.exe.display());
            if let ShellExt::NoDll(dll) = &i.shell_extension {
                report(quiet, &fill(text::INSTALLED_NO_DLL.get(), &[&dll.display().to_string()]), true);
            }
            if !quiet && ask(&fill(text::MB_INSTALLED.get(), &[VERSION]), win::Buttons::YesNo) == win::Answer::Yes {
                if let Err(e) = open_default_apps(l) {
                    report(quiet, &fill(text::DEFAULT_FAILED.get(), &[&e]), true);
                }
            }
            0
        }
        Err(e) => {
            report(quiet, &fill(text::MB_INSTALL_FAILED.get(), &[&e]), true);
            1
        }
    }
}

#[cfg(windows)]
fn cli_uninstall(l: &Layout, quiet: bool, data: Option<bool>) -> i32 {
    if !status(l).installed() && !l.start_menu_shortcut().exists() {
        report(quiet, text::MB_NOT_INSTALLED.get(), true);
        return 1;
    }
    let running = running_copies(l);
    if !running.is_empty() {
        if !quiet && win::message(text::MB_CLOSE_TO_UNINSTALL.get(), win::Buttons::OkCancel, win::Icon::Warning) != win::Answer::Ok {
            return 2;
        }
        close_copies(&running, Duration::from_secs(10));
    }
    let data_dir = l.data.as_ref().filter(|d| d.exists());
    let remove_data = match (data, data_dir) {
        (Some(d), _) => d,
        (None, _) if quiet => false,
        (None, Some(d)) => match ask(&fill(text::MB_UNINSTALL_ASK.get(), &[&d.display().to_string()]), win::Buttons::YesNoCancel) {
            win::Answer::Yes => true,
            win::Answer::No => false,
            _ => return 2,
        },
        (None, None) => {
            if ask(text::MB_UNINSTALL_CONFIRM.get(), win::Buttons::OkCancel) != win::Answer::Ok {
                return 2;
            }
            false
        }
    };
    let removed = match uninstall(l, remove_data) {
        Ok(r) => r,
        Err(e) => {
            report(quiet, &fill(text::MB_UNINSTALL_FAILED.get(), &[&e]), true);
            return 1;
        }
    };
    if removed.left.is_empty() {
        report(quiet, text::MB_UNINSTALLED.get(), false);
    } else {
        let list: Vec<String> = removed.left.iter().map(|p| p.display().to_string()).collect();
        report(quiet, &fill(text::MB_UNINSTALLED_LEFT.get(), &[&list.join("\n")]), false);
    }
    // After the message: the helper waits for this process to end.
    if let Some(exe) = removed.running_exe {
        if let Err(e) = finish_later(l, &exe) {
            report(quiet, &fill(text::MB_UNINSTALL_FAILED.get(), &[&e]), true);
            return 1;
        }
    }
    0
}

#[cfg(not(windows))]
fn cli_install(_l: &Layout, quiet: bool, _desktop: bool, _shell: Option<bool>) -> i32 {
    report(quiet, text::ERR_ONLY_WINDOWS.get(), true);
    1
}

#[cfg(not(windows))]
fn cli_uninstall(_l: &Layout, quiet: bool, _data: Option<bool>) -> i32 {
    report(quiet, text::ERR_ONLY_WINDOWS.get(), true);
    1
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A scratch root and test registry key, removed when dropped.
    struct Scratch {
        root: PathBuf,
        key: String,
    }

    impl Scratch {
        fn new(name: &str) -> Scratch {
            static N: AtomicU32 = AtomicU32::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let id = format!("{name}-{}-{n}", std::process::id());
            let root = std::env::temp_dir().join(format!("pdfrust-install-test-{id}"));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Scratch { root, key: format!("unit-{id}") }
        }
        fn layout(&self) -> Layout {
            Layout::test(&self.root, &self.key)
        }
        /// A stand-in for the program file.
        fn source(&self, content: &[u8]) -> PathBuf {
            let d = self.root.join("Downloads");
            std::fs::create_dir_all(&d).unwrap();
            let p = d.join(EXE_NAME);
            std::fs::write(&p, content).unwrap();
            p
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = win::delete_tree(&format!(r"{TEST_KEY_PARENT}\{}", self.key));
            let _ = win::delete_if_empty(TEST_KEY_PARENT);
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn get(key: &str, name: &str) -> Option<win::Value> {
        win::open_key(key).unwrap().and_then(|k| k.get(name).unwrap())
    }

    fn key_exists(key: &str) -> bool {
        win::open_key(key).unwrap().is_some()
    }

    fn assert_installed(l: &Layout, content: &[u8], desktop: bool) {
        let exe = l.exe();
        assert_eq!(std::fs::read(&exe).unwrap(), content, "program file");
        let s = win::read_shortcut(&l.start_menu_shortcut()).expect("start menu shortcut");
        assert_eq!(path_key(&s.target), path_key(&exe));
        assert_eq!(path_key(&s.working_dir), path_key(&l.dir));
        assert_eq!(path_key(&s.icon), path_key(&exe));
        assert_eq!(s.icon_index, 0);
        assert_eq!(s.description, text::SHORTCUT_DESCRIPTION.get());
        assert_eq!(s.arguments, "");
        assert_eq!(l.desktop_shortcut().exists(), desktop, "desktop shortcut");
        if desktop {
            assert_eq!(path_key(&win::read_shortcut(&l.desktop_shortcut()).unwrap().target), path_key(&exe));
        }
        // Every value, as written.
        let size_kb = (content.len() as u64).div_ceil(1024) as u32;
        let values = registry_values(l, &exe, size_kb);
        assert_eq!(values.len(), 28);
        for rv in &values {
            assert_eq!(get(&rv.key, rv.name), Some(to_win(&rv.value)), "{} / {:?}", rv.key, rv.name);
        }
        // And the ones Windows reads, spelled out.
        let e = exe.display().to_string();
        let cmd = Some(win::Value::Str(format!("\"{e}\" \"%1\"")));
        assert_eq!(get(&l.classes(r"Velor.Document\shell\open\command"), ""), cmd);
        assert_eq!(get(&l.classes(r"Applications\Velor.exe\shell\open\command"), ""), cmd);
        assert_eq!(get(&l.classes(r"Velor.Document\DefaultIcon"), ""), Some(win::Value::Str(format!("\"{e}\",0"))));
        assert_eq!(get(&l.classes(r".pdf\OpenWithProgids"), "Velor.Document"), Some(win::Value::None));
        assert_eq!(get(&l.classes(r"Applications\Velor.exe\SupportedTypes"), ".pdf"), Some(win::Value::Str(String::new())));
        let caps = format!(r"{}Software\Velor\Capabilities", l.reg);
        assert_eq!(get(&l.key(r"Software\RegisteredApplications"), "Velor"), Some(win::Value::Str(caps.clone())));
        assert_eq!(get(&format!(r"{caps}\FileAssociations"), ".pdf"), Some(win::Value::Str("Velor.Document".into())));
        let un = format!(r"{}Software\Microsoft\Windows\CurrentVersion\Uninstall\Velor", l.reg);
        assert_eq!(get(&un, "UninstallString"), Some(win::Value::Str(format!("\"{e}\" --uninstall"))));
        assert_eq!(get(&un, "Publisher"), Some(win::Value::Str("Velor".into())));
        assert_eq!(get(&un, "DisplayVersion"), Some(win::Value::Str(VERSION.into())));
        assert_eq!(get(&un, "InstallLocation"), Some(win::Value::Str(l.dir.display().to_string())));
        assert_eq!(get(&un, "EstimatedSize"), Some(win::Value::Dword(size_kb)));
        assert_eq!(get(&un, "NoModify"), Some(win::Value::Dword(1)));
        assert_eq!(get(&un, "NoRepair"), Some(win::Value::Dword(1)));
        let st = status(l);
        assert!(st.program && st.registered && st.installed());
        assert_eq!(st.version.as_deref(), Some(VERSION));
        for (name, text) in legal::files() {
            assert_eq!(std::fs::read_to_string(l.dir.join(name)).unwrap(), text, "{name} next to the program");
        }
    }

    fn assert_removed(l: &Layout) {
        assert!(!l.exe().exists(), "program file");
        assert!(!l.dir.exists(), "program folder");
        assert!(!l.start_menu_shortcut().exists());
        assert!(!l.desktop_shortcut().exists());
        for k in owned_keys(l) {
            assert!(!key_exists(&k), "{k}");
        }
        for (k, name) in shared_values(l) {
            assert_eq!(get(&k, name), None, "{k} / {name}");
        }
        assert!(!key_exists(&l.key(r"Software\Velor")));
        assert_eq!(status(l), Status::default());
    }

    #[test]
    fn install_update_uninstall_in_test_roots() {
        let s = Scratch::new("full");
        let l = s.layout();
        assert!(l.reg.starts_with(r"Software\PDFRUST-InstallTest\unit-"), "{}", l.reg);
        // Another program's entries, which must survive.
        win::create_key(&l.classes(r".pdf\OpenWithProgids")).unwrap().set("Other.Document", &win::Value::None).unwrap();
        win::create_key(&l.key(r"Software\RegisteredApplications"))
            .unwrap()
            .set("Other", &win::Value::Str("Software\\Other\\Capabilities".into()))
            .unwrap();
        // Data of earlier runs.
        let data = l.data.clone().unwrap();
        std::fs::create_dir_all(data.join("previews")).unwrap();
        std::fs::create_dir_all(data.join("shaders")).unwrap();
        std::fs::write(data.join("recent.txt"), "0\tC:\\a.pdf\n").unwrap();

        assert_eq!(status(&l), Status::default());
        let first = b"MZ first version".to_vec();
        let i = install(&l, &Options { source: s.source(&first), desktop_shortcut: true, shell_extension: None }).unwrap();
        assert!(!i.updated);
        assert_installed(&l, &first, true);

        // Installing over it replaces the program and keeps the desktop
        // shortcut made the first time.
        let second = vec![7u8; 5000];
        let i = install(&l, &Options { source: s.source(&second), desktop_shortcut: false, shell_extension: None }).unwrap();
        assert!(i.updated);
        assert_installed(&l, &second, true);
        // Installing the installed program onto itself changes nothing.
        let i = install(&l, &Options { source: l.exe(), desktop_shortcut: true, shell_extension: None }).unwrap();
        assert!(i.updated);
        assert_installed(&l, &second, true);

        // Keeping the data.
        let r = uninstall(&l, false).unwrap();
        assert!(r.running_exe.is_none() && r.left.is_empty(), "{r:?}");
        assert_removed(&l);
        assert!(data.join("recent.txt").exists() && data.join("previews").exists(), "data kept");
        assert_eq!(get(&l.classes(r".pdf\OpenWithProgids"), "Other.Document"), Some(win::Value::None));
        assert!(get(&l.key(r"Software\RegisteredApplications"), "Other").is_some());

        // Again, now deleting the data; without other programs' entries the
        // `.pdf` keys go too.
        win::delete_tree(&l.classes(".pdf")).unwrap();
        install(&l, &Options { source: s.source(&first), desktop_shortcut: false, shell_extension: None }).unwrap();
        assert_installed(&l, &first, false);
        uninstall(&l, true).unwrap();
        assert_removed(&l);
        assert!(!key_exists(&l.classes(".pdf")));
        assert!(!data.exists(), "data removed");
    }

    #[test]
    fn a_running_program_file_is_replaced_by_renaming_it() {
        let s = Scratch::new("running");
        let l = s.layout();
        // A program that runs for a while without a window, installed as
        // if it were Velor.
        let ping = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\PING.EXE");
        let ping_bytes = std::fs::read(&ping).unwrap();
        install(&l, &Options { source: s.source(&ping_bytes), desktop_shortcut: false, shell_extension: None }).unwrap();
        use std::os::windows::process::CommandExt;
        let mut child = std::process::Command::new(l.exe())
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .unwrap();
        assert_eq!(running_copies(&l), vec![child.id()]);
        assert!(std::fs::remove_file(l.exe()).is_err(), "a running program file cannot be deleted");

        let new = b"MZ new".to_vec();
        let i = install(&l, &Options { source: s.source(&new), desktop_shortcut: false, shell_extension: None }).unwrap();
        assert!(i.updated);
        assert_eq!(std::fs::read(l.exe()).unwrap(), new);
        let aside: Vec<String> = std::fs::read_dir(&l.dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(aside.iter().any(|n| n.starts_with("Velor.exe.old-")), "{aside:?}");
        assert!(running_copies(&l).is_empty(), "the running file is no longer the installed one");

        let _ = child.kill();
        let _ = child.wait();
        // Uninstalling takes the renamed file too.
        let r = uninstall(&l, false).unwrap();
        assert!(r.left.is_empty(), "{r:?}");
        assert_removed(&l);
    }

    /// The opt-in Explorer shell extension in the test roots: off by
    /// default, skipped without the DLL, registered with it (another app's
    /// `.pdf` slots saved first), kept by an update, turned off again, and
    /// removed by uninstalling, which gives the saved slots back.
    #[test]
    fn shell_extension_is_opt_in_and_gives_the_slots_back() {
        use shellext::{PREVIEW_CLSID, PREVIEW_HANDLERS, PREVIEW_SHELLEX, THUMBNAIL_CLSID, THUMBNAIL_SHELLEX};
        const EDGE_THUMB: &str = "{11111111-2222-3333-4444-555555555555}";
        const EDGE_PREVIEW: &str = "{66666666-7777-8888-9999-AAAAAAAAAAAA}";
        let s = Scratch::new("shellext");
        let l = s.layout();
        let slot = |parent: &str, which: &str| l.classes(&format!(r"{parent}\ShellEx\{which}"));
        let default = |key: &str| get(key, "");
        let str_of = |v: &str| Some(win::Value::Str(v.to_owned()));
        // Another app's handlers and preview list entry.
        win::create_key(&slot(".pdf", THUMBNAIL_SHELLEX)).unwrap().set("", &win::Value::Str(EDGE_THUMB.into())).unwrap();
        win::create_key(&slot(r"SystemFileAssociations\.pdf", PREVIEW_SHELLEX)).unwrap().set("", &win::Value::Str(EDGE_PREVIEW.into())).unwrap();
        win::create_key(&l.key(PREVIEW_HANDLERS)).unwrap().set(EDGE_PREVIEW, &win::Value::Str("Edge".into())).unwrap();
        let clsid_key = l.classes(&format!(r"CLSID\{THUMBNAIL_CLSID}"));

        // Off by default.
        let source = s.source(b"MZ program");
        let i = install(&l, &Options { source: source.clone(), desktop_shortcut: true, shell_extension: None }).unwrap();
        assert_eq!(i.shell_extension, ShellExt::Off);
        assert!(!key_exists(&clsid_key) && !l.dir.join(shellext::DLL_NAME).exists());
        assert_eq!(default(&slot(".pdf", THUMBNAIL_SHELLEX)), str_of(EDGE_THUMB));
        assert!(!status(&l).shell_extension);
        // The shortcuts carry the AppUserModelID; an update rewrites the
        // desktop one too although it is not asked for again.
        assert_eq!(win::read_app_id(&l.start_menu_shortcut()).unwrap().as_deref(), Some(crate::startup::APP_USER_MODEL_ID));
        std::fs::remove_file(l.desktop_shortcut()).unwrap();
        win::write_shortcut(&l.desktop_shortcut(), &win::Shortcut {
            target: l.exe(),
            arguments: String::new(),
            working_dir: l.dir.clone(),
            description: "old".into(),
            icon: l.exe(),
            icon_index: 0,
        })
        .unwrap();

        // Asked for, without the DLL next to the program: nothing registered.
        let i = install(&l, &Options { source: source.clone(), desktop_shortcut: false, shell_extension: Some(true) }).unwrap();
        assert_eq!(i.shell_extension, ShellExt::NoDll(source.parent().unwrap().join(shellext::DLL_NAME)));
        assert!(!key_exists(&clsid_key));
        assert_eq!(win::read_shortcut(&l.desktop_shortcut()).unwrap().description, text::SHORTCUT_DESCRIPTION.get(), "rewritten");
        assert_eq!(win::read_app_id(&l.desktop_shortcut()).unwrap().as_deref(), Some(crate::startup::APP_USER_MODEL_ID));

        // With it: copied, registered, the other app's slots saved.
        std::fs::write(source.parent().unwrap().join(shellext::DLL_NAME), b"MZ dll one").unwrap();
        let i = install(&l, &Options { source: source.clone(), desktop_shortcut: false, shell_extension: None }).unwrap();
        assert_eq!(i.shell_extension, ShellExt::Registered, "the remembered choice");
        let dll = l.dir.join(shellext::DLL_NAME);
        assert_eq!(std::fs::read(&dll).unwrap(), b"MZ dll one");
        for e in shellext::entries(&dll) {
            let want = match e.data {
                shellext::RegData::Sz(v) => win::Value::Str(v),
                shellext::RegData::ExpandSz(v) => win::Value::ExpandStr(v),
            };
            assert_eq!(get(&l.key(&e.key), e.name.as_deref().unwrap_or("")), Some(want), "{} / {:?}", e.key, e.name);
        }
        let saved = format!(r"{}\{SAVED_SHELLEX}", l.uninstall_key());
        let rel = |parent: &str, which: &str| format!(r"Software\Classes\{parent}\ShellEx\{which}");
        assert_eq!(get(&saved, &rel(".pdf", THUMBNAIL_SHELLEX)), str_of(EDGE_THUMB));
        assert_eq!(get(&saved, &rel(r"SystemFileAssociations\.pdf", PREVIEW_SHELLEX)), str_of(EDGE_PREVIEW));
        assert_eq!(win::open_key(&saved).unwrap().unwrap().counts().unwrap(), (0, 2), "only slots another class had");
        assert!(status(&l).shell_extension);

        // An update keeps it (and does not save Velor's own values).
        std::fs::write(source.parent().unwrap().join(shellext::DLL_NAME), b"MZ dll two").unwrap();
        let i = install(&l, &Options { source: source.clone(), desktop_shortcut: false, shell_extension: None }).unwrap();
        assert_eq!(i.shell_extension, ShellExt::Registered);
        assert_eq!(std::fs::read(&dll).unwrap(), b"MZ dll two");
        assert_eq!(get(&saved, &rel(".pdf", THUMBNAIL_SHELLEX)), str_of(EDGE_THUMB));

        // Turned off by an update: entries and DLL go, the slots come back.
        let i = install(&l, &Options { source: source.clone(), desktop_shortcut: false, shell_extension: Some(false) }).unwrap();
        assert_eq!(i.shell_extension, ShellExt::Off);
        assert!(!key_exists(&clsid_key) && !dll.exists() && !key_exists(&saved));
        assert_eq!(default(&slot(".pdf", THUMBNAIL_SHELLEX)), str_of(EDGE_THUMB));
        assert_eq!(default(&slot(r"SystemFileAssociations\.pdf", PREVIEW_SHELLEX)), str_of(EDGE_PREVIEW));
        assert!(!key_exists(&slot(".pdf", PREVIEW_SHELLEX)), "a slot nobody had before is removed");
        assert!(!status(&l).shell_extension);

        // On again; then a slot another app takes over meanwhile is left
        // alone by the uninstall, the others are given back.
        install(&l, &Options { source: source.clone(), desktop_shortcut: false, shell_extension: Some(true) }).unwrap();
        const LATER: &str = "{BBBBBBBB-CCCC-DDDD-EEEE-FFFFFFFFFFFF}";
        win::create_key(&slot("Velor.Document", PREVIEW_SHELLEX)).unwrap().set("", &win::Value::Str(LATER.into())).unwrap();
        win::create_key(&slot(".pdf", PREVIEW_SHELLEX)).unwrap().set("", &win::Value::Str(LATER.into())).unwrap();
        assert_eq!(default(&slot(r"SystemFileAssociations\.pdf", THUMBNAIL_SHELLEX)), str_of(THUMBNAIL_CLSID));
        let r = uninstall(&l, true).unwrap();
        assert!(r.left.is_empty(), "{r:?}");
        assert_removed(&l);
        assert!(!key_exists(&clsid_key) && !key_exists(&l.classes(&format!(r"CLSID\{PREVIEW_CLSID}"))));
        assert!(!key_exists(&l.classes(&format!(r"AppID\{}", shellext::PREVIEW_APPID))));
        assert_eq!(get(&l.key(PREVIEW_HANDLERS), PREVIEW_CLSID), None);
        assert_eq!(get(&l.key(PREVIEW_HANDLERS), EDGE_PREVIEW), str_of("Edge"), "other handlers stay");
        assert_eq!(default(&slot(".pdf", THUMBNAIL_SHELLEX)), str_of(EDGE_THUMB), "given back");
        assert_eq!(default(&slot(r"SystemFileAssociations\.pdf", PREVIEW_SHELLEX)), str_of(EDGE_PREVIEW), "given back");
        assert_eq!(default(&slot(".pdf", PREVIEW_SHELLEX)), str_of(LATER), "taken over since: left alone");
        assert!(!key_exists(&slot(r"SystemFileAssociations\.pdf", THUMBNAIL_SHELLEX)));
        assert!(!l.dir.exists());
    }

    /// Uninstalling removes the extension's entries however it was
    /// installed (here: registered by the DLL itself, with no remembered
    /// choice and nothing saved), case-insensitively, "not found" being fine.
    #[test]
    fn uninstall_always_removes_the_shell_extension() {
        let s = Scratch::new("shellext-always");
        let l = s.layout();
        install(&l, &Options { source: s.source(b"MZ"), desktop_shortcut: false, shell_extension: None }).unwrap();
        let dll = l.dir.join(shellext::DLL_NAME);
        std::fs::write(&dll, b"MZ dll").unwrap();
        for e in shellext::entries(&dll) {
            let v = match e.data {
                shellext::RegData::Sz(v) => win::Value::Str(v.to_lowercase()),
                shellext::RegData::ExpandSz(v) => win::Value::ExpandStr(v),
            };
            win::create_key(&l.key(&e.key)).unwrap().set(e.name.as_deref().unwrap_or(""), &v).unwrap();
        }
        let r = uninstall(&l, false).unwrap();
        assert!(r.left.is_empty(), "{r:?}");
        assert_removed(&l);
        for k in shellext::removal() {
            match k {
                shellext::RegKey::Tree(key) | shellext::RegKey::TreeIfDefault { key, .. } => assert!(!key_exists(&l.key(&key)), "{key}"),
                shellext::RegKey::Value { key, name } => assert_eq!(get(&l.key(&key), &name), None),
            }
        }
        assert!(!key_exists(&l.classes(r".pdf\ShellEx")) && !key_exists(&l.classes(r"SystemFileAssociations\.pdf")));
        // Nothing there at all: still fine.
        uninstall(&l, false).unwrap();
    }

    #[test]
    fn shell_files_are_recognised() {
        assert!(is_shell_file("pdfrust_shell.dll") && is_shell_file("PDFRUST_SHELL.DLL.old-2") && is_shell_file("pdfrust_shell.dll.new"));
        assert!(!is_shell_file("Velor.exe") && !is_program_file("pdfrust_shell.dll"));
    }

    #[test]
    fn test_layout_stays_inside_its_roots() {
        let l = Layout::test(Path::new(r"C:\scratch\x"), "k1");
        for p in [&l.dir, &l.start_menu, &l.desktop, &l.temp, l.data.as_ref().unwrap()] {
            assert!(p.starts_with(r"C:\scratch\x"), "{}", p.display());
        }
        assert!(l.test);
        for rv in registry_values(&l, &l.exe(), 1) {
            assert!(rv.key.starts_with(r"Software\PDFRUST-InstallTest\k1\Software\"), "{}", rv.key);
        }
        for k in owned_keys(&l).iter().chain(prune_keys(&l).iter()).chain(shared_values(&l).iter().map(|(k, _)| k)) {
            assert!(k.starts_with(r"Software\PDFRUST-InstallTest\k1\"), "{k}");
        }
        assert_ne!(key_for(Path::new(r"C:\a")), key_for(Path::new(r"C:\b")));
        assert_eq!(key_for(Path::new(r"C:\A")), key_for(Path::new(r"c:\a")));
    }

    /// Files only (no registry, no shortcuts).
    #[test]
    fn the_program_is_replaced_whole_or_not_at_all() {
        let root = std::env::temp_dir().join(format!("pdfrust-copy-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (src, dir) = (root.join("src"), root.join("Programs").join("Velor"));
        std::fs::create_dir_all(&src).unwrap();
        let source = src.join(EXE_NAME);
        std::fs::write(&source, b"MZ one").unwrap();
        assert!(!copy_program(&source, &dir).unwrap(), "a new installation");
        assert_eq!(std::fs::read(dir.join(EXE_NAME)).unwrap(), b"MZ one");
        std::fs::write(&source, b"MZ two").unwrap();
        assert!(copy_program(&source, &dir).unwrap(), "an update");
        assert_eq!(std::fs::read(dir.join(EXE_NAME)).unwrap(), b"MZ two");
        let names: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, [EXE_NAME], "no copies left over");
        // A source that cannot be read: the installed program stays.
        assert!(copy_program(&src.join("missing.exe"), &dir).is_err());
        assert_eq!(std::fs::read(dir.join(EXE_NAME)).unwrap(), b"MZ two");
        assert!(!dir.join(format!("{EXE_NAME}.new")).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn data_files_are_recognised() {
        for n in ["pdfrust.log", "pdfrust.1.log", "PDFRUST.3.LOG", "pdfrust-crash.dmp", "pdfrust-crash.2.dmp", "recent.tmp123", "settings.tmp9"] {
            assert!(is_data_file(n), "{n}");
        }
        for n in ["notes.txt", "pdfrust.x.log", "pdfrust..log", "pdfrust-crash.dmp.bak", "mine.log"] {
            assert!(!is_data_file(n), "{n}");
        }
    }

    #[test]
    fn dates_and_program_files() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_413), (2025, 11, 21));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(today().len(), 8);
        assert!(is_program_file("Velor.exe") && is_program_file("VELOR.EXE.old-3") && is_program_file("velor.exe.new") && !is_program_file("notes.txt"));
        // The binary Cargo builds is not the installed program file.
        assert!(!is_program_file("pdfrust.exe") && !is_program_file("Velor.exö"));
    }
}
