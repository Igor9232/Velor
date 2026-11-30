//! CMS SignedData (RFC 5652) as PAdES baseline signatures need it (ETSI EN
//! 319 122-1 CAdES, detached): DER throughout, one signer identified by
//! issuer and serial number, the signed attributes content-type,
//! message-digest and signing-certificate-v2 (ESSCertIDv2 with the issuer
//! and serial), no signing-time attribute for PAdES (the time is the
//! signature dictionary's `/M`), the signer's certificate and chain
//! embedded, and optionally an RFC 3161 signature time-stamp as an unsigned
//! attribute.

use crate::asn1;
use crate::crypto::DigestAlg;
use crate::der::{self, alg, alg_null, explicit, octets, oid, seq, set_of, small, tlv};
use crate::x509::Cert;
use crate::Error;

pub const OID_DATA: &str = "1.2.840.113549.1.7.1";
pub const OID_SIGNED_DATA: &str = "1.2.840.113549.1.7.2";
pub const OID_CONTENT_TYPE: &str = "1.2.840.113549.1.9.3";
pub const OID_MESSAGE_DIGEST: &str = "1.2.840.113549.1.9.4";
pub const OID_SIGNING_TIME: &str = "1.2.840.113549.1.9.5";
pub const OID_SIGNING_CERT_V2: &str = "1.2.840.113549.1.9.16.2.47";
pub const OID_TIMESTAMP_TOKEN: &str = "1.2.840.113549.1.9.16.2.14";

/// What the key is, read from the certificate's SubjectPublicKeyInfo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyType {
    Rsa { bits: usize },
    EcP256,
    EcP384,
    EcP521,
}

impl KeyType {
    /// Of a SubjectPublicKeyInfo (a whole element).
    pub fn of_spki(spki: &[u8]) -> Result<KeyType, Error> {
        let s = asn1::first(spki)?;
        let mut r = s.reader();
        let a = r.expect(asn1::SEQUENCE)?;
        let mut ar = a.reader();
        let algo = ar.expect(asn1::OID)?.oid()?;
        let params = if ar.is_empty() { None } else { Some(ar.next()?) };
        let key = r.expect(asn1::BIT_STRING)?.bits()?;
        match algo.as_str() {
            "1.2.840.113549.1.1.1" | "1.2.840.113549.1.1.10" => {
                let k = asn1::first(key)?;
                let n = k.reader().expect(asn1::INTEGER)?.value;
                let n: &[u8] = match n.iter().position(|&b| b != 0) {
                    Some(i) => &n[i..],
                    None => return Err(Error::Malformed("RSA modulus")),
                };
                let bits = n.len() * 8 - n[0].leading_zeros() as usize;
                Ok(KeyType::Rsa { bits })
            }
            "1.2.840.10045.2.1" => match params.and_then(|p| p.oid().ok()).as_deref() {
                Some("1.2.840.10045.3.1.7") => Ok(KeyType::EcP256),
                Some("1.3.132.0.34") => Ok(KeyType::EcP384),
                Some("1.3.132.0.35") => Ok(KeyType::EcP521),
                other => Err(Error::Unsupported(format!("elliptic curve {}", other.unwrap_or("(unnamed)")))),
            },
            other => Err(Error::Unsupported(format!("public key algorithm {other}"))),
        }
    }

    /// Of a certificate.
    pub fn of_cert(cert: &[u8]) -> Result<KeyType, Error> {
        KeyType::of_spki(Cert::parse(cert)?.spki)
    }

    pub fn is_rsa(self) -> bool {
        matches!(self, KeyType::Rsa { .. })
    }

    /// Size of a signature value in bytes (ECDSA: the DER form at most).
    pub fn signature_len(self) -> usize {
        match self {
            KeyType::Rsa { bits } => bits.div_ceil(8),
            KeyType::EcP256 => 72,
            KeyType::EcP384 => 104,
            KeyType::EcP521 => 139,
        }
    }

    /// Bytes of each of r and s (ECDSA).
    pub fn ec_field_len(self) -> usize {
        match self {
            KeyType::EcP256 => 32,
            KeyType::EcP384 => 48,
            KeyType::EcP521 => 66,
            KeyType::Rsa { .. } => 0,
        }
    }
}

/// How the signature value is computed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignScheme {
    /// RSASSA-PKCS1-v1_5.
    RsaPkcs1,
    /// RSASSA-PSS, MGF1 with the same digest, salt as long as the digest.
    RsaPss,
    /// ECDSA; the value is the DER `ECDSA-Sig-Value`.
    Ecdsa,
}

impl SignScheme {
    /// The scheme for a key: ECDSA for EC keys, else PKCS #1 v1.5 or PSS.
    pub fn for_key(key: KeyType, pss: bool) -> SignScheme {
        match key {
            KeyType::Rsa { .. } if pss => SignScheme::RsaPss,
            KeyType::Rsa { .. } => SignScheme::RsaPkcs1,
            _ => SignScheme::Ecdsa,
        }
    }
}

/// The digest's AlgorithmIdentifier (parameters absent, RFC 5754).
pub fn digest_alg_id(d: DigestAlg) -> Vec<u8> {
    alg(d.oid())
}

/// Digest length in bytes.
pub fn digest_len(d: DigestAlg) -> usize {
    d.bits() / 8
}

/// The signature AlgorithmIdentifier for `scheme` with `digest`.
pub fn signature_alg_id(scheme: SignScheme, digest: DigestAlg) -> Result<Vec<u8>, Error> {
    let unsupported = || Error::Unsupported(format!("{} for signing", digest.name()));
    Ok(match scheme {
        SignScheme::RsaPkcs1 => alg_null(match digest {
            DigestAlg::Sha256 => "1.2.840.113549.1.1.11",
            DigestAlg::Sha384 => "1.2.840.113549.1.1.12",
            DigestAlg::Sha512 => "1.2.840.113549.1.1.13",
            _ => return Err(unsupported()),
        }),
        SignScheme::RsaPss => {
            if !matches!(digest, DigestAlg::Sha256 | DigestAlg::Sha384 | DigestAlg::Sha512) {
                return Err(unsupported());
            }
            let hash = alg_null(digest.oid());
            let params = seq(&[
                &explicit(0, &hash),
                &explicit(1, &seq(&[&oid("1.2.840.113549.1.1.8"), &hash])),
                &explicit(2, &small(digest_len(digest) as u64)),
            ]);
            seq(&[&oid("1.2.840.113549.1.1.10"), &params])
        }
        SignScheme::Ecdsa => alg(match digest {
            DigestAlg::Sha256 => "1.2.840.10045.4.3.2",
            DigestAlg::Sha384 => "1.2.840.10045.4.3.3",
            DigestAlg::Sha512 => "1.2.840.10045.4.3.4",
            _ => return Err(unsupported()),
        }),
    })
}

/// An Attribute with one value.
pub fn attribute(o: &str, value: &[u8]) -> Vec<u8> {
    seq(&[&oid(o), &set_of(&[value])])
}

/// The issuer and serial number of a certificate: (issuer Name element,
/// serialNumber INTEGER element).
fn issuer_serial(cert: &[u8]) -> Result<(Vec<u8>, Vec<u8>), Error> {
    let c = Cert::parse(cert)?;
    Ok((c.issuer.to_vec(), tlv(asn1::INTEGER, c.serial)))
}

/// signing-certificate-v2 (RFC 5035): the certificate's hash with `digest`
/// (the algorithm omitted for SHA-256, its DEFAULT) and its issuer and
/// serial number.
pub fn signing_certificate_v2(cert: &[u8], digest: DigestAlg) -> Result<Vec<u8>, Error> {
    let (issuer, serial) = issuer_serial(cert)?;
    // IssuerSerial ::= SEQUENCE { issuer GeneralNames, serialNumber }
    // GeneralNames ::= SEQUENCE OF GeneralName; directoryName [4] Name (explicit: Name is a CHOICE).
    let issuer_serial = seq(&[&seq(&[&tlv(asn1::ctx(4), &issuer)]), &serial]);
    let hash = octets(&digest.digest(&[cert]));
    let id = if digest == DigestAlg::Sha256 { seq(&[&hash, &issuer_serial]) } else { seq(&[&digest_alg_id(digest), &hash, &issuer_serial]) };
    Ok(seq(&[&seq(&[&id])]))
}

/// The signed attributes as the DER SET OF that is signed (tag 0x31).
/// `signing_time`: only for `adbe.pkcs7.detached` (PAdES forbids it).
pub fn signed_attributes(message_digest: &[u8], cert: &[u8], digest: DigestAlg, signing_time: Option<i64>) -> Result<Vec<u8>, Error> {
    let mut attrs = vec![
        attribute(OID_CONTENT_TYPE, &oid(OID_DATA)),
        attribute(OID_MESSAGE_DIGEST, &octets(message_digest)),
        attribute(OID_SIGNING_CERT_V2, &signing_certificate_v2(cert, digest)?),
    ];
    if let Some(t) = signing_time {
        // UTCTime for 1950..2049, as RFC 5652 11.3 wants.
        let v = if (-631_152_000..2_524_608_000).contains(&t) { der::utc_time(t) } else { der::generalized_time(t) };
        attrs.push(attribute(OID_SIGNING_TIME, &v));
    }
    let refs: Vec<&[u8]> = attrs.iter().map(|a| a.as_slice()).collect();
    Ok(set_of(&refs))
}

/// The parts of one signature to assemble.
pub struct Parts<'a> {
    pub cert: &'a [u8],
    /// Further certificates (the chain), embedded after the signer's.
    pub chain: &'a [Vec<u8>],
    pub digest: DigestAlg,
    pub scheme: SignScheme,
    /// [`signed_attributes`] output (SET tag).
    pub signed_attrs: &'a [u8],
    pub signature: &'a [u8],
    /// An RFC 3161 time-stamp token (ContentInfo) over `signature`.
    pub timestamp_token: Option<&'a [u8]>,
}

/// ContentInfo(SignedData), detached (no encapsulated content).
pub fn signed_data(p: &Parts<'_>) -> Result<Vec<u8>, Error> {
    let (issuer, serial) = issuer_serial(p.cert)?;
    let sid = seq(&[&issuer, &serial]);
    let digest_alg = digest_alg_id(p.digest);
    let mut signed_attrs = p.signed_attrs.to_vec();
    if signed_attrs.first() != Some(&asn1::SET) {
        return Err(Error::Malformed("signed attributes"));
    }
    signed_attrs[0] = asn1::ctx(0);
    let unsigned = match p.timestamp_token {
        Some(t) => tlv(asn1::ctx(1), &attribute(OID_TIMESTAMP_TOKEN, t)),
        None => Vec::new(),
    };
    let signer_info = seq(&[
        &small(1),
        &sid,
        &digest_alg,
        &signed_attrs,
        &signature_alg_id(p.scheme, p.digest)?,
        &octets(p.signature),
        &unsigned,
    ]);
    // CertificateSet is a SET OF: DER order, duplicates dropped.
    let mut certs: Vec<&[u8]> = vec![p.cert];
    for c in p.chain {
        if !certs.contains(&c.as_slice()) {
            certs.push(c);
        }
    }
    let cert_set = {
        let mut v = certs.clone();
        v.sort();
        tlv(asn1::ctx(0), &v.concat())
    };
    let sd = seq(&[&small(1), &set_of(&[&digest_alg]), &seq(&[&oid(OID_DATA)]), &cert_set, &set_of(&[&signer_info])]);
    Ok(seq(&[&oid(OID_SIGNED_DATA), &explicit(0, &sd)]))
}

/// An upper bound of the size of [`signed_data`] for these certificates and
/// key, without a time-stamp token.
pub fn estimate(cert: &[u8], chain: &[Vec<u8>], key: KeyType) -> usize {
    let certs: usize = cert.len() + chain.iter().map(|c| c.len()).sum::<usize>();
    // Issuer name twice (sid, ESSCertIDv2), attributes, algorithm
    // identifiers and headers: well under 1 KB plus the names.
    let issuer = Cert::parse(cert).map(|c| c.issuer.len()).unwrap_or(512);
    certs + key.signature_len() + 2 * issuer + 900
}

/// DER `ECDSA-Sig-Value` from the raw `r || s` form CNG produces.
pub fn ecdsa_raw_to_der(raw: &[u8]) -> Result<Vec<u8>, Error> {
    if raw.is_empty() || raw.len() % 2 != 0 {
        return Err(Error::Malformed("ECDSA signature"));
    }
    let (r, s) = raw.split_at(raw.len() / 2);
    Ok(seq(&[&der::uint(r), &der::uint(s)]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ecdsa_conversion() {
        let raw = [[0x80u8; 32], [0x01u8; 32]].concat();
        let d = ecdsa_raw_to_der(&raw).unwrap();
        let t = asn1::first(&d).unwrap();
        let mut r = t.reader();
        assert_eq!(r.next().unwrap().value.len(), 33, "a leading zero keeps r positive");
        assert_eq!(r.next().unwrap().value.len(), 32);
        let leading = [[0u8; 32], [0x7fu8; 32]].concat();
        let d = ecdsa_raw_to_der(&leading).unwrap();
        assert_eq!(asn1::first(&d).unwrap().reader().next().unwrap().value, [0], "zero is one octet");
    }

    #[test]
    fn algorithm_identifiers() {
        let a = signature_alg_id(SignScheme::RsaPss, DigestAlg::Sha384).unwrap();
        let t = asn1::first(&a).unwrap();
        assert_eq!(t.reader().next().unwrap().oid().unwrap(), "1.2.840.113549.1.1.10");
        assert!(signature_alg_id(SignScheme::Ecdsa, DigestAlg::Sha1).is_err());
    }
}
