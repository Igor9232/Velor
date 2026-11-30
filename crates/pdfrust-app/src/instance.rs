//! One window for all documents. A PDF opened from Explorer while Velor
//! is already running (the installer registers `"pdfrust.exe" "%1"`) opens
//! as a new tab of the running window, which comes to the front; the second
//! process exits at once.
//!
//! The running instance owns a named pipe (one per user and session,
//! `\\.\pipe\pdfrust-<session>-<user SID>`). Its security is explicit: a
//! protected DACL that grants access to the current user's SID only (no
//! Everyone, no anonymous, no AppContainer access), local clients only
//! (`PIPE_REJECT_REMOTE_CLIENTS`), and `FILE_FLAG_FIRST_PIPE_INSTANCE`, so
//! a pipe of that name created earlier by somebody else is never joined.
//! A second start with documents connects to it (impersonation limited to
//! identification), checks that the process serving it runs as the same
//! user (`GetNamedPipeServerProcessId` + the token's SID) before it allows
//! that process to take the foreground (`AllowSetForegroundWindow`), sends
//! the absolute paths and waits for the interface thread of the first to
//! confirm. If there is no pipe, or the first instance does not answer
//! within a few seconds (hung, starting up too slowly, the pipe broke), the
//! second instance simply starts on its own. A named mutex (same DACL)
//! serialises the check-then-become-the-server step, so several documents
//! opened together (several processes started at once) still end up in one
//! window.
//!
//! The server: up to [`MAX_INSTANCES`] pipe instances, so several clients
//! (Explorer starts one process per selected file) are served at the same
//! time; a fresh instance listens as soon as a client is connected. All I/O
//! is overlapped with timeouts and messages are capped at [`MAX_MESSAGE`]
//! bytes: a client that connects and sends nothing, or too much, ties up
//! one instance for a moment and nothing else.
//!
//! Never forwarded and never serving: the automation modes (`--screenshot`,
//! `--bench-scroll`, `--quit-after`; `--install` and `--print-test` exit
//! before this) and `--new-window`. `--instance-test NAME` is the
//! automation-safe test: a pipe of that name instead of the user's, the
//! screenshot-mode first instance serves it (and records what it receives in
//! `--instance-log FILE`), and a second instance that cannot forward exits
//! with code 5 instead of opening a window.

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::args::Args;

/// Documents for the running window (from another instance, the file
/// dialog or a drop).
pub struct OpenRequest {
    pub paths: Vec<PathBuf>,
    /// Bring the window to the front (another instance asked).
    pub raise: bool,
    /// Told once the interface thread has taken the request.
    pub ack: Option<Sender<()>>,
}

/// What `main` does after [`startup`].
pub enum Startup {
    /// The documents went to the running window (0), or a test client could
    /// not reach its server (5).
    Exit(i32),
    /// Start this instance, serving the pipe if it got it.
    Run(Option<Server>),
}

/// How long a second instance waits for the first to take its documents.
pub const FORWARD_TIMEOUT: Duration = Duration::from_millis(5000);
/// How long the first waits for its interface thread to take them (less, so
/// the client sees a refusal rather than its own timeout).
const ACK_TIMEOUT: Duration = Duration::from_millis(4000);
/// How long the server waits for a connected client's message.
const READ_TIMEOUT: Duration = Duration::from_millis(2000);
/// Pipe instances served at once.
pub const MAX_INSTANCES: u32 = 8;
/// Largest message accepted (some hundred long paths).
pub const MAX_MESSAGE: usize = 256 << 10;
const HELLO: &str = "PDFRUST-OPEN 1";

/// Why forwarding did not work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardError {
    /// Nobody serves the pipe: this instance is the first.
    NoServer,
    /// There is a server, but it did not take the documents in time (or it
    /// is not ours).
    Failed(String),
}

/// The pipe and mutex names: the user's, or a test's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub pipe: String,
    pub mutex: String,
}

fn clean(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(96).collect()
}

pub fn identity(test: Option<&str>) -> Identity {
    match test {
        Some(name) => {
            let n = clean(name);
            Identity { pipe: format!(r"\\.\pipe\pdfrust-test-{n}"), mutex: format!(r"Local\pdfrust-test-start-{n}") }
        }
        None => {
            // The user's SID from the process token (not `USERNAME`, which
            // anybody can set, and which may not be ASCII).
            let user = sys::user_sid()
                .map(|s| clean(&s))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| clean(&std::env::var("USERNAME").unwrap_or_default()));
            let session = sys::session_id();
            Identity { pipe: format!(r"\\.\pipe\pdfrust-{session}-{user}"), mutex: format!(r"Local\pdfrust-start-{user}") }
        }
    }
}

/// The message a second instance sends.
pub fn encode(paths: &[PathBuf]) -> Vec<u8> {
    let mut s = String::from(HELLO);
    for p in paths {
        let p = p.to_string_lossy();
        if !p.contains(['\n', '\r']) {
            s.push('\n');
            s.push_str(&p);
        }
    }
    s.into_bytes()
}

/// The paths of a message (`None`: not one of ours).
pub fn decode(msg: &[u8]) -> Option<Vec<PathBuf>> {
    if msg.len() > MAX_MESSAGE {
        return None;
    }
    let s = std::str::from_utf8(msg).ok()?;
    let mut lines = s.split('\n');
    (lines.next()? == HELLO).then(|| lines.filter(|l| !l.is_empty()).map(PathBuf::from).collect())
}

/// Before the window: hand the documents to a running instance, or get
/// ready to be the one that receives them.
pub fn startup(args: &Args) -> Startup {
    if !cfg!(windows) {
        return Startup::Run(None);
    }
    let automated = args.screenshot.is_some() || args.bench_scroll.is_some() || args.quit_after.is_some();
    let test = args.instance_test.as_deref();
    if args.new_window || (automated && test.is_none()) {
        return Startup::Run(None);
    }
    let id = identity(test);
    let files: Vec<PathBuf> = args.files().map(|p| crate::recent::normalize(p)).collect();
    // A screenshot-mode test instance only serves.
    let may_forward = !files.is_empty() && !automated;
    let failed = |e: String| {
        log_early(&format!("could not hand the documents to the running window: {e}"));
        Startup::Run(None)
    };
    if may_forward {
        match forward(&id.pipe, &files, FORWARD_TIMEOUT) {
            Ok(()) => return Startup::Exit(0),
            Err(ForwardError::Failed(e)) => return if test.is_some() { Startup::Exit(5) } else { failed(e) },
            Err(ForwardError::NoServer) => {}
        }
    }
    // Nobody serves yet. Under the lock, look once more (another instance
    // started at the same time may have just become the server), else
    // become the server.
    let lock = sys::NamedMutex::acquire(&id.mutex, Duration::from_millis(3000));
    if may_forward {
        match forward(&id.pipe, &files, FORWARD_TIMEOUT) {
            Ok(()) => return Startup::Exit(0),
            Err(ForwardError::Failed(e)) => return if test.is_some() { Startup::Exit(5) } else { failed(e) },
            Err(ForwardError::NoServer) => {}
        }
        if test.is_some() {
            // A test client never opens a window.
            return Startup::Exit(5);
        }
    }
    let server = Server::create(&id.pipe, args.instance_log.clone());
    drop(lock);
    Startup::Run(server)
}

/// No log is set up this early; the message goes to standard error.
fn log_early(msg: &str) {
    eprintln!("pdfrust: {msg}");
}

/// The pipe of the first instance, created before its window.
pub struct Server {
    name: String,
    pipe: sys::Pipe,
    log: Option<PathBuf>,
}

fn note(log: &Option<PathBuf>, line: &str) {
    if let Some(f) = log {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
            let _ = writeln!(f, "{line}");
        }
    }
}

type Deliver = Arc<Mutex<dyn FnMut(OpenRequest) -> bool + Send>>;

impl Server {
    /// `None` if another process already serves `name` (or the pipe cannot
    /// be secured).
    pub fn create(name: &str, log: Option<PathBuf>) -> Option<Self> {
        let pipe = sys::Pipe::create(name, true)?;
        note(&log, "listening");
        Some(Self { name: name.to_owned(), pipe, log })
    }

    /// Serve the pipe on a thread of its own: every request is handed to
    /// `deliver` (which passes it to the interface thread) and answered
    /// once the interface has taken it. Each connected client is served on
    /// a short-lived thread while a fresh pipe instance takes the next.
    pub fn spawn(self, deliver: impl Fn(OpenRequest) -> bool + Send + 'static) {
        let deliver: Deliver = Arc::new(Mutex::new(deliver));
        let Server { name, pipe, log } = self;
        let r = std::thread::Builder::new().name("pdfrust-instance".into()).spawn(move || {
            let mut listening = pipe;
            loop {
                if !listening.accept() {
                    // E.g. a client that connected and left at once: the
                    // instance must be disconnected before it listens again.
                    listening.disconnect();
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                match sys::Pipe::create(&name, false) {
                    Some(next) => {
                        let connected = std::mem::replace(&mut listening, next);
                        let (d, l) = (deliver.clone(), log.clone());
                        let spawned = std::thread::Builder::new().name("pdfrust-instance-client".into()).spawn(move || serve(&connected, &d, &l));
                        if let Err(e) = spawned {
                            log::warn!("cannot serve another instance: {e}");
                        }
                    }
                    // All instances busy (or no new one): serve this client
                    // here, then listen on the same instance again.
                    None => serve(&listening, &deliver, &log),
                }
            }
        });
        if let Err(e) = r {
            log::warn!("cannot serve other instances: {e}");
        }
    }
}

/// One connected client: its message, the interface's confirmation, the
/// answer; then the instance is disconnected.
fn serve(pipe: &sys::Pipe, deliver: &Deliver, log: &Option<PathBuf>) {
    if let Some(paths) = pipe.read_message(READ_TIMEOUT, MAX_MESSAGE).as_deref().and_then(decode) {
        for p in &paths {
            note(log, &p.to_string_lossy());
        }
        log::info!("another instance sent {} document(s)", paths.len());
        let (tx, rx) = std::sync::mpsc::channel();
        let taken = !paths.is_empty() && deliver.lock().map(|mut d| (*d)(OpenRequest { paths, raise: true, ack: Some(tx) })).unwrap_or(false);
        if taken && rx.recv_timeout(ACK_TIMEOUT).is_ok() && pipe.write_message(b"OK", Duration::from_millis(1000)) {
            // Disconnecting discards what the client has not read yet.
            pipe.wait_closed(Duration::from_millis(1000));
        }
    }
    pipe.disconnect();
}

/// Send `paths` to the instance serving `pipe` and wait (at most `timeout`)
/// until it has taken them.
pub fn forward(pipe: &str, paths: &[PathBuf], timeout: Duration) -> Result<(), ForwardError> {
    let (tx, rx) = std::sync::mpsc::channel();
    let pipe = pipe.to_owned();
    let msg = encode(paths);
    // Every step has its own timeout; the thread is the last line of
    // defence against a call that blocks anyway.
    let spawned = std::thread::Builder::new().name("pdfrust-forward".into()).spawn(move || {
        let _ = tx.send(sys::exchange(&pipe, &msg, timeout));
    });
    if spawned.is_err() {
        return Err(ForwardError::Failed("no thread".into()));
    }
    match rx.recv_timeout(timeout + Duration::from_millis(250)) {
        Ok(r) => r,
        Err(_) => Err(ForwardError::Failed("the running window did not answer".into())),
    }
}

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use super::{ForwardError, MAX_INSTANCES, MAX_MESSAGE};

    type Handle = isize;
    const INVALID: Handle = -1;
    const PIPE_ACCESS_DUPLEX: u32 = 3;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
    const SECURITY_SQOS_PRESENT: u32 = 0x0010_0000;
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
    const PIPE_TYPE_MESSAGE: u32 = 4;
    const PIPE_READMODE_MESSAGE: u32 = 2;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 8;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;
    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_PIPE_BUSY: u32 = 231;
    const ERROR_MORE_DATA: u32 = 234;
    const ERROR_PIPE_CONNECTED: u32 = 535;
    const ERROR_IO_PENDING: u32 = 997;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_ABANDONED: u32 = 0x80;
    const WAIT_TIMEOUT: u32 = 258;
    const INFINITE: u32 = u32::MAX;
    const TOKEN_QUERY: u32 = 0x8;
    const TOKEN_USER: i32 = 1;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const SDDL_REVISION_1: u32 = 1;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        event: Handle,
    }

    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        descriptor: *mut c_void,
        inherit: i32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateNamedPipeW(name: *const u16, open: u32, mode: u32, instances: u32, out: u32, inp: u32, timeout: u32, sa: *const SecurityAttributes) -> Handle;
        fn ConnectNamedPipe(pipe: Handle, ov: *mut Overlapped) -> i32;
        fn DisconnectNamedPipe(pipe: Handle) -> i32;
        fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *const c_void, disposition: u32, flags: u32, template: Handle) -> Handle;
        fn ReadFile(h: Handle, buf: *mut u8, len: u32, read: *mut u32, ov: *mut Overlapped) -> i32;
        fn WriteFile(h: Handle, buf: *const u8, len: u32, written: *mut u32, ov: *mut Overlapped) -> i32;
        fn GetOverlappedResult(h: Handle, ov: *mut Overlapped, n: *mut u32, wait: i32) -> i32;
        fn CancelIoEx(h: Handle, ov: *mut Overlapped) -> i32;
        fn CreateEventW(sa: *const c_void, manual: i32, initial: i32, name: *const u16) -> Handle;
        fn CloseHandle(h: Handle) -> i32;
        fn WaitNamedPipeW(name: *const u16, timeout: u32) -> i32;
        fn SetNamedPipeHandleState(h: Handle, mode: *const u32, count: *const u32, timeout: *const u32) -> i32;
        fn GetNamedPipeServerProcessId(h: Handle, pid: *mut u32) -> i32;
        fn GetLastError() -> u32;
        fn CreateMutexW(sa: *const SecurityAttributes, owner: i32, name: *const u16) -> Handle;
        fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
        fn ReleaseMutex(h: Handle) -> i32;
        fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
        fn GetCurrentProcessId() -> u32;
        fn GetCurrentProcess() -> Handle;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn LocalFree(p: *mut c_void) -> *mut c_void;
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
        fn GetTokenInformation(token: Handle, class: i32, info: *mut c_void, len: u32, needed: *mut u32) -> i32;
        fn GetLengthSid(sid: *const c_void) -> u32;
        fn ConvertSidToStringSidW(sid: *const c_void, out: *mut *mut u16) -> i32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl: *const u16, revision: u32, sd: *mut *mut c_void, size: *mut u32) -> i32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn AllowSetForegroundWindow(pid: u32) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// A handle closed when dropped.
    struct Owned(Handle);

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: we own the handle.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    pub fn session_id() -> u32 {
        let mut s = 0u32;
        // SAFETY: plain call with a valid out pointer.
        unsafe {
            if ProcessIdToSessionId(GetCurrentProcessId(), &mut s) == 0 {
                return 0;
            }
        }
        s
    }

    /// The binary SID of the user `process` runs as.
    fn token_sid(process: Handle) -> Option<Vec<u8>> {
        let mut token: Handle = 0;
        // SAFETY: valid process handle and out pointer.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return None;
        }
        let token = Owned(token);
        let mut needed = 0u32;
        // SAFETY: a size query (null buffer).
        unsafe { GetTokenInformation(token.0, TOKEN_USER, null_mut(), 0, &mut needed) };
        if needed == 0 || needed > 4096 {
            return None;
        }
        // u64s: TOKEN_USER holds a pointer and must be aligned.
        let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
        // SAFETY: `buf` has `needed` writable bytes.
        if unsafe { GetTokenInformation(token.0, TOKEN_USER, buf.as_mut_ptr().cast(), needed, &mut needed) } == 0 {
            return None;
        }
        // TOKEN_USER { SID_AND_ATTRIBUTES { PSID Sid; DWORD Attributes } }:
        // the SID pointer points into `buf`.
        let sid = buf[0] as usize as *const c_void;
        if sid.is_null() {
            return None;
        }
        // SAFETY: a valid SID inside `buf`, of the length Windows reports.
        unsafe {
            let len = GetLengthSid(sid) as usize;
            Some(std::slice::from_raw_parts(sid.cast::<u8>(), len).to_vec())
        }
    }

    fn own_sid() -> Option<&'static [u8]> {
        static SID: OnceLock<Option<Vec<u8>>> = OnceLock::new();
        // SAFETY: the pseudo handle of this process needs no closing.
        SID.get_or_init(|| token_sid(unsafe { GetCurrentProcess() })).as_deref()
    }

    /// The current user's SID as text (`S-1-5-21-...`).
    pub fn user_sid() -> Option<String> {
        let sid = own_sid()?;
        let mut s: *mut u16 = null_mut();
        // SAFETY: a valid SID; the string is LocalAlloc'd and freed below.
        unsafe {
            if ConvertSidToStringSidW(sid.as_ptr().cast(), &mut s) == 0 || s.is_null() {
                return None;
            }
            let len = (0..).take_while(|&i| *s.add(i) != 0).count();
            let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, len));
            LocalFree(s.cast());
            Some(out)
        }
    }

    /// A security descriptor granting access to the current user only.
    struct Security(*mut c_void);

    impl Security {
        fn current_user() -> Option<Self> {
            // Protected DACL (no inherited entries), one entry: the user.
            let sddl = wide(&format!("D:P(A;;GA;;;{})", user_sid()?));
            let mut sd = null_mut();
            // SAFETY: NUL-terminated SDDL; `sd` is LocalAlloc'd, freed in Drop.
            let ok = unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, null_mut()) };
            (ok != 0 && !sd.is_null()).then_some(Self(sd))
        }

        fn attributes(&self) -> SecurityAttributes {
            SecurityAttributes { length: std::mem::size_of::<SecurityAttributes>() as u32, descriptor: self.0, inherit: 0 }
        }
    }

    impl Drop for Security {
        fn drop(&mut self) {
            // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
            unsafe {
                LocalFree(self.0);
            }
        }
    }

    /// One overlapped operation on `h`, started by `start`, waited for at
    /// most `timeout` (then cancelled). Returns (error code, 0 for success;
    /// bytes transferred).
    fn overlapped(h: Handle, timeout: Duration, start: impl FnOnce(*mut Overlapped) -> i32) -> (u32, u32) {
        // SAFETY: a manual-reset event, closed by `Owned`.
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event == 0 {
            // SAFETY: plain call.
            return (unsafe { GetLastError() }.max(1), 0);
        }
        let event = Owned(event);
        let mut ov = Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event: event.0 };
        let mut n = 0u32;
        // SAFETY: `ov` and the caller's buffers live until the operation has
        // completed or has been cancelled and waited for, below.
        unsafe {
            if start(&mut ov) == 0 {
                match GetLastError() {
                    ERROR_IO_PENDING => {
                        let ms = timeout.as_millis().min(INFINITE as u128 - 1) as u32;
                        if WaitForSingleObject(event.0, ms) != WAIT_OBJECT_0 {
                            CancelIoEx(h, &mut ov);
                            // Wait for the cancellation: the buffers stay borrowed until then.
                            GetOverlappedResult(h, &mut ov, &mut n, 1);
                            return (WAIT_TIMEOUT, 0);
                        }
                    }
                    ERROR_MORE_DATA => {}
                    e => return (e.max(1), 0),
                }
            }
            if GetOverlappedResult(h, &mut ov, &mut n, 0) != 0 {
                (0, n)
            } else {
                (GetLastError().max(1), n)
            }
        }
    }

    /// One whole message from `h` within `timeout`, at most `cap` bytes.
    fn read_message(h: Handle, timeout: Duration, cap: usize) -> Option<Vec<u8>> {
        let end = Instant::now() + timeout;
        let mut out = Vec::new();
        let mut buf = vec![0u8; 16384];
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let len = buf.len() as u32;
            let p = buf.as_mut_ptr();
            // SAFETY: `buf` has `len` writable bytes and outlives the operation.
            let (e, n) = overlapped(h, left, |ov| unsafe { ReadFile(h, p, len, null_mut(), ov) });
            out.extend_from_slice(&buf[..(n as usize).min(buf.len())]);
            if out.len() > cap {
                return None;
            }
            match e {
                0 => return Some(out),
                ERROR_MORE_DATA => continue,
                _ => return None,
            }
        }
    }

    fn write_message(h: Handle, msg: &[u8], timeout: Duration) -> bool {
        let len = msg.len() as u32;
        // SAFETY: `msg` outlives the operation.
        let (e, n) = overlapped(h, timeout, |ov| unsafe { WriteFile(h, msg.as_ptr(), len, null_mut(), ov) });
        e == 0 && n == len
    }

    /// A server end of the pipe.
    pub struct Pipe(Handle);

    // SAFETY: a pipe handle may be used from any thread.
    unsafe impl Send for Pipe {}

    impl Pipe {
        /// A pipe instance; with `first`, the first one (`None` if the pipe
        /// exists already, whoever made it), else one more for the next
        /// client (`None` when all are taken).
        pub fn create(name: &str, first: bool) -> Option<Self> {
            let n = wide(name);
            let Some(security) = Security::current_user() else {
                log::warn!("cannot secure the pipe for other instances; not serving it");
                return None;
            };
            let sa = security.attributes();
            let open = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
            // SAFETY: valid NUL-terminated name and security attributes.
            let h = unsafe {
                CreateNamedPipeW(
                    n.as_ptr(),
                    open,
                    PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_REJECT_REMOTE_CLIENTS,
                    MAX_INSTANCES,
                    4096,
                    MAX_MESSAGE as u32,
                    0,
                    &sa,
                )
            };
            if h == INVALID || h == 0 {
                // SAFETY: plain call.
                let e = unsafe { GetLastError() };
                if !first {
                    log::debug!("no further pipe instance (error {e})");
                }
                return None;
            }
            Some(Pipe(h))
        }

        /// Wait for a client (also one that connected already).
        pub fn accept(&self) -> bool {
            // SAFETY: a manual-reset event and an OVERLAPPED that live until
            // the connect has completed (waited for without a limit).
            unsafe {
                let event = CreateEventW(null(), 1, 0, null());
                if event == 0 {
                    return false;
                }
                let event = Owned(event);
                let mut ov = Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event: event.0 };
                if ConnectNamedPipe(self.0, &mut ov) != 0 {
                    return true;
                }
                match GetLastError() {
                    // Connected between creation and this call (the event
                    // is not signalled for that).
                    ERROR_PIPE_CONNECTED => true,
                    ERROR_IO_PENDING => {
                        let mut n = 0u32;
                        WaitForSingleObject(event.0, INFINITE);
                        GetOverlappedResult(self.0, &mut ov, &mut n, 1) != 0
                    }
                    _ => false,
                }
            }
        }

        pub fn read_message(&self, timeout: Duration, cap: usize) -> Option<Vec<u8>> {
            read_message(self.0, timeout, cap)
        }

        pub fn write_message(&self, msg: &[u8], timeout: Duration) -> bool {
            write_message(self.0, msg, timeout)
        }

        /// Wait until the client has closed its end (it has read the answer).
        pub fn wait_closed(&self, timeout: Duration) {
            let _ = read_message(self.0, timeout, 64);
        }

        pub fn disconnect(&self) {
            // SAFETY: valid handle.
            unsafe {
                DisconnectNamedPipe(self.0);
            }
        }
    }

    impl Drop for Pipe {
        fn drop(&mut self) {
            // SAFETY: we own the handle.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// Whether process `pid` runs as the current user.
    fn same_user(pid: u32) -> bool {
        // SAFETY: the handle is checked and closed by `Owned`.
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h == 0 {
            return false;
        }
        let h = Owned(h);
        matches!((token_sid(h.0), own_sid()), (Some(a), Some(b)) if a == b)
    }

    /// The client's side: connect, check the server, let it take the
    /// foreground, send `msg`, wait for its answer; all within `timeout`.
    pub fn exchange(name: &str, msg: &[u8], timeout: Duration) -> Result<(), ForwardError> {
        let n = wide(name);
        let end = Instant::now() + timeout;
        let left = || end.saturating_duration_since(Instant::now());
        let h = loop {
            // SAFETY: valid NUL-terminated name. The server may only
            // identify this client, never act as it.
            let h = unsafe {
                CreateFileW(
                    n.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    0,
                )
            };
            if h != INVALID {
                break Owned(h);
            }
            // SAFETY: plain calls.
            match unsafe { GetLastError() } {
                ERROR_FILE_NOT_FOUND => return Err(ForwardError::NoServer),
                ERROR_PIPE_BUSY if left() > Duration::from_millis(50) => unsafe {
                    WaitNamedPipeW(n.as_ptr(), left().as_millis().clamp(1, 1000) as u32);
                },
                e => return Err(ForwardError::Failed(format!("cannot connect (error {e})"))),
            }
        };
        let mode = PIPE_READMODE_MESSAGE;
        let mut pid = 0u32;
        // SAFETY: valid handle and pointers.
        unsafe {
            SetNamedPipeHandleState(h.0, &mode, null(), null());
            if GetNamedPipeServerProcessId(h.0, &mut pid) == 0 || pid == 0 {
                return Err(ForwardError::Failed("cannot tell who serves the pipe".into()));
            }
        }
        // Somebody else's pipe under our name: never talk to it.
        if !same_user(pid) {
            return Err(ForwardError::Failed(format!("the pipe is served by process {pid} of another user")));
        }
        // SAFETY: plain call. We were started by the user's action: pass the
        // right to come to the front on to the running window.
        unsafe {
            AllowSetForegroundWindow(pid);
        }
        if !write_message(h.0, msg, left()) {
            return Err(ForwardError::Failed("cannot send".into()));
        }
        match read_message(h.0, left(), 64) {
            Some(a) if a == b"OK" => Ok(()),
            _ => Err(ForwardError::Failed("the running window did not take the documents".into())),
        }
    }

    /// A named mutex held while deciding who serves.
    pub struct NamedMutex(Option<Handle>);

    impl NamedMutex {
        pub fn acquire(name: &str, wait: Duration) -> Self {
            let n = wide(name);
            let security = Security::current_user();
            let sa = security.as_ref().map(Security::attributes);
            // SAFETY: valid name and attributes; the handle is checked.
            unsafe {
                let h = CreateMutexW(sa.as_ref().map_or(null(), |a| a as *const SecurityAttributes), 0, n.as_ptr());
                if h == 0 {
                    return Self(None);
                }
                match WaitForSingleObject(h, wait.as_millis() as u32) {
                    WAIT_OBJECT_0 | WAIT_ABANDONED => Self(Some(h)),
                    _ => {
                        // Somebody holds it too long: go on without it.
                        CloseHandle(h);
                        Self(None)
                    }
                }
            }
        }
    }

    impl Drop for NamedMutex {
        fn drop(&mut self) {
            if let Some(h) = self.0 {
                // SAFETY: we own the handle and the mutex.
                unsafe {
                    ReleaseMutex(h);
                    CloseHandle(h);
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod sys {
    use std::time::Duration;

    use super::ForwardError;

    pub fn session_id() -> u32 {
        0
    }
    pub fn user_sid() -> Option<String> {
        None
    }
    pub struct Pipe;
    impl Pipe {
        pub fn create(_: &str, _: bool) -> Option<Self> {
            None
        }
        pub fn accept(&self) -> bool {
            false
        }
        pub fn read_message(&self, _: Duration, _: usize) -> Option<Vec<u8>> {
            None
        }
        pub fn write_message(&self, _: &[u8], _: Duration) -> bool {
            false
        }
        pub fn wait_closed(&self, _: Duration) {}
        pub fn disconnect(&self) {}
    }
    pub fn exchange(_: &str, _: &[u8], _: Duration) -> Result<(), ForwardError> {
        Err(ForwardError::NoServer)
    }
    pub struct NamedMutex;
    impl NamedMutex {
        pub fn acquire(_: &str, _: Duration) -> Self {
            NamedMutex
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::time::Instant;

    fn name(tag: &str) -> String {
        identity(Some(&format!("unit-{tag}-{}", std::process::id()))).pipe
    }

    /// A server that takes every request at once, reporting the paths.
    fn accepting(pipe: &str) -> std::sync::mpsc::Receiver<Vec<PathBuf>> {
        let server = Server::create(pipe, None).expect("first server");
        let (tx, rx) = std::sync::mpsc::channel();
        server.spawn(move |r| {
            let ack = r.ack.clone();
            tx.send(r.paths.clone()).unwrap();
            ack.unwrap().send(()).unwrap();
            true
        });
        rx
    }

    #[test]
    fn messages_round_trip() {
        let paths = vec![PathBuf::from(r"C:\a b\x.pdf"), PathBuf::from(r"D:\č\y.pdf")];
        assert_eq!(decode(&encode(&paths)), Some(paths));
        assert_eq!(decode(b"something else\nC:\\x.pdf"), None);
        assert_eq!(decode(HELLO.as_bytes()), Some(vec![]));
        let id = identity(None);
        assert!(id.pipe.starts_with(r"\\.\pipe\pdfrust-") && id.mutex.starts_with(r"Local\pdfrust-start-"));
        // The user part is the token's SID, not the USERNAME variable.
        let sid = sys::user_sid().expect("user SID");
        assert!(sid.starts_with("S-1-"), "{sid}");
        assert!(id.pipe.ends_with(&format!("-{sid}")), "{} / {sid}", id.pipe);
        assert_eq!(identity(Some("a b/c")).pipe, r"\\.\pipe\pdfrust-test-abc");
    }

    #[test]
    fn documents_reach_the_server_and_a_second_server_is_refused() {
        let pipe = name("ok");
        assert_eq!(forward(&pipe, &[PathBuf::from("x.pdf")], FORWARD_TIMEOUT), Err(ForwardError::NoServer));
        let rx = accepting(&pipe);
        assert!(Server::create(&pipe, None).is_none(), "only one instance serves");
        let paths = vec![PathBuf::from(r"C:\docs\a.pdf"), PathBuf::from(r"C:\docs\b.pdf")];
        assert_eq!(forward(&pipe, &paths, FORWARD_TIMEOUT), Ok(()));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), paths);
        // And again: the server takes one client after the other.
        assert_eq!(forward(&pipe, &paths[..1], FORWARD_TIMEOUT), Ok(()));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), paths[..1].to_vec());
    }

    #[test]
    fn several_clients_at_once_all_get_through() {
        // Explorer starts one process per selected file.
        let pipe = name("many");
        let rx = accepting(&pipe);
        let clients: Vec<_> = (0..12)
            .map(|i| {
                let pipe = pipe.clone();
                std::thread::spawn(move || forward(&pipe, &[PathBuf::from(format!(r"C:\d\{i}.pdf"))], FORWARD_TIMEOUT))
            })
            .collect();
        for c in clients {
            assert_eq!(c.join().unwrap(), Ok(()));
        }
        let mut got: Vec<_> = (0..12).map(|_| rx.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
        got.sort();
        assert_eq!(got.len(), 12);
    }

    #[test]
    fn a_silent_or_flooding_client_does_not_block_the_others() {
        let pipe = name("dos");
        let rx = accepting(&pipe);
        // A plain client (a fresh instance may take a moment to listen).
        let connect = || {
            for _ in 0..100 {
                if let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).open(&pipe) {
                    return f;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("cannot connect to {pipe}");
        };
        // Connects and never sends anything.
        let silent = connect();
        // Sends far more than a message may hold.
        let flood = {
            use std::io::Write;
            let mut f = connect();
            std::thread::spawn(move || {
                let _ = f.write_all(&vec![b'x'; MAX_MESSAGE + 4096]);
            })
        };
        let t = Instant::now();
        assert_eq!(forward(&pipe, &[PathBuf::from("ok.pdf")], FORWARD_TIMEOUT), Ok(()));
        assert!(t.elapsed() < Duration::from_millis(1500), "{:?}", t.elapsed());
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), vec![PathBuf::from("ok.pdf")]);
        let _ = flood.join();
        assert!(rx.try_recv().is_err(), "the flood was not delivered");
        drop(silent);
    }

    #[test]
    fn a_hung_server_makes_the_client_give_up_quickly() {
        let pipe = name("hung");
        let server = Server::create(&pipe, None).expect("server");
        // The interface never confirms.
        server.spawn(|_| true);
        let t = Instant::now();
        let r = forward(&pipe, &[PathBuf::from("x.pdf")], Duration::from_millis(1500));
        assert!(matches!(r, Err(ForwardError::Failed(_))), "{r:?}");
        assert!(t.elapsed() < Duration::from_millis(4500), "{:?}", t.elapsed());
    }
}
