//! Starting up on machines the program has never run on: a log file, an
//! error message instead of a window that silently closes, and a fallback to
//! the other graphics API when the first one does not work.
//!
//! * **Log:** normal launches write the log to `pdfrust.log` in the data
//!   folder (`%LOCALAPPDATA%\Velor`, `PDFRUST_CACHE_DIR` moves it; also
//!   when the preview cache is off). The logs of the previous starts are kept
//!   as `pdfrust.1.log` .. `pdfrust.3.log`, so the log of a start that crashed
//!   survives the next one. It names the GPU, the graphics API and every
//!   error, and the paths of the documents opened, unless history is off
//!   (`--no-history`, `PDFRUST_NO_HISTORY=1`, "remember recent" unticked):
//!   then file paths are replaced by `<path>`.
//! * **Panics and crashes:** a panic is logged with its backtrace; a crash
//!   (access violation, stack overflow, ...) writes a minidump
//!   `pdfrust-crash.dmp` next to the log (the previous two kept as
//!   `pdfrust-crash.1.dmp`, `.2.dmp`), except when history is off.
//! * **Errors:** a start that fails, and a panic on the main or the raster
//!   thread, show a message box with the error and the log's path, offering
//!   to start again with the other graphics API.
//! * **Crashes:** a driver can take the process down without any error the
//!   program sees. A marker file (`starting.txt`) is written before the GPU is
//!   set up and removed once the first frame is on screen; if it is still
//!   there at the next start, that start uses the other API.
//!
//! The graphics API comes from `--backend`, else `WGPU_BACKEND`, else the
//! remembered choice (`backend.txt`), else wgpu's default. The automation
//! modes (`--screenshot`, `--bench-scroll`, `--quit-after`) use none of this:
//! no files, no dialogs.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use pdfrust_core::wgpu::Backends;

use crate::l10n::{texts, Text};

// The message boxes of a start that fails.
texts! { pub enum T {
    Stopped = "The program stopped because of an error:\n\n{0}", "Program se zaustavio zbog pogreške:\n\n{0}";
    Details = "\n\nDetails: {0}", "\n\nPojedinosti: {0}";
    DefaultApi = "the default graphics API", "zadanom grafičkom sučelju";
    // `{0}`: the message, `{1}`: the API used, `{2}`: the other API, `{3}`: the log line.
    AskOther = "Velor could not continue.\n\n{0}\n\nThis can be the graphics driver with {1}. Start again using {2}?{3}",
        "Velor ne može nastaviti s radom.\n\n{0}\n\nUzrok može biti upravljački program grafičke kartice uz {1}. Pokrenuti ponovno uz {2}?{3}";
    CannotContinue = "Velor could not continue.\n\n{0}{1}", "Velor ne može nastaviti s radom.\n\n{0}{1}";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

/// The graphics APIs worth trying (Vello needs compute shaders, which the GL
/// backend does not offer).
pub const APIS: [(&str, Backends); 2] = [("dx12", Backends::DX12), ("vulkan", Backends::VULKAN)];

pub fn api_name(b: Backends) -> &'static str {
    if b == Backends::DX12 {
        "dx12"
    } else if b == Backends::VULKAN {
        "vulkan"
    } else if b == Backends::GL {
        "gl"
    } else if b == Backends::METAL {
        "metal"
    } else {
        "default"
    }
}

pub fn parse_api(s: &str) -> Option<Backends> {
    match s.trim().to_ascii_lowercase().as_str() {
        "dx12" | "d3d12" | "directx" | "directx12" => Some(Backends::DX12),
        "vulkan" | "vk" => Some(Backends::VULKAN),
        "gl" | "opengl" => Some(Backends::GL),
        "metal" => Some(Backends::METAL),
        _ => None,
    }
}

/// What the program shows a person in front of it (not an automated run).
static INTERACTIVE: AtomicBool = AtomicBool::new(false);
/// The API this run uses, once known.
static API: Mutex<Option<Backends>> = Mutex::new(None);
/// A dialog has been shown (only the first error gets one).
static SHOWN: AtomicBool = AtomicBool::new(false);
static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
/// History is off (`--no-history`, `PDFRUST_NO_HISTORY`, or the setting):
/// the log names no files and no crash dump is written.
static HISTORY_OFF: AtomicBool = AtomicBool::new(false);

/// Logs of earlier starts kept besides the current one.
const KEEP_LOGS: usize = 3;

/// Directory of the log and the startup files (`None`: no files): the data
/// folder, also when the preview cache is switched off.
fn dir() -> Option<PathBuf> {
    DIR.get_or_init(|| {
        if !INTERACTIVE.load(Ordering::Relaxed) {
            return None;
        }
        let d = crate::previews::data_root()?;
        std::fs::create_dir_all(&d).ok()?;
        Some(d)
    })
    .clone()
}

pub fn log_path() -> Option<PathBuf> {
    dir().map(|d| d.join("pdfrust.log"))
}

/// Whether history is off: file paths are left out of the log, and neither
/// previews nor crash dumps are written.
pub fn history_off() -> bool {
    HISTORY_OFF.load(Ordering::Relaxed)
}

/// History was switched on or off: the command line at start, the setting
/// "remember recent documents" while running (`off` must already include
/// `--no-history`; `PDFRUST_NO_HISTORY` is added here).
pub fn set_history_off(off: bool) {
    let off = off || std::env::var_os("PDFRUST_NO_HISTORY").is_some_and(|v| !v.is_empty());
    HISTORY_OFF.store(off, Ordering::Relaxed);
}

/// `stem.ext` -> `stem.1.ext` -> ... -> `stem.<keep>.ext` (the oldest goes),
/// so the files of earlier starts survive this one.
fn rotate(dir: &Path, stem: &str, ext: &str, keep: usize) {
    let name = |i: usize| if i == 0 { dir.join(format!("{stem}.{ext}")) } else { dir.join(format!("{stem}.{i}.{ext}")) };
    let _ = std::fs::remove_file(name(keep));
    for i in (0..keep).rev() {
        let _ = std::fs::rename(name(i), name(i + 1));
    }
}

/// `text` with every file path replaced by `<path>` (history off). A path
/// starts at a drive (`C:\`, `C:/`), a UNC or device prefix (`\\`) or, after
/// a space or quote, a `/` root with a second `/` in the same word; it ends
/// at a character no Windows file name can hold (`:`, `"`, `<`, `>`, `|`, a
/// quote, a line break). A path with spaces may take the rest of the line
/// with it: better too much than a name left in.
pub fn redact_paths(text: &str) -> std::borrow::Cow<'_, str> {
    let b = text.as_bytes();
    let starts = |i: usize| -> bool {
        let sep = |c: u8| c == b'\\' || c == b'/';
        let boundary = i == 0 || !b[i - 1].is_ascii_alphanumeric();
        let drive = boundary && i + 2 < b.len() && b[i].is_ascii_alphabetic() && b[i + 1] == b':' && sep(b[i + 2]);
        let unc = i + 1 < b.len() && b[i] == b'\\' && b[i + 1] == b'\\' && (i == 0 || b[i - 1] != b'\\');
        let root = b[i] == b'/'
            && i + 1 < b.len()
            && b[i + 1].is_ascii_alphabetic()
            && (i == 0 || matches!(b[i - 1], b' ' | b'"' | b'\'' | b'(' | b'='))
            && b[i + 1..].iter().take_while(|c| !c.is_ascii_whitespace()).any(|&c| c == b'/');
        drive || unc || root
    };
    let ends = |c: u8| matches!(c, b':' | b'"' | b'\'' | b'<' | b'>' | b'|' | b'\n' | b'\r' | b'`');
    if !(0..b.len()).any(starts) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let (mut i, mut copied) = (0, 0);
    while i < b.len() {
        if !starts(i) {
            i += 1;
            continue;
        }
        out.push_str(&text[copied..i]);
        out.push_str("<path>");
        // Past the drive's colon, then to the end of the path.
        let mut j = if b[i + 1] == b':' { i + 2 } else { i + 1 };
        // (A drive inside a device path, `\\?\C:\`, does not end it.)
        let inner_drive =
            |j: usize| j >= 2 && b[j - 1].is_ascii_alphabetic() && matches!(b[j - 2], b'\\' | b'/') && matches!(b.get(j + 1), Some(b'\\' | b'/'));
        while j < b.len() && !(ends(b[j]) && !(b[j] == b':' && inner_drive(j))) {
            j += 1;
        }
        // Keep the punctuation a sentence puts after a path.
        while j > i + 3 && matches!(b[j - 1], b'.' | b',' | b')' | b' ' | b';') {
            j -= 1;
        }
        i = j;
        copied = j;
    }
    out.push_str(&text[copied..]);
    std::borrow::Cow::Owned(out)
}

/// Writes every log line to standard error and, if there is one, the file
/// (without file paths while history is off).
struct Tee(Option<std::fs::File>);

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let redacted;
        let out = if history_off() {
            redacted = redact_paths(&String::from_utf8_lossy(buf)).into_owned();
            redacted.as_bytes()
        } else {
            buf
        };
        let _ = std::io::stderr().write_all(out);
        if let Some(f) = &mut self.0 {
            let _ = f.write_all(out);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(f) = &mut self.0 {
            let _ = f.flush();
        }
        std::io::stderr().flush()
    }
}

/// Set up logging (to the file too when `interactive`), the panic hook and
/// the crash dump ([`set_history_off`] first: it decides about paths in the
/// log and the dump).
pub fn init(interactive: bool) {
    INTERACTIVE.store(interactive, Ordering::Relaxed);
    if let Some(d) = dir() {
        rotate(&d, "pdfrust", "log", KEEP_LOGS);
        rotate(&d, "pdfrust-crash", "dmp", 2);
        crash::install(&d.join("pdfrust-crash.dmp"));
    }
    // Unbuffered: the last lines before a crash must reach the file.
    let file = log_path().and_then(|p| std::fs::File::create(p).ok());
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn,pdfrust=info,pdfrust_app=info,pdfrust_render=info"))
        .target(env_logger::Target::Pipe(Box::new(Tee(file))))
        .format_timestamp_millis()
        .init();
    log::info!("Velor {} on {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS);

    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed").to_owned();
        let what = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".into());
        let at = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
        let trace = std::backtrace::Backtrace::force_capture();
        log::error!("panic in thread {name}: {what}{at}\nbacktrace:\n{trace}");
        // Panics elsewhere (a malformed PDF on a worker thread) are caught
        // and handled; these two end the program or its drawing.
        let fatal = name == "main" || name == "pdfrust-raster";
        if fatal {
            report(&T::Stopped.fill(&[&what]));
            if name != "main" {
                // Drawing is dead: nothing more can be shown.
                std::process::exit(1);
            }
        }
        default(info);
    }));
}

/// The graphics API to use, and whether the previous start crashed.
pub fn choose_api(explicit: Option<Backends>) -> Option<Backends> {
    if explicit.is_some() {
        return explicit;
    }
    if std::env::var_os("WGPU_BACKEND").is_some() {
        return None; // wgpu reads it
    }
    choose_api_in(&dir()?)
}

/// [`choose_api`] with the startup files in `d`.
fn choose_api_in(d: &std::path::Path) -> Option<Backends> {
    let saved = std::fs::read_to_string(d.join("backend.txt")).ok().and_then(|s| parse_api(&s));
    // A start that never got to its first frame: the API it used is suspect.
    if let Some(crashed) = std::fs::read_to_string(d.join("starting.txt")).ok().map(|s| parse_api(&s)) {
        // ("default" in the marker: wgpu's pick, Vulkan first.)
        let failed = crashed.or(saved).unwrap_or(Backends::VULKAN);
        if let Some(other) = other_api(failed) {
            log::warn!("the previous start ended before its first frame ({}); using {} this time", api_name(failed), api_name(other));
            let _ = std::fs::write(d.join("backend.txt"), api_name(other));
            return Some(other);
        }
    }
    saved
}

/// The API to try instead of `b`.
fn other_api(b: Backends) -> Option<Backends> {
    APIS.iter().map(|&(_, a)| a).find(|&a| a != b)
}

/// The graphics API chosen for the next start (`backend.txt`: set in the
/// settings, or by the fallback after a failed start); `None`: automatic.
pub fn saved_api() -> Option<Backends> {
    std::fs::read_to_string(dir()?.join("backend.txt")).ok().and_then(|s| parse_api(&s))
}

/// Choose the graphics API of the next start (`None`: wgpu's choice).
pub fn set_saved_api(api: Option<Backends>) {
    let Some(d) = dir() else { return };
    let file = d.join("backend.txt");
    let r = match api {
        Some(b) => std::fs::write(&file, api_name(b)),
        None => std::fs::remove_file(&file).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }),
    };
    match r {
        Ok(()) => log::info!("graphics API for the next start: {}", api.map_or("automatic", api_name)),
        Err(e) => log::warn!("could not save the graphics API in {}: {e}", file.display()),
    }
}

fn remember(b: Backends) {
    if let Some(d) = dir() {
        let _ = std::fs::write(d.join("backend.txt"), api_name(b));
    }
}

/// The GPU is about to be set up with `api` (`None`: wgpu's choice).
pub fn starting(api: Option<Backends>) {
    if let Some(d) = dir() {
        let _ = std::fs::write(d.join("starting.txt"), api.map_or("default", api_name));
    }
}

/// The API chosen for this start and the device being created with it.
pub type EarlyStart = (Option<Backends>, Option<pdfrust_render::EarlyGpu>);

/// Choose the graphics API and begin creating the device in the background
/// (`explicit`: `--backend`).
pub fn begin_gpu(explicit: Option<Backends>) -> EarlyStart {
    let api = choose_api(explicit);
    starting(api);
    // (Automated runs leave nothing in the data folder.)
    let shaders = std::env::var_os("PDFRUST_PIPELINE_CACHE_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).or_else(dir);
    if let Some(d) = shaders {
        pdfrust_render::set_shader_cache_dir(d.join("shaders"));
    }
    (api, pdfrust_render::Gpu::prestart(api))
}

/// The GPU works with `api` (the adapter's backend).
pub fn gpu_ready(api: Backends) {
    *API.lock().unwrap_or_else(|e| e.into_inner()) = Some(api);
}

/// The first frame is on screen: this start succeeded.
pub fn started() {
    if let Some(d) = dir() {
        let _ = std::fs::remove_file(d.join("starting.txt"));
        // Keep the API that worked when it was not the default one.
        if let Ok(saved) = std::fs::read_to_string(d.join("backend.txt")) {
            log::info!("graphics API {} (remembered)", saved.trim());
        }
    }
}

/// Tell the person in front of the computer that the program cannot go on
/// (`message`), offering to start again with the other graphics API.
pub fn report(message: &str) {
    if !INTERACTIVE.load(Ordering::Relaxed) || SHOWN.swap(true, Ordering::SeqCst) {
        return;
    }
    let current = API.lock().ok().and_then(|a| *a).or_else(|| {
        dir().and_then(|d| std::fs::read_to_string(d.join("backend.txt")).ok()).and_then(|s| parse_api(&s))
    });
    let tried: Vec<String> = std::env::var("PDFRUST_TRIED").ok().map(|s| s.split(',').map(str::to_owned).collect()).unwrap_or_default();
    let other = current
        .and_then(other_api)
        .or_else(|| current.is_none().then_some(Backends::DX12))
        .filter(|o| !tried.iter().any(|t| t == api_name(*o)));
    let log = log_path().map(|p| T::Details.fill(&[&p.display()])).unwrap_or_default();
    // The dialog is about to be shown: a start that got this far did not crash.
    if let Some(d) = dir() {
        let _ = std::fs::remove_file(d.join("starting.txt"));
    }
    match other {
        Some(o) => {
            let used = current.map_or(T::DefaultApi.get(), pretty);
            let text = T::AskOther.fill(&[&message, &used, &pretty(o), &log]);
            if dialog(&text, true) {
                remember(o);
                relaunch(current, o);
            }
        }
        None => {
            dialog(&T::CannotContinue.fill(&[&message, &log]), false);
        }
    }
}

pub fn pretty(b: Backends) -> &'static str {
    if b == Backends::DX12 {
        "DirectX 12"
    } else if b == Backends::VULKAN {
        "Vulkan"
    } else {
        api_name(b)
    }
}

/// Start the program again with the same arguments, using `api`.
fn relaunch(current: Option<Backends>, api: Backends) {
    let Ok(exe) = std::env::current_exe() else { return };
    let mut tried: Vec<String> = std::env::var("PDFRUST_TRIED").ok().map(|s| s.split(',').map(str::to_owned).collect()).unwrap_or_default();
    if let Some(c) = current {
        tried.push(api_name(c).to_owned());
    }
    let args = without_backend(std::env::args().skip(1));
    let r = std::process::Command::new(exe)
        .args(args)
        .arg("--backend")
        .arg(api_name(api))
        .env("PDFRUST_TRIED", tried.join(","))
        .spawn();
    if let Err(e) = r {
        log::error!("could not start again: {e}");
    }
}

/// The command line without `--backend API` (only the option and its value:
/// a document or a search text that happens to be called `vulkan` stays).
fn without_backend(args: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        if a == "--backend" {
            it.next();
        } else {
            out.push(a);
        }
    }
    out
}

/// What Windows groups this program's windows, taskbar button and Jump List
/// by. The installer sets the same on the Start menu shortcut and the ProgID.
pub const APP_USER_MODEL_ID: &str = "Velor.Reader";

/// `APPMODEL_ERROR_NO_PACKAGE`: `GetCurrentPackageFullName`'s answer for a
/// process without a package identity.
pub const APPMODEL_ERROR_NO_PACKAGE: i32 = 15700;

/// Whether the process runs with a package identity (installed from an
/// MSIX package), from `GetCurrentPackageFullName`'s answer (`None`: the
/// function is not there, before Windows 8: never packaged). Any answer but
/// "no package" means a package (with no buffer, a packaged process gets
/// `ERROR_INSUFFICIENT_BUFFER`).
pub fn is_packaged(answer: Option<i32>) -> bool {
    answer.is_some_and(|r| r != APPMODEL_ERROR_NO_PACKAGE)
}

/// `GetCurrentPackageFullName` asked with no buffer (looked up at run
/// time: Windows 7 does not have it).
#[cfg(windows)]
fn package_answer() -> Option<i32> {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    }
    type GetName = unsafe extern "system" fn(len: *mut u32, name: *mut u16) -> i32;
    let module: Vec<u16> = "kernel32.dll".encode_utf16().chain([0]).collect();
    // SAFETY: NUL-terminated strings; kernel32 is always loaded.
    let f = unsafe { GetProcAddress(GetModuleHandleW(module.as_ptr()), c"GetCurrentPackageFullName".as_ptr().cast()) };
    if f.is_null() {
        return None;
    }
    // SAFETY: the documented signature of GetCurrentPackageFullName.
    let f: GetName = unsafe { std::mem::transmute::<*mut c_void, GetName>(f) };
    let mut len = 0u32;
    // SAFETY: a zero length with no buffer only asks for the length.
    Some(unsafe { f(&mut len, std::ptr::null_mut()) })
}

/// Give the process its explicit AppUserModelID (before any window). Not
/// inside an MSIX package: the package identity groups the taskbar there,
/// and an explicit ID would break that.
pub fn set_app_id() {
    #[cfg(windows)]
    {
        if is_packaged(package_answer()) {
            log::info!("packaged: the package identity is the AppUserModelID");
            return;
        }
        #[link(name = "shell32")]
        extern "system" {
            fn SetCurrentProcessExplicitAppUserModelID(id: *const u16) -> i32;
        }
        let id: Vec<u16> = APP_USER_MODEL_ID.encode_utf16().chain([0]).collect();
        // SAFETY: NUL-terminated string that outlives the call.
        let hr = unsafe { SetCurrentProcessExplicitAppUserModelID(id.as_ptr()) };
        if hr < 0 {
            log::warn!("could not set the AppUserModelID ({hr:#x})");
        }
    }
}

/// The crash dump: an unhandled exception (an access violation in a driver,
/// a stack overflow) writes a minidump before Windows ends the process.
#[cfg(windows)]
mod crash {
    use std::ffi::c_void;
    use std::path::Path;
    use std::sync::OnceLock;

    #[repr(C)]
    pub struct ExceptionPointers {
        record: *mut c_void,
        context: *mut c_void,
    }

    #[repr(C, packed(4))]
    struct MinidumpExceptionInformation {
        thread_id: u32,
        pointers: *mut ExceptionPointers,
        client_pointers: i32,
    }

    type Filter = unsafe extern "system" fn(*mut ExceptionPointers) -> i32;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetUnhandledExceptionFilter(filter: Option<Filter>) -> Option<Filter>;
        fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *const c_void, disposition: u32, flags: u32, template: isize) -> isize;
        fn CloseHandle(h: isize) -> i32;
        fn GetCurrentProcess() -> isize;
        fn GetCurrentProcessId() -> u32;
        fn GetCurrentThreadId() -> u32;
    }
    #[link(name = "dbghelp")]
    extern "system" {
        fn MiniDumpWriteDump(
            process: isize,
            pid: u32,
            file: isize,
            kind: u32,
            exception: *const MinidumpExceptionInformation,
            user: *const c_void,
            callback: *const c_void,
        ) -> i32;
    }

    /// The dump's path, made before any crash (nothing is allocated then).
    static PATH: OnceLock<Vec<u16>> = OnceLock::new();

    pub fn install(path: &Path) {
        use std::os::windows::ffi::OsStrExt;
        if PATH.set(path.as_os_str().encode_wide().chain([0]).collect()).is_ok() {
            // SAFETY: installs a plain function as the process's filter.
            unsafe {
                SetUnhandledExceptionFilter(Some(filter));
            }
        }
    }

    unsafe extern "system" fn filter(info: *mut ExceptionPointers) -> i32 {
        const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const CREATE_ALWAYS: u32 = 2;
        // Stacks, modules and thread states: small, and enough for a
        // backtrace of every thread.
        const MINIDUMP_NORMAL: u32 = 0;
        const MINIDUMP_WITH_THREAD_INFO: u32 = 0x1000;
        // Privacy: a dump holds pieces of memory (document text, paths).
        if super::history_off() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let Some(path) = PATH.get() else { return EXCEPTION_CONTINUE_SEARCH };
        // SAFETY: the path is NUL-terminated; the file handle is closed below.
        unsafe {
            let f = CreateFileW(path.as_ptr(), GENERIC_WRITE, 0, std::ptr::null(), CREATE_ALWAYS, 0, 0);
            if f != -1 && f != 0 {
                let ex = MinidumpExceptionInformation { thread_id: GetCurrentThreadId(), pointers: info, client_pointers: 0 };
                MiniDumpWriteDump(
                    GetCurrentProcess(),
                    GetCurrentProcessId(),
                    f,
                    MINIDUMP_NORMAL | MINIDUMP_WITH_THREAD_INFO,
                    &ex,
                    std::ptr::null(),
                    std::ptr::null(),
                );
                CloseHandle(f);
            }
        }
        // Windows Error Reporting (and a debugger) still get the crash.
        EXCEPTION_CONTINUE_SEARCH
    }
}

#[cfg(not(windows))]
mod crash {
    pub fn install(_: &std::path::Path) {}
}

/// A message box; with `ask`, Yes/No, returning whether Yes was chosen.
#[cfg(windows)]
fn dialog(text: &str, ask: bool) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, kind: u32) -> i32;
    }
    const MB_OK: u32 = 0x0;
    const MB_YESNO: u32 = 0x4;
    const MB_ICONERROR: u32 = 0x10;
    const MB_SETFOREGROUND: u32 = 0x1_0000;
    const IDYES: i32 = 6;
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (t, c) = (wide(text), wide("Velor"));
    let kind = if ask { MB_YESNO } else { MB_OK } | MB_ICONERROR | MB_SETFOREGROUND;
    // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call.
    unsafe { MessageBoxW(0, t.as_ptr(), c.as_ptr(), kind) == IDYES }
}

#[cfg(not(windows))]
fn dialog(text: &str, _ask: bool) -> bool {
    eprintln!("{text}");
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_id_is_set_only_without_a_package() {
        assert!(!is_packaged(None), "no GetCurrentPackageFullName (Windows 7)");
        assert!(!is_packaged(Some(APPMODEL_ERROR_NO_PACKAGE)));
        assert!(is_packaged(Some(122)), "ERROR_INSUFFICIENT_BUFFER: packaged");
        assert!(is_packaged(Some(0)));
        // The test process itself is not packaged.
        #[cfg(windows)]
        assert!(!is_packaged(package_answer()));
    }

    #[test]
    fn a_start_that_crashed_switches_the_api_for_the_next() {
        let d = std::env::temp_dir().join(format!("pdfrust-startup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        // Nothing known: wgpu decides.
        assert_eq!(choose_api_in(&d), None);
        // The last start with the default never reached its first frame.
        std::fs::write(d.join("starting.txt"), "default").unwrap();
        assert_eq!(choose_api_in(&d), Some(Backends::DX12));
        assert_eq!(std::fs::read_to_string(d.join("backend.txt")).unwrap(), "dx12");
        // That start (with DirectX 12) crashed too: back to Vulkan.
        std::fs::write(d.join("starting.txt"), "dx12").unwrap();
        assert_eq!(choose_api_in(&d), Some(Backends::VULKAN));
        // A start that succeeded leaves no marker: the remembered API stays.
        std::fs::remove_file(d.join("starting.txt")).unwrap();
        assert_eq!(choose_api_in(&d), Some(Backends::VULKAN));
        assert_eq!(choose_api_in(&d), Some(Backends::VULKAN));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn relaunch_drops_only_the_backend_option() {
        let v = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(without_backend(v("a.pdf --backend vulkan --find metal")), v("a.pdf --find metal"));
        assert_eq!(without_backend(v("gl --page 2 --backend dx12")), v("gl --page 2"));
        assert_eq!(without_backend(v("vk")), v("vk"));
    }

    #[test]
    fn logs_rotate_and_keep_the_previous_ones() {
        let d = std::env::temp_dir().join(format!("pdfrust-rotate-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for run in 0..5 {
            rotate(&d, "pdfrust", "log", 3);
            std::fs::write(d.join("pdfrust.log"), format!("run {run}")).unwrap();
        }
        let read = |n: &str| std::fs::read_to_string(d.join(n)).ok();
        assert_eq!(read("pdfrust.log").as_deref(), Some("run 4"));
        assert_eq!(read("pdfrust.1.log").as_deref(), Some("run 3"), "the crashed start's log survives");
        assert_eq!(read("pdfrust.3.log").as_deref(), Some("run 1"));
        assert_eq!(read("pdfrust.4.log"), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn paths_are_redacted() {
        assert_eq!(redact_paths(r"could not open C:\a\b.pdf: denied"), "could not open <path>: denied");
        assert_eq!(redact_paths(r"opened C:\Users\Ana Kovač\tajno (1).pdf"), "opened <path>");
        assert_eq!(redact_paths(r#"x "C:\\a\\b.pdf" y"#), r#"x "<path>" y"#);
        assert_eq!(redact_paths(r"share \\srv\d\x.pdf: gone"), "share <path>: gone");
        // A path may have spaces: the rest of the line goes with it.
        assert_eq!(redact_paths(r"share \\srv\d\x.pdf, page 3"), "share <path>");
        assert_eq!(redact_paths(r"\\?\C:\x\y.pdf"), "<path>");
        assert_eq!(redact_paths("file /home/ana/x.pdf."), "file <path>.");
        assert_eq!(redact_paths("D:/docs/a.pdf"), "<path>");
        let plain = "GPU NVIDIA, API dx12/vulkan, 3 pages at 12:30, w/ 2/3 done";
        assert!(matches!(redact_paths(plain), std::borrow::Cow::Borrowed(_)), "{}", redact_paths(plain));
    }

    #[test]
    fn apis_parse_and_alternate() {
        assert_eq!(parse_api("DX12"), Some(Backends::DX12));
        assert_eq!(parse_api(" vulkan\n"), Some(Backends::VULKAN));
        assert_eq!(parse_api("directx"), Some(Backends::DX12));
        assert_eq!(parse_api("x"), None);
        assert_eq!(other_api(Backends::VULKAN), Some(Backends::DX12));
        assert_eq!(other_api(Backends::DX12), Some(Backends::VULKAN));
        assert_eq!(other_api(Backends::GL), Some(Backends::DX12));
        assert_eq!(api_name(Backends::VULKAN), "vulkan");
        assert_eq!(api_name(Backends::all()), "default");
    }
}
