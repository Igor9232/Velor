//! The Windows certificate store: chain building and policy check
//! (crypt32), and the certificate dialog (cryptui, loaded when needed).

use std::ffi::c_void;
use std::ptr::{null, null_mut};

use crate::trust::{ChainInput, SysRevocation};
use crate::{Trust, TrustProblem};

type Store = *mut c_void;

#[repr(C)]
struct CertContext {
    encoding: u32,
    encoded: *const u8,
    encoded_len: u32,
    info: *mut c_void,
    store: Store,
}

#[repr(C)]
struct TrustStatus {
    error: u32,
    info: u32,
}

/// CERT_CHAIN_ELEMENT (wincrypt.h), all fields up to pRevocationInfo (the
/// rest is not read).
#[repr(C)]
struct ChainElement {
    size: u32,
    cert: *const CertContext,
    status: TrustStatus,
    revocation: *const RevocationInfo,
}

/// CERT_REVOCATION_INFO.
#[repr(C)]
struct RevocationInfo {
    size: u32,
    result: u32,
    oid: *const i8,
    oid_info: *const c_void,
    has_freshness: i32,
    freshness: u32,
    crl_info: *const RevocationCrlInfo,
}

/// CERT_REVOCATION_CRL_INFO.
#[repr(C)]
struct RevocationCrlInfo {
    size: u32,
    base_crl: *const c_void,
    delta_crl: *const c_void,
    entry: *const CrlEntry,
    delta_entry: i32,
}

/// CRL_ENTRY.
#[repr(C)]
struct CrlEntry {
    serial_len: u32,
    serial: *const u8,
    revoked: FileTime,
    ext_count: u32,
    exts: *const c_void,
}

#[repr(C)]
struct DataBlob {
    len: u32,
    data: *const u8,
}

#[repr(C)]
struct SimpleChain {
    size: u32,
    status: TrustStatus,
    elements: u32,
    element: *const *const ChainElement,
}

#[repr(C)]
struct ChainContext {
    size: u32,
    status: TrustStatus,
    chains: u32,
    chain: *const *const SimpleChain,
}

#[repr(C)]
struct EnhKeyUsage {
    count: u32,
    ids: *const *const u8,
}

#[repr(C)]
struct UsageMatch {
    kind: u32,
    usage: EnhKeyUsage,
}

#[repr(C)]
struct ChainPara {
    size: u32,
    usage: UsageMatch,
}

#[repr(C)]
struct PolicyPara {
    size: u32,
    flags: u32,
    extra: *mut c_void,
}

#[repr(C)]
struct PolicyStatus {
    size: u32,
    error: u32,
    chain_index: i32,
    element_index: i32,
    extra: *mut c_void,
}

#[repr(C)]
struct FileTime {
    low: u32,
    high: u32,
}

#[link(name = "crypt32")]
extern "system" {
    fn CertOpenStore(provider: *const i8, encoding: u32, prov: usize, flags: u32, para: *const c_void) -> Store;
    fn CertCloseStore(store: Store, flags: u32) -> i32;
    fn CertAddEncodedCertificateToStore(
        store: Store,
        encoding: u32,
        data: *const u8,
        len: u32,
        disposition: u32,
        out: *mut *const CertContext,
    ) -> i32;
    fn CertFreeCertificateContext(cert: *const CertContext) -> i32;
    fn CertAddEncodedCRLToStore(store: Store, encoding: u32, data: *const u8, len: u32, disposition: u32, out: *mut *const c_void) -> i32;
    fn CertSetCertificateContextProperty(cert: *const CertContext, prop: u32, flags: u32, data: *const c_void) -> i32;
    fn CertGetCertificateChain(
        engine: *mut c_void,
        cert: *const CertContext,
        time: *const FileTime,
        additional: Store,
        para: *const ChainPara,
        flags: u32,
        reserved: *mut c_void,
        out: *mut *const ChainContext,
    ) -> i32;
    fn CertVerifyCertificateChainPolicy(
        policy: *const i8,
        chain: *const ChainContext,
        para: *const PolicyPara,
        status: *mut PolicyStatus,
    ) -> i32;
    fn CertFreeCertificateChain(chain: *const ChainContext);
}

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}

const X509_ASN_ENCODING: u32 = 0x1;
const PKCS_7_ASN_ENCODING: u32 = 0x1_0000;
const CERT_STORE_PROV_MEMORY: usize = 2;
const CERT_STORE_ADD_USE_EXISTING: u32 = 2;
const CERT_CHAIN_POLICY_BASE: usize = 1;
const CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL: u32 = 0x8000_0000;
const CERT_CHAIN_DISABLE_AUTH_ROOT_AUTO_UPDATE: u32 = 0x0000_0100;
const CERT_CHAIN_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT: u32 = 0x4000_0000;
/// Same bit as CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL.
const CERT_CHAIN_REVOCATION_CHECK_CACHE_ONLY: u32 = 0x8000_0000;
const CERT_CHAIN_POLICY_IGNORE_ALL_REV_UNKNOWN_FLAGS: u32 = 0x0000_0F00;
const USAGE_MATCH_TYPE_OR: u32 = 1;
const CERT_OCSP_RESPONSE_PROP_ID: u32 = 70;
const CERT_TRUST_REVOCATION_STATUS_UNKNOWN: u32 = 0x40;
const CERT_TRUST_IS_OFFLINE_REVOCATION: u32 = 0x0100_0000;
const CRYPT_E_REVOKED: u32 = 0x8009_2010;

const CERT_TRUST_IS_NOT_TIME_VALID: u32 = 0x1;
const CERT_TRUST_IS_REVOKED: u32 = 0x4;
const CERT_TRUST_IS_NOT_SIGNATURE_VALID: u32 = 0x8;
const CERT_TRUST_IS_NOT_VALID_FOR_USAGE: u32 = 0x10;
const CERT_TRUST_IS_UNTRUSTED_ROOT: u32 = 0x20;
const CERT_TRUST_IS_PARTIAL_CHAIN: u32 = 0x1_0000;

const CERT_E_EXPIRED: u32 = 0x800B_0101;
const CERT_E_UNTRUSTEDROOT: u32 = 0x800B_0109;
const CERT_E_CHAINING: u32 = 0x800B_010A;
const CERT_E_REVOKED: u32 = 0x800B_010C;
const TRUST_E_CERT_SIGNATURE: u32 = 0x8009_6004;
const CERT_E_WRONG_USAGE: u32 = 0x800B_0110;

/// A memory store with `certs` in it; closed on drop.
struct MemStore(Store);

impl MemStore {
    fn new(certs: &[Vec<u8>]) -> Option<Self> {
        // SAFETY: opening an empty in-memory store; no parameters.
        let store = unsafe { CertOpenStore(CERT_STORE_PROV_MEMORY as *const i8, 0, 0, 0, null()) };
        if store.is_null() {
            return None;
        }
        let s = MemStore(store);
        for c in certs {
            let ctx = s.add(c);
            if !ctx.is_null() {
                // SAFETY: the context came from `add`; the store keeps its own reference.
                unsafe { CertFreeCertificateContext(ctx) };
            }
        }
        Some(s)
    }

    /// Add `der`; returns its context (to be freed) or null.
    fn add(&self, der: &[u8]) -> *const CertContext {
        let mut ctx: *const CertContext = null();
        // SAFETY: `der` is valid for its length; the store is open.
        let ok = unsafe {
            CertAddEncodedCertificateToStore(
                self.0,
                X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
                der.as_ptr(),
                der.len() as u32,
                CERT_STORE_ADD_USE_EXISTING,
                &mut ctx,
            )
        };
        if ok == 0 {
            null()
        } else {
            ctx
        }
    }
}

impl Drop for MemStore {
    fn drop(&mut self) {
        // SAFETY: the store was opened by `new` and is closed once.
        unsafe { CertCloseStore(self.0, 0) };
    }
}

/// UTC seconds since 1970 as a FILETIME.
fn filetime(unix: i64) -> FileTime {
    let t = ((unix + 11_644_473_600).max(0) as u64).saturating_mul(10_000_000);
    FileTime { low: t as u32, high: (t >> 32) as u32 }
}

/// FILETIME as UTC seconds since 1970.
fn unix_of(t: &FileTime) -> i64 {
    let v = ((t.high as u64) << 32) | t.low as u64;
    (v / 10_000_000) as i64 - 11_644_473_600
}

/// The result of the Windows chain check.
pub struct SysChain {
    pub trust: Trust,
    /// The first simple chain's certificates, leaf first.
    pub path: Vec<Vec<u8>>,
    pub revocation: Vec<SysRevocation>,
}

impl SysChain {
    fn of(trust: Trust) -> Self {
        SysChain { trust, path: Vec::new(), revocation: Vec::new() }
    }
}

/// A full OCSPResponse for a BasicOCSPResponse (what the certificate
/// property wants).
fn ocsp_response(basic_or_full: &[u8]) -> Vec<u8> {
    use crate::asn1::{explicit, octets, oid, seq, tlv};
    match crate::asn1::first(basic_or_full) {
        Ok(t) if t.reader().peek_tag() == Some(0x0a) => t.raw.to_vec(),
        _ => seq(&[&tlv(0x0a, &[0]), &explicit(0, &seq(&[&oid("1.3.6.1.5.5.7.48.1.1"), &octets(basic_or_full)]))]),
    }
}

/// Build and check the chain of `cert` at `at` against the Windows store:
/// the embedded certificates and CRLs in an additional store, OCSP
/// responses on the certificates they are for, `usages` (any of them)
/// required along the chain, revocation checked (cache-only with `offline`)
/// when asked, with unknown revocation not failing the policy (the caller
/// decides).
pub fn chain_trust(cert: &[u8], input: &ChainInput<'_>, at: i64, offline: bool, usages: &[&str]) -> SysChain {
    let Some(store) = MemStore::new(&[]) else { return SysChain::of(Trust::Unknown("CertOpenStore failed".into())) };
    let leaf = store.add(cert);
    if leaf.is_null() {
        return SysChain::of(Trust::Unknown("the certificate was not accepted by Windows".into()));
    }
    // The other certificates, kept until the chain is built (OCSP responses
    // are attached to them as a property).
    let mut contexts: Vec<(*const CertContext, Vec<u8>)> = vec![(leaf, cert.to_vec())];
    for o in input.others {
        let ctx = store.add(o);
        if !ctx.is_null() {
            contexts.push((ctx, o.clone()));
        }
    }
    if input.revocation {
        for crl in input.crls {
            // SAFETY: `crl` is valid for its length; the store is open; no context is returned.
            unsafe { CertAddEncodedCRLToStore(store.0, X509_ASN_ENCODING | PKCS_7_ASN_ENCODING, crl.as_ptr(), crl.len() as u32, CERT_STORE_ADD_USE_EXISTING, null_mut()) };
        }
        for der in input.ocsps {
            let Ok(o) = crate::revocation::Ocsp::parse(der) else { continue };
            let full = ocsp_response(der);
            for (ctx, raw) in &contexts {
                let Ok(c) = crate::x509::Cert::parse(raw) else { continue };
                if o.responses.iter().any(|s| s.serial == c.serial_norm()) {
                    let blob = DataBlob { len: full.len() as u32, data: full.as_ptr() };
                    // SAFETY: `ctx` is a valid context; the property data is copied.
                    unsafe { CertSetCertificateContextProperty(*ctx, CERT_OCSP_RESPONSE_PROP_ID, 0, (&blob as *const DataBlob).cast()) };
                }
            }
        }
    }
    let ids: Vec<std::ffi::CString> = usages.iter().filter_map(|u| std::ffi::CString::new(*u).ok()).collect();
    let id_ptrs: Vec<*const u8> = ids.iter().map(|c| c.as_ptr().cast()).collect();
    let para = ChainPara {
        size: std::mem::size_of::<ChainPara>() as u32,
        usage: UsageMatch {
            kind: USAGE_MATCH_TYPE_OR,
            usage: EnhKeyUsage { count: id_ptrs.len() as u32, ids: if id_ptrs.is_empty() { null() } else { id_ptrs.as_ptr() } },
        },
    };
    // With `offline`, nothing is downloaded: neither issuers (AIA), root
    // updates nor revocation data.
    let mut flags = 0;
    if offline {
        flags |= CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL | CERT_CHAIN_DISABLE_AUTH_ROOT_AUTO_UPDATE;
    }
    if input.revocation {
        flags |= CERT_CHAIN_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT;
        if offline {
            flags |= CERT_CHAIN_REVOCATION_CHECK_CACHE_ONLY;
        }
    }
    let time = filetime(at);
    let mut chain: *const ChainContext = null();
    // SAFETY: all pointers are valid for the call; `chain` is freed below.
    let ok = unsafe { CertGetCertificateChain(null_mut(), leaf, &time, store.0, &para, flags, null_mut(), &mut chain) };
    let result = if ok == 0 || chain.is_null() {
        SysChain::of(Trust::Unknown("CertGetCertificateChain failed".into()))
    } else {
        let policy = PolicyPara {
            size: std::mem::size_of::<PolicyPara>() as u32,
            flags: CERT_CHAIN_POLICY_IGNORE_ALL_REV_UNKNOWN_FLAGS,
            extra: null_mut(),
        };
        let mut status = PolicyStatus {
            size: std::mem::size_of::<PolicyStatus>() as u32,
            error: 0,
            chain_index: -1,
            element_index: -1,
            extra: null_mut(),
        };
        // SAFETY: `chain` is a valid chain context.
        let ok = unsafe { CertVerifyCertificateChainPolicy(CERT_CHAIN_POLICY_BASE as *const i8, chain, &policy, &mut status) };
        // SAFETY: `chain` is valid until it is freed.
        let errors = unsafe { (*chain).status.error };
        // SAFETY: as above; the element arrays have the counts they say.
        let (path, revocation) = unsafe { elements(chain, input.revocation) };
        const REVOCATION_BITS: u32 = CERT_TRUST_IS_REVOKED | CERT_TRUST_REVOCATION_STATUS_UNKNOWN | CERT_TRUST_IS_OFFLINE_REVOCATION;
        let trust = if ok == 0 {
            Trust::Unknown("CertVerifyCertificateChainPolicy failed".into())
        } else if status.error == 0 {
            Trust::Trusted
        } else if matches!(status.error, CERT_E_REVOKED | CRYPT_E_REVOKED) && errors & !REVOCATION_BITS == 0 {
            // Only revocation: the chain is good; whether the revocation
            // matters depends on when it happened (the caller decides).
            Trust::Trusted
        } else {
            Trust::Untrusted(problem(status.error, errors))
        };
        // SAFETY: freed once.
        unsafe { CertFreeCertificateChain(chain) };
        SysChain { trust, path, revocation }
    };
    for (ctx, _) in contexts {
        // SAFETY: the contexts came from `add`.
        unsafe { CertFreeCertificateContext(ctx) };
    }
    result
}

/// The certificates of the first simple chain and their revocation results.
///
/// # Safety
/// `chain` must be a valid chain context.
unsafe fn elements(chain: *const ChainContext, checked: bool) -> (Vec<Vec<u8>>, Vec<SysRevocation>) {
    let mut path = Vec::new();
    let mut rev = Vec::new();
    let c = &*chain;
    if c.chains == 0 || c.chain.is_null() {
        return (path, rev);
    }
    let simple = *c.chain;
    if simple.is_null() {
        return (path, rev);
    }
    let simple = &*simple;
    for i in 0..simple.elements as usize {
        let e = *simple.element.add(i);
        if e.is_null() {
            continue;
        }
        let e = &*e;
        if e.cert.is_null() {
            continue;
        }
        let ctx = &*e.cert;
        path.push(std::slice::from_raw_parts(ctx.encoded, ctx.encoded_len as usize).to_vec());
        let r = if !checked {
            SysRevocation::NotChecked
        } else if e.status.error & CERT_TRUST_IS_REVOKED != 0 {
            SysRevocation::Revoked(revocation_time(e))
        } else if e.status.error & (CERT_TRUST_REVOCATION_STATUS_UNKNOWN | CERT_TRUST_IS_OFFLINE_REVOCATION) != 0 {
            SysRevocation::Unknown
        } else if i + 1 == simple.elements as usize {
            // The root is excluded from the check.
            SysRevocation::NotChecked
        } else {
            SysRevocation::Good
        };
        rev.push(r);
    }
    (path, rev)
}

/// The revocation date of the CRL entry that revoked `e`, if Windows says.
///
/// # Safety
/// `e` must be a valid chain element.
unsafe fn revocation_time(e: &ChainElement) -> Option<i64> {
    let have = |size: u32, upto: usize| size as usize >= upto;
    if (e.size as usize) < std::mem::size_of::<ChainElement>() || e.revocation.is_null() {
        return None;
    }
    let info = &*e.revocation;
    if !have(info.size, std::mem::size_of::<RevocationInfo>()) || info.crl_info.is_null() {
        return None;
    }
    let crl = &*info.crl_info;
    if !have(crl.size, std::mem::size_of::<RevocationCrlInfo>()) || crl.entry.is_null() {
        return None;
    }
    Some(unix_of(&(*crl.entry).revoked))
}

fn problem(policy_error: u32, chain_errors: u32) -> TrustProblem {
    match policy_error {
        CERT_E_UNTRUSTEDROOT => TrustProblem::UntrustedRoot,
        CERT_E_CHAINING => TrustProblem::Incomplete,
        CERT_E_EXPIRED => TrustProblem::NotTimeValid,
        CERT_E_REVOKED => TrustProblem::Revoked,
        TRUST_E_CERT_SIGNATURE => TrustProblem::BadChainSignature,
        CERT_E_WRONG_USAGE => TrustProblem::NotForSigning,
        other => {
            if chain_errors & CERT_TRUST_IS_PARTIAL_CHAIN != 0 {
                TrustProblem::Incomplete
            } else if chain_errors & CERT_TRUST_IS_UNTRUSTED_ROOT != 0 {
                TrustProblem::UntrustedRoot
            } else if chain_errors & CERT_TRUST_IS_NOT_TIME_VALID != 0 {
                TrustProblem::NotTimeValid
            } else if chain_errors & CERT_TRUST_IS_REVOKED != 0 {
                TrustProblem::Revoked
            } else if chain_errors & CERT_TRUST_IS_NOT_SIGNATURE_VALID != 0 {
                TrustProblem::BadChainSignature
            } else if chain_errors & CERT_TRUST_IS_NOT_VALID_FOR_USAGE != 0 {
                TrustProblem::NotForSigning
            } else {
                TrustProblem::Other(other)
            }
        }
    }
}

// ------------------------------------------------------------ certificate dialog

#[repr(C)]
struct ViewCertificate {
    size: u32,
    parent: *mut c_void,
    flags: u32,
    title: *const u16,
    cert: *const CertContext,
    purposes: *const *const u8,
    purpose_count: u32,
    provider_data: *const c_void,
    trusted_usage: i32,
    signer: u32,
    cert_index: u32,
    counter_signer: i32,
    counter_signer_index: u32,
    store_count: u32,
    stores: *const Store,
    page_count: u32,
    pages: *const c_void,
    start_page: u32,
}

/// cryptuiapi.h
const CRYPTUI_CACHE_ONLY_URL_RETRIEVAL: u32 = 0x0004_0000;

type ViewCertificateW =unsafe extern "system" fn(info: *const ViewCertificate, changed: *mut i32) -> i32;
type ViewContext = unsafe extern "system" fn(kind: u32, context: *const c_void, parent: *mut c_void, title: *const u16, flags: u32, reserved: *mut c_void) -> i32;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The system's certificate dialog for `der`, with `others` available for
/// its certification path. Blocks until it is closed.
pub fn show_certificate(der: &[u8], others: &[Vec<u8>], title: &str) -> bool {
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
    let name = wide("cryptui.dll");
    // SAFETY: loading a system library from System32 only (never from the
    // current or the document's directory); it stays loaded.
    let module = unsafe { LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return false;
    }
    let Some(store) = MemStore::new(others) else { return false };
    let cert = store.add(der);
    if cert.is_null() {
        return false;
    }
    let title = wide(title);
    // SAFETY: looking up exported functions of the loaded module.
    let view = unsafe { GetProcAddress(module, c"CryptUIDlgViewCertificateW".as_ptr().cast()) };
    let shown = if !view.is_null() {
        // SAFETY: the export has this signature (cryptuiapi.h).
        let view: ViewCertificateW = unsafe { std::mem::transmute(view) };
        let stores = [store.0];
        let info = ViewCertificate {
            size: std::mem::size_of::<ViewCertificate>() as u32,
            parent: null_mut(),
            // No downloads for the certification path.
            flags: CRYPTUI_CACHE_ONLY_URL_RETRIEVAL,
            title: title.as_ptr(),
            cert,
            purposes: null(),
            purpose_count: 0,
            provider_data: null(),
            trusted_usage: 0,
            signer: 0,
            cert_index: 0,
            counter_signer: 0,
            counter_signer_index: 0,
            store_count: 1,
            stores: stores.as_ptr(),
            page_count: 0,
            pages: null(),
            start_page: 0,
        };
        let mut changed = 0;
        // SAFETY: `info` and everything it points to live across the call.
        unsafe { view(&info, &mut changed) };
        true
    } else {
        // SAFETY: as above.
        let ctx = unsafe { GetProcAddress(module, c"CryptUIDlgViewContext".as_ptr().cast()) };
        if ctx.is_null() {
            false
        } else {
            // SAFETY: the export has this signature (cryptuiapi.h).
            let ctx: ViewContext = unsafe { std::mem::transmute(ctx) };
            const CERT_STORE_CERTIFICATE_CONTEXT: u32 = 1;
            // SAFETY: `cert` is a valid certificate context.
            unsafe { ctx(CERT_STORE_CERTIFICATE_CONTEXT, cert.cast(), null_mut(), title.as_ptr(), 0, null_mut()) };
            true
        }
    };
    // SAFETY: the context came from `add`.
    unsafe { CertFreeCertificateContext(cert) };
    shown
}
