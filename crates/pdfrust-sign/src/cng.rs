//! Signing keys in Windows: certificates of the current user's personal
//! store ("MY") with a private key, which includes smart cards, eID cards
//! and tokens through their minidrivers or key storage providers (the PIN
//! prompt is the provider's own dialog), and keys imported from PKCS #12
//! files (see [`crate::pkcs12`]). The key is opened with
//! `CryptAcquireCertificatePrivateKey` (CNG preferred, legacy CryptoAPI
//! providers still work for RSA PKCS #1 v1.5) and signs with
//! `NCryptSignHash`.
//!
//! Hand-written bindings to crypt32, ncrypt, advapi32 and bcrypt (cryptui
//! is loaded when its dialog is shown), in the style of `win.rs`.

use std::ffi::c_void;
use std::ptr::{null, null_mut};

use crate::cades::{self, KeyType, SignScheme};
use crate::crypto::DigestAlg;
use crate::signer::{Identity, SignError};
use crate::x509::Cert;
use crate::CertInfo;

type Store = *mut c_void;

#[repr(C)]
pub(crate) struct CertContext {
    encoding: u32,
    encoded: *const u8,
    encoded_len: u32,
    info: *mut c_void,
    store: Store,
}

#[repr(C)]
pub(crate) struct Blob {
    pub len: u32,
    pub data: *mut u8,
}

#[repr(C)]
struct KeyProvInfo {
    container: *const u16,
    provider: *const u16,
    prov_type: u32,
    flags: u32,
    param_count: u32,
    params: *mut c_void,
    key_spec: u32,
}

#[repr(C)]
struct TrustStatus {
    error: u32,
    info: u32,
}

#[repr(C)]
struct ChainElement {
    size: u32,
    cert: *const CertContext,
    status: TrustStatus,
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
struct ChainPara {
    size: u32,
    usage_kind: u32,
    usage_count: u32,
    usage_ids: *const *const u8,
}

#[repr(C)]
struct Pkcs1Padding {
    alg: *const u16,
}

#[repr(C)]
struct PssPadding {
    alg: *const u16,
    salt: u32,
}

#[allow(clashing_extern_declarations)]
#[link(name = "crypt32")]
extern "system" {
    fn CertOpenStore(provider: *const i8, encoding: u32, prov: usize, flags: u32, para: *const c_void) -> Store;
    fn CertCloseStore(store: Store, flags: u32) -> i32;
    fn CertEnumCertificatesInStore(store: Store, prev: *const CertContext) -> *const CertContext;
    fn CertDuplicateCertificateContext(cert: *const CertContext) -> *const CertContext;
    fn CertFreeCertificateContext(cert: *const CertContext) -> i32;
    fn CertGetCertificateContextProperty(cert: *const CertContext, prop: u32, data: *mut c_void, len: *mut u32) -> i32;
    pub(crate) fn CertSetCertificateContextProperty(cert: *const CertContext, prop: u32, flags: u32, data: *const c_void) -> i32;
    pub(crate) fn CertAddEncodedCertificateToStore(store: Store, encoding: u32, data: *const u8, len: u32, disposition: u32, out: *mut *const CertContext) -> i32;
    fn CertAddCertificateContextToStore(store: Store, cert: *const CertContext, disposition: u32, out: *mut *const CertContext) -> i32;
    fn CryptAcquireCertificatePrivateKey(cert: *const CertContext, flags: u32, para: *const c_void, key: *mut usize, spec: *mut u32, free: *mut i32) -> i32;
    fn CertGetCertificateChain(
        engine: *mut c_void,
        cert: *const CertContext,
        time: *const c_void,
        additional: Store,
        para: *const ChainPara,
        flags: u32,
        reserved: *mut c_void,
        out: *mut *const ChainContext,
    ) -> i32;
    fn CertFreeCertificateChain(chain: *const ChainContext);
    pub(crate) fn PFXImportCertStore(pfx: *const Blob, password: *const u16, flags: u32) -> Store;
    pub(crate) fn PFXExportCertStoreEx(store: Store, pfx: *mut Blob, password: *const u16, reserved: *mut c_void, flags: u32) -> i32;
    pub(crate) fn PFXIsPFXBlob(pfx: *const Blob) -> i32;
}

#[link(name = "ncrypt")]
extern "system" {
    fn NCryptSignHash(key: usize, padding: *const c_void, hash: *const u8, hash_len: u32, sig: *mut u8, sig_len: u32, result: *mut u32, flags: u32) -> i32;
    fn NCryptFreeObject(object: usize) -> i32;
    fn NCryptSetProperty(object: usize, property: *const u16, input: *const u8, input_len: u32, flags: u32) -> i32;
    fn NCryptOpenStorageProvider(provider: *mut usize, name: *const u16, flags: u32) -> i32;
    fn NCryptCreatePersistedKey(provider: usize, key: *mut usize, alg: *const u16, name: *const u16, spec: u32, flags: u32) -> i32;
    fn NCryptFinalizeKey(key: usize, flags: u32) -> i32;
    fn NCryptExportKey(key: usize, export: usize, blob_type: *const u16, params: *const c_void, out: *mut u8, out_len: u32, result: *mut u32, flags: u32) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn CryptCreateHash(prov: usize, alg: u32, key: usize, flags: u32, hash: *mut usize) -> i32;
    fn CryptSetHashParam(hash: usize, param: u32, data: *const u8, flags: u32) -> i32;
    fn CryptSignHashW(hash: usize, spec: u32, description: *const u16, flags: u32, sig: *mut u8, sig_len: *mut u32) -> i32;
    fn CryptDestroyHash(hash: usize) -> i32;
    fn CryptReleaseContext(prov: usize, flags: u32) -> i32;
}

#[link(name = "bcrypt")]
extern "system" {
    fn BCryptGenRandom(alg: usize, buf: *mut u8, len: u32, flags: u32) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}

pub(crate) const ENCODING: u32 = 0x1 | 0x1_0000; // X509_ASN_ENCODING | PKCS_7_ASN_ENCODING
const CERT_STORE_PROV_MEMORY: usize = 2;
const CERT_STORE_PROV_SYSTEM_W: usize = 10;
const CERT_SYSTEM_STORE_CURRENT_USER: u32 = 1 << 16;
const CERT_STORE_READONLY_FLAG: u32 = 0x8000;
const CERT_STORE_OPEN_EXISTING_FLAG: u32 = 0x4000;
pub(crate) const CERT_STORE_ADD_ALWAYS: u32 = 4;
const CERT_KEY_PROV_INFO_PROP_ID: u32 = 2;
const CERT_KEY_CONTEXT_PROP_ID: u32 = 5;
const CERT_FRIENDLY_NAME_PROP_ID: u32 = 11;
pub(crate) const CERT_NCRYPT_KEY_HANDLE_PROP_ID: u32 = 78;
const CRYPT_ACQUIRE_CACHE_FLAG: u32 = 0x1;
const CRYPT_ACQUIRE_COMPARE_KEY_FLAG: u32 = 0x4;
const CRYPT_ACQUIRE_WINDOW_HANDLE_FLAG: u32 = 0x80;
const CRYPT_ACQUIRE_PREFER_NCRYPT_KEY_FLAG: u32 = 0x2_0000;
const CERT_NCRYPT_KEY_SPEC: u32 = 0xffff_ffff;
const CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL: u32 = 0x8000_0000;
const BCRYPT_PAD_PKCS1: u32 = 0x2;
const BCRYPT_PAD_PSS: u32 = 0x8;
const HP_HASHVAL: u32 = 2;
const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 2;

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(p: *const u16) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let mut n = 0;
    // SAFETY: a NUL-terminated wide string from the API; bounded scan.
    unsafe {
        while n < 4096 && *p.add(n) != 0 {
            n += 1;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)))
    }
}

/// Fill `buf` from the system's random number generator.
pub fn random(buf: &mut [u8]) {
    // SAFETY: `buf` is valid for its length.
    unsafe { BCryptGenRandom(0, buf.as_mut_ptr(), buf.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
}

/// The message for a key provider's status code.
fn key_error(status: u32) -> SignError {
    match status {
        0x8010_006e | 0x8007_04c7 | 0x8009_0036 | 0x0000_04c7 => SignError::Cancelled,
        0x8010_006b => SignError::Key("the PIN is not correct".into()),
        0x8010_006c => SignError::Key("the PIN is blocked".into()),
        0x8010_000c | 0x8010_0069 | 0x8010_0066 => SignError::Key("the smart card is not inserted (or was removed)".into()),
        0x8010_002e | 0x8010_001d => SignError::Key("no smart card reader is available".into()),
        0x8009_0016 | 0x8009_000d => SignError::Key("the private key is not available on this computer or card".into()),
        0x8009_0022 => SignError::Key("the key provider needs to show a dialog".into()),
        0x8009_0029 | 0x8009_0008 => SignError::Key("the key does not support this signature algorithm".into()),
        other => SignError::Key(format!("the key provider failed (0x{other:08X})")),
    }
}

fn hash_alg_name(d: DigestAlg) -> Result<Vec<u16>, SignError> {
    Ok(wide(match d {
        DigestAlg::Sha256 => "SHA256",
        DigestAlg::Sha384 => "SHA384",
        DigestAlg::Sha512 => "SHA512",
        DigestAlg::Sha1 => "SHA1",
        DigestAlg::Sha224 => return Err(SignError::Unsupported("SHA-224 with Windows keys".into())),
    }))
}

/// Sign with a CNG key handle (the one code path for store, card, PKCS #12
/// and ephemeral keys).
fn ncrypt_sign(key: usize, key_type: KeyType, digest: DigestAlg, hash: &[u8], scheme: SignScheme) -> Result<Vec<u8>, SignError> {
    let alg = hash_alg_name(digest)?;
    let pkcs1 = Pkcs1Padding { alg: alg.as_ptr() };
    let pss = PssPadding { alg: alg.as_ptr(), salt: (digest.bits() / 8) as u32 };
    let (padding, flags): (*const c_void, u32) = match scheme {
        SignScheme::RsaPkcs1 => ((&pkcs1 as *const Pkcs1Padding).cast(), BCRYPT_PAD_PKCS1),
        SignScheme::RsaPss => ((&pss as *const PssPadding).cast(), BCRYPT_PAD_PSS),
        SignScheme::Ecdsa => (null(), 0),
    };
    let mut buf = vec![0u8; 1024];
    let mut len = 0u32;
    // SAFETY: the key handle is open; padding info, hash and output buffer
    // are valid for the call (the buffer exceeds every signature size of
    // the keys supported: RSA up to 8192 bits, ECDSA up to P-521).
    let status = unsafe { NCryptSignHash(key, padding, hash.as_ptr(), hash.len() as u32, buf.as_mut_ptr(), buf.len() as u32, &mut len, flags) };
    if status != 0 {
        return Err(key_error(status as u32));
    }
    buf.truncate(len as usize);
    match scheme {
        SignScheme::Ecdsa => {
            if key_type.is_rsa() {
                return Err(SignError::Key("an RSA key cannot sign with ECDSA".into()));
            }
            Ok(cades::ecdsa_raw_to_der(&buf)?)
        }
        _ => Ok(buf),
    }
}

/// Sign with a legacy CryptoAPI provider (RSA PKCS #1 v1.5 only).
fn capi_sign(prov: usize, spec: u32, digest: DigestAlg, hash: &[u8], scheme: SignScheme) -> Result<Vec<u8>, SignError> {
    if scheme != SignScheme::RsaPkcs1 {
        return Err(SignError::Unsupported("this key's provider signs with RSA PKCS #1 v1.5 only".into()));
    }
    let alg = match digest {
        DigestAlg::Sha256 => 0x800c,
        DigestAlg::Sha384 => 0x800d,
        DigestAlg::Sha512 => 0x800e,
        _ => return Err(SignError::Unsupported("this digest with this key's provider".into())),
    };
    let mut h = 0usize;
    // SAFETY: `prov` is an open provider; the hash object is destroyed below.
    unsafe {
        if CryptCreateHash(prov, alg, 0, 0, &mut h) == 0 {
            return Err(key_error(GetLastError()));
        }
        let result = (|| {
            if CryptSetHashParam(h, HP_HASHVAL, hash.as_ptr(), 0) == 0 {
                return Err(key_error(GetLastError()));
            }
            let mut len = 0u32;
            if CryptSignHashW(h, spec, null(), 0, null_mut(), &mut len) == 0 {
                return Err(key_error(GetLastError()));
            }
            let mut sig = vec![0u8; len as usize];
            if CryptSignHashW(h, spec, null(), 0, sig.as_mut_ptr(), &mut len) == 0 {
                return Err(key_error(GetLastError()));
            }
            sig.truncate(len as usize);
            // CryptoAPI writes little-endian.
            sig.reverse();
            Ok(sig)
        })();
        CryptDestroyHash(h);
        result
    }
}

/// The DER bytes of a certificate context.
fn der_of(ctx: *const CertContext) -> Vec<u8> {
    // SAFETY: a valid context; its encoded bytes live as long as it does.
    unsafe { std::slice::from_raw_parts((*ctx).encoded, (*ctx).encoded_len as usize).to_vec() }
}

fn has_property(ctx: *const CertContext, prop: u32) -> bool {
    let mut len = 0u32;
    // SAFETY: a size query on a valid context.
    unsafe { CertGetCertificateContextProperty(ctx, prop, null_mut(), &mut len) != 0 }
}

fn has_private_key(ctx: *const CertContext) -> bool {
    has_property(ctx, CERT_KEY_PROV_INFO_PROP_ID) || has_property(ctx, CERT_NCRYPT_KEY_HANDLE_PROP_ID) || has_property(ctx, CERT_KEY_CONTEXT_PROP_ID)
}

/// A property's bytes.
fn property(ctx: *const CertContext, prop: u32) -> Option<Vec<u8>> {
    let mut len = 0u32;
    // SAFETY: size query, then a buffer of that size.
    unsafe {
        if CertGetCertificateContextProperty(ctx, prop, null_mut(), &mut len) == 0 || len == 0 || len > 1 << 20 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        if CertGetCertificateContextProperty(ctx, prop, buf.as_mut_ptr().cast(), &mut len) == 0 {
            return None;
        }
        buf.truncate(len as usize);
        Some(buf)
    }
}

fn friendly_name(ctx: *const CertContext) -> Option<String> {
    let b = property(ctx, CERT_FRIENDLY_NAME_PROP_ID)?;
    let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
    Some(String::from_utf16_lossy(&w)).filter(|s| !s.is_empty())
}

fn provider_name(ctx: *const CertContext) -> Option<String> {
    let b = property(ctx, CERT_KEY_PROV_INFO_PROP_ID)?;
    if b.len() < std::mem::size_of::<KeyProvInfo>() {
        return None;
    }
    // SAFETY: the property is a CRYPT_KEY_PROV_INFO whose strings point into the same buffer.
    let info = unsafe { &*(b.as_ptr() as *const KeyProvInfo) };
    from_wide(info.provider)
}

/// An open certificate store; closed on drop.
pub(crate) struct StoreHandle(pub(crate) Store);

impl StoreHandle {
    pub(crate) fn memory() -> Result<Self, SignError> {
        // SAFETY: an empty in-memory store.
        let s = unsafe { CertOpenStore(CERT_STORE_PROV_MEMORY as *const i8, 0, 0, 0, null()) };
        if s.is_null() {
            return Err(SignError::Key("a certificate store cannot be opened".into()));
        }
        Ok(StoreHandle(s))
    }

    fn personal() -> Result<Self, SignError> {
        let name = wide("MY");
        // SAFETY: opening the current user's MY store read-only.
        let s = unsafe {
            CertOpenStore(
                CERT_STORE_PROV_SYSTEM_W as *const i8,
                0,
                0,
                CERT_SYSTEM_STORE_CURRENT_USER | CERT_STORE_READONLY_FLAG | CERT_STORE_OPEN_EXISTING_FLAG,
                name.as_ptr().cast(),
            )
        };
        if s.is_null() {
            return Err(SignError::Key("the personal certificate store cannot be opened".into()));
        }
        Ok(StoreHandle(s))
    }

    /// Every certificate context (each duplicated: free them).
    fn contexts(&self) -> Vec<*const CertContext> {
        let mut out = Vec::new();
        let mut prev: *const CertContext = null();
        loop {
            // SAFETY: enumeration frees `prev` and returns the next context (or null).
            let next = unsafe { CertEnumCertificatesInStore(self.0, prev) };
            if next.is_null() {
                break;
            }
            // SAFETY: keep our own reference beyond the enumeration.
            out.push(unsafe { CertDuplicateCertificateContext(next) });
            prev = next;
            if out.len() > 10_000 {
                // SAFETY: stop the enumeration; `prev` must be freed.
                unsafe { CertFreeCertificateContext(prev) };
                break;
            }
        }
        out
    }
}

impl Drop for StoreHandle {
    fn drop(&mut self) {
        // SAFETY: opened once, closed once (contexts keep it alive as needed).
        unsafe { CertCloseStore(self.0, 0) };
    }
}

fn free_all(v: Vec<*const CertContext>) {
    for c in v {
        // SAFETY: each was duplicated by `contexts`.
        unsafe { CertFreeCertificateContext(c) };
    }
}

/// A certificate of the personal store that can sign.
#[derive(Debug, Clone, PartialEq)]
pub struct StoreCertificate {
    pub der: Vec<u8>,
    /// SHA-1 of the certificate (what Windows calls its thumbprint).
    pub thumbprint: Vec<u8>,
    /// Subject, issuer, validity, eIDAS QC statements.
    pub info: CertInfo,
    pub friendly_name: Option<String>,
    /// The key storage provider or CSP (e.g. "Microsoft Smart Card Key
    /// Storage Provider").
    pub provider: Option<String>,
    pub key: KeyType,
    /// The extended key usage names document signing (or nothing more
    /// specific).
    pub for_documents: bool,
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn describe(ctx: *const CertContext, at: i64) -> Option<StoreCertificate> {
    if !has_private_key(ctx) {
        return None;
    }
    let der = der_of(ctx);
    let c = Cert::parse(&der).ok()?;
    if !c.may_sign() || c.is_ca == Some(true) {
        return None;
    }
    if c.not_before.is_some_and(|nb| at < nb) || c.not_after.is_some_and(|na| at > na) {
        return None;
    }
    let key = KeyType::of_spki(c.spki).ok()?;
    if matches!(key, KeyType::Rsa { bits } if bits < 2048) {
        return None;
    }
    Some(StoreCertificate {
        thumbprint: DigestAlg::Sha1.digest(&[&der]),
        info: c.info(),
        friendly_name: friendly_name(ctx),
        provider: provider_name(ctx),
        key,
        for_documents: c.may_sign_documents(),
        der,
    })
}

/// The certificates of the current user's personal store that can sign
/// now: a private key, digitalSignature or nonRepudiation key usage (if
/// the certificate limits it), valid now, not a CA, a supported key of
/// adequate size. Smart card certificates appear while the card's
/// certificates are propagated to the store (the card need not be
/// inserted to list them).
pub fn signing_certificates() -> Result<Vec<StoreCertificate>, SignError> {
    let store = StoreHandle::personal()?;
    let ctxs = store.contexts();
    let at = now();
    let mut out: Vec<StoreCertificate> = ctxs.iter().filter_map(|&c| describe(c, at)).collect();
    free_all(ctxs);
    // Document-signing certificates first, then the longest valid.
    out.sort_by_key(|c| (!c.for_documents, std::cmp::Reverse(c.info.not_after.unwrap_or(0))));
    Ok(out)
}

/// A signing identity backed by a Windows certificate context and its key.
pub struct CngIdentity {
    ctx: *const CertContext,
    cert: Vec<u8>,
    chain: Vec<Vec<u8>>,
    key_type: KeyType,
    hwnd: isize,
    prompt: Option<Vec<u16>>,
    /// The store the context's key lives in (a PKCS #12 import); dropped after the context.
    _store: Option<StoreHandle>,
}

// SAFETY: the context is only read and freed; CryptoAPI contexts may be
// used from any thread (one at a time, which `&self`/`&mut self` ensures
// together with `!Sync`).
unsafe impl Send for CngIdentity {}

impl Drop for CngIdentity {
    fn drop(&mut self) {
        // SAFETY: our own duplicate, freed once (before the store closes).
        unsafe { CertFreeCertificateContext(self.ctx) };
    }
}

impl CngIdentity {
    /// The certificate of the personal store with this thumbprint (SHA-1).
    pub fn from_store(thumbprint: &[u8]) -> Result<CngIdentity, SignError> {
        let store = StoreHandle::personal()?;
        let ctxs = store.contexts();
        let found = ctxs.iter().copied().find(|&c| DigestAlg::Sha1.digest(&[&der_of(c)]) == thumbprint);
        let result = match found {
            // SAFETY: a further reference for the identity.
            Some(c) => CngIdentity::from_context(unsafe { CertDuplicateCertificateContext(c) }, None, None),
            None => Err(SignError::Certificate("the certificate is no longer in the personal store".into())),
        };
        free_all(ctxs);
        result
    }

    /// Take ownership of `ctx`; `extra` helps to build the chain.
    pub(crate) fn from_context(ctx: *const CertContext, extra: Option<&StoreHandle>, keep: Option<StoreHandle>) -> Result<CngIdentity, SignError> {
        let cert = der_of(ctx);
        let key_type = match KeyType::of_cert(&cert) {
            Ok(k) => k,
            Err(e) => {
                // SAFETY: owned by us, freed on this error path.
                unsafe { CertFreeCertificateContext(ctx) };
                return Err(e.into());
            }
        };
        let chain = build_chain(ctx, extra.or(keep.as_ref()));
        Ok(CngIdentity { ctx, cert, chain, key_type, hwnd: 0, prompt: None, _store: keep })
    }

    /// The parent window for the provider's PIN dialog.
    pub fn set_window(&mut self, hwnd: isize) {
        self.hwnd = hwnd;
    }

    /// The text the provider's PIN dialog shows (where supported), e.g.
    /// "Signing Ugovor.pdf".
    pub fn set_prompt(&mut self, text: &str) {
        self.prompt = Some(wide(text));
    }

    pub fn key_type(&self) -> KeyType {
        self.key_type
    }

    pub fn info(&self) -> Option<CertInfo> {
        Cert::parse(&self.cert).ok().map(|c| c.info())
    }
}

/// The certificates above `ctx` (built offline from the system stores and
/// `extra`), without `ctx` itself.
fn build_chain(ctx: *const CertContext, extra: Option<&StoreHandle>) -> Vec<Vec<u8>> {
    let para = ChainPara { size: std::mem::size_of::<ChainPara>() as u32, usage_kind: 0, usage_count: 0, usage_ids: null() };
    let mut chain: *const ChainContext = null();
    let store = extra.map_or(null_mut(), |s| s.0);
    // SAFETY: valid context and parameters; the chain is freed below.
    let ok = unsafe { CertGetCertificateChain(null_mut(), ctx, null(), store, &para, CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL, null_mut(), &mut chain) };
    let mut out = Vec::new();
    if ok != 0 && !chain.is_null() {
        // SAFETY: walking the chain context the API returned.
        unsafe {
            if (*chain).chains > 0 {
                let simple = *(*chain).chain;
                for i in 1..(*simple).elements as usize {
                    let e = *(*simple).element.add(i);
                    out.push(der_of((*e).cert));
                }
            }
            CertFreeCertificateChain(chain);
        }
    }
    if out.is_empty() {
        // The other certificates of a PKCS #12 file, as they are.
        if let Some(s) = extra {
            let me = der_of(ctx);
            let ctxs = s.contexts();
            out = ctxs.iter().map(|&c| der_of(c)).filter(|d| *d != me).collect();
            free_all(ctxs);
        }
    }
    out
}

impl Identity for CngIdentity {
    fn certificate(&self) -> &[u8] {
        &self.cert
    }

    fn chain(&self) -> Vec<Vec<u8>> {
        self.chain.clone()
    }

    fn sign_hash(&self, digest: DigestAlg, hash: &[u8], scheme: SignScheme) -> Result<Vec<u8>, SignError> {
        let mut key = 0usize;
        let mut spec = 0u32;
        let mut free = 0i32;
        let hwnd = self.hwnd;
        // Cached in our context: a PKCS #12 key that is not persisted can be opened once only.
        let mut flags = CRYPT_ACQUIRE_CACHE_FLAG | CRYPT_ACQUIRE_PREFER_NCRYPT_KEY_FLAG | CRYPT_ACQUIRE_COMPARE_KEY_FLAG;
        if hwnd != 0 {
            flags |= CRYPT_ACQUIRE_WINDOW_HANDLE_FLAG;
        }
        // SAFETY: a valid context; `hwnd` outlives the call.
        let ok = unsafe { CryptAcquireCertificatePrivateKey(self.ctx, flags, (&hwnd as *const isize).cast(), &mut key, &mut spec, &mut free) };
        if ok == 0 {
            // SAFETY: reading the thread's last error.
            return Err(key_error(unsafe { GetLastError() }));
        }
        let result = if spec == CERT_NCRYPT_KEY_SPEC {
            if hwnd != 0 {
                let v = hwnd.to_ne_bytes();
                // SAFETY: setting a property of the open key handle.
                unsafe { NCryptSetProperty(key, wide("HWND Handle").as_ptr(), v.as_ptr(), v.len() as u32, 0) };
            }
            if let Some(p) = &self.prompt {
                // SAFETY: as above; the string is NUL-terminated UTF-16.
                unsafe { NCryptSetProperty(key, wide("Use Context").as_ptr(), p.as_ptr().cast(), (p.len() * 2) as u32, 0) };
            }
            ncrypt_sign(key, self.key_type, digest, hash, scheme)
        } else {
            capi_sign(key, spec, digest, hash, scheme)
        };
        if free != 0 {
            // SAFETY: we own the handle when `free` says so.
            unsafe {
                if spec == CERT_NCRYPT_KEY_SPEC {
                    NCryptFreeObject(key);
                } else {
                    CryptReleaseContext(key, 0);
                }
            }
        }
        result
    }
}

// ------------------------------------------------------------ the system picker

type SelectCertificate = unsafe extern "system" fn(store: Store, hwnd: isize, title: *const u16, text: *const u16, dont_use: u32, flags: u32, reserved: *mut c_void) -> *const CertContext;

/// Show the system's certificate selection dialog with the certificates
/// [`signing_certificates`] lists. Returns the chosen certificate's
/// thumbprint (for [`CngIdentity::from_store`]), or `None` if the user
/// cancelled. Blocks until the dialog is closed.
pub fn pick_certificate(hwnd: isize, title: &str, text: &str) -> Result<Option<Vec<u8>>, SignError> {
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
    let name = wide("cryptui.dll");
    // SAFETY: a system library from System32 only.
    let module = unsafe { LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(SignError::Unsupported("the certificate dialog is not available".into()));
    }
    // SAFETY: looking up an export of the loaded module.
    let f = unsafe { GetProcAddress(module, c"CryptUIDlgSelectCertificateFromStore".as_ptr().cast()) };
    if f.is_null() {
        return Err(SignError::Unsupported("the certificate dialog is not available".into()));
    }
    // SAFETY: the export has this signature (cryptuiapi.h).
    let select: SelectCertificate = unsafe { std::mem::transmute(f) };
    let personal = StoreHandle::personal()?;
    let mem = StoreHandle::memory()?;
    let at = now();
    let ctxs = personal.contexts();
    for &c in &ctxs {
        if describe(c, at).is_some() {
            // SAFETY: copies the certificate with its properties (the key link).
            unsafe { CertAddCertificateContextToStore(mem.0, c, CERT_STORE_ADD_ALWAYS, null_mut()) };
        }
    }
    free_all(ctxs);
    let (t, x) = (wide(title), wide(text));
    // SAFETY: valid store and strings for the call.
    let chosen = unsafe { select(mem.0, hwnd, t.as_ptr(), x.as_ptr(), 0, 0, null_mut()) };
    if chosen.is_null() {
        return Ok(None);
    }
    let der = der_of(chosen);
    // SAFETY: the dialog returned a context we must free.
    unsafe { CertFreeCertificateContext(chosen) };
    Ok(Some(DigestAlg::Sha1.digest(&[&der])))
}

// ------------------------------------------------------------ ephemeral keys

/// A CNG key in the Microsoft Software Key Storage Provider that is never
/// persisted (no name): for tests and for exporting to a PKCS #12 file.
pub struct EphemeralKey {
    provider: usize,
    pub(crate) handle: usize,
    kind: KeyType,
}

impl Drop for EphemeralKey {
    fn drop(&mut self) {
        // SAFETY: our own handles, freed once.
        unsafe {
            NCryptFreeObject(self.handle);
            NCryptFreeObject(self.provider);
        }
    }
}

impl EphemeralKey {
    /// A new key: RSA (2048..=16384 bits), P-256 or P-384. `exportable`:
    /// its private key may be exported (to a PKCS #12 file).
    pub fn generate(kind: KeyType, exportable: bool) -> Result<EphemeralKey, SignError> {
        let alg = match kind {
            KeyType::Rsa { bits } if (2048..=16384).contains(&bits) => "RSA",
            KeyType::EcP256 => "ECDSA_P256",
            KeyType::EcP384 => "ECDSA_P384",
            KeyType::EcP521 => "ECDSA_P521",
            _ => return Err(SignError::Unsupported("this key size".into())),
        };
        let mut provider = 0usize;
        let name = wide("Microsoft Software Key Storage Provider");
        // SAFETY: opening the software provider.
        let s = unsafe { NCryptOpenStorageProvider(&mut provider, name.as_ptr(), 0) };
        if s != 0 {
            return Err(key_error(s as u32));
        }
        let mut handle = 0usize;
        let alg = wide(alg);
        // SAFETY: a key without a name is not persisted.
        let s = unsafe { NCryptCreatePersistedKey(provider, &mut handle, alg.as_ptr(), null(), 0, 0) };
        if s != 0 {
            // SAFETY: opened above.
            unsafe { NCryptFreeObject(provider) };
            return Err(key_error(s as u32));
        }
        let key = EphemeralKey { provider, handle, kind };
        // SAFETY: properties of the key being created, then finalizing it.
        unsafe {
            if let KeyType::Rsa { bits } = kind {
                let v = (bits as u32).to_le_bytes();
                let s = NCryptSetProperty(handle, wide("Length").as_ptr(), v.as_ptr(), 4, 0);
                if s != 0 {
                    return Err(key_error(s as u32));
                }
            }
            if exportable {
                let v = 3u32.to_le_bytes(); // NCRYPT_ALLOW_EXPORT_FLAG | NCRYPT_ALLOW_PLAINTEXT_EXPORT_FLAG
                let s = NCryptSetProperty(handle, wide("Export Policy").as_ptr(), v.as_ptr(), 4, 0);
                if s != 0 {
                    return Err(key_error(s as u32));
                }
            }
            let s = NCryptFinalizeKey(handle, 0);
            if s != 0 {
                return Err(key_error(s as u32));
            }
        }
        Ok(key)
    }

    pub fn kind(&self) -> KeyType {
        self.kind
    }

    /// The SubjectPublicKeyInfo (DER).
    pub fn spki(&self) -> Result<Vec<u8>, SignError> {
        use crate::der::{bit_string, null as der_null, oid, seq, uint};
        let blob_type = wide(if self.kind.is_rsa() { "RSAPUBLICBLOB" } else { "ECCPUBLICBLOB" });
        let mut len = 0u32;
        // SAFETY: size query, then export into a buffer of that size.
        let blob = unsafe {
            let s = NCryptExportKey(self.handle, 0, blob_type.as_ptr(), null(), null_mut(), 0, &mut len, 0);
            if s != 0 {
                return Err(key_error(s as u32));
            }
            let mut b = vec![0u8; len as usize];
            let s = NCryptExportKey(self.handle, 0, blob_type.as_ptr(), null(), b.as_mut_ptr(), len, &mut len, 0);
            if s != 0 {
                return Err(key_error(s as u32));
            }
            b.truncate(len as usize);
            b
        };
        let u32_at = |i: usize| blob.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
        let bad = || SignError::Key("the public key cannot be exported".into());
        if self.kind.is_rsa() {
            // BCRYPT_RSAKEY_BLOB: magic, bits, exponent length, modulus length, primes; exponent, modulus.
            let (e_len, n_len) = (u32_at(8).ok_or_else(bad)?, u32_at(12).ok_or_else(bad)?);
            let e = blob.get(24..24 + e_len).ok_or_else(bad)?;
            let n = blob.get(24 + e_len..24 + e_len + n_len).ok_or_else(bad)?;
            Ok(seq(&[&seq(&[&oid("1.2.840.113549.1.1.1"), &der_null()]), &bit_string(&seq(&[&uint(n), &uint(e)]))]))
        } else {
            // BCRYPT_ECCKEY_BLOB: magic, key length; X, Y.
            let k = u32_at(4).ok_or_else(bad)?;
            let xy = blob.get(8..8 + 2 * k).ok_or_else(bad)?;
            let curve = match self.kind {
                KeyType::EcP256 => "1.2.840.10045.3.1.7",
                KeyType::EcP384 => "1.3.132.0.34",
                _ => "1.3.132.0.35",
            };
            let mut point = vec![4u8];
            point.extend_from_slice(xy);
            Ok(seq(&[&seq(&[&oid("1.2.840.10045.2.1"), &oid(curve)]), &bit_string(&point)]))
        }
    }

    /// Sign as a store or card key would (the same CNG call).
    pub fn sign_hash(&self, digest: DigestAlg, hash: &[u8], scheme: SignScheme) -> Result<Vec<u8>, SignError> {
        ncrypt_sign(self.handle, self.kind, digest, hash, scheme)
    }

    /// An identity of this key with `cert` (its certificate) and `chain`.
    pub fn identity(self, cert: Vec<u8>, chain: Vec<Vec<u8>>) -> EphemeralIdentity {
        EphemeralIdentity { key: self, cert, chain }
    }
}

/// An [`EphemeralKey`] with its certificate.
pub struct EphemeralIdentity {
    pub key: EphemeralKey,
    pub cert: Vec<u8>,
    pub chain: Vec<Vec<u8>>,
}

impl Identity for EphemeralIdentity {
    fn certificate(&self) -> &[u8] {
        &self.cert
    }
    fn chain(&self) -> Vec<Vec<u8>> {
        self.chain.clone()
    }
    fn sign_hash(&self, digest: DigestAlg, hash: &[u8], scheme: SignScheme) -> Result<Vec<u8>, SignError> {
        self.key.sign_hash(digest, hash, scheme)
    }
}

/// The last error of the calling thread.
pub(crate) fn last_error() -> u32 {
    // SAFETY: no arguments.
    unsafe { GetLastError() }
}

pub(crate) fn free_context(ctx: *const CertContext) {
    // SAFETY: the caller owns `ctx`.
    unsafe { CertFreeCertificateContext(ctx) };
}

pub(crate) fn store_contexts(s: &StoreHandle) -> Vec<*const CertContext> {
    s.contexts()
}

pub(crate) fn context_der(ctx: *const CertContext) -> Vec<u8> {
    der_of(ctx)
}

/// Whether a context (of an in-memory PKCS #12 store) has a key: its
/// properties, else whether the key can be opened silently.
pub(crate) fn context_has_key(ctx: *const CertContext) -> bool {
    const CERT_NCRYPT_KEY_HANDLE_TRANSFER_PROP_ID: u32 = 99;
    const CRYPT_ACQUIRE_SILENT_FLAG: u32 = 0x40;
    if has_private_key(ctx) || has_property(ctx, CERT_NCRYPT_KEY_HANDLE_TRANSFER_PROP_ID) {
        return true;
    }
    let (mut key, mut spec, mut free) = (0usize, 0u32, 0i32);
    // SAFETY: a valid context; the key is freed below when we own it.
    let ok = unsafe { CryptAcquireCertificatePrivateKey(ctx, CRYPT_ACQUIRE_CACHE_FLAG | CRYPT_ACQUIRE_SILENT_FLAG | CRYPT_ACQUIRE_PREFER_NCRYPT_KEY_FLAG, null(), &mut key, &mut spec, &mut free) };
    if ok != 0 && free != 0 {
        // SAFETY: owned handle, freed once.
        unsafe {
            if spec == CERT_NCRYPT_KEY_SPEC {
                NCryptFreeObject(key);
            } else {
                CryptReleaseContext(key, 0);
            }
        }
    }
    ok != 0
}

pub(crate) fn free_contexts(v: Vec<*const CertContext>) {
    free_all(v)
}
