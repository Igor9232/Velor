//! The update check: a signed manifest, verified exactly as
//! `docs/release/updates.md` ("Verification algorithm") describes.
//!
//! Inert unless this build has both an update source ([`UPDATE_BASE`]) and
//! at least one Active key ([`UPDATE_KEYS`]). The keys are in the
//! repository (public keys, printed by `scripts/release-github.ps1
//! -InitKey`); the source is empty in everyday builds (never a
//! placeholder), so the interface says "Updates are not configured in this
//! build" and nothing is ever requested. A release build gets the source
//! as `PDFRUST_UPDATE_BASE` (see `docs/release/updates.md`).
//!
//! Off by default (`Prefs::mode` = never) until the user chooses; in a
//! configured build the first-run Setup wizard offers automatic checks,
//! ticked. When it runs, it is one HTTPS GET
//! of `<UPDATE_BASE><channel>.json` and one of `... .json.sig` over the
//! program's only transport ([`crate::net::WinHttp`]: system certificate
//! validation, no https -> http redirects, at most 3 redirects, a size cap
//! that does not trust `Content-Length`, a deadline): no identifiers, no
//! version in the query.
//!
//! Order of the checks (the step numbers of the spec, also in the log):
//! 1 fetch with limits, 2 parse the signature document, 3 ECDSA P-256 /
//! SHA-256 over `"Velor-update-manifest-v1\n" || manifest bytes` with an
//! Active embedded key (the bytes as received: never re-serialized),
//! 4 only then parse the manifest strictly, 5 expiry and the rollback
//! counter `sequence`, 6 downgrade protection (offer only a higher
//! version), 7 minimum Windows and the installation kind, 8 download with
//! the exact size, 9 SHA-256 (constant-time compare), 10 Authenticode:
//! with a publisher compiled in ([`UPDATE_PUBLISHER`]) a valid signature by
//! exactly that signer is required; without one an unsigned file is
//! accepted (steps 3 and 9 already tie it to the embedded key), but a
//! signature that is present and broken (changed after signing, revoked,
//! expired, untrusted) is always refused ([`authenticode_rule`]).
//!
//! An installer (MSI, MSIX) is never run automatically: the user clicks
//! "Run installer". A standalone program update (`kind` `exe`: the
//! self-installed copy in `%LOCALAPPDATA%\Programs\Velor`, or a portable
//! copy in a folder it may write) is staged in the data folder's `updates`
//! folder and applied when the user clicks "Update and restart": this
//! program starts the staged one with `--apply-update <pid> <program
//! file>`, which waits for this one to end, swaps the program file
//! ([`replace_exe`]: copy to `.new`, the old one renamed to `.old`, the new
//! one renamed into place, the old one put back on any failure), and starts
//! the updated program, which deletes the staged copy
//! ([`CLEANUP_VAR`]).
//!
//! Everything here except the Windows calls at the bottom is a pure
//! function (or one on explicit paths), tested without any request.

use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use pdfrust_sign::policy::{Fetch, FetchRequest};
use pdfrust_sign::DigestAlg;

// ------------------------------------------------------------ configuration

/// HTTPS base URL of the update files, ending in `/` (for example
/// `https://github.com/<owner>/<repo>/releases/latest/download/`). EMPTY in
/// the repository: a release build sets it, with the environment variable
/// `PDFRUST_UPDATE_BASE` while building (what `scripts/release-github.ps1`
/// does) or by writing it here, together with [`UPDATE_KEYS`].
pub const UPDATE_BASE: &str = match option_env!("PDFRUST_UPDATE_BASE") {
    Some(base) => base,
    None => "",
};

/// The embedded update-signing keys (spec "Keys"): real public keys only,
/// never a placeholder. Each entry: the key id (first 8 bytes of
/// SHA-256 of the 65-byte SEC1 uncompressed point, lowercase hex) and the
/// point itself; [`key_id`] recomputes the id and a key whose listed id
/// differs is never used. `scripts/release-github.ps1 -InitKey` prints the
/// entry of a new key, ready to paste here (a public key: it belongs in
/// the source).
pub const UPDATE_KEYS: &[UpdateKey] = &[
    // update-2026.pem, made 2026-11-22. A public key: commit it; the .pem stays offline.
    UpdateKey {
        id: "890daebdb63de720",
        sec1: [
            0x04, 0x37, 0x44, 0x9f, 0xf6, 0x12, 0xc0, 0x23, 0x6d, 0x22, 0xb0, 0x89, 0x06,
            0xb7, 0xc5, 0x16, 0xac, 0x24, 0x2b, 0x38, 0xc0, 0x68, 0x71, 0xd9, 0xd9, 0x67,
            0xf5, 0x8d, 0xf0, 0x9c, 0xf0, 0x8f, 0x62, 0x69, 0x32, 0x76, 0xcf, 0xa1, 0x76,
            0xfe, 0x67, 0x1b, 0xe4, 0x9d, 0x0d, 0x3c, 0xac, 0x7c, 0x54, 0xd4, 0xda, 0xd8,
            0x5c, 0xb5, 0x61, 0xfd, 0x3b, 0x99, 0xdf, 0x36, 0x1f, 0x9d, 0x21, 0x0a, 0x23,
        ],
        status: KeyStatus::Active,
    },
];

/// The Authenticode signer the downloaded file must carry (the
/// certificate's simple display name, i.e. its CN, as `CertGetNameString`
/// gives it); `PDFRUST_UPDATE_PUBLISHER` while building sets it too. EMPTY:
/// an unsigned file is accepted on the strength of the signed manifest
/// (ECDSA P-256 key + SHA-256), a signed one must carry a signature that
/// `WinVerifyTrust` accepts (the interface shows who signed it). A release
/// with a code-signing certificate sets it, and then every update must be
/// signed by exactly that publisher.
pub const UPDATE_PUBLISHER: &str = match option_env!("PDFRUST_UPDATE_PUBLISHER") {
    Some(publisher) => publisher,
    None => "",
};

/// Domain separation of the signed message.
pub const SIG_PREFIX: &[u8] = b"Velor-update-manifest-v1\n";
/// The manifest's `product` (the same in `scripts/make-update-manifest.ps1`).
pub const PRODUCT: &str = "Velor";
/// Largest manifest read (spec "Files").
pub const MAX_MANIFEST: usize = 64 * 1024;
/// Largest signature document read.
pub const MAX_SIG_DOC: usize = 16 * 1024;
/// Signature entries examined at most.
pub const MAX_SIGNATURES: usize = 8;
/// Largest artifact a manifest may announce.
pub const MAX_ARTIFACT: u64 = 1 << 30;
/// Longest artifact URL.
pub const MAX_URL: usize = 2048;
/// Tolerated clock skew for `expires`.
pub const CLOCK_SKEW: i64 = 24 * 3600;
/// Timeout of each manifest request.
pub const MANIFEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Deadline of the installer download.
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Automatic checks: once in every run, this long after the start (the
/// window is up and the first document drawn: the check never competes
/// with them)...
pub const START_DELAY: Duration = Duration::from_secs(4);
/// ... but not sooner than this after the last check (seconds), so that a
/// program started again and again does not ask each time...
pub const RESTART_COOLDOWN: i64 = 60;
/// ... and then, while the program stays open, again this often (seconds):
/// a version published while the program is open is offered within minutes,
/// not at the next start. A check is two small requests for static files.
pub const AUTO_INTERVAL: i64 = 10 * 60;
/// When the window comes to the front, an automatic check runs at once
/// unless the last one was within this many seconds ([`focus_check_due`]).
pub const FOCUS_COOLDOWN: i64 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStatus {
    /// Verifies manifests.
    Active,
    /// Only recognized (and logged); verifies nothing. (No key is retired
    /// yet.)
    #[allow(dead_code)]
    Retired,
}

#[derive(Debug, Clone, Copy)]
pub struct UpdateKey {
    pub id: &'static str,
    pub sec1: [u8; 65],
    pub status: KeyStatus,
}

/// Whether this build can check for updates at all.
pub fn configured() -> bool {
    configured_with(UPDATE_BASE, UPDATE_KEYS)
}

/// A usable base URL and at least one usable Active key.
pub fn configured_with(base: &str, keys: &[UpdateKey]) -> bool {
    base_ok(base) && keys.iter().any(|k| k.status == KeyStatus::Active && key_usable(k))
}

fn base_ok(base: &str) -> bool {
    base.starts_with("https://") && base.ends_with('/') && base.len() < 512 && crate::net::parse_url(base).is_ok_and(|u| u.https && u.user.is_none())
}

fn key_usable(k: &UpdateKey) -> bool {
    key_id(&k.sec1) == k.id && p256::ecdsa::VerifyingKey::from_sec1_bytes(&k.sec1).is_ok()
}

/// The host the check contacts (shown before the first request).
pub fn update_host() -> Option<String> {
    crate::net::host_of(UPDATE_BASE).filter(|_| base_ok(UPDATE_BASE))
}

/// The two addresses of a channel.
pub fn manifest_urls(base: &str, channel: Channel) -> (String, String) {
    let m = format!("{base}{}.json", channel.code());
    let s = format!("{m}.sig");
    (m, s)
}

// ---------------------------------------------------------------- settings

/// "Check for updates" (Settings).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CheckMode {
    /// No request, ever (the default).
    #[default]
    Never,
    /// Only Help > "Check for updates…".
    OnRequest,
    /// Also by itself: a few seconds after each start, then every few
    /// hours while the program stays open ([`next_auto_check`]).
    Automatic,
}

impl CheckMode {
    pub fn code(self) -> &'static str {
        match self {
            CheckMode::Never => "never",
            CheckMode::OnRequest => "request",
            CheckMode::Automatic => "auto",
        }
    }

    pub fn from_code(s: &str) -> Option<Self> {
        match s {
            "never" | "off" | "no" => Some(CheckMode::Never),
            "request" | "manual" => Some(CheckMode::OnRequest),
            "auto" | "automatic" | "daily" => Some(CheckMode::Automatic),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Channel {
    #[default]
    Stable,
    Beta,
}

impl Channel {
    pub fn code(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Beta => "beta",
        }
    }

    pub fn from_code(s: &str) -> Option<Self> {
        match s {
            "stable" => Some(Channel::Stable),
            "beta" => Some(Channel::Beta),
            _ => None,
        }
    }
}

/// The update part of `settings.txt`: the user's choices and the state the
/// check keeps (the spec keeps `last_sequence` in the settings file, not
/// in the cache folder).
#[derive(Debug, Clone, Copy, Default, Eq)]
pub struct Prefs {
    pub mode: CheckMode,
    /// The user picked `mode` (Settings, the update dialog, the Setup
    /// wizard; [`Prefs::choose`]). Not set: `mode` is the default, which
    /// the first-run Setup wizard offers as "Check for updates
    /// automatically", ticked (`install/dialogs.rs`); a "never" the user
    /// chose is kept there.
    pub chosen: bool,
    /// Automatic checks also while history is off (`--no-history`, "remember
    /// recent documents" off): only when the user ticked it.
    pub auto_when_history_off: bool,
    pub channel: Channel,
    /// Unix seconds of the last check (0: never).
    pub last_check: i64,
    /// Highest verified `sequence` seen per channel (rollback protection).
    pub seq_stable: u64,
    pub seq_beta: u64,
}

/// Only the choices count: the stored state (last check, sequences) is not
/// something the user set, so it does not make the settings "differ from
/// the defaults" (the settings dialog's Reset button).
impl PartialEq for Prefs {
    fn eq(&self, o: &Self) -> bool {
        (self.mode, self.auto_when_history_off, self.channel) == (o.mode, o.auto_when_history_off, o.channel)
    }
}

impl Prefs {
    pub fn last_sequence(&self, c: Channel) -> u64 {
        match c {
            Channel::Stable => self.seq_stable,
            Channel::Beta => self.seq_beta,
        }
    }

    /// The user picked `mode`.
    pub fn choose(&mut self, mode: CheckMode) {
        self.mode = mode;
        self.chosen = true;
    }

    /// Raise (never lower) the stored sequence of `c`.
    pub fn raise_sequence(&mut self, c: Channel, seq: u64) {
        let s = match c {
            Channel::Stable => &mut self.seq_stable,
            Channel::Beta => &mut self.seq_beta,
        };
        *s = (*s).max(seq);
    }

    /// The defaults with the kept state: "Reset to defaults" must not
    /// forget the rollback counters.
    pub fn reset(self) -> Prefs {
        Prefs { last_check: self.last_check, seq_stable: self.seq_stable, seq_beta: self.seq_beta, ..Prefs::default() }
    }

    /// Lines of `settings.txt`.
    pub fn format(&self) -> String {
        format!(
            "update_check={}\nupdate_check_chosen={}\nupdate_auto_when_history_off={}\nupdate_channel={}\nupdate_last_check={}\nupdate_sequence_stable={}\nupdate_sequence_beta={}\n",
            self.mode.code(),
            if self.chosen { "yes" } else { "no" },
            if self.auto_when_history_off { "yes" } else { "no" },
            self.channel.code(),
            self.last_check,
            self.seq_stable,
            self.seq_beta,
        )
    }

    /// One `key=value` line (`value` already trimmed and lower-cased);
    /// `false` when the key is not an update key. A value that cannot be
    /// read keeps the current one.
    pub fn parse_line(&mut self, key: &str, value: &str) -> bool {
        match key {
            "update_check" => self.mode = CheckMode::from_code(value).unwrap_or(self.mode),
            "update_check_chosen" => self.chosen = parse_yes_no(value).unwrap_or(self.chosen),
            "update_auto_when_history_off" => self.auto_when_history_off = parse_yes_no(value).unwrap_or(self.auto_when_history_off),
            "update_channel" => self.channel = Channel::from_code(value).unwrap_or(self.channel),
            "update_last_check" => self.last_check = value.parse::<i64>().ok().filter(|&t| t >= 0).unwrap_or(self.last_check),
            "update_sequence_stable" => self.seq_stable = value.parse().unwrap_or(self.seq_stable),
            "update_sequence_beta" => self.seq_beta = value.parse().unwrap_or(self.seq_beta),
            _ => return false,
        }
        true
    }
}

fn parse_yes_no(value: &str) -> Option<bool> {
    match value {
        "yes" | "true" | "1" | "on" => Some(true),
        "no" | "false" | "0" | "off" => Some(false),
        _ => None,
    }
}

/// When the next automatic check is due: `None` never (not configured, not
/// automatic, or history off without the user's consent), else the time
/// from now (zero: now).
///
/// The first check of a run ([`START_DELAY`] after the start; at least
/// [`RESTART_COOLDOWN`] after the last check, of an earlier run too), then
/// one every [`AUTO_INTERVAL`] after the last. So a version published an
/// hour after this morning's check is found when the program is started
/// again, not a day later.
///
/// Whether the window coming to the front starts an automatic check now:
/// automatic checks are on (as for [`next_auto_check`]), the program has
/// been up for [`START_DELAY`], and the last check is at least
/// [`FOCUS_COOLDOWN`] old. Someone who comes back to the program after a
/// while (or who has just published a version and looks at it) is told
/// about a new version at once, not at the next tick of the interval.
/// Pure, like [`next_auto_check`].
pub fn focus_check_due(p: &Prefs, configured: bool, history_off: bool, uptime: Duration, now: i64) -> bool {
    configured
        && p.mode == CheckMode::Automatic
        && !(history_off && !p.auto_when_history_off)
        && uptime >= START_DELAY
        && (p.last_check <= 0 || now.saturating_sub(p.last_check) >= FOCUS_COOLDOWN)
}

/// Pure: settings, whether history is off, the time since the start, the
/// wall clock (Unix seconds) and whether this run has checked already
/// (automatically or on request).
pub fn next_auto_check(p: &Prefs, configured: bool, history_off: bool, uptime: Duration, now: i64, checked_this_run: bool) -> Option<Duration> {
    if !configured || p.mode != CheckMode::Automatic || (history_off && !p.auto_when_history_off) {
        return None;
    }
    let after_start = START_DELAY.saturating_sub(uptime);
    let gap = if checked_this_run { AUTO_INTERVAL } else { RESTART_COOLDOWN };
    // A clock set back (last check "in the future") waits one gap at most,
    // not until the clock catches up.
    let since = now.saturating_sub(p.last_check).max(0);
    let after_last = if p.last_check <= 0 { 0 } else { gap.saturating_sub(since).clamp(0, gap) };
    Some(after_start.max(Duration::from_secs(after_last as u64)))
}

// --------------------------------------------------------------------- JSON

/// A JSON value (numbers kept as their text).
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    /// Members in document order; duplicate keys are refused while parsing.
    Obj(Vec<(String, Json)>),
}

const JSON_MAX_DEPTH: usize = 8;
const JSON_MAX_VALUES: usize = 4096;
const JSON_MAX_STRING: usize = 8192;

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    /// A non-negative integer written as plain digits (no sign, fraction or
    /// exponent).
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Json::Num(t) if t.bytes().all(|b| b.is_ascii_digit()) => t.parse().ok(),
            _ => None,
        }
    }
}

/// Strict JSON (RFC 8259): UTF-8 without a BOM, one value, no trailing
/// commas or comments, duplicate keys refused, nesting at most 8 deep, at
/// most 4096 values and 8 KiB per string.
pub fn parse_json(bytes: &[u8]) -> Result<Json, String> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err("a byte order mark".into());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "not UTF-8")?;
    let mut r = JsonReader { b: text.as_bytes(), i: 0, values: 0 };
    r.ws();
    let v = r.value(0)?;
    r.ws();
    if r.i != r.b.len() {
        return Err(format!("text after the value at byte {}", r.i));
    }
    Ok(v)
}

struct JsonReader<'a> {
    b: &'a [u8],
    i: usize,
    values: usize,
}

impl JsonReader<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn err<T>(&self, what: &str) -> Result<T, String> {
        Err(format!("{what} at byte {}", self.i))
    }

    fn eat(&mut self, c: u8) -> Result<(), String> {
        if self.peek() == Some(c) {
            self.i += 1;
            Ok(())
        } else {
            self.err(&format!("'{}' expected", c as char))
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json, String> {
        self.values += 1;
        if self.values > JSON_MAX_VALUES {
            return self.err("too many values");
        }
        match self.peek() {
            Some(b'{') => self.object(depth + 1),
            Some(b'[') => self.array(depth + 1),
            Some(b'"') => self.string().map(Json::Str),
            Some(b't') => self.word("true", Json::Bool(true)),
            Some(b'f') => self.word("false", Json::Bool(false)),
            Some(b'n') => self.word("null", Json::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => self.err("a value expected"),
            None => self.err("unexpected end"),
        }
    }

    fn word(&mut self, w: &str, v: Json) -> Result<Json, String> {
        if self.b[self.i..].starts_with(w.as_bytes()) {
            self.i += w.len();
            Ok(v)
        } else {
            self.err("a bad literal")
        }
    }

    fn object(&mut self, depth: usize) -> Result<Json, String> {
        if depth > JSON_MAX_DEPTH {
            return self.err("nested too deeply");
        }
        self.eat(b'{')?;
        let mut members: Vec<(String, Json)> = Vec::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Ok(Json::Obj(members));
        }
        loop {
            self.ws();
            if self.peek() != Some(b'"') {
                return self.err("a key expected");
            }
            let k = self.string()?;
            if members.iter().any(|(m, _)| *m == k) {
                return self.err(&format!("duplicate key \"{k}\""));
            }
            self.ws();
            self.eat(b':')?;
            self.ws();
            let v = self.value(depth)?;
            members.push((k, v));
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Ok(Json::Obj(members));
                }
                _ => return self.err("',' or '}' expected"),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Json, String> {
        if depth > JSON_MAX_DEPTH {
            return self.err("nested too deeply");
        }
        self.eat(b'[')?;
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            self.ws();
            items.push(self.value(depth)?);
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return self.err("',' or ']' expected"),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let h = self.b.get(self.i..self.i + 4).ok_or("a short \\u escape")?;
        if !h.iter().all(u8::is_ascii_hexdigit) {
            return self.err("a bad \\u escape");
        }
        self.i += 4;
        Ok(u32::from_str_radix(std::str::from_utf8(h).unwrap_or("0"), 16).unwrap_or(0))
    }

    fn string(&mut self) -> Result<String, String> {
        self.eat(b'"')?;
        let mut out: Vec<u8> = Vec::new();
        loop {
            if out.len() > JSON_MAX_STRING {
                return self.err("a string too long");
            }
            let Some(c) = self.peek() else { return self.err("an unterminated string") };
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let Some(e) = self.peek() else { return self.err("an unterminated escape") };
                    self.i += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let u = self.hex4()?;
                            let cp = if (0xD800..0xDC00).contains(&u) {
                                if self.b.get(self.i..self.i + 2) != Some(b"\\u") {
                                    return self.err("a lone surrogate");
                                }
                                self.i += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return self.err("a lone surrogate");
                                }
                                0x10000 + ((u - 0xD800) << 10) + (lo - 0xDC00)
                            } else if (0xDC00..0xE000).contains(&u) {
                                return self.err("a lone surrogate");
                            } else {
                                u
                            };
                            char::from_u32(cp).ok_or("a bad code point")?
                        }
                        _ => return self.err("a bad escape"),
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                0..=0x1F => return self.err("a control character in a string"),
                _ => out.push(c),
            }
        }
        // The input is UTF-8 and escapes produce UTF-8.
        String::from_utf8(out).map_err(|_| "not UTF-8".into())
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.i;
        let digits = |r: &mut Self| {
            let s = r.i;
            while r.peek().is_some_and(|c| c.is_ascii_digit()) {
                r.i += 1;
            }
            r.i - s
        };
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.peek() {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                digits(self);
            }
            _ => return self.err("a bad number"),
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            if digits(self) == 0 {
                return self.err("a bad fraction");
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if digits(self) == 0 {
                return self.err("a bad exponent");
            }
        }
        if self.i - start > 40 {
            return self.err("a number too long");
        }
        Ok(Json::Num(String::from_utf8_lossy(&self.b[start..self.i]).into_owned()))
    }
}

// ---------------------------------------------------------- small formats

/// `MAJOR.MINOR.PATCH`, each 0..=65535, compared numerically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(pub u16, pub u16, pub u16);

impl Version {
    /// Exactly three dot-separated decimal numbers (no prefix, no suffix).
    pub fn parse(s: &str) -> Option<Version> {
        let mut it = s.split('.');
        let mut n = || -> Option<u16> {
            let p = it.next()?;
            if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            p.parse::<u32>().ok().filter(|&v| v <= 65535).map(|v| v as u16)
        };
        let v = Version(n()?, n()?, n()?);
        it.next().is_none().then_some(v)
    }

    /// The running program's version (`CARGO_PKG_VERSION`; a pre-release
    /// or build suffix is ignored for the comparison).
    pub fn installed() -> Version {
        let v = env!("CARGO_PKG_VERSION");
        let core = v.split(['-', '+']).next().unwrap_or(v);
        Version::parse(core).unwrap_or(Version(0, 0, 0))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// A Windows version `MAJOR.MINOR.BUILD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct OsVersion(pub u32, pub u32, pub u32);

impl OsVersion {
    pub fn parse(s: &str) -> Option<OsVersion> {
        let mut it = s.split('.');
        let mut n = || -> Option<u32> {
            let p = it.next()?;
            if p.is_empty() || p.len() > 9 || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            p.parse().ok()
        };
        let v = OsVersion(n()?, n()?, n()?);
        it.next().is_none().then_some(v)
    }
}

impl std::fmt::Display for OsVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` (RFC 3339, UTC, no fraction) to Unix seconds.
pub fn parse_utc(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || b[19] != b'Z' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let p = &b[r];
        p.iter().all(u8::is_ascii_digit).then(|| p.iter().fold(0i64, |a, &d| a * 10 + i64::from(d - b'0')))
    };
    let (y, mo, d, h, mi, se) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days_in = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=12).contains(&mo) || d < 1 || d > days_in[(mo - 1) as usize] || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    Some(pdfrust_sign::time::from_civil(y, mo as u32, d as u32) * 86_400 + h * 3600 + mi * 60 + se)
}

/// Strict standard base64 (RFC 4648 alphabet, padding required, no white
/// space).
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if !b.len().is_multiple_of(4) {
        return None;
    }
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(b.len() / 4 * 3);
    for (n, q) in b.chunks(4).enumerate() {
        let last = n + 1 == b.len() / 4;
        let pad = q.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let mut acc = 0u32;
        for &c in &q[..4 - pad] {
            acc = (acc << 6) | val(c)?;
        }
        acc <<= 6 * pad as u32;
        let bytes = [(acc >> 16) as u8, (acc >> 8) as u8, acc as u8];
        // Bits beyond the data must be zero (one encoding per value).
        if (pad == 1 && bytes[2] != 0) || (pad == 2 && bytes[1] != 0) {
            return None;
        }
        out.extend_from_slice(&bytes[..3 - pad]);
    }
    Some(out)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256(parts: &[&[u8]]) -> Vec<u8> {
    DigestAlg::Sha256.digest(parts)
}

/// The key id of a SEC1 uncompressed point.
pub fn key_id(sec1: &[u8; 65]) -> String {
    hex(&sha256(&[sec1])[..8])
}

/// Equal without an early exit on the first difference.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// ---------------------------------------------------------------- manifest

/// How this copy was installed, and what an artifact is; an update is
/// downloaded only for a matching kind ([`downloadable`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    MsiPerUser,
    MsiPerMachine,
    Msix,
    /// The portable ZIP: only told that a new version exists (unless the
    /// update is a standalone program it can take in place).
    Zip,
    /// A standalone `Velor.exe`: as an installation, the self-installed
    /// copy (`Velor.exe --install`: `%LOCALAPPDATA%\Programs\Velor` with
    /// its own `Uninstall\Velor` entry, which the MSI does not write); as
    /// an artifact, the program file that replaces the running one in place.
    Exe,
}

impl Kind {
    pub fn code(self) -> &'static str {
        match self {
            Kind::MsiPerUser => "msi-peruser",
            Kind::MsiPerMachine => "msi-permachine",
            Kind::Msix => "msix",
            Kind::Zip => "zip",
            Kind::Exe => "exe",
        }
    }

    pub fn from_code(s: &str) -> Option<Kind> {
        [Kind::MsiPerUser, Kind::MsiPerMachine, Kind::Msix, Kind::Zip, Kind::Exe].into_iter().find(|k| k.code() == s)
    }

    /// File extension of the artifact.
    pub fn extension(self) -> &'static str {
        match self {
            Kind::MsiPerUser | Kind::MsiPerMachine => "msi",
            Kind::Msix => "msix",
            Kind::Zip => "zip",
            Kind::Exe => "exe",
        }
    }
}

/// A manifest that passed every rule of the field table.
#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    pub channel: Channel,
    pub version: Version,
    pub sequence: u64,
    pub published: i64,
    pub expires: i64,
    pub minimum_os: OsVersion,
    pub kind: Kind,
    pub url: String,
    pub size: u64,
    pub sha256: [u8; 32],
    /// Empty or an https address.
    pub release_notes_url: String,
}

/// Why a check or a download stopped. `step` is the spec's step number;
/// the log gets [`Failure::log`], the interface one sentence for the kind.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    NotConfigured,
    /// A request failed (step 1, or 8 for the installer).
    Fetch { step: u8, detail: String },
    /// A body larger than its limit (step 1).
    TooLarge(&'static str),
    /// The signature document cannot be read (step 2).
    SignatureDoc(String),
    /// No entry verified with an Active key (step 3).
    NotVerified { seen: Vec<String>, retired: Vec<String> },
    /// `schema` is not 1 (step 4): an older app cannot read it.
    Schema(u64),
    /// A field breaks the field table (step 4).
    Manifest(String),
    /// `expires` passed (step 5).
    Expired { expires: i64 },
    /// `sequence` lower than one already seen (step 5).
    Replayed { sequence: u64, last: u64 },
    /// The artifact address is not https (step 8).
    NotHttps,
    /// The download's length differs (step 8).
    Size { expected: u64, got: u64 },
    /// SHA-256 mismatch (step 9).
    Hash,
    /// An `exe` artifact that is not a Windows x64 program (step 9).
    NotProgram,
    /// Saving the file (step 8/9).
    Save(String),
    /// Authenticode (step 10).
    Authenticode(AuthFailure),
}

/// Why the installer's Authenticode signature was refused.
#[derive(Debug, Clone, PartialEq)]
pub enum AuthFailure {
    NotSigned,
    /// The file was changed after signing.
    BadDigest,
    Revoked,
    Expired,
    /// Not trusted for another reason (`WinVerifyTrust` HRESULT).
    Untrusted(i32),
    /// Signed by someone else than [`UPDATE_PUBLISHER`].
    WrongPublisher { found: String },
    /// Not available on this system.
    #[cfg_attr(windows, allow(dead_code))]
    Unavailable,
}

impl Failure {
    pub fn step(&self) -> u8 {
        match self {
            Failure::NotConfigured => 0,
            Failure::Fetch { step, .. } => *step,
            Failure::TooLarge(_) => 1,
            Failure::SignatureDoc(_) => 2,
            Failure::NotVerified { .. } => 3,
            Failure::Schema(_) | Failure::Manifest(_) => 4,
            Failure::Expired { .. } | Failure::Replayed { .. } => 5,
            Failure::NotHttps | Failure::Size { .. } | Failure::Save(_) => 8,
            Failure::Hash | Failure::NotProgram => 9,
            Failure::Authenticode(_) => 10,
        }
    }

    /// The log line (never shown in the interface).
    pub fn log(&self) -> String {
        let what = match self {
            Failure::NotConfigured => "updates are not configured in this build".to_owned(),
            Failure::Fetch { detail, .. } => format!("request failed: {detail}"),
            Failure::TooLarge(what) => format!("the {what} is larger than its limit"),
            Failure::SignatureDoc(e) => format!("signature document: {e}"),
            Failure::NotVerified { seen, retired } => {
                format!("the update information could not be verified (key ids seen: [{}]; retired: [{}])", seen.join(", "), retired.join(", "))
            }
            Failure::Schema(s) => format!("manifest schema {s} is not read by this version"),
            Failure::Manifest(e) => format!("manifest: {e}"),
            Failure::Expired { expires } => format!("update information is out of date (expired {expires})"),
            Failure::Replayed { sequence, last } => format!("a replayed older manifest (sequence {sequence} < {last})"),
            Failure::NotHttps => "the artifact address is not https".to_owned(),
            Failure::Size { expected, got } => format!("downloaded {got} bytes, the manifest says {expected}"),
            Failure::Hash => "SHA-256 of the download differs from the manifest".to_owned(),
            Failure::NotProgram => "the exe artifact is not a Windows x64 program".to_owned(),
            Failure::Save(e) => format!("could not save the installer: {e}"),
            Failure::Authenticode(a) => format!("Authenticode: {a:?}"),
        };
        format!("update step {}: {what}", self.step())
    }
}

/// Steps 2 and 3: the key id of the first entry that verifies `manifest`
/// with an Active key of `keys`.
pub fn verify_signature(manifest: &[u8], sig_doc: &[u8], keys: &[UpdateKey]) -> Result<String, Failure> {
    use p256::ecdsa::signature::hazmat::PrehashVerifier;
    if sig_doc.len() > MAX_SIG_DOC {
        return Err(Failure::TooLarge("signature document"));
    }
    let doc = parse_json(sig_doc).map_err(Failure::SignatureDoc)?;
    if !matches!(doc, Json::Obj(_)) {
        return Err(Failure::SignatureDoc("not an object".into()));
    }
    if doc.get("schema").and_then(Json::as_u64) != Some(1) {
        return Err(Failure::SignatureDoc("schema is not 1".into()));
    }
    let Some(Json::Arr(entries)) = doc.get("signatures") else {
        return Err(Failure::SignatureDoc("no signatures array".into()));
    };
    let digest = sha256(&[SIG_PREFIX, manifest]);
    let (mut seen, mut retired) = (Vec::new(), Vec::new());
    for e in entries.iter().take(MAX_SIGNATURES) {
        let (Some(id), Some(alg), Some(sig)) = (e.get("key_id").and_then(Json::as_str), e.get("alg").and_then(Json::as_str), e.get("sig").and_then(Json::as_str))
        else {
            continue;
        };
        if id.len() != 16 || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            continue;
        }
        seen.push(id.to_owned());
        if alg != "ES256" {
            continue;
        }
        let Some(key) = keys.iter().find(|k| k.id == id) else { continue };
        if key.status != KeyStatus::Active {
            retired.push(id.to_owned());
            continue;
        }
        if key_id(&key.sec1) != id {
            continue;
        }
        let Some(raw) = base64_decode(sig).filter(|r| r.len() == 64) else { continue };
        let Ok(vk) = p256::ecdsa::VerifyingKey::from_sec1_bytes(&key.sec1) else { continue };
        // Rejects r or s = 0 or >= n; high S is accepted (spec step 3).
        let Ok(sig) = p256::ecdsa::Signature::from_slice(&raw) else { continue };
        if vk.verify_prehash(&digest, &sig).is_ok() {
            return Ok(id.to_owned());
        }
    }
    Err(Failure::NotVerified { seen, retired })
}

/// Exactly 64 lowercase hex digits.
pub fn parse_sha256(h: &str) -> Option<[u8; 32]> {
    if h.len() != 64 || !h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

fn https_url_ok(u: &str) -> bool {
    u.starts_with("https://") && u.len() <= MAX_URL && !u.bytes().any(|b| b <= b' ' || b == 0x7F || b == b'"') && crate::net::parse_url(u).is_ok_and(|p| p.https && p.user.is_none())
}

/// Step 4: the manifest's rules (call only after [`verify_signature`]).
pub fn parse_manifest(bytes: &[u8], channel: Channel) -> Result<Manifest, Failure> {
    if bytes.len() > MAX_MANIFEST {
        return Err(Failure::TooLarge("manifest"));
    }
    let bad = |what: &str| Failure::Manifest(what.to_owned());
    let doc = parse_json(bytes).map_err(Failure::Manifest)?;
    if !matches!(doc, Json::Obj(_)) {
        return Err(bad("not an object"));
    }
    match doc.get("schema").and_then(Json::as_u64) {
        Some(1) => {}
        Some(s) => return Err(Failure::Schema(s)),
        None => return Err(bad("schema missing")),
    }
    let s = |k: &str| doc.get(k).and_then(Json::as_str).ok_or_else(|| bad(&format!("{k} missing or not a string")));
    let n = |k: &str| doc.get(k).and_then(Json::as_u64).ok_or_else(|| bad(&format!("{k} missing or not an integer")));
    if s("product")? != PRODUCT {
        return Err(bad("another product"));
    }
    if s("channel")? != channel.code() {
        return Err(bad("another channel"));
    }
    if s("arch")? != "x64" {
        return Err(bad("another architecture"));
    }
    let version = Version::parse(s("version")?).ok_or_else(|| bad("version is not MAJOR.MINOR.PATCH"))?;
    let sequence = n("sequence")?;
    if sequence == 0 || sequence >= 1 << 53 {
        return Err(bad("sequence out of range"));
    }
    let published = parse_utc(s("published")?).ok_or_else(|| bad("published is not RFC 3339 UTC"))?;
    let expires = parse_utc(s("expires")?).ok_or_else(|| bad("expires is not RFC 3339 UTC"))?;
    let minimum_os = OsVersion::parse(s("minimum_os")?).ok_or_else(|| bad("minimum_os is not MAJOR.MINOR.BUILD"))?;
    let kind = Kind::from_code(s("kind")?).ok_or_else(|| bad("unknown kind"))?;
    let url = s("url")?;
    if !https_url_ok(url) {
        return Err(bad("url is not an https address"));
    }
    let size = n("size")?;
    if size == 0 || size > MAX_ARTIFACT {
        return Err(bad("size out of range"));
    }
    let sha256 = parse_sha256(s("sha256")?).ok_or_else(|| bad("sha256 is not 64 lowercase hex digits"))?;
    let notes = s("release_notes_url")?;
    if !notes.is_empty() && !https_url_ok(notes) {
        return Err(bad("release_notes_url is not an https address"));
    }
    Ok(Manifest { channel, version, sequence, published, expires, minimum_os, kind, url: url.to_owned(), size, sha256, release_notes_url: notes.to_owned() })
}

/// What the running program brings to a check.
#[derive(Debug, Clone, Copy)]
pub struct CheckContext {
    pub installed: Version,
    pub channel: Channel,
    /// `last_sequence[channel]` from the settings.
    pub last_sequence: u64,
    /// Unix seconds.
    pub now: i64,
    pub os: OsVersion,
    pub kind: Kind,
    /// The running program file's folder can be written ([`exe_replaceable`]):
    /// an `exe` update can replace it in place.
    pub in_place: bool,
}

/// What may be offered (steps 6 and 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    /// Equal or lower version: never a downgrade.
    UpToDate,
    /// Newer, but needs a newer Windows.
    RequiresOs,
    /// Newer, packaged for another installation kind (or this is the
    /// portable copy): the release notes link only.
    NotesOnly,
    /// Newer and downloadable: an installer to run, or (`kind` `exe`) a
    /// program to put in place with "Update and restart".
    Download,
}

/// Step 7's kind rule: whether an artifact of kind `artifact` is offered
/// for download to a copy installed as `installed` (`in_place`: the running
/// program file's folder can be written).
pub fn downloadable(installed: Kind, artifact: Kind, in_place: bool) -> bool {
    match (installed, artifact) {
        // A standalone program replaces the running one: the self-installed
        // copy, and a portable one where it may write.
        (Kind::Exe | Kind::Zip, Kind::Exe) => in_place,
        // Before `exe` existed the self-installed copy counted as
        // `msi-peruser` (the same folder): such manifests still reach it.
        (Kind::Exe, Kind::MsiPerUser) => true,
        // A portable copy has no installer to run.
        (Kind::Zip, _) => false,
        // An MSI or MSIX installation is never patched behind its back.
        (a, b) => a == b,
    }
}

/// A verified manifest and what it allows.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked {
    pub manifest: Manifest,
    pub key_id: String,
    pub offer: Offer,
    /// How the running copy was installed.
    pub installed_kind: Kind,
}

/// Steps 2-7 on the two downloaded bodies. The caller stores
/// `manifest.sequence` as the new `last_sequence` when it is higher (also
/// for [`Offer::UpToDate`]), before anything is downloaded.
pub fn evaluate(manifest: &[u8], sig_doc: &[u8], keys: &[UpdateKey], cx: &CheckContext) -> Result<Checked, Failure> {
    if manifest.len() > MAX_MANIFEST {
        return Err(Failure::TooLarge("manifest"));
    }
    let key_id = verify_signature(manifest, sig_doc, keys)?;
    let m = parse_manifest(manifest, cx.channel)?;
    if m.expires <= cx.now - CLOCK_SKEW {
        return Err(Failure::Expired { expires: m.expires });
    }
    if m.sequence < cx.last_sequence {
        return Err(Failure::Replayed { sequence: m.sequence, last: cx.last_sequence });
    }
    let offer = if m.version <= cx.installed {
        Offer::UpToDate
    } else if m.minimum_os > cx.os {
        Offer::RequiresOs
    } else if !downloadable(cx.kind, m.kind, cx.in_place) {
        Offer::NotesOnly
    } else {
        Offer::Download
    };
    Ok(Checked { manifest: m, key_id, offer, installed_kind: cx.kind })
}

/// Step 1 and 2-7: fetch both files with `fetch` and evaluate them.
pub fn check(fetch: &dyn Fetch, base: &str, keys: &[UpdateKey], cx: &CheckContext) -> Result<Checked, Failure> {
    if !configured_with(base, keys) {
        return Err(Failure::NotConfigured);
    }
    let (murl, surl) = manifest_urls(base, cx.channel);
    let get = |url: &str, max_len: usize| {
        fetch.fetch(&FetchRequest { url, body: None, content_type: None, max_len, timeout: MANIFEST_TIMEOUT }).map_err(|e| Failure::Fetch { step: 1, detail: e })
    };
    let manifest = get(&murl, MAX_MANIFEST)?;
    let sig = get(&surl, MAX_SIG_DOC)?;
    evaluate(&manifest, &sig, keys, cx)
}

// ---------------------------------------------------------------- download

/// The file name the installer is saved as: the last segment of its
/// address when that is a plain name with the kind's extension, else
/// `Velor-<version>-update.<ext>`.
pub fn file_name(m: &Manifest) -> String {
    let ext = m.kind.extension();
    let path = m.url.split(['?', '#']).next().unwrap_or("");
    let last = path.rsplit('/').next().unwrap_or("");
    let plain = !last.is_empty()
        && last.len() <= 120
        && !last.starts_with('.')
        && last.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && last.to_ascii_lowercase().ends_with(&format!(".{ext}"));
    if plain {
        last.to_owned()
    } else {
        format!("Velor-{}-update.{ext}", m.version)
    }
}

/// Steps 8 and 9 on a downloaded body: the exact size and SHA-256.
pub fn check_download(m: &Manifest, body: &[u8]) -> Result<(), Failure> {
    if body.len() as u64 != m.size {
        return Err(Failure::Size { expected: m.size, got: body.len() as u64 });
    }
    if !ct_eq(&sha256(&[body]), &m.sha256) {
        return Err(Failure::Hash);
    }
    Ok(())
}

/// Write `body` to a new file `name` in `dir` (never over an existing
/// file: "name (1).msi", ...).
pub fn save_new(dir: &Path, name: &str, body: &[u8]) -> Result<PathBuf, Failure> {
    use std::io::Write;
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) => (s.to_owned(), format!(".{e}")),
        None => (name.to_owned(), String::new()),
    };
    for i in 0..100 {
        let p = if i == 0 { dir.join(name) } else { dir.join(format!("{stem} ({i}){ext}")) };
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(mut f) => {
                let r = f.write_all(body).and_then(|_| f.sync_all());
                drop(f);
                return match r {
                    Ok(()) => Ok(p),
                    Err(e) => {
                        let _ = std::fs::remove_file(&p);
                        Err(Failure::Save(e.to_string()))
                    }
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(Failure::Save(e.to_string())),
        }
    }
    Err(Failure::Save("no free file name".into()))
}

/// The name a program update (`kind` `exe`) is staged under: the cleanup
/// after the update deletes only such names ([`is_staged_file`]).
pub fn staged_name(v: Version) -> String {
    format!("{STAGED_PREFIX}{v}.exe")
}

/// The start of a staged program's name ([`staged_name`]).
const STAGED_PREFIX: &str = "velor-";
/// What builds before the rename to Velor staged (`pdfrust-<version>.exe`):
/// still recognized, so such a copy is cleaned up too.
const LEGACY_STAGED_PREFIX: &str = "pdfrust-";

/// A downloaded, verified installer or program update.
#[derive(Debug, Clone, PartialEq)]
pub struct Downloaded {
    pub path: PathBuf,
    /// Who signed it (Authenticode). `None`: not signed, verified by the
    /// update key alone (the signed manifest's SHA-256), which is accepted
    /// only while no publisher is compiled in.
    pub signer: Option<String>,
    pub kind: Kind,
    pub version: Version,
    pub size: u64,
    pub sha256: [u8; 32],
}

/// Steps 8-10: download `m.url` into `dir`, check its size and SHA-256
/// before anything is written (and that an `exe` is an x64 program), then
/// its Authenticode signature: `trust` is `WinVerifyTrust`
/// ([`verify_trust`]), judged by [`authenticode_rule`] with `publisher`
/// (the file is deleted again when that fails). An installer goes to
/// `dir` under its own name with the zone mark of a download; a program
/// update is staged as [`staged_name`] (an earlier attempt's file of that
/// name is replaced) without one: this program starts it itself, after
/// checking it again.
pub fn download(
    fetch: &dyn Fetch,
    m: &Manifest,
    dir: &Path,
    trust: &dyn Fn(&Path) -> Result<String, AuthFailure>,
    publisher: &str,
) -> Result<Downloaded, Failure> {
    if !https_url_ok(&m.url) {
        return Err(Failure::NotHttps);
    }
    let max_len = usize::try_from(m.size.saturating_add(1)).unwrap_or(usize::MAX);
    let body = fetch.fetch(&FetchRequest { url: &m.url, body: None, content_type: None, max_len, timeout: DOWNLOAD_TIMEOUT }).map_err(|e| {
        if e.contains("larger than") {
            Failure::Size { expected: m.size, got: m.size + 1 }
        } else {
            Failure::Fetch { step: 8, detail: e }
        }
    })?;
    check_download(m, &body)?;
    let exe = m.kind == Kind::Exe;
    let pe = pe_info(&body);
    if exe && !pe.is_some_and(|p| p.x64) {
        return Err(Failure::NotProgram);
    }
    let path = if exe {
        let name = staged_name(m.version);
        let _ = std::fs::remove_file(dir.join(&name));
        save_new(dir, &name, &body)?
    } else {
        let p = save_new(dir, &file_name(m), &body)?;
        mark_of_the_web(&p, &m.url);
        p
    };
    match authenticode_rule(publisher, trust(&path), pe.is_some_and(|p| p.signed)) {
        Ok(signer) => Ok(Downloaded { path, signer, kind: m.kind, version: m.version, size: m.size, sha256: m.sha256 }),
        Err(a) => {
            let _ = std::fs::remove_file(&path);
            Err(Failure::Authenticode(a))
        }
    }
}

/// The file at `path` is still exactly the verified download (it waited in
/// a folder of the user before it is started).
pub fn verify_file(path: &Path, size: u64, sha256: &[u8; 32]) -> Result<(), String> {
    let body = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if body.len() as u64 != size || !ct_eq(&self::sha256(&[&body]), sha256) {
        return Err(format!("{} no longer matches the signed update information", path.display()));
    }
    Ok(())
}

/// What the header of a Windows program says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeInfo {
    /// `IMAGE_FILE_MACHINE_AMD64`.
    pub x64: bool,
    /// The certificate table (where Authenticode puts the signature) is
    /// not empty.
    pub signed: bool,
}

/// The PE header of `b` (`None`: not a PE file, or cut short).
pub fn pe_info(b: &[u8]) -> Option<PeInfo> {
    let u16_at = |o: usize| b.get(o..o.checked_add(2)?).map(|s| u16::from_le_bytes([s[0], s[1]]));
    let u32_at = |o: usize| b.get(o..o.checked_add(4)?).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
    if b.get(..2)? != b"MZ" {
        return None;
    }
    let pe = u32_at(0x3C)? as usize;
    if b.get(pe..pe.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let coff = pe + 4;
    let machine = u16_at(coff)?;
    let opt_size = u16_at(coff + 16)? as usize;
    let opt = coff + 20;
    // Where NumberOfRvaAndSizes and the data directories are.
    let (count_at, dirs) = match u16_at(opt)? {
        0x20B => (opt + 108, opt + 112),
        0x10B => (opt + 92, opt + 96),
        _ => return None,
    };
    let count = u32_at(count_at)? as usize;
    // IMAGE_DIRECTORY_ENTRY_SECURITY (index 4): file offset and size.
    const SECURITY: usize = 4;
    let signed = if count > SECURITY && dirs + (SECURITY + 1) * 8 <= opt + opt_size {
        let (at, size) = (u32_at(dirs + SECURITY * 8)?, u32_at(dirs + SECURITY * 8 + 4)?);
        at != 0 && size != 0
    } else {
        false
    };
    Some(PeInfo { x64: machine == 0x8664, signed })
}

/// The zone mark browsers give downloads (SmartScreen checks the file when
/// it is run). Best effort: not every file system keeps it.
fn mark_of_the_web(path: &Path, url: &str) {
    if !cfg!(windows) {
        return;
    }
    let mut ads = path.as_os_str().to_owned();
    ads.push(":Zone.Identifier");
    let text = format!("[ZoneTransfer]\r\nZoneId=3\r\nHostUrl={}\r\n", crate::net::redact(url));
    if let Err(e) = std::fs::write(PathBuf::from(ads), text) {
        log::info!("update: no zone mark on the download: {e}");
    }
}

/// The publisher rule of step 10 on the signer `WinVerifyTrust` accepted.
pub fn publisher_ok(expected: &str, signer: &str) -> Result<(), AuthFailure> {
    if expected.is_empty() || signer == expected {
        Ok(())
    } else {
        Err(AuthFailure::WrongPublisher { found: signer.to_owned() })
    }
}

/// `TRUST_E_NOSIGNATURE`: what a signature that is there but cannot be
/// read is refused as.
const TRUST_E_NOSIGNATURE: i32 = 0x800B_0100_u32 as i32;

/// Step 10's rule on what `WinVerifyTrust` said about a download that
/// passed steps 1-9 (`embedded_signature`: its PE header has a certificate
/// table). Returns the signer, or `None` for an accepted unsigned file.
///
/// * `publisher` set (a release with a code-signing certificate): a valid
///   signature by exactly that signer is required; unsigned is refused.
/// * `publisher` empty: a valid signature passes (the interface names the
///   signer); an unsigned file passes too, authenticated by the embedded
///   ECDSA P-256 key and the exact SHA-256 of steps 3 and 9.
/// * Always: a signature that is present but broken (changed after
///   signing, revoked, expired, untrusted, or one `WinVerifyTrust` calls
///   absent although the header has one) is refused.
pub fn authenticode_rule(publisher: &str, trust: Result<String, AuthFailure>, embedded_signature: bool) -> Result<Option<String>, AuthFailure> {
    match trust {
        Ok(signer) => publisher_ok(publisher, &signer).map(|()| Some(signer)),
        Err(AuthFailure::NotSigned) if embedded_signature => Err(AuthFailure::Untrusted(TRUST_E_NOSIGNATURE)),
        Err(AuthFailure::NotSigned) if publisher.is_empty() => Ok(None),
        Err(a) => Err(a),
    }
}

/// `WinVerifyTrust` on a file: the signer's name, or why not.
pub fn verify_trust(path: &Path) -> Result<String, AuthFailure> {
    imp::verify_trust(path)
}

// -------------------------------------------------------- the running system

/// How this copy was installed: packaged (MSIX), the per-user folder (the
/// self-installer when its own uninstall entry `Uninstall\Velor` is
/// there, else the per-user MSI), `%ProgramFiles%\PDFRUST` (MSI per
/// machine), else portable.
pub fn install_kind() -> Kind {
    if imp::packaged() {
        return Kind::Msix;
    }
    if let Ok(l) = crate::install::Layout::current() {
        if crate::install::running_from(&l) {
            return if crate::install::status(&l).version.is_some() { Kind::Exe } else { Kind::MsiPerUser };
        }
    }
    let Ok(me) = std::env::current_exe() else { return Kind::Zip };
    let me = me.to_string_lossy().to_lowercase();
    let machine = ["ProgramW6432", "ProgramFiles"].iter().filter_map(std::env::var_os).any(|pf| {
        let dir = format!("{}\\pdfrust\\", pf.to_string_lossy().trim_end_matches('\\').to_lowercase());
        me.starts_with(&dir)
    });
    if machine {
        Kind::MsiPerMachine
    } else {
        Kind::Zip
    }
}

/// The running Windows version (`RtlGetVersion`).
pub fn os_version() -> OsVersion {
    imp::os_version()
}

/// The user's Downloads folder.
pub fn downloads_dir() -> Option<PathBuf> {
    imp::downloads().or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("Downloads"))).filter(|p| p.is_dir())
}

/// Start the installer the user asked for (never automatically): MSI with
/// `msiexec /i "<file>" /passive` (per machine elevated), MSIX with App
/// Installer.
pub fn run_installer(d: &Downloaded) -> Result<(), String> {
    let file = d.path.display().to_string();
    match d.kind {
        Kind::MsiPerUser => imp::shell("open", "msiexec.exe", Some(&format!("/i \"{file}\" /passive"))),
        Kind::MsiPerMachine => imp::shell("runas", "msiexec.exe", Some(&format!("/i \"{file}\" /passive"))),
        Kind::Msix => imp::shell("open", &file, None),
        Kind::Zip => Err("a portable copy is not installed".into()),
        Kind::Exe => Err("a program update is applied with \"Update and restart\"".into()),
    }
}

/// Unix seconds now.
pub fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

// ------------------------------------------------- in-place program update

/// Set by the helper for the program it starts after an update: the staged
/// file to delete ([`command_line`]). An environment variable, so the
/// program's own command line stays as it always is.
pub const CLEANUP_VAR: &str = "PDFRUST_CLEANUP_STAGED_UPDATE";
/// How long the helper waits for the old program to end before it asks.
pub const EXIT_WAIT: Duration = Duration::from_secs(15);

const APPLY_USAGE: &str = "usage: velor-<version>.exe --apply-update <pid> <program file> [--target-version X.Y.Z] [--sha256 <hex>]\n\
     (started by Velor itself for \"Update and restart\"; it runs only from the updates folder)\n";

/// Comparable form of a path: `\\?\` dropped, separators unified, lower case.
fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.trim_end_matches('\\').to_lowercase()
}

/// The resolved form of an existing path (else the path as given).
fn canon_key(p: &Path) -> String {
    path_key(&std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned()))
}

/// Where program updates are staged: the data folder's `updates` (next to
/// the settings, previews and log), else `%TEMP%\pdfrust-updates`.
pub fn staged_dirs() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = crate::previews::data_root().map(|d| d.join("updates")).into_iter().collect();
    v.push(std::env::temp_dir().join("pdfrust-updates"));
    v
}

/// The first of [`staged_dirs`] that exists (or can be made) and accepts a
/// new file.
pub fn staging_dir() -> Option<PathBuf> {
    staged_dirs().into_iter().find(|d| std::fs::create_dir_all(d).is_ok() && dir_writable(d))
}

/// A new file can be made in `dir` (a probe, deleted again).
pub fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".pdfrust-write-probe-{}", std::process::id()));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(f) => {
            drop(f);
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Whether the running program file's folder can be written (an `exe`
/// update can be put in place).
pub fn exe_replaceable() -> bool {
    std::env::current_exe().ok().and_then(|e| e.parent().map(dir_writable)).unwrap_or(false)
}

/// The guard of everything that runs or deletes a staged update: `path` is
/// absolute, without `.`/`..` parts, a plain file (not a link or folder)
/// named `velor-*.exe` (or, from builds before the rename,
/// `pdfrust-*.exe`) directly in one of `dirs`.
pub fn is_staged_file(path: &Path, dirs: &[PathBuf]) -> bool {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return false;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_lowercase) else { return false };
    let plain = name.len() <= 120 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-() ".contains(&b));
    if !plain || !(name.starts_with(STAGED_PREFIX) || name.starts_with(LEGACY_STAGED_PREFIX)) || !name.ends_with(".exe") {
        return false;
    }
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file()) {
        return false;
    }
    let Some(parent) = path.parent() else { return false };
    let parent = canon_key(parent);
    dirs.iter().any(|d| canon_key(d) == parent)
}

/// `target` with `suffix` added to its file name (`Velor.exe.new`).
pub fn sibling(target: &Path, suffix: &str) -> PathBuf {
    let mut s = target.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// The names the previous program file may be moved aside to (an older one
/// that still runs keeps its name until it ends).
pub fn old_names(target: &Path) -> Vec<PathBuf> {
    std::iter::once(sibling(target, ".old")).chain((1..10).map(|i| sibling(target, &format!(".old{i}")))).collect()
}

/// How often and how long apart a file operation is tried again (an
/// antivirus scanner or the program that just ended may hold the file for
/// a moment).
#[derive(Debug, Clone, Copy)]
pub struct Retry {
    pub attempts: u32,
    pub pause: Duration,
}

impl Retry {
    /// About ten seconds.
    pub const FILES: Retry = Retry { attempts: 40, pause: Duration::from_millis(250) };
}

/// `op` until it succeeds, fails for good (a missing file) or the attempts
/// run out.
fn retry<T>(r: &Retry, mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut n = 1;
    loop {
        match op() {
            Err(e) if e.kind() != io::ErrorKind::NotFound && n < r.attempts.max(1) => {
                n += 1;
                std::thread::sleep(r.pause);
            }
            other => return other,
        }
    }
}

/// The file operations of [`replace_exe`] (tests make them fail).
pub trait FileOps {
    fn copy(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn remove(&self, path: &Path) -> io::Result<()>;
}

/// The real ones.
pub struct RealFs;

impl FileOps for RealFs {
    fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::copy(from, to).map(drop)
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }
    fn remove(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }
}

/// Why [`replace_exe`] stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplaceError {
    /// The program file is as it was.
    Unchanged(String),
    /// The new file could not be put in place and the previous one could
    /// not be put back: it is at `old`.
    NotRestored { error: String, old: PathBuf },
}

/// Put the program `staged` in place of `target`: copy it to
/// `<target>.new` and check that copy against `expected` (SHA-256), move
/// `target` aside to `<target>.old` (a running program file may be
/// renamed), move `.new` to `target`. Any failure on the way leaves
/// `target` as it was (the previous file is moved back). Returns the old
/// file when it could not be deleted afterwards (still in use: the updated
/// program deletes it when it starts).
pub fn replace_exe(ops: &dyn FileOps, staged: &Path, target: &Path, expected: &[u8; 32], r: &Retry) -> Result<Option<PathBuf>, ReplaceError> {
    let unchanged = |what: &str, e: &dyn std::fmt::Display| ReplaceError::Unchanged(format!("{what}: {e}"));
    if !std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_file()) {
        return Err(ReplaceError::Unchanged(format!("{} is not a program file", target.display())));
    }
    let new = sibling(target, ".new");
    let _ = ops.remove(&new);
    if let Err(e) = retry(r, || ops.copy(staged, &new)) {
        let _ = ops.remove(&new);
        return Err(unchanged(&format!("copying {} to {}", staged.display(), new.display()), &e));
    }
    if !std::fs::read(&new).is_ok_and(|b| ct_eq(&sha256(&[&b]), expected)) {
        let _ = ops.remove(&new);
        return Err(ReplaceError::Unchanged(format!("the copy {} does not match the signed update information", new.display())));
    }
    let Some(old) = old_names(target).into_iter().find(|o| !o.exists() || ops.remove(o).is_ok()) else {
        let _ = ops.remove(&new);
        return Err(ReplaceError::Unchanged(format!("no free name next to {} for the previous version", target.display())));
    };
    if let Err(e) = retry(r, || ops.rename(target, &old)) {
        let _ = ops.remove(&new);
        return Err(unchanged(&format!("moving {} aside", target.display()), &e));
    }
    if let Err(e) = retry(r, || ops.rename(&new, target)) {
        let back = retry(r, || ops.rename(&old, target));
        let _ = ops.remove(&new);
        return match back {
            Ok(()) => Err(unchanged(&format!("putting the new version in place of {}", target.display()), &e)),
            Err(e2) => Err(ReplaceError::NotRestored { error: format!("{e}; putting it back: {e2}"), old }),
        };
    }
    Ok(ops.remove(&old).err().map(|_| old))
}

/// Whether the uninstall entry whose `InstallLocation` is
/// `install_location` belongs to `target` (only then its `DisplayVersion`
/// is changed: a portable copy's update leaves an installation's entry).
pub fn display_version_applies(install_location: &str, target: &Path) -> bool {
    let loc = install_location.trim().trim_matches('"');
    !loc.is_empty() && target.parent().is_some_and(|d| path_key(d) == path_key(Path::new(loc)))
}

/// `--apply-update <pid> <program file> [--target-version X.Y.Z] [--sha256 <hex>]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyArgs {
    /// The program that asked for the update (it is ending).
    pub pid: u32,
    /// Its program file, to be replaced.
    pub target: PathBuf,
    /// The version the staged program must be.
    pub version: Option<Version>,
    /// The SHA-256 the staged program must have.
    pub sha256: Option<[u8; 32]>,
}

/// `None` unless the command line starts with `--apply-update`; then its
/// arguments, or what is wrong with them.
pub fn parse_apply_args(args: &[OsString]) -> Option<Result<ApplyArgs, String>> {
    if args.first()?.to_str() != Some("--apply-update") {
        return None;
    }
    Some(apply_args(args))
}

fn apply_args(args: &[OsString]) -> Result<ApplyArgs, String> {
    let pid = args.get(1).and_then(|a| a.to_str()).and_then(|s| s.parse::<u32>().ok()).filter(|&p| p != 0).ok_or("--apply-update: a process id expected")?;
    let target = PathBuf::from(args.get(2).ok_or("--apply-update: the program file expected")?);
    let (mut version, mut sha) = (None, None);
    let mut rest = args[3..].iter();
    while let Some(a) = rest.next() {
        match (a.to_str(), rest.next().and_then(|v| v.to_str())) {
            (Some("--target-version"), Some(v)) if version.is_none() => version = Some(Version::parse(v).ok_or("--target-version: not X.Y.Z")?),
            (Some("--sha256"), Some(h)) if sha.is_none() => sha = Some(parse_sha256(h).ok_or("--sha256: not 64 lowercase hex digits")?),
            _ => return Err(format!("--apply-update: unexpected argument {a:?}")),
        }
    }
    Ok(ApplyArgs { pid, target, version, sha256: sha })
}

/// The program file an update may replace: an existing plain `.exe` file
/// given with its full path, and not `me` (the staged program).
fn validate_target(target: &Path, me: &Path) -> Result<(), String> {
    let exe = target.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if !target.is_absolute() || !exe || target.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return Err(format!("{} is not a program file given with its full path", target.display()));
    }
    if !std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_file()) {
        return Err(format!("{} is not a program file", target.display()));
    }
    if canon_key(target) == canon_key(me) {
        return Err("the update cannot replace itself".into());
    }
    Ok(())
}

/// The early command line (`main.rs`, next to `install::command_line`):
/// `--apply-update ...` is the staged program doing the update (no window;
/// its exit code), anything else is a normal start (`None`), which first
/// deletes, in the background, the staged copy that [`CLEANUP_VAR`] names
/// and the previous program file.
pub fn command_line() -> Option<i32> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if let Some(parsed) = parse_apply_args(&args) {
        return Some(match parsed {
            Ok(a) => apply_update(&a),
            Err(e) => {
                eprintln!("error: {e}\n\n{APPLY_USAGE}");
                64
            }
        });
    }
    if let Some(staged) = std::env::var_os(CLEANUP_VAR).filter(|v| !v.is_empty()) {
        // Not passed on to the programs this one starts. (No other thread
        // runs yet.)
        std::env::remove_var(CLEANUP_VAR);
        cleanup_after_update(PathBuf::from(staged));
    }
    None
}

/// The staged program (`velor-<version>.exe` in the updates folder)
/// replacing the program file and starting it again.
fn apply_update(a: &ApplyArgs) -> i32 {
    use crate::l10n::Text;
    use crate::updater_ui::T;
    // The messages in the interface language.
    crate::settings::init(true, None, None);
    let me = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    if !is_staged_file(&me, &staged_dirs()) {
        eprintln!("error: --apply-update runs only from a staged update ({} is not one)\n\n{APPLY_USAGE}", me.display());
        return 64;
    }
    if let Err(e) = validate_target(&a.target, &me) {
        eprintln!("error: {e}\n\n{APPLY_USAGE}");
        return 64;
    }
    // 1. The old program ends (it was asked to close; it may still ask to
    // save changes).
    while !imp::wait_for_exit(a.pid, EXIT_WAIT) {
        if !imp::ask_retry(T::ApplyStillOpen.get()) {
            eprintln!("update cancelled: process {} still runs", a.pid);
            return 1;
        }
    }
    // 2. The program file, unless this is not the announced version.
    let mine = Version::installed();
    match a.version.filter(|&v| v != mine) {
        Some(v) => imp::error_box(&T::ApplyWrongVersion.fill(&[&mine, &v])),
        None => {
            let expected = match a.sha256 {
                Some(h) => h,
                None => match std::fs::read(&me) {
                    Ok(b) => sha256(&[&b]).try_into().unwrap_or([0; 32]),
                    Err(e) => {
                        imp::error_box(&T::ApplyFailed.fill(&[&e]));
                        return 1;
                    }
                },
            };
            match replace_exe(&RealFs, &me, &a.target, &expected, &Retry::FILES) {
                Ok(left) => {
                    if let Some(old) = left {
                        eprintln!("the previous program file {} is still in use; it is deleted at the next start", old.display());
                    }
                    update_display_version(&a.target);
                    // The legal texts next to the program are this
                    // version's too (only where an installation or the
                    // portable ZIP put them; never new files elsewhere).
                    if let Some(dir) = a.target.parent() {
                        if dir.join(crate::install::legal::NOTICES_FILE).is_file() {
                            if let Err(e) = crate::install::legal::write_files(dir) {
                                eprintln!("the license texts in {} were not updated: {e}", dir.display());
                            }
                        }
                    }
                }
                Err(ReplaceError::Unchanged(e)) => imp::error_box(&T::ApplyFailed.fill(&[&e])),
                Err(ReplaceError::NotRestored { error, old }) => {
                    imp::error_box(&T::ApplyNotRestored.fill(&[&error, &old.display(), &a.target.display()]));
                    return 1;
                }
            }
        }
    }
    // 3. The program again (updated, or as it was), which deletes this copy.
    let mut c = std::process::Command::new(&a.target);
    c.env(CLEANUP_VAR, &me);
    if let Some(dir) = a.target.parent() {
        c.current_dir(dir);
    }
    match c.spawn() {
        Ok(_) => 0,
        Err(e) => {
            imp::error_box(&T::ApplyNotStarted.fill(&[&a.target.display(), &e]));
            1
        }
    }
}

/// `DisplayVersion` of the self-installer's uninstall entry, when there is
/// one and it is the entry of `target` (never a new key).
fn update_display_version(target: &Path) {
    let Ok(l) = crate::install::Layout::current() else { return };
    let key = l.uninstall_key();
    if let Some(loc) = imp::reg_get_string(&key, "InstallLocation") {
        if display_version_applies(&loc, target) {
            if let Err(e) = imp::reg_set_string(&key, "DisplayVersion", env!("CARGO_PKG_VERSION")) {
                eprintln!("could not update DisplayVersion of HKEY_CURRENT_USER\\{key}: {e}");
            }
        }
    }
}

/// Delete `path` if [`is_staged_file`] allows it (tried again while the
/// helper that started this program is still ending). `true`: it is gone
/// (or was never there).
pub fn remove_staged(path: &Path, dirs: &[PathBuf], r: &Retry) -> bool {
    if std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return true;
    }
    if !is_staged_file(path, dirs) {
        return false;
    }
    retry(r, || match std::fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    })
    .is_ok()
}

/// After an update (in the background, the start goes on): the staged
/// copy, and what the helper left next to the program file.
fn cleanup_after_update(staged: PathBuf) {
    let job = std::thread::Builder::new().name("pdfrust-update-cleanup".into()).spawn(move || {
        let dirs = staged_dirs();
        if !remove_staged(&staged, &dirs, &Retry { attempts: 60, pause: Duration::from_millis(500) }) {
            log::warn!("update: the staged copy {} was not deleted", staged.display());
        }
        if let Ok(me) = std::env::current_exe() {
            for p in old_names(&me).into_iter().chain([sibling(&me, ".new")]) {
                if std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_file()) {
                    if let Err(e) = std::fs::remove_file(&p) {
                        log::info!("update: {} stays for now: {e}", p.display());
                    }
                }
            }
        }
    });
    if let Err(e) = job {
        log::warn!("update cleanup: no thread: {e}");
    }
}

/// "Update and restart": check the staged program again and start it with
/// `--apply-update` for this process and its program file. The caller then
/// closes this program ([`request_close`]); the helper waits for that.
pub fn start_apply(d: &Downloaded) -> Result<(), String> {
    if d.kind != Kind::Exe {
        return Err("not a program update".into());
    }
    let target = std::env::current_exe().map_err(|e| format!("the program file: {e}"))?;
    if !is_staged_file(&d.path, &staged_dirs()) {
        return Err(format!("{} is not a staged update", d.path.display()));
    }
    validate_target(&target, &d.path)?;
    verify_file(&d.path, d.size, &d.sha256)?;
    let mut c = std::process::Command::new(&d.path);
    c.arg("--apply-update")
        .arg(std::process::id().to_string())
        .arg(&target)
        .arg("--target-version")
        .arg(d.version.to_string())
        .arg("--sha256")
        .arg(hex(&d.sha256))
        .env_remove(CLEANUP_VAR);
    if let Some(dir) = d.path.parent() {
        c.current_dir(dir);
    }
    c.spawn().map(drop).map_err(|e| format!("could not start {}: {e}", d.path.display()))
}

/// Ask this program's windows to close, as their close button does (a
/// document with unsaved changes asks first).
pub fn request_close() {
    imp::close_own_windows();
}

#[cfg(windows)]
mod imp {
    #![allow(non_snake_case, clippy::upper_case_acronyms)]

    use std::ffi::c_void;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use std::ptr::{null, null_mut};

    use super::{AuthFailure, OsVersion};

    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);

    /// FOLDERID_Downloads.
    const FOLDER_DOWNLOADS: Guid = Guid(0x374D_E290, 0x123F, 0x4565, [0x91, 0x64, 0x39, 0xC4, 0x92, 0x5E, 0x46, 0x7B]);
    /// WINTRUST_ACTION_GENERIC_VERIFY_V2.
    const GENERIC_VERIFY_V2: Guid = Guid(0x00AA_C56B, 0xCD44, 0x11D0, [0x8C, 0xC2, 0x00, 0xC0, 0x4F, 0xC2, 0x95, 0xEE]);

    #[repr(C)]
    struct OSVERSIONINFOW {
        dwOSVersionInfoSize: u32,
        dwMajorVersion: u32,
        dwMinorVersion: u32,
        dwBuildNumber: u32,
        dwPlatformId: u32,
        szCSDVersion: [u16; 128],
    }

    #[repr(C)]
    struct WINTRUST_FILE_INFO {
        cbStruct: u32,
        pcwszFilePath: *const u16,
        hFile: *mut c_void,
        pgKnownSubject: *const Guid,
    }

    #[repr(C)]
    struct WINTRUST_DATA {
        cbStruct: u32,
        pPolicyCallbackData: *mut c_void,
        pSIPClientData: *mut c_void,
        dwUIChoice: u32,
        fdwRevocationChecks: u32,
        dwUnionChoice: u32,
        pFile: *mut WINTRUST_FILE_INFO,
        dwStateAction: u32,
        hWVTStateData: *mut c_void,
        pwszURLReference: *mut u16,
        dwProvFlags: u32,
        dwUIContext: u32,
        pSignatureSettings: *mut c_void,
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHGetKnownFolderPath(id: *const Guid, flags: u32, token: isize, path: *mut *mut u16) -> i32;
        fn ShellExecuteW(hwnd: isize, op: *const u16, file: *const u16, params: *const u16, dir: *const u16, show: i32) -> isize;
    }
    #[link(name = "ole32")]
    extern "system" {
        fn CoTaskMemFree(p: *mut c_void);
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentPackageFullName(len: *mut u32, name: *mut u16) -> i32;
        fn GetLastError() -> u32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        fn WaitForSingleObject(handle: isize, ms: u32) -> u32;
        fn CloseHandle(handle: isize) -> i32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, kind: u32) -> i32;
        fn EnumWindows(callback: unsafe extern "system" fn(isize, isize) -> i32, lparam: isize) -> i32;
        fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(hkey: isize, subkey: *const u16, options: u32, sam: u32, result: *mut isize) -> i32;
        fn RegQueryValueExW(hkey: isize, name: *const u16, reserved: *mut u32, kind: *mut u32, data: *mut u8, len: *mut u32) -> i32;
        fn RegSetValueExW(hkey: isize, name: *const u16, reserved: u32, kind: u32, data: *const u8, len: u32) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }
    #[link(name = "wintrust")]
    extern "system" {
        fn WinVerifyTrust(hwnd: isize, action: *const Guid, data: *mut c_void) -> i32;
    }
    #[link(name = "crypt32")]
    extern "system" {
        fn CryptQueryObject(
            object_type: u32,
            object: *const c_void,
            content_flags: u32,
            format_flags: u32,
            flags: u32,
            encoding: *mut u32,
            content_type: *mut u32,
            format_type: *mut u32,
            store: *mut *mut c_void,
            msg: *mut *mut c_void,
            context: *mut *const c_void,
        ) -> i32;
        fn CryptMsgGetParam(msg: *mut c_void, param: u32, index: u32, data: *mut c_void, len: *mut u32) -> i32;
        fn CryptMsgClose(msg: *mut c_void) -> i32;
        fn CertFindCertificateInStore(store: *mut c_void, encoding: u32, flags: u32, find_type: u32, para: *const c_void, prev: *const c_void) -> *const c_void;
        fn CertGetNameStringW(cert: *const c_void, kind: u32, flags: u32, para: *const c_void, name: *mut u16, len: u32) -> u32;
        fn CertFreeCertificateContext(cert: *const c_void) -> i32;
        fn CertCloseStore(store: *mut c_void, flags: u32) -> i32;
    }

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    pub fn downloads() -> Option<PathBuf> {
        const KF_FLAG_DONT_VERIFY: u32 = 0x4000;
        let mut p: *mut u16 = null_mut();
        // SAFETY: `p` receives a CoTaskMemAlloc'd string, freed below.
        let hr = unsafe { SHGetKnownFolderPath(&FOLDER_DOWNLOADS, KF_FLAG_DONT_VERIFY, 0, &mut p) };
        if p.is_null() {
            return None;
        }
        let out = (hr >= 0).then(|| {
            // SAFETY: a NUL-terminated string from the shell.
            let len = (0..).take_while(|&i| unsafe { *p.add(i) } != 0).count();
            // SAFETY: `len` elements were just read.
            PathBuf::from(std::ffi::OsString::from_wide(unsafe { std::slice::from_raw_parts(p, len) }))
        });
        // SAFETY: allocated by the shell for us.
        unsafe { CoTaskMemFree(p.cast()) };
        out.filter(|p| !p.as_os_str().is_empty())
    }

    pub fn os_version() -> OsVersion {
        // SAFETY: zero is a valid bit pattern of the plain struct.
        let mut v: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
        v.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;
        // SAFETY: a correctly sized structure.
        if unsafe { RtlGetVersion(&mut v) } != 0 {
            return OsVersion(10, 0, 0);
        }
        OsVersion(v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber)
    }

    pub fn packaged() -> bool {
        const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
        let mut len = 0u32;
        // SAFETY: a zero-length query; only the length is written.
        unsafe { GetCurrentPackageFullName(&mut len, null_mut()) == ERROR_INSUFFICIENT_BUFFER }
    }

    pub fn shell(op: &str, file: &str, params: Option<&str>) -> Result<(), String> {
        let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (op, f, p) = (w(op), w(file), params.map(w));
        // SAFETY: NUL-terminated strings that outlive the call.
        let r = unsafe { ShellExecuteW(0, op.as_ptr(), f.as_ptr(), p.as_ref().map_or(null(), |p| p.as_ptr()), null(), 1) };
        if r > 32 {
            Ok(())
        } else {
            Err(format!("ShellExecute failed ({r})"))
        }
    }

    /// `WinVerifyTrust` (no UI, revocation of the whole chain from the
    /// cache only: no network request of its own; "could not check
    /// revocation" passes, "revoked" fails), then the signer's name.
    pub fn verify_trust(path: &Path) -> Result<String, AuthFailure> {
        const WTD_UI_NONE: u32 = 2;
        const WTD_REVOKE_WHOLECHAIN: u32 = 1;
        const WTD_CHOICE_FILE: u32 = 1;
        const WTD_STATEACTION_VERIFY: u32 = 1;
        const WTD_STATEACTION_CLOSE: u32 = 2;
        const WTD_CACHE_ONLY_URL_RETRIEVAL: u32 = 0x1000;
        let file = wide(path.as_os_str());
        let mut fi = WINTRUST_FILE_INFO { cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32, pcwszFilePath: file.as_ptr(), hFile: null_mut(), pgKnownSubject: null() };
        let mut data = WINTRUST_DATA {
            cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
            pPolicyCallbackData: null_mut(),
            pSIPClientData: null_mut(),
            dwUIChoice: WTD_UI_NONE,
            fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
            dwUnionChoice: WTD_CHOICE_FILE,
            pFile: &mut fi,
            dwStateAction: WTD_STATEACTION_VERIFY,
            hWVTStateData: null_mut(),
            pwszURLReference: null_mut(),
            dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
            dwUIContext: 0,
            pSignatureSettings: null_mut(),
        };
        // SAFETY: valid structures that outlive both calls; the state is closed.
        let r = unsafe { WinVerifyTrust(-1, &GENERIC_VERIFY_V2, (&mut data as *mut WINTRUST_DATA).cast()) };
        // SAFETY: no arguments; read before the next call changes it.
        let last = unsafe { GetLastError() };
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        // SAFETY: as above.
        unsafe { WinVerifyTrust(-1, &GENERIC_VERIFY_V2, (&mut data as *mut WINTRUST_DATA).cast()) };
        trust_result(r as u32, last)?;
        // Trusted, but no signer name to compare: never "unsigned".
        signer_name(&file).ok_or(AuthFailure::Untrusted(0))
    }

    /// `WinVerifyTrust`'s answer: `TRUST_E_NOSIGNATURE` means "not signed"
    /// only when the last error says so too (else a signature is there but
    /// could not be read: Microsoft's documented distinction).
    pub fn trust_result(r: u32, last_error: u32) -> Result<(), AuthFailure> {
        const NOSIGNATURE: u32 = 0x800B_0100;
        const SUBJECT_FORM_UNKNOWN: u32 = 0x800B_0003;
        const PROVIDER_UNKNOWN: u32 = 0x800B_0001;
        match r {
            0 | 0x800B_010E => Ok(()), // trusted; revocation could not be checked (offline)
            NOSIGNATURE if matches!(last_error, NOSIGNATURE | SUBJECT_FORM_UNKNOWN | PROVIDER_UNKNOWN) => Err(AuthFailure::NotSigned),
            SUBJECT_FORM_UNKNOWN | PROVIDER_UNKNOWN => Err(AuthFailure::NotSigned),
            0x8009_6010 => Err(AuthFailure::BadDigest),
            0x800B_010C => Err(AuthFailure::Revoked),
            0x800B_0101 => Err(AuthFailure::Expired),
            _ => Err(AuthFailure::Untrusted(r as i32)),
        }
    }

    /// Waits until process `pid` has ended; `true` when it has (or never was).
    pub fn wait_for_exit(pid: u32, timeout: std::time::Duration) -> bool {
        const SYNCHRONIZE: u32 = 0x0010_0000;
        // SAFETY: a process handle, closed below.
        unsafe {
            let h = OpenProcess(SYNCHRONIZE, 0, pid);
            if h == 0 {
                return true;
            }
            let r = WaitForSingleObject(h, timeout.as_millis().min(u32::MAX as u128 - 1) as u32);
            CloseHandle(h);
            r == 0
        }
    }

    fn message_box(text: &str, kind: u32) -> i32 {
        const MB_SETFOREGROUND: u32 = 0x1_0000;
        let (t, c) = (wide(std::ffi::OsStr::new(text)), wide(std::ffi::OsStr::new("Velor")));
        // SAFETY: NUL-terminated strings that outlive the call.
        unsafe { MessageBoxW(0, t.as_ptr(), c.as_ptr(), kind | MB_SETFOREGROUND) }
    }

    /// A warning with Retry and Cancel: `true` for Retry.
    pub fn ask_retry(text: &str) -> bool {
        const MB_RETRYCANCEL: u32 = 0x5;
        const MB_ICONWARNING: u32 = 0x30;
        const IDRETRY: i32 = 4;
        message_box(text, MB_RETRYCANCEL | MB_ICONWARNING) == IDRETRY
    }

    /// An error message (also on standard error).
    pub fn error_box(text: &str) {
        const MB_ICONERROR: u32 = 0x10;
        eprintln!("{text}");
        message_box(text, MB_ICONERROR);
    }

    unsafe extern "system" fn close_if_ours(hwnd: isize, pid: isize) -> i32 {
        const WM_CLOSE: u32 = 0x0010;
        let mut owner = 0u32;
        // SAFETY: `hwnd` comes from EnumWindows; `owner` is a local.
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut owner);
            if owner as isize == pid && IsWindowVisible(hwnd) != 0 {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }
        1
    }

    /// Posts `WM_CLOSE` to this process's visible top-level windows.
    pub fn close_own_windows() {
        // SAFETY: the callback reads only its arguments.
        unsafe { EnumWindows(close_if_ours, std::process::id() as isize) };
    }

    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
    const KEY_QUERY_VALUE: u32 = 0x0001;
    const KEY_SET_VALUE: u32 = 0x0002;
    const REG_SZ: u32 = 1;

    /// Opens an existing key below `HKEY_CURRENT_USER` (never creates one).
    fn open_key(path: &str, sam: u32) -> Option<isize> {
        let p = wide(std::ffi::OsStr::new(path));
        let mut k: isize = 0;
        // SAFETY: a NUL-terminated path and an out pointer to a local.
        (unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, p.as_ptr(), 0, sam, &mut k) } == 0).then_some(k)
    }

    /// A `REG_SZ` value of an existing key.
    pub fn reg_get_string(path: &str, name: &str) -> Option<String> {
        let k = open_key(path, KEY_QUERY_VALUE)?;
        let n = wide(std::ffi::OsStr::new(name));
        let (mut kind, mut len) = (0u32, 0u32);
        let mut out = None;
        // SAFETY: a size query, then a buffer of that size; the key is closed.
        unsafe {
            if RegQueryValueExW(k, n.as_ptr(), null_mut(), &mut kind, null_mut(), &mut len) == 0 && kind == REG_SZ && len > 0 && len < 65_536 {
                let mut buf = vec![0u16; (len as usize).div_ceil(2)];
                if RegQueryValueExW(k, n.as_ptr(), null_mut(), &mut kind, buf.as_mut_ptr().cast(), &mut len) == 0 {
                    let used = (len as usize / 2).min(buf.len());
                    let s = &buf[..used];
                    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
                    out = Some(String::from_utf16_lossy(&s[..end]));
                }
            }
            RegCloseKey(k);
        }
        out
    }

    /// Sets a `REG_SZ` value of an existing key.
    pub fn reg_set_string(path: &str, name: &str, value: &str) -> std::io::Result<()> {
        let k = open_key(path, KEY_SET_VALUE).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such key"))?;
        let n = wide(std::ffi::OsStr::new(name));
        let v = wide(std::ffi::OsStr::new(value));
        // SAFETY: a NUL-terminated name and value; the key is closed.
        let r = unsafe {
            let r = RegSetValueExW(k, n.as_ptr(), 0, REG_SZ, v.as_ptr().cast(), (v.len() * 2) as u32);
            RegCloseKey(k);
            r
        };
        if r == 0 {
            Ok(())
        } else {
            Err(std::io::Error::from_raw_os_error(r))
        }
    }

    /// The simple display name (CN) of the embedded signature's signer.
    fn signer_name(file: &[u16]) -> Option<String> {
        const CERT_QUERY_OBJECT_FILE: u32 = 1;
        const CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED: u32 = 1 << 10;
        const CERT_QUERY_FORMAT_FLAG_BINARY: u32 = 1 << 1;
        const CMSG_SIGNER_CERT_INFO_PARAM: u32 = 7;
        const ENCODING: u32 = 0x0001_0001; // X509_ASN_ENCODING | PKCS_7_ASN_ENCODING
        const CERT_FIND_SUBJECT_CERT: u32 = 11 << 16;
        const CERT_NAME_SIMPLE_DISPLAY_TYPE: u32 = 4;
        let (mut enc, mut ct, mut ft) = (0u32, 0u32, 0u32);
        let (mut store, mut msg): (*mut c_void, *mut c_void) = (null_mut(), null_mut());
        // SAFETY: a NUL-terminated path; out pointers to locals.
        let ok = unsafe {
            CryptQueryObject(
                CERT_QUERY_OBJECT_FILE,
                file.as_ptr().cast(),
                CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
                CERT_QUERY_FORMAT_FLAG_BINARY,
                0,
                &mut enc,
                &mut ct,
                &mut ft,
                &mut store,
                &mut msg,
                null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        let mut name = None;
        let mut len = 0u32;
        // SAFETY: the size query of a parameter of a valid message.
        if unsafe { CryptMsgGetParam(msg, CMSG_SIGNER_CERT_INFO_PARAM, 0, null_mut(), &mut len) } != 0 && len > 0 {
            // u64 elements: CERT_INFO holds pointers and needs their alignment.
            let mut info = vec![0u64; (len as usize).div_ceil(8)];
            // SAFETY: a buffer of at least `len` bytes.
            if unsafe { CryptMsgGetParam(msg, CMSG_SIGNER_CERT_INFO_PARAM, 0, info.as_mut_ptr().cast(), &mut len) } != 0 {
                // SAFETY: the CERT_INFO just read, in the message's store.
                let cert = unsafe { CertFindCertificateInStore(store, ENCODING, 0, CERT_FIND_SUBJECT_CERT, info.as_ptr().cast(), null()) };
                if !cert.is_null() {
                    let mut buf = vec![0u16; 512];
                    // SAFETY: a valid certificate context and buffer.
                    let n = unsafe { CertGetNameStringW(cert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, null(), buf.as_mut_ptr(), buf.len() as u32) };
                    if n > 1 {
                        name = Some(String::from_utf16_lossy(&buf[..n as usize - 1]));
                    }
                    // SAFETY: found above, freed once.
                    unsafe { CertFreeCertificateContext(cert) };
                }
            }
        }
        // SAFETY: handles from CryptQueryObject, closed once.
        unsafe {
            CryptMsgClose(msg);
            CertCloseStore(store, 0);
        }
        name
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::{Path, PathBuf};

    use super::{AuthFailure, OsVersion};

    pub fn downloads() -> Option<PathBuf> {
        None
    }
    pub fn os_version() -> OsVersion {
        OsVersion(0, 0, 0)
    }
    pub fn packaged() -> bool {
        false
    }
    pub fn shell(_op: &str, _file: &str, _params: Option<&str>) -> Result<(), String> {
        Err("not available on this system".into())
    }
    pub fn verify_trust(_path: &Path) -> Result<String, AuthFailure> {
        Err(AuthFailure::Unavailable)
    }
    pub fn wait_for_exit(_pid: u32, _timeout: std::time::Duration) -> bool {
        true
    }
    pub fn ask_retry(_text: &str) -> bool {
        false
    }
    pub fn error_box(text: &str) {
        eprintln!("{text}");
    }
    pub fn close_own_windows() {}
    pub fn reg_get_string(_path: &str, _name: &str) -> Option<String> {
        None
    }
    pub fn reg_set_string(_path: &str, _name: &str, _value: &str) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "not available on this system"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::signature::hazmat::PrehashSigner;
    use p256::ecdsa::{Signature, SigningKey};

    // ------------------------------------------------------------ helpers

    /// A throwaway key made in the test (deterministic: the scalar is
    /// SHA-256 of `seed`; never a real key).
    fn test_key(seed: &str) -> (SigningKey, UpdateKey) {
        let sk = SigningKey::from_slice(&sha256(&[b"pdfrust-update-test-key/", seed.as_bytes()])).unwrap();
        let point = sk.verifying_key().to_encoded_point(false);
        let sec1: [u8; 65] = point.as_bytes().try_into().unwrap();
        let id: &'static str = Box::leak(key_id(&sec1).into_boxed_str());
        (sk, UpdateKey { id, sec1, status: KeyStatus::Active })
    }

    fn b64(data: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for c in data.chunks(3) {
            let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
            for i in 0..4 {
                if i <= c.len() {
                    s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    s.push('=');
                }
            }
        }
        s
    }

    /// r||s over the spec's message.
    fn sign_raw(sk: &SigningKey, manifest: &[u8]) -> [u8; 64] {
        let sig: Signature = sk.sign_prehash(&sha256(&[SIG_PREFIX, manifest])).unwrap();
        sig.to_bytes().into()
    }

    fn sig_doc(entries: &[(&str, &str, String)]) -> Vec<u8> {
        let e: Vec<String> = entries.iter().map(|(id, alg, sig)| format!("{{ \"key_id\": \"{id}\", \"alg\": \"{alg}\", \"sig\": \"{sig}\" }}")).collect();
        format!("{{\n    \"schema\": 1,\n    \"signatures\": [\n        {}\n    ]\n}}\n", e.join(",\n        ")).into_bytes()
    }

    const ARTIFACT: &[u8] = b"pretend this is an MSI";

    fn manifest_text(version: &str, sequence: u64, channel: &str, expires: &str) -> Vec<u8> {
        format!(
            "{{\n    \"schema\": 1,\n    \"product\": \"Velor\",\n    \"channel\": \"{channel}\",\n    \"version\": \"{version}\",\n    \"sequence\": {sequence},\n    \"published\": \"2026-11-22T12:47:58Z\",\n    \"expires\": \"{expires}\",\n    \"arch\": \"x64\",\n    \"minimum_os\": \"10.0.17763\",\n    \"kind\": \"msi-peruser\",\n    \"url\": \"https://downloads.example.invalid/PDFRUST-{version}-x64-peruser.msi\",\n    \"size\": {},\n    \"sha256\": \"{}\",\n    \"release_notes_url\": \"https://example.invalid/notes/{version}\"\n}}\n",
            ARTIFACT.len(),
            hex(&sha256(&[ARTIFACT])),
        )
        .into_bytes()
    }

    /// The tests' wall clock: 2026-11-19T12:00:00Z.
    const NOW: i64 = 1_795_089_600;
    fn cx() -> CheckContext {
        CheckContext { installed: Version(0, 1, 0), channel: Channel::Stable, last_sequence: 0, now: NOW, os: OsVersion(10, 0, 26100), kind: Kind::MsiPerUser, in_place: false }
    }

    fn signed(sk: &SigningKey, k: &UpdateKey, m: &[u8]) -> Vec<u8> {
        sig_doc(&[(k.id, "ES256", b64(&sign_raw(sk, m)))])
    }

    // -------------------------------------------------------------- tests

    #[test]
    fn inert_without_configuration() {
        // Never a placeholder key: every listed key is a real P-256 point
        // under its own id.
        assert!(UPDATE_KEYS.iter().all(key_usable));
        // The release key (update-2026.pem) is embedded and active.
        assert!(UPDATE_KEYS.iter().any(|k| k.id == "890daebdb63de720" && k.status == KeyStatus::Active));
        // The repository ships no source: only a release build sets it.
        if option_env!("PDFRUST_UPDATE_BASE").is_none() {
            assert!(UPDATE_BASE.is_empty());
            assert!(!configured());
            assert!(update_host().is_none());
        }
        if option_env!("PDFRUST_UPDATE_PUBLISHER").is_none() {
            assert!(UPDATE_PUBLISHER.is_empty());
        }
        assert_eq!(configured(), configured_with(UPDATE_BASE, UPDATE_KEYS));
        let (_, k) = test_key("a");
        assert!(!configured_with("", &[k]));
        assert!(!configured_with("https://u.example.invalid/pdfrust/", &[]));
        assert!(!configured_with("http://u.example.invalid/pdfrust/", &[k]), "https only");
        assert!(!configured_with("https://u.example.invalid/pdfrust", &[k]), "a base ends in /");
        assert!(configured_with("https://u.example.invalid/pdfrust/", &[k]));
        let retired = UpdateKey { status: KeyStatus::Retired, ..k };
        assert!(!configured_with("https://u.example.invalid/pdfrust/", &[retired]));
        let wrong_id = UpdateKey { id: "0000000000000000", ..k };
        assert!(!configured_with("https://u.example.invalid/pdfrust/", &[wrong_id]));
        // The check itself refuses before any request.
        struct NoNet;
        impl Fetch for NoNet {
            fn fetch(&self, _r: &FetchRequest<'_>) -> Result<Vec<u8>, String> {
                panic!("no request may be made");
            }
        }
        if !configured() {
            assert_eq!(check(&NoNet, UPDATE_BASE, UPDATE_KEYS, &cx()), Err(Failure::NotConfigured));
        }
        assert_eq!(check(&NoNet, "", &[k], &cx()), Err(Failure::NotConfigured));
        assert_eq!(manifest_urls("https://h/p/", Channel::Beta).1, "https://h/p/beta.json.sig");
        // The GitHub Releases source the release script compiles in.
        assert!(configured_with("https://github.com/Igor9232/Velor/releases/latest/download/", &[k]));
        assert_eq!(manifest_urls("https://github.com/o/r/releases/latest/download/", Channel::Stable).0, "https://github.com/o/r/releases/latest/download/stable.json");
    }

    #[test]
    fn json_is_strict() {
        let v = parse_json(br#" {"a": [1, -2.5e3, true, false, null], "b": "x\u00e9\ud83d\ude00\n"} "#).unwrap();
        assert_eq!(v.get("b").and_then(Json::as_str), Some("x\u{e9}\u{1F600}\n"));
        assert_eq!(v.get("a"), Some(&Json::Arr(vec![Json::Num("1".into()), Json::Num("-2.5e3".into()), Json::Bool(true), Json::Bool(false), Json::Null])));
        for bad in [
            &b"\xEF\xBB\xBF{}"[..],
            b"{\"a\":1,\"a\":2}",
            b"{\"a\":1,}",
            b"[1,]",
            b"{\"a\":01}",
            b"{\"a\":1} x",
            b"{\"a\":\"\x01\"}",
            b"{\"a\":\"\\ud800\"}",
            b"{\"a\":\"\\udc00\"}",
            b"{\"a\":\"\\x\"}",
            b"{'a':1}",
            b"{\"a\":1 // c\n}",
            b"{\"a\":\xff}",
            b"",
            b"[[[[[[[[[[1]]]]]]]]]]",
            b"{\"a\":.5}",
            b"{\"a\":1.}",
            b"{\"a\":tru}",
        ] {
            assert!(parse_json(bad).is_err(), "{:?}", String::from_utf8_lossy(bad));
        }
        // Integers only as plain digits.
        assert_eq!(Json::Num("12".into()).as_u64(), Some(12));
        assert_eq!(Json::Num("-1".into()).as_u64(), None);
        assert_eq!(Json::Num("1e3".into()).as_u64(), None);
        // Many values are refused.
        let many = format!("[{}0]", "0,".repeat(5000));
        assert!(parse_json(many.as_bytes()).is_err());
        let long = format!("\"{}\"", "a".repeat(10_000));
        assert!(parse_json(long.as_bytes()).is_err());
    }

    #[test]
    fn small_formats() {
        assert_eq!(Version::parse("0.2.0"), Some(Version(0, 2, 0)));
        assert_eq!(Version::parse("65535.0.1"), Some(Version(65535, 0, 1)));
        for bad in ["v0.2.0", "0.2", "0.2.0.1", "0.2.0-beta", "65536.0.0", "1..2", " 1.2.3", "1.2.3 "] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        assert!(Version(0, 10, 0) > Version(0, 9, 99), "numeric, not textual");
        assert!(Version::installed() >= Version(0, 1, 0));
        assert_eq!(OsVersion::parse("10.0.17763"), Some(OsVersion(10, 0, 17763)));
        assert!(OsVersion(10, 0, 22000) > OsVersion(10, 0, 17763));
        assert_eq!(parse_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_utc("2000-01-01T00:00:00Z"), Some(946_684_800));
        assert_eq!(parse_utc("2026-11-19T12:00:00Z"), Some(NOW));
        assert_eq!(parse_utc("2026-11-22T12:47:58Z").unwrap() - parse_utc("2026-11-22T00:00:00Z").unwrap(), 46_078);
        assert_eq!(parse_utc("2024-02-29T00:00:00Z").map(|t| t % 86_400), Some(0));
        for bad in ["2025-02-29T00:00:00Z", "2026-11-22 12:47:58Z", "2026-11-22T12:47:58+01:00", "2026-13-01T00:00:00Z", "2026-11-22T24:00:00Z"] {
            assert_eq!(parse_utc(bad), None, "{bad}");
        }
        assert_eq!(base64_decode("TWFu").unwrap(), b"Man");
        assert_eq!(base64_decode("TWE=").unwrap(), b"Ma");
        assert_eq!(base64_decode("TQ==").unwrap(), b"M");
        for bad in ["TWF", "TW=u", "TQ=", "TR==", "TQ==TQ==", "TW Fu", "TWFu\n"] {
            assert!(base64_decode(bad).is_none(), "{bad}");
        }
        let data: Vec<u8> = (0..=255).collect();
        assert_eq!(base64_decode(&b64(&data)).unwrap(), data);
        assert!(ct_eq(b"abc", b"abc") && !ct_eq(b"abc", b"abd") && !ct_eq(b"abc", b"ab"));
    }

    #[test]
    fn a_signed_manifest_is_accepted() {
        let (sk, k) = test_key("a");
        let m = manifest_text("0.2.0", 100, "stable", "2027-02-20T12:47:58Z");
        let c = evaluate(&m, &signed(&sk, &k, &m), &[k], &cx()).unwrap();
        assert_eq!(c.key_id, k.id);
        assert_eq!(c.offer, Offer::Download);
        assert_eq!(c.manifest.version, Version(0, 2, 0));
        assert_eq!(c.manifest.sequence, 100);
        assert_eq!(c.manifest.size, ARTIFACT.len() as u64);
        assert_eq!(file_name(&c.manifest), "PDFRUST-0.2.0-x64-peruser.msi");
        // DER-encoded signatures are not the format (r||s only).
        let der = sk.sign_prehash(&sha256(&[SIG_PREFIX, &m])).map(|s: Signature| s.to_der().as_bytes().to_vec()).unwrap();
        let doc = sig_doc(&[(k.id, "ES256", b64(&der))]);
        assert!(matches!(evaluate(&m, &doc, &[k], &cx()), Err(Failure::NotVerified { .. })));
    }

    #[test]
    fn tampered_or_unsigned_manifests_are_refused() {
        let (sk, k) = test_key("a");
        let (sk2, k2) = test_key("b");
        let m = manifest_text("0.2.0", 100, "stable", "2027-02-20T12:47:58Z");
        let sig = signed(&sk, &k, &m);
        // One flipped byte anywhere.
        for i in [0, 40, m.len() / 2, m.len() - 1] {
            let mut t = m.clone();
            t[i] ^= 0x01;
            assert!(matches!(evaluate(&t, &sig, &[k], &cx()), Err(Failure::NotVerified { .. }) | Err(Failure::TooLarge(_))), "byte {i}");
        }
        // Re-serialized (same JSON, other bytes) is not the signed text.
        let compact: Vec<u8> = m.iter().copied().filter(|&b| b != b'\n').collect();
        assert!(matches!(evaluate(&compact, &sig, &[k], &cx()), Err(Failure::NotVerified { .. })));
        // Signed without the prefix.
        let bare: Signature = sk.sign_prehash(&sha256(&[&m])).unwrap();
        let doc = sig_doc(&[(k.id, "ES256", b64(&bare.to_bytes()))]);
        assert!(matches!(evaluate(&m, &doc, &[k], &cx()), Err(Failure::NotVerified { .. })));
        // An unknown key, a key id that names our key but another key's signature.
        assert!(matches!(evaluate(&m, &signed(&sk2, &k2, &m), &[k], &cx()), Err(Failure::NotVerified { .. })));
        let doc = sig_doc(&[(k.id, "ES256", b64(&sign_raw(&sk2, &m)))]);
        assert!(matches!(evaluate(&m, &doc, &[k], &cx()), Err(Failure::NotVerified { .. })));
        // Other algorithms, short signatures, bad ids, zero r/s are skipped.
        let raw = sign_raw(&sk, &m);
        for (id, alg, s) in [
            (k.id, "ES384", b64(&raw)),
            (k.id, "es256", b64(&raw)),
            (k.id, "ES256", b64(&raw[..63])),
            (k.id, "ES256", b64(&[0u8; 64])),
            (&k.id[..15], "ES256", b64(&raw)),
        ] {
            let doc = sig_doc(&[(id, alg, s)]);
            assert!(matches!(evaluate(&m, &doc, &[k], &cx()), Err(Failure::NotVerified { .. })), "{alg}");
        }
        // A retired key verifies nothing (but is named in the log).
        let retired = UpdateKey { status: KeyStatus::Retired, ..k };
        match evaluate(&m, &sig, &[retired], &cx()) {
            Err(f @ Failure::NotVerified { .. }) => assert!(f.log().contains(k.id) && f.log().starts_with("update step 3")),
            other => panic!("{other:?}"),
        }
        // Key rotation: two entries, either key alone accepts.
        let both = sig_doc(&[(k.id, "ES256", b64(&sign_raw(&sk, &m))), (k2.id, "ES256", b64(&sign_raw(&sk2, &m)))]);
        assert_eq!(evaluate(&m, &both, &[k2], &cx()).unwrap().key_id, k2.id);
        assert_eq!(evaluate(&m, &both, &[k], &cx()).unwrap().key_id, k.id);
        // At most 8 entries are examined.
        let mut many: Vec<(&str, &str, String)> = (0..8).map(|_| (k2.id, "ES256", b64(&[1u8; 64]))).collect();
        many.push((k.id, "ES256", b64(&raw)));
        assert!(matches!(evaluate(&m, &sig_doc(&many), &[k], &cx()), Err(Failure::NotVerified { .. })));
        // Bad signature documents.
        for bad in [&b"{\"schema\": 2, \"signatures\": []}"[..], b"{\"schema\": 1}", b"[]", b"{\"schema\":1,\"signatures\":[],\"schema\":1}"] {
            assert!(matches!(evaluate(&m, bad, &[k], &cx()), Err(Failure::SignatureDoc(_))));
        }
    }

    #[test]
    fn oversized_bodies_are_refused() {
        let (sk, k) = test_key("a");
        // A manifest padded past 64 KiB (an unknown field) is refused even
        // though it is validly signed.
        let mut m = manifest_text("0.2.0", 100, "stable", "2027-02-20T12:47:58Z");
        m.truncate(m.len() - 2);
        m.extend_from_slice(format!(",\n    \"pad\": \"{}\"\n}}\n", "x".repeat(MAX_MANIFEST)).as_bytes());
        assert_eq!(evaluate(&m, &signed(&sk, &k, &m), &[k], &cx()), Err(Failure::TooLarge("manifest")));
        let m = manifest_text("0.2.0", 100, "stable", "2027-02-20T12:47:58Z");
        let mut doc = signed(&sk, &k, &m);
        doc.extend(std::iter::repeat_n(b' ', MAX_SIG_DOC));
        assert_eq!(evaluate(&m, &doc, &[k], &cx()), Err(Failure::TooLarge("signature document")));
        // The fetch asks the transport for those limits.
        struct Limits(std::sync::Mutex<Vec<(String, usize)>>);
        impl Fetch for Limits {
            fn fetch(&self, r: &FetchRequest<'_>) -> Result<Vec<u8>, String> {
                self.0.lock().unwrap().push((r.url.to_owned(), r.max_len));
                assert!(r.body.is_none() && r.timeout == MANIFEST_TIMEOUT);
                Err("offline".into())
            }
        }
        let f = Limits(Default::default());
        let r = check(&f, "https://u.example.invalid/pdfrust/", &[k], &cx());
        assert_eq!(r, Err(Failure::Fetch { step: 1, detail: "offline".into() }));
        assert_eq!(f.0.lock().unwrap()[0], ("https://u.example.invalid/pdfrust/stable.json".to_owned(), MAX_MANIFEST));
    }

    #[test]
    fn manifest_rules() {
        let (sk, k) = test_key("a");
        let good = String::from_utf8(manifest_text("0.2.0", 100, "stable", "2027-02-20T12:47:58Z")).unwrap();
        let run = |text: &str| {
            let m = text.as_bytes();
            evaluate(m, &signed(&sk, &k, m), &[k], &cx())
        };
        assert!(run(&good).is_ok());
        // A newer schema is not read; unknown fields are ignored.
        assert_eq!(run(&good.replace("\"schema\": 1", "\"schema\": 2")), Err(Failure::Schema(2)));
        assert!(run(&good.replace("\"arch\"", "\"future\": {\"x\": [1.5]},\n    \"arch\"")).is_ok());
        for (from, to) in [
            ("\"product\": \"Velor\"", "\"product\": \"Other\""),
            ("\"arch\": \"x64\"", "\"arch\": \"arm64\""),
            ("\"version\": \"0.2.0\"", "\"version\": \"v0.2.0\""),
            ("\"sequence\": 100", "\"sequence\": 0"),
            ("\"sequence\": 100", "\"sequence\": 9007199254740992"),
            ("\"sequence\": 100", "\"sequence\": \"100\""),
            ("\"sequence\": 100", "\"sequence\": 100.0"),
            ("\"expires\": \"2027-02-20T12:47:58Z\"", "\"expires\": \"tomorrow\""),
            ("\"minimum_os\": \"10.0.17763\"", "\"minimum_os\": \"10\""),
            ("\"kind\": \"msi-peruser\"", "\"kind\": \"EXE\""),
            ("\"kind\": \"msi-peruser\"", "\"kind\": \"setup\""),
            ("\"kind\": \"msi-peruser\"", "\"kind\": \"\""),
            ("https://downloads", "http://downloads"),
            ("\"size\": 22", "\"size\": 0"),
            ("\"size\": 22", "\"size\": 1073741825"),
            ("\"sha256\": \"", "\"sha256\": \"A"),
            ("\"release_notes_url\": \"https://", "\"release_notes_url\": \"javascript:"),
            ("\"url\"", "\"url\": \"https://a.invalid/x.msi\",\n    \"url\""),
        ] {
            assert!(good.contains(from), "{from}");
            let r = run(&good.replace(from, to));
            assert!(matches!(r, Err(Failure::Manifest(_))), "{to}: {r:?}");
        }
        // Missing required field.
        let without: String = good.lines().filter(|l| !l.contains("\"kind\"")).collect::<Vec<_>>().join("\n");
        assert!(matches!(run(&without), Err(Failure::Manifest(_))));
        // An empty release notes address is allowed.
        assert_eq!(run(&good.replace("https://example.invalid/notes/0.2.0", "")).unwrap().manifest.release_notes_url, "");
    }

    #[test]
    fn channels_are_not_mixed() {
        let (sk, k) = test_key("a");
        let beta = manifest_text("0.3.0", 100, "beta", "2027-02-20T12:47:58Z");
        let sig = signed(&sk, &k, &beta);
        // A genuine beta manifest served as stable.json is refused...
        assert!(matches!(evaluate(&beta, &sig, &[k], &cx()), Err(Failure::Manifest(e)) if e.contains("channel")));
        // ... and accepted when beta was asked for.
        let c = evaluate(&beta, &sig, &[k], &CheckContext { channel: Channel::Beta, ..cx() }).unwrap();
        assert_eq!((c.manifest.channel, c.offer), (Channel::Beta, Offer::Download));
        // Sequences are kept per channel.
        let mut p = Prefs::default();
        p.raise_sequence(Channel::Beta, 7);
        p.raise_sequence(Channel::Beta, 5);
        assert_eq!((p.last_sequence(Channel::Stable), p.last_sequence(Channel::Beta)), (0, 7));
    }

    #[test]
    fn no_downgrade_no_rollback_no_freeze() {
        let (sk, k) = test_key("a");
        let run = |m: &[u8], c: &CheckContext| evaluate(m, &signed(&sk, &k, m), &[k], c);
        let installed = CheckContext { installed: Version(0, 2, 0), ..cx() };
        // Equal or lower version: up to date, never offered.
        for v in ["0.2.0", "0.1.9", "0.0.1"] {
            let c = run(&manifest_text(v, 100, "stable", "2027-02-20T12:47:58Z"), &installed).unwrap();
            assert_eq!(c.offer, Offer::UpToDate, "{v}");
        }
        assert_eq!(run(&manifest_text("0.10.0", 100, "stable", "2027-02-20T12:47:58Z"), &installed).unwrap().offer, Offer::Download);
        // A replayed older manifest (lower sequence) is refused; equal is fine.
        let seen = CheckContext { last_sequence: 101, ..installed };
        assert_eq!(run(&manifest_text("0.3.0", 100, "stable", "2027-02-20T12:47:58Z"), &seen), Err(Failure::Replayed { sequence: 100, last: 101 }));
        assert!(run(&manifest_text("0.3.0", 101, "stable", "2027-02-20T12:47:58Z"), &seen).is_ok());
        // Expired beyond the tolerated skew.
        let expires = "2026-11-18T11:00:00Z"; // NOW - 25 h
        assert!(matches!(run(&manifest_text("0.3.0", 200, "stable", expires), &installed), Err(Failure::Expired { .. })));
        let within_skew = "2026-11-18T13:00:00Z"; // NOW - 23 h
        assert!(run(&manifest_text("0.3.0", 200, "stable", within_skew), &installed).is_ok());
        // A newer Windows, another installation kind, the portable copy.
        let m = String::from_utf8(manifest_text("0.3.0", 200, "stable", "2027-02-20T12:47:58Z")).unwrap();
        let m_os = m.replace("10.0.17763", "10.0.99999");
        assert_eq!(run(m_os.as_bytes(), &installed).unwrap().offer, Offer::RequiresOs);
        assert_eq!(run(m.as_bytes(), &CheckContext { kind: Kind::Msix, ..installed }).unwrap().offer, Offer::NotesOnly);
        assert_eq!(run(m.as_bytes(), &CheckContext { kind: Kind::Zip, ..installed }).unwrap().offer, Offer::NotesOnly);
        let zip = m.replace("msi-peruser", "zip");
        assert_eq!(run(zip.as_bytes(), &CheckContext { kind: Kind::Zip, ..installed }).unwrap().offer, Offer::NotesOnly, "a portable copy downloads nothing");
    }

    #[test]
    fn scheduling() {
        let secs = Duration::from_secs;
        let interval = secs(AUTO_INTERVAL as u64);
        let auto = Prefs { mode: CheckMode::Automatic, ..Prefs::default() };
        let up = secs(3600);
        assert_eq!(
            (START_DELAY, AUTO_INTERVAL, RESTART_COOLDOWN, FOCUS_COOLDOWN),
            (secs(4), 10 * 60, 60, 120),
            "the schedule docs/release/updates.md describes"
        );
        // Off by default, on request only, not configured: never, whatever
        // this run did.
        for checked in [false, true] {
            assert_eq!(next_auto_check(&Prefs::default(), true, false, up, NOW, checked), None);
            assert_eq!(next_auto_check(&Prefs { mode: CheckMode::OnRequest, ..auto }, true, false, up, NOW, checked), None);
            assert_eq!(next_auto_check(&auto, false, false, up, NOW, checked), None);
        }
        // The first check of a run: a few seconds after the start...
        assert_eq!(next_auto_check(&auto, true, false, Duration::ZERO, NOW, false), Some(START_DELAY));
        assert_eq!(next_auto_check(&auto, true, false, secs(1), NOW, false), Some(secs(3)));
        assert_eq!(next_auto_check(&auto, true, false, up, NOW, false), Some(Duration::ZERO));
        // ... also when an earlier run checked this morning (a version
        // published since is found when the program starts again)...
        let morning = Prefs { last_check: NOW - 3600, ..auto };
        assert_eq!(next_auto_check(&morning, true, false, secs(1), NOW, false), Some(secs(3)));
        assert_eq!(next_auto_check(&morning, true, false, up, NOW, false), Some(Duration::ZERO));
        let recent = Prefs { last_check: NOW - 240, ..auto };
        // ... but not again and again when it is started again and again.
        let just_now = Prefs { last_check: NOW - 20, ..auto };
        assert_eq!(next_auto_check(&just_now, true, false, secs(4), NOW, false), Some(secs(40)));
        assert_eq!(next_auto_check(&Prefs { last_check: NOW - RESTART_COOLDOWN, ..auto }, true, false, secs(4), NOW, false), Some(Duration::ZERO));
        // Then, while it stays open: every few minutes.
        assert_eq!(next_auto_check(&recent, true, false, up, NOW, true), Some(interval - secs(240)));
        assert_eq!(next_auto_check(&morning, true, false, up, NOW, true), Some(Duration::ZERO));
        assert_eq!(next_auto_check(&Prefs { last_check: NOW - AUTO_INTERVAL, ..auto }, true, false, up, NOW, true), Some(Duration::ZERO));
        // A clock set back waits one gap, not years.
        let future = Prefs { last_check: NOW + 10 * AUTO_INTERVAL, ..auto };
        assert_eq!(next_auto_check(&future, true, false, up, NOW, true), Some(interval));
        assert_eq!(next_auto_check(&future, true, false, up, NOW, false), Some(secs(RESTART_COOLDOWN as u64)));
        // History off: only with the user's explicit consent.
        assert_eq!(next_auto_check(&auto, true, true, up, NOW, false), None);
        let consent = Prefs { auto_when_history_off: true, ..auto };
        assert_eq!(next_auto_check(&consent, true, true, up, NOW, false), Some(Duration::ZERO));

        // The window coming to the front: at once, unless a check was made
        // a moment ago; never when automatic checks are off, not configured
        // or history is off without consent; not before the start delay.
        assert!(focus_check_due(&recent, true, false, up, NOW));
        assert!(focus_check_due(&auto, true, false, up, NOW), "never checked yet");
        assert!(focus_check_due(&Prefs { last_check: NOW - FOCUS_COOLDOWN, ..auto }, true, false, up, NOW));
        assert!(!focus_check_due(&Prefs { last_check: NOW - FOCUS_COOLDOWN + 1, ..auto }, true, false, up, NOW));
        assert!(!focus_check_due(&Prefs { last_check: NOW + 500, ..auto }, true, false, up, NOW), "a clock set back");
        assert!(!focus_check_due(&recent, true, false, secs(1), NOW));
        assert!(!focus_check_due(&recent, false, false, up, NOW));
        assert!(!focus_check_due(&recent, true, true, up, NOW));
        assert!(focus_check_due(&Prefs { auto_when_history_off: true, ..recent }, true, true, up, NOW));
        assert!(!focus_check_due(&Prefs { mode: CheckMode::OnRequest, ..recent }, true, false, up, NOW));
        assert!(!focus_check_due(&Prefs { mode: CheckMode::Never, ..recent }, true, false, up, NOW));
    }

    #[test]
    fn prefs_round_trip_and_reset_keeps_the_counters() {
        let p = Prefs { mode: CheckMode::Automatic, chosen: true, auto_when_history_off: true, channel: Channel::Beta, last_check: 123, seq_stable: 4, seq_beta: 5 };
        let mut q = Prefs::default();
        for line in p.format().lines() {
            let (k, v) = line.split_once('=').unwrap();
            assert!(q.parse_line(k, v), "{k}");
        }
        assert_eq!(
            (q.mode, q.chosen, q.auto_when_history_off, q.channel, q.last_check, q.seq_stable, q.seq_beta),
            (p.mode, true, p.auto_when_history_off, p.channel, 123, 4, 5)
        );
        assert!(!q.parse_line("theme", "dark"));
        assert!(q.parse_line("update_check", "purple") && q.mode == CheckMode::Automatic, "unreadable keeps");
        assert!(q.parse_line("update_check_chosen", "maybe") && q.chosen, "unreadable keeps");
        let r = p.reset();
        assert_eq!((r.mode, r.chosen, r.channel, r.seq_stable, r.seq_beta, r.last_check), (CheckMode::Never, false, Channel::Stable, 4, 5, 123));
        assert_eq!(r, Prefs::default(), "the kept state is not a user choice");
        // Through the settings file.
        let s = crate::settings::Settings { updates: p, ..Default::default() };
        let back = crate::settings::Settings::parse(&s.format());
        assert_eq!((back.updates.mode, back.updates.chosen, back.updates.seq_beta, back.updates.last_check), (CheckMode::Automatic, true, 5, 123));
    }

    /// "Never" as the default and "never" as the user's choice: only the
    /// second is kept by the Setup wizard. A file written before the flag
    /// existed reads as not chosen.
    #[test]
    fn a_chosen_mode_is_remembered() {
        let mut p = Prefs::default();
        assert!(!p.chosen && p.mode == CheckMode::Never);
        p.choose(CheckMode::Never);
        assert!(p.chosen && p.mode == CheckMode::Never);
        assert_eq!(p, Prefs::default(), "picking the default changes no visible choice (the Reset button stays off)");
        assert!(p.format().contains("update_check=never
update_check_chosen=yes
"), "{}", p.format());
        let back = crate::settings::Settings::parse(&crate::settings::Settings { updates: p, ..Default::default() }.format());
        assert!(back.updates.chosen);
        let old = crate::settings::Settings::parse("update_check=never
update_last_check=5
");
        assert!(!old.updates.chosen && old.updates.mode == CheckMode::Never);
    }

    struct Serve(Vec<u8>);
    impl Fetch for Serve {
        fn fetch(&self, r: &FetchRequest<'_>) -> Result<Vec<u8>, String> {
            assert!(r.url.starts_with("https://"));
            if self.0.len() > r.max_len {
                return Err(format!("the answer is larger than {} bytes", r.max_len));
            }
            Ok(self.0.clone())
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pdfrust-updater-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn downloads_are_checked_before_they_are_offered() {
        let (sk, k) = test_key("a");
        let mt = manifest_text("0.2.0", 100, "stable", "2027-02-20T12:47:58Z");
        let m = evaluate(&mt, &signed(&sk, &k, &mt), &[k], &cx()).unwrap().manifest;
        let dir = temp_dir("dl");
        let ok_sig = |_: &Path| Ok("Example d.o.o.".to_owned());
        // Good: saved under its name, then under a new one (never over a file).
        let d = download(&Serve(ARTIFACT.to_vec()), &m, &dir, &ok_sig, "").unwrap();
        assert_eq!(d.path, dir.join("PDFRUST-0.2.0-x64-peruser.msi"));
        assert_eq!(std::fs::read(&d.path).unwrap(), ARTIFACT);
        assert_eq!(d.signer.as_deref(), Some("Example d.o.o."));
        assert_eq!((d.kind, d.version, d.size, d.sha256), (Kind::MsiPerUser, Version(0, 2, 0), m.size, m.sha256));
        let d2 = download(&Serve(ARTIFACT.to_vec()), &m, &dir, &ok_sig, "Example d.o.o.").unwrap();
        assert_eq!(d2.path, dir.join("PDFRUST-0.2.0-x64-peruser (1).msi"));
        // Wrong length, wrong content: nothing is written.
        let before = std::fs::read_dir(&dir).unwrap().count();
        let mut longer = ARTIFACT.to_vec();
        longer.push(0);
        assert!(matches!(download(&Serve(longer), &m, &dir, &ok_sig, ""), Err(Failure::Size { .. })));
        assert!(matches!(download(&Serve(ARTIFACT[1..].to_vec()), &m, &dir, &ok_sig, ""), Err(Failure::Size { .. })));
        let mut evil = ARTIFACT.to_vec();
        evil[0] ^= 1;
        assert_eq!(download(&Serve(evil), &m, &dir, &ok_sig, ""), Err(Failure::Hash));
        let entries = || std::fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().is_ok_and(|e| !e.file_name().to_string_lossy().contains(':'))).count();
        assert_eq!(entries(), before);
        // An Authenticode failure deletes the file again and says why: an
        // unsigned file while a publisher is compiled in, a broken
        // signature always, a signature by someone else.
        let unsigned = |_: &Path| Err(AuthFailure::NotSigned);
        assert_eq!(download(&Serve(ARTIFACT.to_vec()), &m, &dir, &unsigned, "Example d.o.o."), Err(Failure::Authenticode(AuthFailure::NotSigned)));
        assert_eq!(entries(), before);
        for broken in [AuthFailure::BadDigest, AuthFailure::Revoked, AuthFailure::Expired, AuthFailure::Untrusted(-2146762487)] {
            let trust = |_: &Path| Err(broken.clone());
            for publisher in ["", "Example d.o.o."] {
                assert_eq!(download(&Serve(ARTIFACT.to_vec()), &m, &dir, &trust, publisher), Err(Failure::Authenticode(broken.clone())), "{broken:?} {publisher:?}");
                assert_eq!(entries(), before);
            }
        }
        let evil_sig = |_: &Path| Ok("Evil Ltd".to_owned());
        assert_eq!(
            download(&Serve(ARTIFACT.to_vec()), &m, &dir, &evil_sig, "Example d.o.o."),
            Err(Failure::Authenticode(AuthFailure::WrongPublisher { found: "Evil Ltd".into() }))
        );
        assert_eq!(entries(), before);
        // No publisher compiled in: an unsigned installer is accepted after
        // steps 1-9 and says so (no signer).
        let d3 = download(&Serve(ARTIFACT.to_vec()), &m, &dir, &unsigned, "").unwrap();
        assert_eq!(d3.signer, None);
        assert_eq!(std::fs::read(&d3.path).unwrap(), ARTIFACT);
        // The publisher rule.
        assert!(publisher_ok("", "Anyone").is_ok());
        assert!(publisher_ok("Example d.o.o.", "Example d.o.o.").is_ok());
        assert_eq!(publisher_ok("Example d.o.o.", "Evil Ltd"), Err(AuthFailure::WrongPublisher { found: "Evil Ltd".into() }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_names_are_plain() {
        let (sk, k) = test_key("a");
        let mt = String::from_utf8(manifest_text("0.2.0", 100, "stable", "2027-02-20T12:47:58Z")).unwrap();
        let with_url = |u: &str| {
            let t = mt.replace("https://downloads.example.invalid/PDFRUST-0.2.0-x64-peruser.msi", u);
            evaluate(t.as_bytes(), &signed(&sk, &k, t.as_bytes()), &[k], &cx()).unwrap().manifest
        };
        assert_eq!(file_name(&with_url("https://h.invalid/a/PDFRUST.msi?token=1")), "PDFRUST.msi");
        assert_eq!(file_name(&with_url("https://h.invalid/a/evil.exe")), "Velor-0.2.0-update.msi");
        assert_eq!(file_name(&with_url("https://h.invalid/a/..%5c..%5cx.msi")), "Velor-0.2.0-update.msi");
        assert_eq!(file_name(&with_url("https://h.invalid/")), "Velor-0.2.0-update.msi");
    }

    // ----------------------------------------------- the release script

    /// DER ECDSA-Sig-Value -> r||s, as `ConvertFrom-DerSignature` in
    /// `scripts/make-update-manifest.ps1` does it.
    fn der_to_raw(der: &[u8]) -> [u8; 64] {
        assert_eq!(der[0], 0x30);
        let mut i = 2 + if der[1] & 0x80 != 0 { (der[1] & 0x7f) as usize } else { 0 };
        let mut out = [0u8; 64];
        for half in 0..2 {
            assert_eq!(der[i], 0x02);
            let n = der[i + 1] as usize;
            let mut v = &der[i + 2..i + 2 + n];
            i += 2 + n;
            while v.len() > 32 && v[0] == 0 {
                v = &v[1..];
            }
            out[half * 32 + 32 - v.len()..half * 32 + 32].copy_from_slice(v);
        }
        out
    }

    /// The manifest the script writes: an ordered table through
    /// `ConvertTo-Json` (Windows PowerShell 5.1's layout: two spaces after
    /// the colon, `\u0026`-style escapes of & < > '), CRLF -> LF, a final LF,
    /// UTF-8 without BOM.
    fn script_manifest(fields: &[(&str, &str)]) -> Vec<u8> {
        let esc = |s: &str| s.replace('&', "\\u0026").replace('<', "\\u003c").replace('>', "\\u003e").replace('\'', "\\u0027");
        let body: Vec<String> = fields
            .iter()
            .map(|(k, v)| if v.starts_with('"') { format!("    \"{k}\":  {}", esc(v)) } else { format!("    \"{k}\":  {v}") })
            .collect();
        let crlf = format!("{{\r\n{}\r\n}}", body.join(",\r\n"));
        (crlf.replace("\r\n", "\n") + "\n").into_bytes()
    }

    #[test]
    fn the_release_scripts_output_verifies() {
        let (sk, k) = test_key("release-script");
        let artifact_sha = hex(&sha256(&[ARTIFACT]));
        let size = ARTIFACT.len().to_string();
        let fields = [
            ("schema", "1"),
            ("product", "\"Velor\""),
            ("channel", "\"stable\""),
            ("version", "\"0.2.0\""),
            ("sequence", "3625247"),
            ("published", "\"2026-11-22T12:47:58Z\""),
            ("expires", "\"2027-02-20T12:47:58Z\""),
            ("arch", "\"x64\""),
            ("minimum_os", "\"10.0.17763\""),
            ("kind", "\"msi-peruser\""),
            ("url", "\"https://downloads.example.invalid/PDFRUST-0.2.0-x64-peruser.msi?a=1&b=2\""),
            ("size", &size),
            ("sha256", &format!("\"{artifact_sha}\"")),
            ("release_notes_url", "\"https://example.invalid/releases/tag/v0.2.0\""),
        ];
        let manifest = script_manifest(&fields);
        assert!(!manifest.contains(&b'\r') && manifest.ends_with(b"}\n"));
        // `-KeyPem`: openssl dgst -sha256 -sign over the .tbs (prefix ||
        // manifest) gives DER, converted to r||s; key id from the public point.
        let tbs = [SIG_PREFIX, &manifest[..]].concat();
        let der: Signature = sk.sign_prehash(&sha256(&[&tbs])).unwrap();
        let raw = der_to_raw(der.to_der().as_bytes());
        assert_eq!(raw, <[u8; 64]>::from(der.to_bytes()));
        // The signature document as ConvertTo-Json -Depth 4 lays it out.
        let sig_doc = format!(
            "{{\n    \"schema\":  1,\n    \"signatures\":  [\n                       {{\n                           \"key_id\":  \"{}\",\n                           \"alg\":  \"ES256\",\n                           \"sig\":  \"{}\"\n                       }}\n                   ]\n}}\n",
            key_id(&k.sec1),
            b64(&raw)
        );
        let c = evaluate(&manifest, sig_doc.as_bytes(), &[k], &cx()).unwrap();
        assert_eq!(c.manifest.url, "https://downloads.example.invalid/PDFRUST-0.2.0-x64-peruser.msi?a=1&b=2", "escapes are read");
        assert_eq!((c.manifest.sequence, c.offer), (3_625_247, Offer::Download));
        // PowerShell 7's layout (one space, no escapes) verifies the same way.
        let ps7: Vec<u8> = String::from_utf8(manifest.clone()).unwrap().replace("\":  ", "\": ").replace("\\u0026", "&").into_bytes();
        let doc7 = signed(&sk, &k, &ps7);
        assert!(evaluate(&ps7, &doc7, &[k], &cx()).is_ok());
        // The script's -Signature path (a signature made elsewhere, DER).
        let d2: Signature = sk.sign_prehash(&sha256(&[&tbs])).unwrap();
        assert_eq!(der_to_raw(d2.to_der().as_bytes()), raw, "RFC 6979: deterministic");
        // The flipped byte of the spec's own check.
        let mut t = manifest.clone();
        t[100] ^= 0x20;
        assert!(matches!(evaluate(&t, sig_doc.as_bytes(), &[k], &cx()), Err(Failure::NotVerified { .. })));
        // `-Kind exe` (scripts/release-github.ps1): a program update for the
        // self-installed copy.
        let exe_fields: Vec<(&str, &str)> = fields
            .iter()
            .map(|&(f, v)| match f {
                "kind" => (f, "\"exe\""),
                "url" => (f, "\"https://github.com/Igor9232/Velor/releases/download/v0.2.0/Velor-0.2.0-x64.exe\""),
                _ => (f, v),
            })
            .collect();
        let exe_text = script_manifest(&exe_fields);
        let c = evaluate(&exe_text, &signed(&sk, &k, &exe_text), &[k], &CheckContext { kind: Kind::Exe, in_place: true, ..cx() }).unwrap();
        assert_eq!((c.manifest.kind, c.offer), (Kind::Exe, Offer::Download));
        assert_eq!(file_name(&c.manifest), "Velor-0.2.0-x64.exe");
    }

    // ---------------------------------------- program updates (kind exe)

    /// A minimal PE32+ header (`machine`; a certificate table or not),
    /// then a few bytes.
    fn fake_pe(machine: u16, signed: bool) -> Vec<u8> {
        let mut b = vec![0u8; 0x400];
        b[..2].copy_from_slice(b"MZ");
        b[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        b[0x80..0x84].copy_from_slice(b"PE\0\0");
        b[0x84..0x86].copy_from_slice(&machine.to_le_bytes());
        // SizeOfOptionalHeader: PE32+ with 16 data directories.
        b[0x94..0x96].copy_from_slice(&240u16.to_le_bytes());
        let opt = 0x98;
        b[opt..opt + 2].copy_from_slice(&0x20Bu16.to_le_bytes());
        b[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());
        if signed {
            b[opt + 144..opt + 148].copy_from_slice(&0x300u32.to_le_bytes());
            b[opt + 148..opt + 152].copy_from_slice(&0x100u32.to_le_bytes());
        }
        b.extend_from_slice(b"pretend this is Velor");
        b
    }

    /// The test manifest as a program update with `body` as its artifact.
    fn exe_manifest(version: &str, body: &[u8]) -> Vec<u8> {
        String::from_utf8(manifest_text(version, 100, "stable", "2027-02-20T12:47:58Z"))
            .unwrap()
            .replace("\"kind\": \"msi-peruser\"", "\"kind\": \"exe\"")
            .replace(&format!("PDFRUST-{version}-x64-peruser.msi"), &format!("Velor-{version}-x64.exe"))
            .replace(&format!("\"size\": {}", ARTIFACT.len()), &format!("\"size\": {}", body.len()))
            .replace(&hex(&sha256(&[ARTIFACT])), &hex(&sha256(&[body])))
            .into_bytes()
    }

    fn exe_cx() -> CheckContext {
        CheckContext { kind: Kind::Exe, in_place: true, ..cx() }
    }

    #[test]
    fn program_updates_reach_the_right_copies() {
        use Kind::{Exe, Msix, MsiPerMachine, MsiPerUser, Zip};
        for (installed, artifact, in_place, want) in [
            (Exe, Exe, true, true),
            (Exe, Exe, false, false),
            (Zip, Exe, true, true),
            (Zip, Exe, false, false),
            (Exe, MsiPerUser, false, true),
            (MsiPerUser, Exe, true, false),
            (MsiPerMachine, Exe, true, false),
            (Msix, Exe, true, false),
            (Exe, Zip, true, false),
            (Zip, Zip, true, false),
            (Exe, Msix, true, false),
            (MsiPerUser, MsiPerUser, false, true),
            (MsiPerMachine, MsiPerMachine, false, true),
            (Msix, Msix, false, true),
            (MsiPerUser, MsiPerMachine, false, false),
        ] {
            assert_eq!(downloadable(installed, artifact, in_place), want, "{installed:?} <- {artifact:?} (in place: {in_place})");
        }
        // Through the whole check.
        let (sk, k) = test_key("a");
        let mt = exe_manifest("0.2.0", &fake_pe(0x8664, false));
        let run = |kind, in_place| evaluate(&mt, &signed(&sk, &k, &mt), &[k], &CheckContext { kind, in_place, ..cx() }).unwrap();
        let c = run(Exe, true);
        assert_eq!((c.offer, c.manifest.kind, c.installed_kind), (Offer::Download, Exe, Exe));
        assert_eq!(c.manifest.url, "https://downloads.example.invalid/Velor-0.2.0-x64.exe");
        assert_eq!(run(Zip, true).offer, Offer::Download, "a portable copy it may write");
        assert_eq!(run(Zip, false).offer, Offer::NotesOnly);
        assert_eq!(run(Exe, false).offer, Offer::NotesOnly);
        assert_eq!(run(MsiPerUser, true).offer, Offer::NotesOnly, "an MSI installation is not patched");
        assert_eq!(staged_name(c.manifest.version), "velor-0.2.0.exe");
        assert_eq!(Kind::from_code("exe"), Some(Exe));
        assert_eq!((Exe.code(), Exe.extension()), ("exe", "exe"));
        assert!(run_installer(&Downloaded { path: "x".into(), signer: None, kind: Exe, version: Version(0, 2, 0), size: 1, sha256: [0; 32] }).is_err());
    }

    #[test]
    fn step_10_with_and_without_a_publisher() {
        let by = |s: &str| Ok::<String, AuthFailure>(s.to_owned());
        // A publisher compiled in: exactly that signature, nothing else.
        let p = "Example d.o.o.";
        assert_eq!(authenticode_rule(p, by(p), true), Ok(Some(p.to_owned())));
        assert_eq!(authenticode_rule(p, by("Evil Ltd"), true), Err(AuthFailure::WrongPublisher { found: "Evil Ltd".into() }));
        assert_eq!(authenticode_rule(p, Err(AuthFailure::NotSigned), false), Err(AuthFailure::NotSigned), "no weakening for signed releases");
        // None: unsigned passes (steps 3 and 9 authenticated it); a valid
        // signature passes and is named.
        assert_eq!(authenticode_rule("", Err(AuthFailure::NotSigned), false), Ok(None));
        assert_eq!(authenticode_rule("", by("Someone"), true), Ok(Some("Someone".into())));
        // Always refused: a broken signature...
        for broken in [AuthFailure::BadDigest, AuthFailure::Revoked, AuthFailure::Expired, AuthFailure::Untrusted(-2146762487), AuthFailure::Unavailable] {
            for publisher in ["", p] {
                for embedded in [false, true] {
                    assert_eq!(authenticode_rule(publisher, Err(broken.clone()), embedded), Err(broken.clone()), "{broken:?} {publisher:?}");
                }
            }
        }
        // ... and one WinVerifyTrust calls absent although the header has one.
        for publisher in ["", p] {
            assert_eq!(authenticode_rule(publisher, Err(AuthFailure::NotSigned), true), Err(AuthFailure::Untrusted(TRUST_E_NOSIGNATURE)));
        }
    }

    #[test]
    fn program_updates_are_staged_and_checked() {
        let (sk, k) = test_key("a");
        let manifest_of = |body: &[u8]| {
            let mt = exe_manifest("0.2.0", body);
            evaluate(&mt, &signed(&sk, &k, &mt), &[k], &exe_cx()).unwrap().manifest
        };
        let body = fake_pe(0x8664, false);
        let m = manifest_of(&body);
        let dir = temp_dir("stage");
        let unsigned = |_: &Path| Err(AuthFailure::NotSigned);
        // Unsigned, no publisher: staged as velor-<version>.exe, vouched
        // for by the update key alone, without a zone mark.
        let d = download(&Serve(body.clone()), &m, &dir, &unsigned, "").unwrap();
        assert_eq!(d.path, dir.join("velor-0.2.0.exe"));
        assert_eq!((d.signer.clone(), d.kind, d.version, d.size), (None, Kind::Exe, Version(0, 2, 0), body.len() as u64));
        assert_eq!(std::fs::read(&d.path).unwrap(), body);
        assert!(std::fs::metadata(sibling(&d.path, ":Zone.Identifier")).is_err(), "no zone mark on a staged update");
        assert!(verify_file(&d.path, d.size, &d.sha256).is_ok());
        assert!(is_staged_file(&d.path, std::slice::from_ref(&dir)));
        // An earlier attempt's file is replaced, not kept beside it.
        let d2 = download(&Serve(body.clone()), &m, &dir, &unsigned, "").unwrap();
        assert_eq!(d2.path, d.path);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // Changed while it waited: refused before it is started.
        std::fs::write(&d.path, b"MZ changed").unwrap();
        assert!(verify_file(&d.path, d.size, &d.sha256).is_err());
        std::fs::remove_file(&d.path).unwrap();
        // A publisher compiled in: an unsigned program is deleted again.
        assert_eq!(download(&Serve(body.clone()), &m, &dir, &unsigned, "Example d.o.o."), Err(Failure::Authenticode(AuthFailure::NotSigned)));
        // A broken signature: always deleted again.
        let bad = |_: &Path| Err(AuthFailure::BadDigest);
        assert_eq!(download(&Serve(body.clone()), &m, &dir, &bad, ""), Err(Failure::Authenticode(AuthFailure::BadDigest)));
        // A certificate table that WinVerifyTrust calls absent: refused
        // even without a publisher.
        let tricky = fake_pe(0x8664, true);
        assert_eq!(
            download(&Serve(tricky.clone()), &manifest_of(&tricky), &dir, &unsigned, ""),
            Err(Failure::Authenticode(AuthFailure::Untrusted(TRUST_E_NOSIGNATURE)))
        );
        // Signed and valid: named.
        let good = |_: &Path| Ok("Example d.o.o.".to_owned());
        let d3 = download(&Serve(tricky.clone()), &manifest_of(&tricky), &dir, &good, "Example d.o.o.").unwrap();
        assert_eq!(d3.signer.as_deref(), Some("Example d.o.o."));
        std::fs::remove_file(&d3.path).unwrap();
        // Not an x64 program (the hash matched: a release mistake): nothing
        // is written.
        for wrong in [fake_pe(0x014C, false), fake_pe(0xAA64, false), b"#!/bin/sh\necho not a program\n".to_vec()] {
            assert_eq!(download(&Serve(wrong.clone()), &manifest_of(&wrong), &dir, &unsigned, ""), Err(Failure::NotProgram));
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pe_headers() {
        assert_eq!(pe_info(&fake_pe(0x8664, false)), Some(PeInfo { x64: true, signed: false }));
        assert_eq!(pe_info(&fake_pe(0x8664, true)), Some(PeInfo { x64: true, signed: true }));
        assert_eq!(pe_info(&fake_pe(0x014C, false)).map(|p| p.x64), Some(false));
        // Not PE, cut short, bogus offsets.
        for bad in [&b""[..], b"MZ", ARTIFACT, &fake_pe(0x8664, true)[..0x100]] {
            assert_eq!(pe_info(bad), None);
        }
        let mut b = fake_pe(0x8664, false);
        b[0x80] = b'X';
        assert_eq!(pe_info(&b), None);
        let mut b = fake_pe(0x8664, false);
        b[0x3C..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(pe_info(&b), None);
        let mut b = fake_pe(0x8664, false);
        b[0x98] = 0x07; // not an optional header magic
        assert_eq!(pe_info(&b), None);
        // This test program: an x64 PE without an embedded signature.
        #[cfg(windows)]
        {
            let me = std::fs::read(std::env::current_exe().unwrap()).unwrap();
            assert_eq!(pe_info(&me), Some(PeInfo { x64: cfg!(target_arch = "x86_64"), signed: false }));
        }
    }

    /// `WinVerifyTrust` itself: its answers, this unsigned test program, and
    /// (when this computer has a program with an embedded signature) a
    /// signed program changed after signing.
    #[cfg(windows)]
    #[test]
    fn authenticode_on_real_files() {
        use imp::trust_result;
        const NOSIG: u32 = 0x800B_0100;
        assert_eq!(trust_result(0, 0), Ok(()));
        assert_eq!(trust_result(0x800B_010E, 0), Ok(()), "revocation unknown offline");
        // Unsigned only when the last error agrees.
        assert_eq!(trust_result(NOSIG, NOSIG), Err(AuthFailure::NotSigned));
        assert_eq!(trust_result(NOSIG, 0x800B_0003), Err(AuthFailure::NotSigned));
        assert_eq!(trust_result(NOSIG, 0x800B_0001), Err(AuthFailure::NotSigned));
        assert_eq!(trust_result(NOSIG, 0x8009_6010), Err(AuthFailure::Untrusted(NOSIG as i32)));
        assert_eq!(trust_result(NOSIG, 5), Err(AuthFailure::Untrusted(NOSIG as i32)));
        assert_eq!(trust_result(0x8009_6010, 0), Err(AuthFailure::BadDigest));
        assert_eq!(trust_result(0x800B_010C, 0), Err(AuthFailure::Revoked));
        assert_eq!(trust_result(0x800B_0101, 0), Err(AuthFailure::Expired));
        assert_eq!(trust_result(0x800B_0109, 0), Err(AuthFailure::Untrusted(-2146762487)));
        // This test program is not signed.
        let me = std::env::current_exe().unwrap();
        let pe = pe_info(&std::fs::read(&me).unwrap()).unwrap();
        assert_eq!(verify_trust(&me), Err(AuthFailure::NotSigned));
        assert_eq!(authenticode_rule("", verify_trust(&me), pe.signed), Ok(None));
        assert_eq!(authenticode_rule("Example d.o.o.", verify_trust(&me), pe.signed), Err(AuthFailure::NotSigned));
        // A signed program with one byte changed: refused with and without
        // a publisher.
        let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
        let candidates: Vec<PathBuf> = [
            env("ProgramFiles(x86)").map(|p| p.join(r"Microsoft\Edge\Application\msedge.exe")),
            env("ProgramFiles").map(|p| p.join(r"Microsoft\Edge\Application\msedge.exe")),
            env("ProgramFiles").map(|p| p.join(r"Git\cmd\git.exe")),
            env("ProgramFiles").map(|p| p.join(r"GitHub CLI\gh.exe")),
            env("ProgramFiles").map(|p| p.join(r"PowerShell\7\pwsh.exe")),
        ]
        .into_iter()
        .flatten()
        .collect();
        let signed = candidates.iter().find_map(|p| {
            let b = std::fs::read(p).ok()?;
            (b.len() > 0x10000 && pe_info(&b)?.signed).then(|| (p.clone(), b))
        });
        let Some((src, mut b)) = signed else {
            eprintln!("no program with an embedded signature found: the tampered-signature case is not run");
            return;
        };
        let dir = temp_dir("authenticode");
        let copy = dir.join("signed.exe");
        std::fs::write(&copy, &b).unwrap();
        let intact = verify_trust(&copy);
        let mid = b.len() / 2;
        b[mid] ^= 0x01;
        std::fs::write(&copy, &b).unwrap();
        let tampered = verify_trust(&copy);
        assert_eq!(tampered, Err(AuthFailure::BadDigest), "{} (intact: {intact:?})", src.display());
        for publisher in ["", "Example d.o.o."] {
            assert_eq!(authenticode_rule(publisher, tampered.clone(), true), Err(AuthFailure::BadDigest));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------------------------------------- the in-place replacement

    const OLD: &[u8] = b"MZ the installed version";
    const NEW: &[u8] = b"MZ the new version";
    const QUICK: Retry = Retry { attempts: 3, pause: Duration::from_millis(1) };

    /// `<root>\Programs\Velor\Velor.exe` (OLD) and
    /// `<root>\updates\velor-0.3.0.exe` (NEW), and NEW's SHA-256.
    fn install_dir(name: &str) -> (PathBuf, PathBuf, PathBuf, [u8; 32]) {
        let root = temp_dir(name);
        let (prog, updates) = (root.join("Programs").join("Velor"), root.join("updates"));
        std::fs::create_dir_all(&prog).unwrap();
        std::fs::create_dir_all(&updates).unwrap();
        let (target, staged) = (prog.join("Velor.exe"), updates.join("velor-0.3.0.exe"));
        std::fs::write(&target, OLD).unwrap();
        std::fs::write(&staged, NEW).unwrap();
        (root, target, staged, sha256(&[NEW]).try_into().unwrap())
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    /// File operations that fail where a test says.
    struct Faulty {
        /// Renames from these files fail.
        rename_from: Vec<PathBuf>,
        /// Removing these fails ("in use").
        keep: Vec<PathBuf>,
        copy_fails: bool,
        /// The first n copies and renames fail with a sharing violation.
        flaky: std::cell::Cell<u32>,
    }

    impl Faulty {
        fn new() -> Self {
            Faulty { rename_from: Vec::new(), keep: Vec::new(), copy_fails: false, flaky: std::cell::Cell::new(0) }
        }
        fn flake(&self) -> io::Result<()> {
            let n = self.flaky.get();
            if n > 0 {
                self.flaky.set(n - 1);
                return Err(io::Error::from_raw_os_error(32));
            }
            Ok(())
        }
    }

    impl FileOps for Faulty {
        fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.flake()?;
            if self.copy_fails {
                return Err(io::Error::other("disk full"));
            }
            RealFs.copy(from, to)
        }
        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.flake()?;
            if self.rename_from.iter().any(|p| p == from) {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            RealFs.rename(from, to)
        }
        fn remove(&self, path: &Path) -> io::Result<()> {
            if self.keep.iter().any(|p| p == path) {
                return Err(io::Error::from_raw_os_error(32));
            }
            RealFs.remove(path)
        }
    }

    #[test]
    fn a_program_update_replaces_the_program_file() {
        let (root, target, staged, h) = install_dir("swap");
        let dir = target.parent().unwrap().to_owned();
        assert_eq!(sibling(&target, ".new"), dir.join("Velor.exe.new"));
        assert_eq!(old_names(&target)[..2], [dir.join("Velor.exe.old"), dir.join("Velor.exe.old1")]);
        assert_eq!(replace_exe(&RealFs, &staged, &target, &h, &QUICK), Ok(None));
        assert_eq!(std::fs::read(&target).unwrap(), NEW);
        assert_eq!(files_in(&dir), ["Velor.exe"], "no .new or .old left");
        assert_eq!(std::fs::read(&staged).unwrap(), NEW, "the staged copy is deleted by the next start");
        // Leftovers of an interrupted attempt go; an older program file
        // that still runs keeps its name and another one is used.
        std::fs::write(&target, OLD).unwrap();
        std::fs::write(sibling(&target, ".new"), b"half a copy").unwrap();
        std::fs::write(sibling(&target, ".old"), b"an older version, still running").unwrap();
        let ops = Faulty { keep: vec![sibling(&target, ".old")], ..Faulty::new() };
        assert_eq!(replace_exe(&ops, &staged, &target, &h, &QUICK), Ok(None));
        assert_eq!(std::fs::read(&target).unwrap(), NEW);
        assert_eq!(files_in(&dir), ["Velor.exe", "Velor.exe.old"]);
        std::fs::remove_file(sibling(&target, ".old")).unwrap();
        // The previous file still in use afterwards: left for the next start.
        std::fs::write(&target, OLD).unwrap();
        let ops = Faulty { keep: vec![sibling(&target, ".old")], ..Faulty::new() };
        assert_eq!(replace_exe(&ops, &staged, &target, &h, &QUICK), Ok(Some(sibling(&target, ".old"))));
        assert_eq!(std::fs::read(sibling(&target, ".old")).unwrap(), OLD);
        assert_eq!(std::fs::read(&target).unwrap(), NEW);
        std::fs::remove_file(sibling(&target, ".old")).unwrap();
        // A scanner holding the files a moment: tried again.
        std::fs::write(&target, OLD).unwrap();
        let ops = Faulty { flaky: std::cell::Cell::new(2), ..Faulty::new() };
        assert_eq!(replace_exe(&ops, &staged, &target, &h, &QUICK), Ok(None));
        assert_eq!(std::fs::read(&target).unwrap(), NEW);
        assert_eq!(files_in(&dir), ["Velor.exe"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failed_program_update_keeps_the_installed_one() {
        let (root, target, staged, h) = install_dir("rollback");
        let dir = target.parent().unwrap().to_owned();
        let unchanged = |r: Result<Option<PathBuf>, ReplaceError>| {
            assert!(matches!(r, Err(ReplaceError::Unchanged(_))), "{r:?}");
            assert_eq!(std::fs::read(&target).unwrap(), OLD);
            assert_eq!(files_in(&dir), ["Velor.exe"]);
        };
        // The copy fails (disk full), for good and not only for a moment.
        unchanged(replace_exe(&Faulty { copy_fails: true, ..Faulty::new() }, &staged, &target, &h, &QUICK));
        unchanged(replace_exe(&Faulty { flaky: std::cell::Cell::new(3), ..Faulty::new() }, &staged, &target, &h, &QUICK));
        // The copy is not what the manifest signed.
        unchanged(replace_exe(&RealFs, &staged, &target, &[0u8; 32], &QUICK));
        // The staged file is gone.
        unchanged(replace_exe(&RealFs, &dir.join("gone.exe"), &target, &h, &QUICK));
        // The installed file cannot be moved aside.
        unchanged(replace_exe(&Faulty { rename_from: vec![target.clone()], ..Faulty::new() }, &staged, &target, &h, &QUICK));
        // The new file cannot be put in place: the previous one goes back.
        unchanged(replace_exe(&Faulty { rename_from: vec![sibling(&target, ".new")], ..Faulty::new() }, &staged, &target, &h, &QUICK));
        // ... and when even that fails, the error says where it is.
        let ops = Faulty { rename_from: vec![sibling(&target, ".new"), sibling(&target, ".old")], ..Faulty::new() };
        match replace_exe(&ops, &staged, &target, &h, &QUICK) {
            Err(ReplaceError::NotRestored { old, .. }) => {
                assert_eq!(old, sibling(&target, ".old"));
                assert_eq!(std::fs::read(&old).unwrap(), OLD);
                assert!(!target.exists() && !sibling(&target, ".new").exists());
                std::fs::rename(&old, &target).unwrap();
            }
            other => panic!("{other:?}"),
        }
        // No program file: nothing is replaced or made.
        let missing = dir.join("nothing.exe");
        assert!(matches!(replace_exe(&RealFs, &staged, &missing, &h, &QUICK), Err(ReplaceError::Unchanged(_))));
        assert_eq!(files_in(&dir), ["Velor.exe"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_staged_updates_are_run_or_deleted() {
        let root = temp_dir("guard");
        let (updates, other) = (root.join("updates"), root.join("Documents"));
        std::fs::create_dir_all(updates.join("sub")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::create_dir_all(updates.join("velor-dir.exe")).unwrap();
        let write = |p: PathBuf| {
            std::fs::write(&p, NEW).unwrap();
            p
        };
        let staged = write(updates.join("velor-0.3.0.exe"));
        let dirs = vec![updates.clone()];
        assert!(is_staged_file(&staged, &dirs));
        assert!(is_staged_file(&write(updates.join("VELOR-0.3.0 (1).EXE")), &dirs));
        // What builds before the rename to Velor staged.
        assert!(is_staged_file(&write(updates.join("pdfrust-0.3.0.exe")), &dirs));
        for refused in [
            write(other.join("velor-0.3.0.exe")),
            write(updates.join("report.exe")),
            write(updates.join("velorium-0.3.0.exe")),
            write(updates.join("velor-0.3.0.dll")),
            write(updates.join("velor-notes.txt")),
            write(updates.join("sub").join("velor-0.3.0.exe")),
            updates.join("velor-dir.exe"),
            updates.join("velor-missing.exe"),
            updates.join("..").join("updates").join("velor-0.3.0.exe"),
            updates.join("velor-0.3.0.exe:Zone.Identifier"),
            PathBuf::from("velor-0.3.0.exe"),
        ] {
            assert!(!is_staged_file(&refused, &dirs), "{}", refused.display());
        }
        assert!(!is_staged_file(&staged, std::slice::from_ref(&other)));
        // Deleting: only what the guard allows.
        let victim = other.join("velor-0.3.0.exe");
        assert!(!remove_staged(&victim, &dirs, &QUICK) && victim.exists());
        assert!(!remove_staged(&updates.join("report.exe"), &dirs, &QUICK) && updates.join("report.exe").exists());
        assert!(remove_staged(&staged, &dirs, &QUICK) && !staged.exists());
        assert!(remove_staged(&staged, &dirs, &QUICK), "gone already");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_update_arguments() {
        let a = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(parse_apply_args(&a(&[])), None);
        assert_eq!(parse_apply_args(&a(&["doc.pdf"])), None);
        assert_eq!(parse_apply_args(&a(&["doc.pdf", "--apply-update"])), None, "only as the first argument");
        let h = hex(&sha256(&[NEW]));
        let t = r"C:\Users\someone\AppData\Local\Programs\Velor\Velor.exe";
        let ok = parse_apply_args(&a(&["--apply-update", "1234", t, "--target-version", "0.3.0", "--sha256", &h])).unwrap().unwrap();
        assert_eq!(ok, ApplyArgs { pid: 1234, target: PathBuf::from(t), version: Some(Version(0, 3, 0)), sha256: Some(sha256(&[NEW]).try_into().unwrap()) });
        assert_eq!(parse_apply_args(&a(&["--apply-update", "1", t])).unwrap().unwrap().version, None);
        for bad in [
            &["--apply-update"][..],
            &["--apply-update", "0", t],
            &["--apply-update", "-1", t],
            &["--apply-update", "abc", t],
            &["--apply-update", "12"],
            &["--apply-update", "12", t, "--target-version"],
            &["--apply-update", "12", t, "--target-version", "v1"],
            &["--apply-update", "12", t, "--sha256", "ABC"],
            &["--apply-update", "12", t, "--target-version", "0.3.0", "--target-version", "0.3.0"],
            &["--apply-update", "12", t, "calc.exe"],
            &["--apply-update", "12", t, "--run", "cmd.exe"],
        ] {
            assert!(matches!(parse_apply_args(&a(bad)), Some(Err(_))), "{bad:?}");
        }
        // The program file: a full .exe path, not the update itself.
        let (root, target, staged, _) = install_dir("args");
        assert!(validate_target(&target, &staged).is_ok());
        assert!(validate_target(&staged, &staged).is_err(), "not itself");
        assert!(validate_target(Path::new("Velor.exe"), &staged).is_err(), "a full path");
        let txt = target.with_extension("txt");
        std::fs::write(&txt, OLD).unwrap();
        assert!(validate_target(&txt, &staged).is_err(), "a program");
        let dir = target.parent().unwrap();
        assert!(validate_target(&dir.join("missing.exe"), &staged).is_err());
        std::fs::create_dir(dir.join("folder.exe")).unwrap();
        assert!(validate_target(&dir.join("folder.exe"), &staged).is_err());
        assert!(validate_target(&dir.join("..").join("Velor").join("Velor.exe"), &staged).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_uninstall_entry_follows_only_its_own_program() {
        let t = Path::new(r"C:\Users\someone\AppData\Local\Programs\Velor\Velor.exe");
        assert!(display_version_applies(r"C:\Users\someone\AppData\Local\Programs\Velor", t));
        assert!(display_version_applies(r"c:\users\SOMEONE\appdata\local\programs\velor\", t));
        assert!(display_version_applies(r#""C:\Users\someone\AppData\Local\Programs\Velor""#, t));
        assert!(!display_version_applies("", t));
        assert!(!display_version_applies(r"C:\Users\someone\Downloads", t));
        assert!(!display_version_applies(r"C:\Users\someone\AppData\Local\Programs\Velor", Path::new(r"C:\Users\someone\Downloads\Velor.exe")));
    }

    /// The files `scripts/release-github.ps1` is about to publish, checked
    /// with this program's own code (the script runs it; ignored
    /// otherwise): `PDFRUST_VERIFY_RELEASE_DIR` holds `<channel>.json`, its
    /// `.sig` and the artifact the manifest names
    /// (`PDFRUST_VERIFY_RELEASE_CHANNEL`, default stable). The keys are
    /// [`UPDATE_KEYS`], or `PDFRUST_VERIFY_RELEASE_KEY` (the 130 hex digits
    /// of a SEC1 point) while the table is empty.
    #[test]
    #[ignore = "run by scripts/release-github.ps1 on the files it publishes"]
    fn verify_release_files() {
        let dir = PathBuf::from(std::env::var_os("PDFRUST_VERIFY_RELEASE_DIR").expect("PDFRUST_VERIFY_RELEASE_DIR"));
        let channel = Channel::from_code(&std::env::var("PDFRUST_VERIFY_RELEASE_CHANNEL").unwrap_or_else(|_| "stable".into())).expect("stable or beta");
        let manifest = std::fs::read(dir.join(format!("{}.json", channel.code()))).expect("the manifest");
        let sig = std::fs::read(dir.join(format!("{}.json.sig", channel.code()))).expect("the signature document");
        let keys: Vec<UpdateKey> = if UPDATE_KEYS.is_empty() {
            let h = std::env::var("PDFRUST_VERIFY_RELEASE_KEY").expect("UPDATE_KEYS is empty: set PDFRUST_VERIFY_RELEASE_KEY");
            assert_eq!(h.len(), 130, "PDFRUST_VERIFY_RELEASE_KEY: 130 hex digits");
            let sec1: [u8; 65] = (0..65).map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap()).collect::<Vec<u8>>().try_into().unwrap();
            let id: &'static str = Box::leak(key_id(&sec1).into_boxed_str());
            vec![UpdateKey { id, sec1, status: KeyStatus::Active }]
        } else {
            UPDATE_KEYS.to_vec()
        };
        let key = verify_signature(&manifest, &sig, &keys).expect("the signature verifies with the embedded key");
        let m = parse_manifest(&manifest, channel).expect("the manifest is valid");
        let cx = CheckContext { installed: Version(0, 0, 0), channel, last_sequence: 0, now: now_unix(), os: OsVersion(u32::MAX, 0, 0), kind: m.kind, in_place: true };
        let c = evaluate(&manifest, &sig, &keys, &cx).expect("the manifest passes steps 2-7");
        let name = m.url.split(['?', '#']).next().unwrap_or("").rsplit('/').next().unwrap_or("");
        let body = std::fs::read(dir.join(name)).expect("the artifact the manifest names, next to it");
        check_download(&m, &body).expect("size and SHA-256 of the artifact");
        if m.kind == Kind::Exe {
            assert!(pe_info(&body).is_some_and(|p| p.x64), "an x64 program");
        }
        println!(
            "verified: {} {} {} (sequence {}, expires {}) signed by key {key}; {name}: {} bytes; offer for a {} copy: {:?}",
            m.channel.code(),
            m.version,
            m.kind.code(),
            m.sequence,
            m.expires,
            m.size,
            m.kind.code(),
            c.offer
        );
    }
}
