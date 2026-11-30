//! RFC 3161 time-stamps: the request (a message imprint, a nonce, the
//! authority's certificate requested), sending it through [`Fetch`], and
//! checking the response before it is embedded: granted, the token a valid
//! CMS SignedData over a TSTInfo whose imprint and nonce are the requested
//! ones, signed by a certificate with the (critical) id-kp-timeStamping
//! purpose.

use crate::asn1;
use crate::cms::{self, Content};
use crate::crypto::DigestAlg;
use crate::der::{boolean, octets, seq, small, uint};
use crate::policy::{Credentials, Fetch, FetchRequest};
use crate::signer::SignError;
use crate::x509::Cert;

/// A time-stamping authority.
#[derive(Clone, PartialEq, Eq)]
pub struct TsaConfig {
    /// `http(s)://` URL of the authority. (Credentials as its userinfo are
    /// still accepted and passed on as they are; prefer `credentials`.)
    pub url: String,
    /// HTTP basic authentication (user, password). Kept for compatibility:
    /// prefer `credentials`, which is wiped when dropped (this is not; the
    /// owner wipes it, e.g. with [`crate::policy::wipe_string`]).
    pub basic_auth: Option<(String, String)>,
    /// HTTP basic authentication, wiped when dropped. Used instead of
    /// `basic_auth` when both are set. Sent through
    /// [`Fetch::fetch_authenticated`], never as part of a URL built here
    /// unless the transport only knows [`Fetch::fetch`].
    pub credentials: Option<Credentials>,
    /// The digest of the message imprint (SHA-256 by default).
    pub digest: DigestAlg,
    /// TSA policy OID to request, if any.
    pub policy: Option<String>,
}

impl TsaConfig {
    pub fn new(url: &str) -> Self {
        TsaConfig { url: url.to_owned(), basic_auth: None, credentials: None, digest: DigestAlg::Sha256, policy: None }
    }

    /// The credentials the request is made with (`credentials`, else a
    /// wiped-on-drop copy of `basic_auth`).
    pub fn effective_credentials(&self) -> Option<Credentials> {
        self.credentials.clone().or_else(|| self.basic_auth.as_ref().map(|(u, p)| Credentials::new(u.as_str(), p.as_str())))
    }

    /// Wipe and drop the credentials (both fields).
    pub fn wipe_credentials(&mut self) {
        if let Some((u, p)) = self.basic_auth.as_mut() {
            crate::policy::wipe_string(u);
            crate::policy::wipe_string(p);
        }
        self.basic_auth = None;
        self.credentials = None;
    }
}

/// The password is not printed (nor a password in the URL's userinfo).
impl std::fmt::Debug for TsaConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let url = match (self.url.find("://"), self.url.find('@')) {
            (Some(i), Some(at)) if at > i && !self.url[i + 3..at].contains('/') => format!("{}(hidden)@{}", &self.url[..i + 3], &self.url[at + 1..]),
            _ => self.url.clone(),
        };
        f.debug_struct("TsaConfig")
            .field("url", &url)
            .field("basic_auth", &self.basic_auth.as_ref().map(|(u, _)| (u.as_str(), "(hidden)")))
            .field("credentials", &self.credentials)
            .field("digest", &self.digest)
            .field("policy", &self.policy)
            .finish()
    }
}

/// A TimeStampReq (DER) for `hash` (a `digest` digest) with `nonce`.
pub fn request(digest: DigestAlg, hash: &[u8], nonce: &[u8], policy: Option<&str>) -> Result<Vec<u8>, SignError> {
    let imprint = seq(&[&crate::cades::digest_alg_id(digest), &octets(hash)]);
    let policy = match policy {
        Some(p) => crate::der::try_oid(p).ok_or_else(|| SignError::Options(format!("{p} is not an object identifier")))?,
        None => Vec::new(),
    };
    Ok(seq(&[&small(1), &imprint, &policy, &uint(nonce), &boolean(true)]))
}

/// A random 8-byte nonce (positive as an INTEGER).
pub fn nonce() -> Vec<u8> {
    let mut n = crate::signer::random_bytes(8);
    n[0] &= 0x7f;
    if n[0] == 0 {
        n[0] = 1;
    }
    n
}

/// What a TSTInfo says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TstInfo {
    pub policy: String,
    pub digest: DigestAlg,
    pub imprint: Vec<u8>,
    pub serial: Vec<u8>,
    /// genTime (UTC seconds).
    pub time: i64,
    pub nonce: Option<Vec<u8>>,
}

fn strip(b: &[u8]) -> &[u8] {
    let i = b.iter().position(|&x| x != 0).unwrap_or(b.len());
    &b[i..]
}

pub fn parse_tst_info(der: &[u8]) -> Result<TstInfo, SignError> {
    let bad = |m: &str| SignError::Timestamp(format!("the time-stamp cannot be read ({m})"));
    let t = asn1::first(der).map_err(|_| bad("TSTInfo"))?;
    let mut r = t.reader();
    r.expect(asn1::INTEGER).map_err(|_| bad("version"))?;
    let policy = r.expect(asn1::OID).and_then(|o| o.oid()).map_err(|_| bad("policy"))?;
    let imprint = r.expect(asn1::SEQUENCE).map_err(|_| bad("imprint"))?;
    let mut ir = imprint.reader();
    let alg = ir.expect(asn1::SEQUENCE).map_err(|_| bad("imprint"))?;
    let alg_oid = alg.reader().expect(asn1::OID).and_then(|o| o.oid()).map_err(|_| bad("imprint"))?;
    let digest = DigestAlg::from_oid(&alg_oid).ok_or_else(|| bad("imprint digest"))?;
    let imprint = ir.expect(asn1::OCTET_STRING).map_err(|_| bad("imprint"))?.value.to_vec();
    let serial = r.expect(asn1::INTEGER).map_err(|_| bad("serial"))?.value.to_vec();
    let time = r.expect(asn1::GENERALIZED_TIME).and_then(|g| asn1::time(&g)).map_err(|_| bad("time"))?;
    r.optional(asn1::SEQUENCE).map_err(|_| bad("accuracy"))?;
    r.optional(asn1::BOOLEAN).map_err(|_| bad("ordering"))?;
    let nonce = r.optional(asn1::INTEGER).map_err(|_| bad("nonce"))?.map(|n| n.value.to_vec());
    Ok(TstInfo { policy, digest, imprint, serial, time, nonce })
}

/// A checked time-stamp token.
#[derive(Debug, Clone)]
pub struct Token {
    /// The token (ContentInfo SignedData), DER as received.
    pub der: Vec<u8>,
    pub info: TstInfo,
    /// The authority's certificate and the others in the token.
    pub tsa_cert: Vec<u8>,
    pub certs: Vec<Vec<u8>>,
}

/// Check a token: a CMS SignedData over a TSTInfo that stamps `hash` with
/// `digest` (and carries `nonce`, if given), whose signature verifies with
/// an embedded time-stamping certificate.
pub fn check_token(token: &[u8], digest: DigestAlg, hash: &[u8], nonce: Option<&[u8]>) -> Result<Token, SignError> {
    let sd = cms::parse(token).map_err(|e| SignError::Timestamp(format!("the time-stamp token cannot be read ({e})")))?;
    if sd.econtent_type != cms::OID_TST_INFO {
        return Err(SignError::Timestamp("the token is not a time-stamp".into()));
    }
    let econtent = sd.econtent.as_deref().ok_or_else(|| SignError::Timestamp("the token has no content".into()))?;
    let info = parse_tst_info(econtent)?;
    if info.digest != digest || info.imprint != hash {
        return Err(SignError::Timestamp("the time-stamp does not stamp the requested data".into()));
    }
    if let Some(n) = nonce {
        if info.nonce.as_deref().map(strip) != Some(strip(n)) {
            return Err(SignError::Timestamp("the time-stamp's nonce is not the requested one".into()));
        }
    }
    let v = cms::verify(&sd, Content::Encapsulated);
    if !v.integrity.is_valid() {
        return Err(SignError::Timestamp(format!("the time-stamp's signature does not verify ({:?})", v.integrity)));
    }
    let i = v.signer_index.ok_or_else(|| SignError::Timestamp("the authority's certificate is not in the token".into()))?;
    let tsa_cert = sd.certs[i].to_vec();
    let c = Cert::parse(&tsa_cert).map_err(|e| SignError::Timestamp(format!("the authority's certificate cannot be read ({e})")))?;
    if !c.is_tsa() {
        return Err(SignError::Timestamp("the token is not signed by a time-stamping authority's certificate".into()));
    }
    Ok(Token { der: asn1::first(token).map(|t| t.raw.to_vec()).unwrap_or_else(|_| token.to_vec()), info, tsa_cert, certs: sd.certs.iter().map(|c| c.to_vec()).collect() })
}

/// Read a TimeStampResp: the token if the request was granted.
pub fn parse_response(resp: &[u8]) -> Result<Vec<u8>, SignError> {
    let bad = || SignError::Timestamp("the authority's answer cannot be read".into());
    let t = asn1::first(resp).map_err(|_| bad())?;
    let mut r = t.reader();
    let status = r.expect(asn1::SEQUENCE).map_err(|_| bad())?;
    let mut sr = status.reader();
    let code = sr.expect(asn1::INTEGER).and_then(|i| i.small_uint()).map_err(|_| bad())?;
    if code > 1 {
        let mut text = String::new();
        if let Ok(Some(strings)) = sr.optional(asn1::SEQUENCE) {
            let mut s = strings.reader();
            while let Ok(x) = s.next() {
                if let Some(t) = asn1::text(&x) {
                    text.push_str(&t);
                    text.push(' ');
                }
            }
        }
        let fail = sr.optional(asn1::BIT_STRING).ok().flatten().and_then(|b| b.bits().ok().map(|v| v.to_vec())).unwrap_or_default();
        const FAILS: [&str; 26] = [
            "bad algorithm", "", "bad request", "", "", "bad data format", "", "", "", "", "", "", "", "", "time not available", "unaccepted policy",
            "unaccepted extension", "add-info not available", "", "", "", "", "", "", "", "system failure",
        ];
        let mut reasons: Vec<&str> = Vec::new();
        for (i, name) in FAILS.iter().enumerate() {
            if !name.is_empty() && fail.get(i / 8).is_some_and(|b| b & (0x80 >> (i % 8)) != 0) {
                reasons.push(name);
            }
        }
        let status = match code {
            2 => "rejected",
            3 => "waiting",
            4 => "revocation warning",
            5 => "revocation notification",
            _ => "refused",
        };
        return Err(SignError::Timestamp(format!("the time-stamping authority {status} the request {} {}", reasons.join(", "), text.trim()).trim().to_owned()));
    }
    let token = r.next().map_err(|_| SignError::Timestamp("the authority granted the request but sent no token".into()))?;
    Ok(token.raw.to_vec())
}

/// `url` with HTTP basic authentication as its userinfo
/// (`https://user:password@host/...`, percent-encoded): the one transport
/// ([`Fetch`]) has no field for credentials, so it takes them from the URL
/// (as WinHTTP's URL cracking does).
///
/// The result holds the password: the caller wipes it
/// ([`crate::policy::wipe_string`]). No other copy is left behind.
pub fn url_with_credentials(url: &str, auth: Option<&(String, String)>) -> String {
    let Some((user, password)) = auth else { return url.to_owned() };
    userinfo_url(url, user, password)
}

/// [`url_with_credentials`] with [`Credentials`] (what
/// [`Fetch::fetch_authenticated`]'s default puts in the URL). The caller
/// wipes the result.
pub fn url_with_credentials_secret(url: &str, credentials: &Credentials) -> String {
    userinfo_url(url, credentials.user(), credentials.password())
}

/// Percent-encoded userinfo written straight into one buffer allocated at
/// its final size (no temporary copies of the password, no reallocation).
fn userinfo_url(url: &str, user: &str, password: &str) -> String {
    let Some(i) = url.find("://") else { return url.to_owned() };
    let keep = |b: u8| b.is_ascii_alphanumeric() || b"-._~".contains(&b);
    let enc_len = |s: &str| s.bytes().map(|b| if keep(b) { 1 } else { 3 }).sum::<usize>();
    let mut out = String::with_capacity(url.len() + enc_len(user) + enc_len(password) + 2);
    out.push_str(&url[..i + 3]);
    let push = |out: &mut String, s: &str| {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        for b in s.bytes() {
            if keep(b) {
                out.push(b as char);
            } else {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 15) as usize] as char);
            }
        }
    };
    push(&mut out, user);
    out.push(':');
    push(&mut out, password);
    out.push('@');
    out.push_str(&url[i + 3..]);
    out
}

/// Get a time-stamp token over `data` (its `cfg.digest` digest) from the
/// authority, checked. Credentials ([`TsaConfig::effective_credentials`])
/// go through [`Fetch::fetch_authenticated`]; the URL passed to the
/// transport is `cfg.url` as it is.
pub fn timestamp(fetch: &dyn Fetch, cfg: &TsaConfig, data: &[u8]) -> Result<Token, SignError> {
    let hash = cfg.digest.digest(&[data]);
    let nonce = nonce();
    let req = request(cfg.digest, &hash, &nonce, cfg.policy.as_deref())?;
    if !crate::policy::fetchable(&cfg.url) {
        // The address is not repeated: it may hold credentials.
        return Err(SignError::Options("the time-stamping authority's address is not an http(s) address".into()));
    }
    let http = FetchRequest {
        url: &cfg.url,
        body: Some(&req),
        content_type: Some("application/timestamp-query"),
        max_len: 1 << 20,
        timeout: std::time::Duration::from_secs(30),
    };
    let credentials = cfg.effective_credentials();
    let body = match &credentials {
        Some(c) => fetch.fetch_authenticated(&http, c),
        None => fetch.fetch(&http),
    };
    drop(credentials);
    let body = body.map_err(|e| SignError::Network(format!("the time-stamping authority: {e}")))?;
    let token = parse_response(&body)?;
    check_token(&token, cfg.digest, &hash, Some(&nonce))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_der() {
        let r = request(DigestAlg::Sha256, &[7u8; 32], &[0x01, 0x02], Some("1.2.3.4")).unwrap();
        let t = asn1::first(&r).unwrap();
        let mut x = t.reader();
        assert_eq!(x.next().unwrap().small_uint().unwrap(), 1);
        x.expect(asn1::SEQUENCE).unwrap();
        assert_eq!(x.next().unwrap().oid().unwrap(), "1.2.3.4");
        assert_eq!(x.next().unwrap().value, [1, 2]);
        assert_eq!(x.next().unwrap().value, [0xff]);
        assert!(x.is_empty());
        assert!(request(DigestAlg::Sha256, &[0; 32], &[1], Some("nope")).is_err());
    }

    #[test]
    fn refusals_are_reported() {
        // status rejection (2), failInfo badAlg.
        let resp = seq(&[&seq(&[&small(2), &asn1::tlv(asn1::BIT_STRING, &[7, 0x80])])]);
        let e = parse_response(&resp).unwrap_err();
        assert!(format!("{e}").contains("bad algorithm"), "{e}");
    }
}