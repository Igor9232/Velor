//! Digests and signature verification (RustCrypto).

use rsa::traits::PublicKeyParts;
use rsa::{BigUint, Pkcs1v15Sign, Pss, RsaPublicKey};
use sha1::Sha1;
use sha2::{Digest, Sha224, Sha256, Sha384, Sha512};

use crate::asn1::{self, Tlv};
use crate::x509::AlgId;
use crate::{Algorithm, Error};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestAlg {
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}

/// How the signature value was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    RsaPkcs1,
    RsaPss,
    EcdsaP256,
    EcdsaP384,
}

impl DigestAlg {
    pub fn from_oid(oid: &str) -> Option<Self> {
        Some(match oid {
            "1.3.14.3.2.26" => DigestAlg::Sha1,
            "2.16.840.1.101.3.4.2.4" => DigestAlg::Sha224,
            "2.16.840.1.101.3.4.2.1" => DigestAlg::Sha256,
            "2.16.840.1.101.3.4.2.2" => DigestAlg::Sha384,
            "2.16.840.1.101.3.4.2.3" => DigestAlg::Sha512,
            _ => return None,
        })
    }

    pub fn oid(self) -> &'static str {
        match self {
            DigestAlg::Sha1 => "1.3.14.3.2.26",
            DigestAlg::Sha224 => "2.16.840.1.101.3.4.2.4",
            DigestAlg::Sha256 => "2.16.840.1.101.3.4.2.1",
            DigestAlg::Sha384 => "2.16.840.1.101.3.4.2.2",
            DigestAlg::Sha512 => "2.16.840.1.101.3.4.2.3",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            DigestAlg::Sha1 => "SHA-1",
            DigestAlg::Sha224 => "SHA-224",
            DigestAlg::Sha256 => "SHA-256",
            DigestAlg::Sha384 => "SHA-384",
            DigestAlg::Sha512 => "SHA-512",
        }
    }

    /// Output size in bits (the order of strength).
    pub fn bits(self) -> usize {
        match self {
            DigestAlg::Sha1 => 160,
            DigestAlg::Sha224 => 224,
            DigestAlg::Sha256 => 256,
            DigestAlg::Sha384 => 384,
            DigestAlg::Sha512 => 512,
        }
    }

    /// Broken for signatures (collisions): SHA-1. (MD5 is not accepted at all.)
    pub fn is_weak(self) -> bool {
        self == DigestAlg::Sha1
    }

    /// The weaker of two digests.
    pub fn weaker(self, other: DigestAlg) -> DigestAlg {
        if other.bits() < self.bits() {
            other
        } else {
            self
        }
    }

    /// Digest of the concatenation of `parts`.
    pub fn digest(self, parts: &[&[u8]]) -> Vec<u8> {
        fn run<D: Digest>(parts: &[&[u8]]) -> Vec<u8> {
            let mut h = D::new();
            for p in parts {
                // In pieces, so a memory-mapped file is read in order.
                for chunk in p.chunks(1 << 20) {
                    h.update(chunk);
                }
            }
            h.finalize().to_vec()
        }
        match self {
            DigestAlg::Sha1 => run::<Sha1>(parts),
            DigestAlg::Sha224 => run::<Sha224>(parts),
            DigestAlg::Sha256 => run::<Sha256>(parts),
            DigestAlg::Sha384 => run::<Sha384>(parts),
            DigestAlg::Sha512 => run::<Sha512>(parts),
        }
    }
}

/// The digest an algorithm identifier names, if any.
pub fn digest_of(alg: &AlgId<'_>) -> Result<DigestAlg, Error> {
    let oid = alg.dotted();
    DigestAlg::from_oid(&oid).ok_or_else(|| Error::Unsupported(format!("digest algorithm {oid}")))
}

/// Verify `signature` over `message` with the key of `spki` (a whole
/// SubjectPublicKeyInfo element). `sig_alg` is the signature algorithm
/// identifier; `default_digest` is used when it does not name a digest
/// (`rsaEncryption`, `id-ecPublicKey`). Returns the algorithms on success.
pub fn verify(spki: &[u8], sig_alg: &AlgId<'_>, default_digest: DigestAlg, message: &[u8], signature: &[u8]) -> Result<Result<Algorithm, ()>, Error> {
    let oid = sig_alg.dotted();
    let (family, digest) = match oid.as_str() {
        "1.2.840.113549.1.1.1" => ("rsa", default_digest),
        "1.2.840.113549.1.1.5" => ("rsa", DigestAlg::Sha1),
        "1.2.840.113549.1.1.14" => ("rsa", DigestAlg::Sha224),
        "1.2.840.113549.1.1.11" => ("rsa", DigestAlg::Sha256),
        "1.2.840.113549.1.1.12" => ("rsa", DigestAlg::Sha384),
        "1.2.840.113549.1.1.13" => ("rsa", DigestAlg::Sha512),
        "1.2.840.113549.1.1.10" => ("pss", default_digest),
        "1.2.840.10045.2.1" => ("ecdsa", default_digest),
        "1.2.840.10045.4.1" => ("ecdsa", DigestAlg::Sha1),
        "1.2.840.10045.4.3.1" => ("ecdsa", DigestAlg::Sha224),
        "1.2.840.10045.4.3.2" => ("ecdsa", DigestAlg::Sha256),
        "1.2.840.10045.4.3.3" => ("ecdsa", DigestAlg::Sha384),
        "1.2.840.10045.4.3.4" => ("ecdsa", DigestAlg::Sha512),
        _ => return Err(Error::Unsupported(format!("signature algorithm {oid}"))),
    };
    let key = Key::parse(spki)?;
    match (family, key) {
        ("rsa", Key::Rsa(k)) => {
            let hashed = digest.digest(&[message]);
            let ok = k.verify(pkcs1(digest), &hashed, signature).is_ok();
            Ok(if ok { Ok(Algorithm { digest, scheme: Scheme::RsaPkcs1, key_bits: k.size() * 8 }) } else { Err(()) })
        }
        ("pss", Key::Rsa(k)) => {
            let (digest, salt) = pss_params(sig_alg.params)?;
            let hashed = digest.digest(&[message]);
            let ok = k.verify(pss(digest, salt), &hashed, signature).is_ok();
            Ok(if ok { Ok(Algorithm { digest, scheme: Scheme::RsaPss, key_bits: k.size() * 8 }) } else { Err(()) })
        }
        ("ecdsa", Key::P256(k)) => {
            use p256::ecdsa::signature::hazmat::PrehashVerifier;
            let hashed = digest.digest(&[message]);
            let ok = p256::ecdsa::Signature::from_der(signature)
                .or_else(|_| p256::ecdsa::Signature::from_slice(signature))
                .is_ok_and(|s| k.verify_prehash(&hashed, &s).is_ok());
            Ok(if ok { Ok(Algorithm { digest, scheme: Scheme::EcdsaP256, key_bits: 256 }) } else { Err(()) })
        }
        ("ecdsa", Key::P384(k)) => {
            use p384::ecdsa::signature::hazmat::PrehashVerifier;
            let hashed = digest.digest(&[message]);
            let ok = p384::ecdsa::Signature::from_der(signature)
                .or_else(|_| p384::ecdsa::Signature::from_slice(signature))
                .is_ok_and(|s| k.verify_prehash(&hashed, &s).is_ok());
            Ok(if ok { Ok(Algorithm { digest, scheme: Scheme::EcdsaP384, key_bits: 384 }) } else { Err(()) })
        }
        _ => Err(Error::Unsupported("the key does not match the signature algorithm".into())),
    }
}

fn pkcs1(d: DigestAlg) -> Pkcs1v15Sign {
    match d {
        DigestAlg::Sha1 => Pkcs1v15Sign::new::<Sha1>(),
        DigestAlg::Sha224 => Pkcs1v15Sign::new::<Sha224>(),
        DigestAlg::Sha256 => Pkcs1v15Sign::new::<Sha256>(),
        DigestAlg::Sha384 => Pkcs1v15Sign::new::<Sha384>(),
        DigestAlg::Sha512 => Pkcs1v15Sign::new::<Sha512>(),
    }
}

fn pss(d: DigestAlg, salt: usize) -> Pss {
    match d {
        DigestAlg::Sha1 => Pss::new_with_salt::<Sha1>(salt),
        DigestAlg::Sha224 => Pss::new_with_salt::<Sha224>(salt),
        DigestAlg::Sha256 => Pss::new_with_salt::<Sha256>(salt),
        DigestAlg::Sha384 => Pss::new_with_salt::<Sha384>(salt),
        DigestAlg::Sha512 => Pss::new_with_salt::<Sha512>(salt),
    }
}

/// RSASSA-PSS-params: the digest and the salt length (MGF1 with the same
/// digest is the only mask generation supported).
fn pss_params(params: Option<Tlv<'_>>) -> Result<(DigestAlg, usize), Error> {
    let mut digest = DigestAlg::Sha1;
    let mut salt = 20usize;
    let Some(p) = params.filter(|p| p.tag == asn1::SEQUENCE) else { return Ok((digest, salt)) };
    let mut r = p.reader();
    let mut mgf_digest = None;
    while !r.is_empty() {
        let f = r.next()?;
        let inner = asn1::first(f.value)?;
        match f.tag {
            t if t == asn1::ctx(0) => digest = digest_of(&AlgId::parse(&inner)?)?,
            t if t == asn1::ctx(1) => {
                let mgf = AlgId::parse(&inner)?;
                if mgf.dotted() != "1.2.840.113549.1.1.8" {
                    return Err(Error::Unsupported("PSS mask generation function".into()));
                }
                if let Some(h) = mgf.params {
                    mgf_digest = Some(digest_of(&AlgId::parse(&h)?)?);
                }
            }
            t if t == asn1::ctx(2) => salt = inner.small_uint()? as usize,
            _ => {}
        }
    }
    if mgf_digest.is_some_and(|m| m != digest) {
        return Err(Error::Unsupported("PSS with a different MGF1 digest".into()));
    }
    Ok((digest, salt))
}

/// Shorter RSA moduli are factorable or close to it.
const MIN_RSA_BITS: usize = 2048;

enum Key {
    Rsa(RsaPublicKey),
    P256(p256::ecdsa::VerifyingKey),
    P384(p384::ecdsa::VerifyingKey),
}

impl Key {
    fn parse(spki: &[u8]) -> Result<Self, Error> {
        let s = asn1::first(spki)?;
        let mut r = s.reader();
        let alg = AlgId::parse(&r.next()?)?;
        let key = r.expect(asn1::BIT_STRING)?.bits()?;
        match alg.dotted().as_str() {
            "1.2.840.113549.1.1.1" | "1.2.840.113549.1.1.10" => {
                // RSAPublicKey ::= SEQUENCE { modulus INTEGER, publicExponent INTEGER }
                let k = asn1::first(key)?;
                let mut kr = k.reader();
                let n = BigUint::from_bytes_be(kr.expect(asn1::INTEGER)?.value);
                let e = kr.expect(asn1::INTEGER)?.value;
                if n.bits() < MIN_RSA_BITS {
                    return Err(Error::Unsupported(format!("an RSA key of {} bits (at least {MIN_RSA_BITS} are needed)", n.bits())));
                }
                RsaPublicKey::new_with_max_size(n, BigUint::from_bytes_be(e), 16384)
                    .map(Key::Rsa)
                    .map_err(|_| Error::Malformed("bad RSA key"))
            }
            "1.2.840.10045.2.1" => {
                let curve = alg.params.and_then(|p| p.oid().ok()).unwrap_or_default();
                match curve.as_str() {
                    "1.2.840.10045.3.1.7" => p256::ecdsa::VerifyingKey::from_sec1_bytes(key)
                        .map(Key::P256)
                        .map_err(|_| Error::Malformed("bad P-256 key")),
                    "1.3.132.0.34" => p384::ecdsa::VerifyingKey::from_sec1_bytes(key)
                        .map(Key::P384)
                        .map_err(|_| Error::Malformed("bad P-384 key")),
                    other => Err(Error::Unsupported(format!("elliptic curve {other}"))),
                }
            }
            other => Err(Error::Unsupported(format!("public key algorithm {other}"))),
        }
    }
}
