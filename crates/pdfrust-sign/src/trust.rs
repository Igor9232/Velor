//! Whether a certificate chains up to a trusted root.
//!
//! Two engines: the operating system's (Windows: `CertGetCertificateChain`,
//! with the document's certificates, CRLs and OCSP responses as additional
//! material, the usage OIDs required along the chain, and revocation checked
//! cache-only unless the user opted in to downloads), and a chain builder of
//! its own against a fixed set of roots (tests, `PDFRUST_SIGN_ROOTS`, and the
//! additional anchors of the trust lists) that enforces basic constraints,
//! key usage, extended key usage along the chain, path lengths and
//! certificate policies (RFC 5280 6.1, with anyPolicy as the acceptable set),
//! and fails closed on name constraints and unprocessed critical extensions.

use std::collections::HashSet;

use crate::policy::{Anchor, TrustSource};
use crate::revocation::signed_by;
use crate::x509::{self, Cert, ANY_POLICY};
use crate::{Trust, TrustProblem};

/// Where trusted roots come from.
#[derive(Debug, Clone)]
pub enum TrustStore {
    /// The operating system's (Windows: the certificate store, through
    /// `CertGetCertificateChain`). With `offline`, Windows is told not to
    /// download anything (missing issuers, root updates, revocation data):
    /// the URLs come from the document, i.e. from whoever made it.
    System { offline: bool },
    /// Exactly these root certificates (DER); for tests, and
    /// `PDFRUST_SIGN_ROOTS`.
    Roots(Vec<Vec<u8>>),
    /// No trust check.
    None,
}

impl TrustStore {
    /// The store the application uses: `PDFRUST_SIGN_ROOTS=file;file` (DER
    /// or PEM certificates) replaces the system's roots, for testing. The
    /// system check is offline (cache only: opening a document must not
    /// make requests to addresses in it); `PDFRUST_SIGN_ONLINE=1` lets
    /// Windows download missing issuers, root updates and revocation data.
    pub fn from_env() -> Self {
        if let Some(list) = std::env::var_os("PDFRUST_SIGN_ROOTS").filter(|v| !v.is_empty()) {
            let roots = std::env::split_paths(&list)
                .filter_map(|p| std::fs::read(&p).ok())
                .flat_map(|b| pem_or_der(&b))
                .collect();
            return TrustStore::Roots(roots);
        }
        TrustStore::System { offline: !online_opt_in(std::env::var_os("PDFRUST_SIGN_ONLINE")) }
    }
}

fn online_opt_in(v: Option<std::ffi::OsString>) -> bool {
    v.is_some_and(|v| !v.is_empty() && v != "0")
}

/// What the checked certificate is used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// A document signature (or the signer of one).
    Document,
    /// An RFC 3161 time-stamp (signature or document time-stamp).
    Timestamp,
}

impl Purpose {
    /// The extended key usages that allow it (anyExtendedKeyUsage too).
    pub fn usages(self) -> &'static [&'static str] {
        match self {
            Purpose::Document => {
                &[x509::EKU_EMAIL_PROTECTION, x509::EKU_DOCUMENT_SIGNING, x509::EKU_ADOBE_DOCUMENT, x509::EKU_MS_DOCUMENT]
            }
            Purpose::Timestamp => &[x509::EKU_TIME_STAMPING],
        }
    }
}

/// The certificates in a PEM file, or the file itself as DER.
pub(crate) fn pem_or_der(b: &[u8]) -> Vec<Vec<u8>> {
    let Ok(text) = std::str::from_utf8(b) else { return vec![b.to_vec()] };
    if !text.contains("-----BEGIN") {
        return vec![b.to_vec()];
    }
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("-----BEGIN CERTIFICATE") || line.starts_with("-----BEGIN PKCS7") || line.starts_with("-----BEGIN X509 CRL") {
            cur = Some(String::new());
        } else if line.starts_with("-----END") {
            if let Some(s) = cur.take() {
                out.extend(base64(&s));
            }
        } else if let Some(s) = &mut cur {
            s.push_str(line);
        }
    }
    out
}

pub(crate) fn base64(s: &str) -> Option<Vec<u8>> {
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
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut n = 0;
    for &c in s.as_bytes() {
        if c == b'=' {
            break;
        }
        if c.is_ascii_whitespace() {
            continue;
        }
        acc = (acc << 6) | val(c)?;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((acc >> n) as u8);
            acc &= (1 << n) - 1;
        }
    }
    Some(out)
}

/// What the system's chain check says about one element's revocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SysRevocation {
    NotChecked,
    Good,
    /// Revoked (at this time, if the system says).
    Revoked(Option<i64>),
    Unknown,
}

/// Material for a chain check besides the certificate.
#[derive(Default, Clone, Copy)]
pub struct ChainInput<'a> {
    /// Candidate intermediates (untrusted).
    pub others: &'a [Vec<u8>],
    /// Additional trust anchors.
    pub anchors: &'a [Anchor],
    /// CRLs and OCSP responses the system check may use.
    pub crls: &'a [Vec<u8>],
    pub ocsps: &'a [Vec<u8>],
    /// Ask the system to check revocation (its result is merged by the caller).
    pub revocation: bool,
}

/// The result of a chain check.
#[derive(Debug, Clone)]
pub struct ChainResult {
    pub trust: Trust,
    /// The chain as built, leaf first; it ends in the trust anchor when the
    /// chain is trusted.
    pub path: Vec<Vec<u8>>,
    /// Where the anchor comes from.
    pub anchor: Option<TrustSource>,
    /// The system's revocation result for each element of `path` (empty for
    /// the own chain builder).
    pub system: Vec<SysRevocation>,
}

impl ChainResult {
    fn of(trust: Trust) -> Self {
        ChainResult { trust, path: Vec::new(), anchor: None, system: Vec::new() }
    }
}

/// Check the chain of `cert` at time `at` (UTC seconds), with `others`
/// (the certificates embedded in the signature) as candidate issuers.
pub fn check(store: &TrustStore, cert: &[u8], others: &[Vec<u8>], at: i64, purpose: Purpose) -> Trust {
    check_chain(store, cert, &ChainInput { others, ..Default::default() }, at, purpose).trust
}

/// [`check`] with all the material, returning the chain.
pub fn check_chain(store: &TrustStore, cert: &[u8], input: &ChainInput<'_>, at: i64, purpose: Purpose) -> ChainResult {
    let mut r = match store {
        TrustStore::None => return ChainResult::of(Trust::Unknown("not checked".into())),
        TrustStore::Roots(roots) => {
            let mut all: Vec<(&[u8], TrustSource)> = roots.iter().map(|r| (r.as_slice(), TrustSource::OwnRoots)).collect();
            all.extend(input.anchors.iter().map(|a| (a.cert.as_slice(), a.source)));
            chain(&all, cert, input.others, at, purpose)
        }
        TrustStore::System { offline } => {
            let sys = system(cert, input, at, *offline, purpose);
            // The additional anchors (trust lists) where the system does not
            // know the root.
            let unknown_root = matches!(sys.trust, Trust::Untrusted(TrustProblem::UntrustedRoot | TrustProblem::Incomplete) | Trust::Unknown(_));
            if unknown_root && !input.anchors.is_empty() {
                let all: Vec<(&[u8], TrustSource)> = input.anchors.iter().map(|a| (a.cert.as_slice(), a.source)).collect();
                let own = chain(&all, cert, input.others, at, purpose);
                if own.trust == Trust::Trusted {
                    own
                } else {
                    sys
                }
            } else {
                sys
            }
        }
    };
    if r.trust != Trust::Trusted {
        return r;
    }
    let Ok(c) = Cert::parse(cert) else { return ChainResult { trust: Trust::Unknown("the certificate cannot be read".into()), ..r } };
    // The validity must be readable (the platform may be more lenient).
    if !c.valid_at(at) {
        r.trust = Trust::Untrusted(TrustProblem::NotTimeValid);
        return r;
    }
    // The chain may be fine, but the key not meant for this.
    let fit = c.may_sign()
        && match purpose {
            Purpose::Document => c.may_sign_documents(),
            Purpose::Timestamp => c.is_tsa(),
        };
    if !fit {
        r.trust = Trust::Untrusted(TrustProblem::NotForSigning);
    }
    r
}

#[cfg(windows)]
fn system(cert: &[u8], input: &ChainInput<'_>, at: i64, offline: bool, purpose: Purpose) -> ChainResult {
    let mut usages: Vec<&str> = purpose.usages().to_vec();
    if purpose == Purpose::Document {
        usages.push(x509::EKU_ANY);
    }
    let r = crate::win::chain_trust(cert, input, at, offline, &usages);
    ChainResult { trust: r.trust, path: r.path, anchor: Some(TrustSource::System), system: r.revocation }
}

#[cfg(not(windows))]
fn system(_cert: &[u8], _input: &ChainInput<'_>, _at: i64, _offline: bool, _purpose: Purpose) -> ChainResult {
    ChainResult::of(Trust::Unknown("no certificate store on this platform".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn going_online_is_an_explicit_choice() {
        assert!(!online_opt_in(None));
        assert!(!online_opt_in(Some("".into())));
        assert!(!online_opt_in(Some("0".into())));
        assert!(online_opt_in(Some("1".into())));
    }

    #[test]
    fn base64_skips_white_space() {
        assert_eq!(base64("aGVs\nbG8=").unwrap(), b"hello");
        assert!(base64("a$b").is_none());
    }
}

/// Chain building against a fixed set of anchors.
fn chain(roots: &[(&[u8], TrustSource)], cert: &[u8], others: &[Vec<u8>], at: i64, purpose: Purpose) -> ChainResult {
    let Ok(leaf) = Cert::parse(cert) else { return ChainResult::of(Trust::Unknown("the certificate cannot be read".into())) };
    let parsed_roots: Vec<(Cert, TrustSource)> = roots.iter().filter_map(|(r, s)| Cert::parse(r).ok().map(|c| (c, *s))).collect();
    let others: Vec<Cert> = others.iter().filter_map(|r| Cert::parse(r).ok()).collect();
    let mut path: Vec<Cert> = vec![leaf];
    let done = |path: &[Cert], trust: Trust, anchor: Option<TrustSource>| ChainResult {
        trust,
        path: path.iter().map(|c| c.raw.to_vec()).collect(),
        anchor,
        system: Vec::new(),
    };
    // CA certificates between the leaf and the issuer being looked at.
    let mut below = 0u64;
    for _ in 0..12 {
        let current = path.last().expect("not empty");
        if !current.valid_at(at) {
            return done(&path, Trust::Untrusted(TrustProblem::NotTimeValid), None);
        }
        if let Some((_, src)) = parsed_roots.iter().find(|(r, _)| r.raw == current.raw) {
            // The certificate is itself an anchor: the certificates below it
            // were checked on the way here.
            let below_anchor = &path[..path.len() - 1];
            if !policies_ok(below_anchor) {
                return done(&path, Trust::Untrusted(TrustProblem::ChainConstraints), None);
            }
            return done(&path, Trust::Trusted, Some(*src));
        }
        // Constraints this check does not enforce make the certificate
        // unusable rather than ignored.
        if current.unhandled_critical || current.name_constraints {
            return done(&path, Trust::Untrusted(TrustProblem::ChainConstraints), None);
        }
        if let Some((root, src)) = parsed_roots.iter().find(|(r, _)| signed_by(current, r)) {
            if !root.valid_at(at) {
                return done(&path, Trust::Untrusted(TrustProblem::NotTimeValid), None);
            }
            // A trust anchor's own constraints are honoured where it has them.
            if root.is_ca == Some(false) || !root.may_sign_certs() || root.path_len.is_some_and(|p| below > p) || root.name_constraints {
                return done(&path, Trust::Untrusted(TrustProblem::ChainConstraints), None);
            }
            if !policies_ok(&path) {
                return done(&path, Trust::Untrusted(TrustProblem::ChainConstraints), None);
            }
            path.push(Cert::parse(root.raw).expect("parsed before"));
            return done(&path, Trust::Trusted, Some(*src));
        }
        let named = others.iter().any(|o| o.subject == current.issuer && o.raw != current.raw);
        match others.iter().find(|o| o.raw != current.raw && !path.iter().any(|p| p.raw == o.raw) && signed_by(current, o)) {
            Some(next) => {
                // An issuer must say it is a CA (a v3 certificate without
                // basicConstraints is an end entity), may sign certificates,
                // and allow this many CAs below it.
                if next.is_ca != Some(true) || !next.may_sign_certs() || next.path_len.is_some_and(|p| below > p) {
                    return done(&path, Trust::Untrusted(TrustProblem::ChainConstraints), None);
                }
                // An intermediate's extended key usage restricts what the
                // certificates below it may be used for.
                if !next.eku_allows(purpose.usages()) {
                    return done(&path, Trust::Untrusted(TrustProblem::NotForSigning), None);
                }
                // Self-issued intermediates do not count (RFC 5280 4.2.1.9).
                if next.issuer != next.subject {
                    below += 1;
                }
                path.push(Cert::parse(next.raw).expect("parsed before"));
            }
            None if named => return done(&path, Trust::Untrusted(TrustProblem::BadChainSignature), None),
            None if current.issuer == current.subject => return done(&path, Trust::Untrusted(TrustProblem::UntrustedRoot), None),
            None => return done(&path, Trust::Untrusted(TrustProblem::Incomplete), None),
        }
    }
    done(&path, Trust::Untrusted(TrustProblem::Incomplete), None)
}

/// Certificate policy processing (RFC 5280 6.1.3 d-f, 6.1.4 a-b and h-j,
/// 6.1.5 a-b) for `path` (leaf first, without the trust anchor), with
/// anyPolicy as the acceptable set and no initial requirements: the chain
/// fails when a certificate demands an explicit policy that the chain does
/// not carry through.
///
/// The valid policy tree is kept as the set of its policies (the qualifiers
/// and the shape of the tree do not change acceptance here).
pub(crate) fn policies_ok(path: &[Cert<'_>]) -> bool {
    let certs: Vec<&Cert> = path.iter().rev().collect();
    let n = certs.len();
    if n == 0 {
        return true;
    }
    let mut explicit = n + 1;
    let mut mapping = n + 1;
    let mut inhibit_any = n + 1;
    let mut valid: Option<HashSet<String>> = Some(HashSet::from([ANY_POLICY.to_owned()]));
    for (idx, c) in certs.iter().enumerate() {
        let last = idx + 1 == n;
        let self_issued = c.issuer == c.subject;
        // (d), (e)
        match (&valid, &c.policies) {
            (Some(set), Some(pols)) => {
                let any_in_set = set.contains(ANY_POLICY);
                let mut next: HashSet<String> = pols.iter().filter(|p| p.as_str() != ANY_POLICY && (any_in_set || set.contains(*p))).cloned().collect();
                if pols.iter().any(|p| p == ANY_POLICY) && (inhibit_any > 0 || (!last && self_issued)) {
                    next.extend(set.iter().cloned());
                }
                valid = (!next.is_empty()).then_some(next);
            }
            (Some(_), None) => valid = None,
            (None, _) => {}
        }
        // (f)
        if explicit == 0 && valid.is_none() {
            return false;
        }
        if last {
            break;
        }
        // 6.1.4 (a): anyPolicy may not be mapped.
        if c.policy_mappings.iter().any(|(a, b)| a == ANY_POLICY || b == ANY_POLICY) {
            return false;
        }
        // (b)
        if !c.policy_mappings.is_empty() {
            if let Some(set) = &mut valid {
                let issuers: HashSet<&String> = c.policy_mappings.iter().map(|(a, _)| a).collect();
                for p in issuers {
                    let subjects: Vec<String> = c.policy_mappings.iter().filter(|(a, _)| a == p).map(|(_, b)| b.clone()).collect();
                    if mapping > 0 {
                        if set.remove(p.as_str()) || set.contains(ANY_POLICY) {
                            set.extend(subjects);
                        }
                    } else {
                        set.remove(p.as_str());
                    }
                }
                if set.is_empty() {
                    valid = None;
                }
            }
        }
        // (h)
        if !self_issued {
            explicit = explicit.saturating_sub(1);
            mapping = mapping.saturating_sub(1);
            inhibit_any = inhibit_any.saturating_sub(1);
        }
        // (i), (j)
        if let Some((req, inh)) = c.policy_constraints {
            if let Some(r) = req {
                explicit = explicit.min(r as usize);
            }
            if let Some(m) = inh {
                mapping = mapping.min(m as usize);
            }
        }
        if let Some(k) = c.inhibit_any_policy {
            inhibit_any = inhibit_any.min(k as usize);
        }
    }
    // 6.1.5 (a), (b)
    let leaf = certs[n - 1];
    explicit = explicit.saturating_sub(1);
    if leaf.policy_constraints.and_then(|p| p.0) == Some(0) {
        explicit = 0;
    }
    explicit > 0 || valid.is_some_and(|s| !s.is_empty())
}
