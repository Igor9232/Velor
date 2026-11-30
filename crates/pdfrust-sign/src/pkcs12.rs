//! PKCS #12 (PFX) files: imported into an in-memory certificate store
//! whose private key is never persisted (`PKCS12_NO_PERSIST_KEY`), then
//! used exactly like a certificate of the Windows store ([`CngIdentity`]).
//! The password is wiped after the import.

use std::ptr::null_mut;

use crate::cng::{self, Blob, CngIdentity, EphemeralKey, StoreHandle};
use crate::signer::SignError;
use crate::x509::Cert;

const PKCS12_NO_PERSIST_KEY: u32 = 0x0000_8000;
const PKCS12_ALWAYS_CNG_KSP: u32 = 0x0000_0200;
const ERROR_INVALID_PASSWORD: u32 = 86;
const NTE_BAD_DATA: u32 = 0x8009_0005;
const EXPORT_PRIVATE_KEYS: u32 = 0x0004;
const REPORT_NOT_ABLE_TO_EXPORT_PRIVATE_KEY: u32 = 0x0002;
const REPORT_NO_PRIVATE_KEY: u32 = 0x0001;

/// Overwrite `v` so the compiler cannot drop the stores.
fn wipe(v: &mut [u8]) {
    for b in v.iter_mut() {
        // SAFETY: a valid, exclusively borrowed byte.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

fn wipe_wide(v: &mut [u16]) {
    for b in v.iter_mut() {
        // SAFETY: as above.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Wipe a password string in place and empty it.
pub fn wipe_password(password: &mut String) {
    // SAFETY: zero bytes are valid UTF-8.
    wipe(unsafe { password.as_bytes_mut() });
    password.clear();
}

/// Open a PKCS #12 file with `password` (wiped afterwards, also on error).
/// The identity is the certificate with a private key (the one allowed to
/// sign if there are several); the file's other certificates help to build
/// its chain.
pub fn open(pfx: &[u8], password: &mut String) -> Result<CngIdentity, SignError> {
    let mut pw = cng::wide(password);
    wipe_password(password);
    let result = import(pfx, &pw);
    wipe_wide(&mut pw);
    result
}

fn import(pfx: &[u8], pw: &[u16]) -> Result<CngIdentity, SignError> {
    let mut data = pfx.to_vec();
    let blob = Blob { len: data.len() as u32, data: data.as_mut_ptr() };
    // SAFETY: the blob points to `data` for the call.
    if unsafe { cng::PFXIsPFXBlob(&blob) } == 0 {
        return Err(SignError::Options("the file is not a PKCS #12 (PFX/P12) file".into()));
    }
    // SAFETY: as above; the store is closed by `StoreHandle`.
    let store = unsafe { cng::PFXImportCertStore(&blob, pw.as_ptr(), PKCS12_NO_PERSIST_KEY | PKCS12_ALWAYS_CNG_KSP) };
    wipe(&mut data);
    if store.is_null() {
        return Err(match cng::last_error() {
            ERROR_INVALID_PASSWORD => SignError::WrongPassword,
            NTE_BAD_DATA => SignError::Options("the PKCS #12 file is damaged or uses an unsupported encryption".into()),
            e => SignError::Key(format!("the PKCS #12 file cannot be imported (0x{e:08X})")),
        });
    }
    let store = StoreHandle(store);
    let ctxs = cng::store_contexts(&store);
    // The certificate with a key; prefer one that may sign and is no CA.
    let pick = ctxs
        .iter()
        .copied()
        .filter(|&c| cng::context_has_key(c))
        .max_by_key(|&c| {
            let der = cng::context_der(c);
            Cert::parse(&der).map_or(0, |p| (p.may_sign() as u8) * 2 + (p.is_ca != Some(true)) as u8)
        });
    let Some(ctx) = pick else {
        cng::free_contexts(ctxs);
        return Err(SignError::Options("the PKCS #12 file holds no private key".into()));
    };
    let others: Vec<*const cng::CertContext> = ctxs.into_iter().filter(|&c| c != ctx).collect();
    cng::free_contexts(others);
    CngIdentity::from_context(ctx, None, Some(store))
}

/// A PKCS #12 file holding `cert` with the (exportable) ephemeral `key` and
/// the `chain` certificates, protected by `password`. For tests and for
/// handing a newly created test identity to other programs.
pub fn export(cert: &[u8], key: &EphemeralKey, chain: &[Vec<u8>], password: &str) -> Result<Vec<u8>, SignError> {
    let store = StoreHandle::memory()?;
    let mut ctx: *const cng::CertContext = std::ptr::null();
    // SAFETY: the certificate bytes are valid for the call; `ctx` is freed below.
    let ok = unsafe { cng::CertAddEncodedCertificateToStore(store.0, cng::ENCODING, cert.as_ptr(), cert.len() as u32, cng::CERT_STORE_ADD_ALWAYS, &mut ctx) };
    if ok == 0 {
        return Err(SignError::Certificate("Windows does not accept the certificate".into()));
    }
    // CERT_KEY_CONTEXT with CERT_NCRYPT_KEY_SPEC; CERT_STORE_NO_CRYPT_RELEASE_FLAG:
    // the handle stays the caller's (never freed with the context).
    #[repr(C)]
    struct KeyContext {
        size: u32,
        key: usize,
        spec: u32,
    }
    const CERT_KEY_CONTEXT_PROP_ID: u32 = 5;
    const CERT_STORE_NO_CRYPT_RELEASE_FLAG: u32 = 1;
    let kc = KeyContext { size: std::mem::size_of::<KeyContext>() as u32, key: key.handle, spec: 0xffff_ffff };
    // SAFETY: the property refers to the key handle, which outlives the
    // store and the context (both closed before `key` is dropped).
    let ok = unsafe { cng::CertSetCertificateContextProperty(ctx, CERT_KEY_CONTEXT_PROP_ID, CERT_STORE_NO_CRYPT_RELEASE_FLAG, (&kc as *const KeyContext).cast()) };
    if ok == 0 {
        cng::free_context(ctx);
        return Err(SignError::Key("the key cannot be attached to the certificate".into()));
    }
    for c in chain {
        let mut x: *const cng::CertContext = std::ptr::null();
        // SAFETY: as above.
        if unsafe { cng::CertAddEncodedCertificateToStore(store.0, cng::ENCODING, c.as_ptr(), c.len() as u32, cng::CERT_STORE_ADD_ALWAYS, &mut x) } != 0 {
            cng::free_context(x);
        }
    }
    let pw = cng::wide(password);
    let flags = EXPORT_PRIVATE_KEYS | REPORT_NOT_ABLE_TO_EXPORT_PRIVATE_KEY | REPORT_NO_PRIVATE_KEY;
    let mut blob = Blob { len: 0, data: null_mut() };
    // SAFETY: size query, then the export into a buffer of that size.
    let out = unsafe {
        if cng::PFXExportCertStoreEx(store.0, &mut blob, pw.as_ptr(), null_mut(), flags) == 0 {
            Err(cng::last_error())
        } else {
            let mut buf = vec![0u8; blob.len as usize];
            blob.data = buf.as_mut_ptr();
            if cng::PFXExportCertStoreEx(store.0, &mut blob, pw.as_ptr(), null_mut(), flags) == 0 {
                Err(cng::last_error())
            } else {
                buf.truncate(blob.len as usize);
                Ok(buf)
            }
        }
    };
    // The key stays the caller's: detach it before the context goes.
    // SAFETY: removing the property of our context.
    unsafe { cng::CertSetCertificateContextProperty(ctx, CERT_KEY_CONTEXT_PROP_ID, CERT_STORE_NO_CRYPT_RELEASE_FLAG, std::ptr::null()) };
    cng::free_context(ctx);
    drop(store);
    out.map_err(|e| SignError::Key(format!("the PKCS #12 export failed (0x{e:08X})")))
}
