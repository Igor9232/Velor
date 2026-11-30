//! The one network transport of the program: [`pdfrust_sign::policy::Fetch`]
//! over WinHTTP, for revocation data (OCSP, CRL), issuer certificates (AIA),
//! RFC 3161 time-stamps and the EU trusted lists.
//!
//! Nothing calls it unless the user allowed online checks in the settings
//! or clicked an action that says it goes online (see `trust_settings.rs`,
//! `sign_dialog.rs`). Each request:
//! - only http and https (the URLs come from certificates, i.e. from
//!   whoever made the document); white space and control characters refused;
//! - the system's proxy settings (`WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY`,
//!   falling back to the configured WinHTTP proxy on older systems);
//! - TLS certificate validation stays on (no security flags are relaxed);
//! - at most [`MAX_REDIRECTS`] redirects, never from https to http (WinHTTP
//!   itself follows redirects only to http and https);
//! - no cookies, never the Windows logon credentials;
//! - `max_len` (also against `Content-Length` before reading) and `timeout`
//!   (per operation and as a deadline for the whole request) enforced;
//! - POST bodies with their content type (OCSP, TSA);
//! - HTTP basic authentication through `WinHttpSetCredentials` (basic
//!   scheme, server target), only over https: the credentials come from
//!   [`Fetch::fetch_authenticated`] (a time-stamping authority's account)
//!   and are never put into a URL; the URL's userinfo
//!   (`https://user:password@host/`) is still read as a compatibility path.
//!   The buffers are wiped afterwards; nothing is logged but [`redact`]ed
//!   addresses;
//! - a User-Agent naming the program and its version, nothing personal.
//!
//! The pure parts (URL checks, header text, the size limit) are tested
//! without any request.

use std::time::Instant;

use pdfrust_sign::policy::{Credentials, Fetch, FetchRequest};

/// Redirects WinHTTP may follow per request.
pub const MAX_REDIRECTS: u32 = 3;

/// The User-Agent: the program and its version only.
pub fn user_agent() -> String {
    format!("Velor/{} (PDF signature validation)", env!("CARGO_PKG_VERSION"))
}

/// The parts of an address the transport needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlParts {
    pub https: bool,
    pub host: String,
    pub port: u16,
    /// Path and query ("/" at least).
    pub path: String,
    /// Percent-decoded user name and password of the userinfo.
    pub user: Option<String>,
    pub password: Option<String>,
}

/// Read an http(s) address (pure Rust; the request itself cracks the URL
/// with WinHTTP, this is the same reading for checks and the interface).
pub fn parse_url(url: &str) -> Result<UrlParts, String> {
    if !pdfrust_sign::policy::fetchable(url) {
        return Err("not an http or https address".into());
    }
    let (https, rest) = match url.split_once("://") {
        Some((s, r)) if s.eq_ignore_ascii_case("https") => (true, r),
        Some((s, r)) if s.eq_ignore_ascii_case("http") => (false, r),
        _ => return Err("not an http or https address".into()),
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let tail = tail.split('#').next().unwrap_or("");
    let path = if tail.is_empty() {
        "/".to_owned()
    } else if tail.starts_with('?') {
        format!("/{tail}")
    } else {
        tail.to_owned()
    };
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    let (host, port) = if let Some(v6) = hostport.strip_prefix('[') {
        let close = v6.find(']').ok_or("a bad IPv6 address")?;
        let host = &v6[..close];
        let after = &v6[close + 1..];
        let port = match after.strip_prefix(':') {
            Some(p) => Some(p),
            None if after.is_empty() => None,
            None => return Err("a bad address".into()),
        };
        (format!("[{host}]"), port)
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_owned(), Some(p)),
            None => (hostport.to_owned(), None),
        }
    };
    if host.is_empty() || host.len() > 253 || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._[]:".contains(&b)) {
        return Err("a bad host name".into());
    }
    let port = match port {
        Some(p) => p.parse::<u16>().ok().filter(|&p| p > 0).ok_or("a bad port")?,
        None if https => 443,
        None => 80,
    };
    let (user, password) = match userinfo {
        Some(u) => {
            let (a, b) = u.split_once(':').map_or((u, None), |(a, b)| (a, Some(b)));
            (Some(percent_decode(a)?), b.map(percent_decode).transpose()?)
        }
        None => (None, None),
    };
    Ok(UrlParts { https, host: host.to_ascii_lowercase(), port, path, user, password })
}

/// `%XX` decoded (UTF-8); a malformed escape is an error.
pub fn percent_decode(s: &str) -> Result<String, String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3).ok_or("a bad escape")?;
            out.push(u8::from_str_radix(hex, 16).map_err(|_| "a bad escape")?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "a bad escape".into())
}

/// The host an address names, for the interface ("ocsp.example.hr"); `None`
/// for anything the transport would not fetch.
pub fn host_of(url: &str) -> Option<String> {
    parse_url(url).ok().map(|u| u.host)
}

/// The address without its userinfo (credentials), for the log and the
/// interface.
pub fn redact(url: &str) -> String {
    match parse_url(url) {
        Ok(u) => {
            let default = if u.https { 443 } else { 80 };
            let port = if u.port == default { String::new() } else { format!(":{}", u.port) };
            format!("{}://{}{}{}", if u.https { "https" } else { "http" }, u.host, port, u.path)
        }
        Err(_) => "(an address that is not fetched)".into(),
    }
}

/// The request headers: the content type of a body, and what is accepted.
/// A content type with line breaks (header injection) is refused.
pub fn request_headers(content_type: Option<&str>) -> Result<String, String> {
    let mut h = String::from("Accept: */*\r\n");
    if let Some(ct) = content_type {
        if ct.is_empty() || !ct.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
            return Err("a bad content type".into());
        }
        h.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    Ok(h)
}

/// A response body that arrives in pieces (WinHTTP, or a test's).
pub trait Body {
    /// Up to `buf.len()` bytes; 0 at the end.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String>;
}

/// Read `body` to its end: an error once it is longer than `max_len` or
/// the `deadline` passed.
pub fn read_limited(body: &mut dyn Body, max_len: usize, deadline: Instant) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        if Instant::now() > deadline {
            return Err("the server took too long".into());
        }
        let n = body.read(&mut buf)?;
        if n == 0 {
            return Ok(out);
        }
        if out.len() + n > max_len {
            return Err(format!("the answer is larger than {max_len} bytes"));
        }
        out.extend_from_slice(&buf[..n]);
    }
}

/// Words for a WinHTTP error code.
pub fn error_text(code: u32) -> String {
    let what = match code {
        12002 => "the server did not answer in time",
        12005 | 12006 => "the address is not valid",
        12007 => "the server's name could not be resolved",
        12029 => "the server cannot be reached",
        12030 | 12031 => "the connection was broken",
        12152 => "the server's answer cannot be read",
        12156 => "the server redirected to an address that is not allowed",
        12175 => "the server's TLS certificate is not accepted",
        12037 | 12038 | 12044 | 12045 | 12169 | 12157 => "the secure connection failed",
        12180 => "the proxy could not be found",
        _ => "the request failed",
    };
    format!("{what} (WinHTTP {code})")
}

/// The basic credentials a request carries (user, password): `explicit`
/// ones ([`Fetch::fetch_authenticated`]) win over the address's userinfo
/// (the compatibility path); either is refused over plain http.
pub fn basic_auth<'a>(parts: &'a UrlParts, explicit: Option<&'a Credentials>) -> Result<Option<(&'a str, &'a str)>, String> {
    let auth = match explicit {
        Some(c) => Some((c.user(), c.password())),
        None => parts.user.as_deref().map(|u| (u, parts.password.as_deref().unwrap_or(""))),
    };
    if auth.is_some() && !parts.https {
        return Err("credentials are sent over https only".into());
    }
    Ok(auth)
}

/// The transport (stateless: a WinHTTP session per request).
#[derive(Debug, Default, Clone, Copy)]
pub struct WinHttp;

impl WinHttp {
    fn request(&self, req: &FetchRequest<'_>, explicit: Option<&Credentials>) -> Result<Vec<u8>, String> {
        let mut parts = parse_url(req.url)?;
        let t0 = Instant::now();
        let r = (|| {
            let auth = basic_auth(&parts, explicit)?;
            let headers = request_headers(req.content_type)?;
            imp::fetch(req, &parts, &headers, auth)
        })();
        // The userinfo read from the address (the compatibility path).
        for s in [parts.user.as_mut(), parts.password.as_mut()].into_iter().flatten() {
            pdfrust_sign::policy::wipe_string(s);
        }
        match &r {
            Ok(b) => log::info!("fetched {} ({} bytes, {:.0} ms)", redact(req.url), b.len(), t0.elapsed().as_secs_f64() * 1000.0),
            Err(e) => log::warn!("could not fetch {}: {e}", redact(req.url)),
        }
        r
    }
}

impl Fetch for WinHttp {
    fn fetch(&self, req: &FetchRequest<'_>) -> Result<Vec<u8>, String> {
        self.request(req, None)
    }

    /// The credentials go through `WinHttpSetCredentials`, never into a URL.
    fn fetch_authenticated(&self, req: &FetchRequest<'_>, credentials: &Credentials) -> Result<Vec<u8>, String> {
        self.request(req, Some(credentials))
    }
}

#[cfg(windows)]
mod imp {
    #![allow(clippy::upper_case_acronyms, non_snake_case)]

    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::time::Instant;

    use super::{read_limited, Body, UrlParts, MAX_REDIRECTS};
    use pdfrust_sign::policy::FetchRequest;

    type HINTERNET = *mut c_void;

    #[repr(C)]
    struct URL_COMPONENTS {
        dwStructSize: u32,
        lpszScheme: *mut u16,
        dwSchemeLength: u32,
        nScheme: i32,
        lpszHostName: *mut u16,
        dwHostNameLength: u32,
        nPort: u16,
        lpszUserName: *mut u16,
        dwUserNameLength: u32,
        lpszPassword: *mut u16,
        dwPasswordLength: u32,
        lpszUrlPath: *mut u16,
        dwUrlPathLength: u32,
        lpszExtraInfo: *mut u16,
        dwExtraInfoLength: u32,
    }

    #[link(name = "winhttp")]
    extern "system" {
        fn WinHttpOpen(agent: *const u16, access: u32, proxy: *const u16, bypass: *const u16, flags: u32) -> HINTERNET;
        fn WinHttpConnect(session: HINTERNET, server: *const u16, port: u16, reserved: u32) -> HINTERNET;
        fn WinHttpOpenRequest(
            connect: HINTERNET,
            verb: *const u16,
            object: *const u16,
            version: *const u16,
            referrer: *const u16,
            accept: *const *const u16,
            flags: u32,
        ) -> HINTERNET;
        fn WinHttpSetTimeouts(h: HINTERNET, resolve: i32, connect: i32, send: i32, receive: i32) -> i32;
        fn WinHttpSetOption(h: HINTERNET, option: u32, buffer: *const c_void, len: u32) -> i32;
        fn WinHttpSetCredentials(req: HINTERNET, targets: u32, scheme: u32, user: *const u16, password: *const u16, params: *mut c_void) -> i32;
        fn WinHttpSendRequest(req: HINTERNET, headers: *const u16, headers_len: u32, optional: *const c_void, optional_len: u32, total: u32, context: usize) -> i32;
        fn WinHttpReceiveResponse(req: HINTERNET, reserved: *mut c_void) -> i32;
        fn WinHttpQueryHeaders(req: HINTERNET, level: u32, name: *const u16, buffer: *mut c_void, len: *mut u32, index: *mut u32) -> i32;
        fn WinHttpQueryDataAvailable(req: HINTERNET, available: *mut u32) -> i32;
        fn WinHttpReadData(req: HINTERNET, buffer: *mut c_void, to_read: u32, read: *mut u32) -> i32;
        fn WinHttpCloseHandle(h: HINTERNET) -> i32;
        fn WinHttpCrackUrl(url: *const u16, len: u32, flags: u32, components: *mut URL_COMPONENTS) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLastError() -> u32;
    }

    const ACCESS_DEFAULT_PROXY: u32 = 0;
    const ACCESS_AUTOMATIC_PROXY: u32 = 4;
    const FLAG_SECURE: u32 = 0x0080_0000;
    const OPTION_DISABLE_FEATURE: u32 = 63;
    const DISABLE_COOKIES: u32 = 0x1;
    const OPTION_AUTOLOGON_POLICY: u32 = 77;
    const AUTOLOGON_HIGH: u32 = 2;
    const OPTION_REDIRECT_POLICY: u32 = 88;
    const REDIRECT_DISALLOW_HTTPS_TO_HTTP: u32 = 1;
    const OPTION_MAX_REDIRECTS: u32 = 89;
    const QUERY_STATUS_CODE: u32 = 19;
    const QUERY_CONTENT_LENGTH: u32 = 5;
    const QUERY_FLAG_NUMBER: u32 = 0x2000_0000;
    const AUTH_TARGET_SERVER: u32 = 0;
    const AUTH_SCHEME_BASIC: u32 = 1;
    const SCHEME_HTTPS: i32 = 2;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn wipe(v: &mut [u16]) {
        for x in v.iter_mut() {
            // SAFETY: a valid, exclusively borrowed element.
            unsafe { std::ptr::write_volatile(x, 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }

    /// A handle closed when it goes.
    struct Handle(HINTERNET);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: a handle WinHTTP gave us, closed once.
                unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    fn last_error() -> String {
        // SAFETY: reads the thread's last error.
        super::error_text(unsafe { GetLastError() })
    }

    fn opt_u32(h: HINTERNET, option: u32, v: u32) {
        // SAFETY: a valid handle and a u32 option value.
        unsafe { WinHttpSetOption(h, option, (&v as *const u32).cast(), 4) };
    }

    /// Host, port, object, the scheme and the userinfo as `WinHttpCrackUrl`
    /// reads them (pointers into `url`), cross-checked with `parse_url`.
    struct Cracked {
        host: Vec<u16>,
        port: u16,
        object: Vec<u16>,
        https: bool,
        user: Option<Vec<u16>>,
        password: Option<Vec<u16>>,
    }

    impl Drop for Cracked {
        fn drop(&mut self) {
            for v in [self.user.as_mut(), self.password.as_mut()].into_iter().flatten() {
                wipe(v);
            }
        }
    }

    fn crack(url: &str, parts: &UrlParts, auth: Option<(&str, &str)>) -> Result<Cracked, String> {
        let mut w: Vec<u16> = url.encode_utf16().collect();
        let mut c = URL_COMPONENTS {
            dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
            lpszScheme: null_mut(),
            dwSchemeLength: u32::MAX,
            nScheme: 0,
            lpszHostName: null_mut(),
            dwHostNameLength: u32::MAX,
            nPort: 0,
            lpszUserName: null_mut(),
            dwUserNameLength: u32::MAX,
            lpszPassword: null_mut(),
            dwPasswordLength: u32::MAX,
            lpszUrlPath: null_mut(),
            dwUrlPathLength: u32::MAX,
            lpszExtraInfo: null_mut(),
            dwExtraInfoLength: u32::MAX,
        };
        // SAFETY: `w` outlives the call and the pointers into it that are read below.
        let ok = unsafe { WinHttpCrackUrl(w.as_ptr(), w.len() as u32, 0, &mut c) };
        let result = if ok == 0 {
            Err(last_error())
        } else {
            let piece = |p: *mut u16, n: u32| -> Vec<u16> {
                if p.is_null() || n == 0 {
                    Vec::new()
                } else {
                    // SAFETY: WinHTTP points into `w` with this length.
                    unsafe { std::slice::from_raw_parts(p, n as usize) }.to_vec()
                }
            };
            let mut object = piece(c.lpszUrlPath, c.dwUrlPathLength);
            object.extend(piece(c.lpszExtraInfo, c.dwExtraInfoLength));
            // The fragment is not sent.
            if let Some(i) = object.iter().position(|&ch| ch == b'#' as u16) {
                object.truncate(i);
            }
            if object.is_empty() {
                object.push(b'/' as u16);
            }
            object.push(0);
            let mut host = piece(c.lpszHostName, c.dwHostNameLength);
            let host_s = String::from_utf16_lossy(&host).to_ascii_lowercase();
            host.push(0);
            let https = c.nScheme == SCHEME_HTTPS;
            if https != parts.https || c.nPort != parts.port || host_s.trim_matches(['[', ']']) != parts.host.trim_matches(['[', ']']) {
                Err("the address is read differently by WinHTTP; not fetched".to_owned())
            } else {
                // `super::basic_auth`'s choice (the userinfo percent-decoded
                // as `parse_url` decoded it, or the explicit credentials).
                let user = auth.map(|(u, _)| wide(u));
                let password = auth.map(|(_, p)| wide(p));
                Ok(Cracked { host, port: c.nPort, object, https, user, password })
            }
        };
        wipe(&mut w);
        result
    }

    struct WinBody(HINTERNET);

    impl Body for WinBody {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
            let mut avail = 0u32;
            // SAFETY: a valid request handle after a received response.
            if unsafe { WinHttpQueryDataAvailable(self.0, &mut avail) } == 0 {
                return Err(last_error());
            }
            if avail == 0 {
                return Ok(0);
            }
            let want = (avail as usize).min(buf.len()) as u32;
            let mut got = 0u32;
            // SAFETY: `buf` has room for `want` bytes.
            if unsafe { WinHttpReadData(self.0, buf.as_mut_ptr().cast(), want, &mut got) } == 0 {
                return Err(last_error());
            }
            Ok(got as usize)
        }
    }

    fn query_number(req: HINTERNET, what: u32) -> Option<u32> {
        let mut v = 0u32;
        let mut len = 4u32;
        // SAFETY: a u32 buffer for a numeric header.
        let ok = unsafe { WinHttpQueryHeaders(req, what | QUERY_FLAG_NUMBER, null(), (&mut v as *mut u32).cast(), &mut len, null_mut()) };
        (ok != 0).then_some(v)
    }

    pub fn fetch(req: &FetchRequest<'_>, parts: &UrlParts, headers: &str, auth: Option<(&str, &str)>) -> Result<Vec<u8>, String> {
        let deadline = Instant::now() + req.timeout;
        let ms = req.timeout.as_millis().clamp(1000, 600_000) as i32;
        if auth.is_some() && !parts.https {
            return Err("credentials are sent over https only".into());
        }
        let cracked = crack(req.url, parts, auth)?;
        let agent = wide(&super::user_agent());
        // SAFETY: valid strings; the handles are closed by `Handle`.
        let mut session = Handle(unsafe { WinHttpOpen(agent.as_ptr(), ACCESS_AUTOMATIC_PROXY, null(), null(), 0) });
        if session.0.is_null() {
            // Before Windows 8.1: the WinHTTP proxy configuration.
            // SAFETY: as above.
            session = Handle(unsafe { WinHttpOpen(agent.as_ptr(), ACCESS_DEFAULT_PROXY, null(), null(), 0) });
        }
        if session.0.is_null() {
            return Err(last_error());
        }
        // SAFETY: a valid session handle.
        unsafe { WinHttpSetTimeouts(session.0, ms, ms, ms, ms) };
        opt_u32(session.0, OPTION_REDIRECT_POLICY, REDIRECT_DISALLOW_HTTPS_TO_HTTP);
        opt_u32(session.0, OPTION_MAX_REDIRECTS, MAX_REDIRECTS);
        // SAFETY: valid session and host string.
        let connect = Handle(unsafe { WinHttpConnect(session.0, cracked.host.as_ptr(), cracked.port, 0) });
        if connect.0.is_null() {
            return Err(last_error());
        }
        let verb = wide(if req.body.is_some() { "POST" } else { "GET" });
        let flags = if cracked.https { FLAG_SECURE } else { 0 };
        // SAFETY: valid connection, strings and a null accept list.
        let request = Handle(unsafe { WinHttpOpenRequest(connect.0, verb.as_ptr(), cracked.object.as_ptr(), null(), null(), null(), flags) });
        if request.0.is_null() {
            return Err(last_error());
        }
        opt_u32(request.0, OPTION_DISABLE_FEATURE, DISABLE_COOKIES);
        opt_u32(request.0, OPTION_AUTOLOGON_POLICY, AUTOLOGON_HIGH);
        opt_u32(request.0, OPTION_REDIRECT_POLICY, REDIRECT_DISALLOW_HTTPS_TO_HTTP);
        opt_u32(request.0, OPTION_MAX_REDIRECTS, MAX_REDIRECTS);
        let set_credentials = || {
            if let (Some(u), Some(p)) = (&cracked.user, &cracked.password) {
                // SAFETY: a valid request handle and NUL-terminated strings.
                unsafe { WinHttpSetCredentials(request.0, AUTH_TARGET_SERVER, AUTH_SCHEME_BASIC, u.as_ptr(), p.as_ptr(), null_mut()) };
            }
        };
        set_credentials();
        let h = wide(headers);
        let body = req.body.unwrap_or(&[]);
        let send = || -> Result<u32, String> {
            // SAFETY: the headers and the body outlive the synchronous call.
            let ok = unsafe {
                WinHttpSendRequest(request.0, h.as_ptr(), (h.len() - 1) as u32, body.as_ptr().cast(), body.len() as u32, body.len() as u32, 0)
            };
            // SAFETY: as above.
            if ok == 0 || unsafe { WinHttpReceiveResponse(request.0, null_mut()) } == 0 {
                return Err(last_error());
            }
            query_number(request.0, QUERY_STATUS_CODE).ok_or_else(last_error)
        };
        let mut status = send()?;
        if status == 401 && cracked.user.is_some() {
            // Basic credentials once more, after the server asked for them.
            set_credentials();
            status = send()?;
        }
        if status != 200 {
            return Err(format!("the server answered with status {status}"));
        }
        if let Some(n) = query_number(request.0, QUERY_CONTENT_LENGTH) {
            if n as usize > req.max_len {
                return Err(format!("the answer is larger than {} bytes", req.max_len));
            }
        }
        read_limited(&mut WinBody(request.0), req.max_len, deadline)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::UrlParts;
    use pdfrust_sign::policy::FetchRequest;

    pub fn fetch(_req: &FetchRequest<'_>, _parts: &UrlParts, _headers: &str, _auth: Option<(&str, &str)>) -> Result<Vec<u8>, String> {
        Err("network access is not available on this system".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn addresses_are_read_and_checked() {
        let u = parse_url("http://ocsp.example.hr/").unwrap();
        assert_eq!((u.https, u.host.as_str(), u.port, u.path.as_str(), u.user.as_deref()), (false, "ocsp.example.hr", 80, "/", None));
        let u = parse_url("HTTPS://TSA.Example.hr:8443/tsa?x=1#frag").unwrap();
        assert_eq!((u.https, u.host.as_str(), u.port, u.path.as_str()), (true, "tsa.example.hr", 8443, "/tsa?x=1"));
        let u = parse_url("https://ana:p%40ss%3Aw@tsa.example.hr/").unwrap();
        assert_eq!((u.user.as_deref(), u.password.as_deref()), (Some("ana"), Some("p@ss:w")));
        let u = parse_url("http://crl.example.hr?a").unwrap();
        assert_eq!(u.path, "/?a");
        let u = parse_url("https://[::1]:444/x").unwrap();
        assert_eq!((u.host.as_str(), u.port), ("[::1]", 444));
        for bad in [
            "ldap://ldap.example.hr/cn=CA",
            "file:///C:/Windows/win.ini",
            "http://exa mple.hr/",
            "http:///nohost",
            "http://host:0/",
            "http://host:99999/",
            "http://ho\u{7f}st/",
            "http://a%zz@host/",
            "javascript:alert(1)",
        ] {
            assert!(parse_url(bad).is_err(), "{bad}");
        }
        assert_eq!(host_of("https://u:p@tsa.example.hr/x").as_deref(), Some("tsa.example.hr"));
        assert_eq!(host_of("ldap://x/"), None);
    }

    #[test]
    fn credentials_never_reach_the_log() {
        assert_eq!(redact("https://ana:secret@tsa.example.hr/tsa"), "https://tsa.example.hr/tsa");
        assert_eq!(redact("http://crl.example.hr:8080/ca.crl"), "http://crl.example.hr:8080/ca.crl");
        assert!(!redact("https://ana:secret@x.hr/").contains("secret"));
        assert!(!user_agent().is_empty() && user_agent().starts_with("Velor/"));
        // Basic credentials over plain http are refused before any request.
        let r = WinHttp.fetch(&FetchRequest {
            url: "http://ana:secret@tsa.example.hr/",
            body: None,
            content_type: None,
            max_len: 10,
            timeout: Duration::from_secs(1),
        });
        assert!(r.unwrap_err().contains("https only"));
        // And so is anything but http(s).
        let r = WinHttp.fetch(&FetchRequest { url: "file:///C:/x", body: None, content_type: None, max_len: 10, timeout: Duration::from_secs(1) });
        assert!(r.is_err());
    }

    #[test]
    fn explicit_credentials_win_and_need_https() {
        let c = Credentials::new("ana", "s3cret");
        let plain = parse_url("https://tsa.example.hr/tsa").unwrap();
        assert_eq!(basic_auth(&plain, None).unwrap(), None);
        assert_eq!(basic_auth(&plain, Some(&c)).unwrap(), Some(("ana", "s3cret")));
        // The compatibility path: the address's userinfo.
        let old = parse_url("https://bob:pw%21@tsa.example.hr/").unwrap();
        assert_eq!(basic_auth(&old, None).unwrap(), Some(("bob", "pw!")));
        let user_only = parse_url("https://bob@tsa.example.hr/").unwrap();
        assert_eq!(basic_auth(&user_only, None).unwrap(), Some(("bob", "")));
        // Explicit credentials win over the userinfo.
        assert_eq!(basic_auth(&old, Some(&c)).unwrap(), Some(("ana", "s3cret")));
        // Never over plain http, either way.
        let http = parse_url("http://tsa.example.hr/").unwrap();
        assert!(basic_auth(&http, Some(&c)).unwrap_err().contains("https only"));
        assert_eq!(basic_auth(&http, None).unwrap(), None);
        // The transport refuses before any request.
        let req = FetchRequest { url: "http://tsa.example.hr/", body: None, content_type: None, max_len: 10, timeout: Duration::from_secs(1) };
        assert!(WinHttp.fetch_authenticated(&req, &c).unwrap_err().contains("https only"));
    }

    #[test]
    fn headers_name_the_body() {
        assert_eq!(request_headers(None).unwrap(), "Accept: */*\r\n");
        assert_eq!(request_headers(Some("application/ocsp-request")).unwrap(), "Accept: */*\r\nContent-Type: application/ocsp-request\r\n");
        assert!(request_headers(Some("text/plain\r\nX-Evil: 1")).is_err());
        assert!(request_headers(Some("")).is_err());
    }

    struct Fake {
        chunks: Vec<Vec<u8>>,
    }

    impl Body for Fake {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
            if self.chunks.is_empty() {
                return Ok(0);
            }
            let c = self.chunks.remove(0);
            buf[..c.len()].copy_from_slice(&c);
            Ok(c.len())
        }
    }

    #[test]
    fn answers_are_limited() {
        let later = Instant::now() + Duration::from_secs(60);
        let mut f = Fake { chunks: vec![vec![1; 10], vec![2; 5]] };
        assert_eq!(read_limited(&mut f, 15, later).unwrap().len(), 15);
        let mut f = Fake { chunks: vec![vec![1; 10], vec![2; 6]] };
        assert!(read_limited(&mut f, 15, later).unwrap_err().contains("larger"));
        let mut f = Fake { chunks: vec![vec![1; 10]] };
        let past = Instant::now() - Duration::from_millis(1);
        assert!(read_limited(&mut f, 100, past).unwrap_err().contains("too long"));
        assert!(error_text(12175).contains("TLS certificate"));
    }
}
