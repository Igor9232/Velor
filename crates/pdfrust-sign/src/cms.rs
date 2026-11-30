//! CMS SignedData (RFC 5652) as PDF signatures and RFC 3161 time-stamp
//! tokens use it: parsing and verification of one signer.

use crate::asn1::{self, Tlv};
use crate::crypto::{self, DigestAlg};
use crate::x509::{AlgId, Cert};
use crate::{Algorithm, Error, Integrity};

pub const OID_SIGNED_DATA: &str = "1.2.840.113549.1.7.2";
pub const OID_TST_INFO: &str = "1.2.840.113549.1.9.16.1.4";
const OID_CONTENT_TYPE: &str = "1.2.840.113549.1.9.3";
const OID_MESSAGE_DIGEST: &str = "1.2.840.113549.1.9.4";
const OID_SIGNING_TIME: &str = "1.2.840.113549.1.9.5";
const OID_SIGNING_CERT: &str = "1.2.840.113549.1.9.16.2.12";
const OID_SIGNING_CERT_V2: &str = "1.2.840.113549.1.9.16.2.47";
pub const OID_TIMESTAMP_TOKEN: &str = "1.2.840.113549.1.9.16.2.14";

pub struct SignedData<'a> {
    pub econtent_type: String,
    /// The encapsulated content, when the signature carries it.
    pub econtent: Option<Vec<u8>>,
    /// The embedded certificates, whole elements.
    pub certs: Vec<&'a [u8]>,
    pub signers: Vec<SignerInfo<'a>>,
}

pub enum Sid<'a> {
    IssuerSerial { issuer: &'a [u8], serial: &'a [u8] },
    KeyId(&'a [u8]),
}

pub struct SignerInfo<'a> {
    pub sid: Sid<'a>,
    pub digest_alg: AlgId<'a>,
    /// The `[0]` element of the signed attributes, as encoded.
    pub signed_attrs: Option<Tlv<'a>>,
    pub sig_alg: AlgId<'a>,
    pub signature: &'a [u8],
    pub unsigned_attrs: Option<Tlv<'a>>,
}

/// Parse a ContentInfo holding SignedData (anything after it is ignored).
pub fn parse(der: &[u8]) -> Result<SignedData<'_>, Error> {
    let ci = asn1::first(der)?;
    let mut r = ci.reader();
    let ct = r.expect(asn1::OID)?.oid()?;
    if ct != OID_SIGNED_DATA {
        return Err(Error::Unsupported(format!("content type {ct}")));
    }
    let explicit = r.expect(asn1::ctx(0))?;
    let sd = asn1::first(explicit.value)?;
    let mut s = sd.reader();
    s.expect(asn1::INTEGER)?; // version
    s.expect(asn1::SET)?; // digestAlgorithms
    let eci = s.expect(asn1::SEQUENCE)?;
    let mut e = eci.reader();
    let econtent_type = e.expect(asn1::OID)?.oid()?;
    let econtent = match e.optional(asn1::ctx(0))? {
        Some(x) => Some(asn1::first(x.value)?.octets()?),
        None => None,
    };
    let mut certs = Vec::new();
    if let Some(c) = s.optional(asn1::ctx(0))? {
        let mut cr = c.reader();
        while !cr.is_empty() {
            let cert = cr.next()?;
            // Only plain certificates (not attribute or other certificates).
            if cert.tag == asn1::SEQUENCE {
                certs.push(cert.raw);
            }
        }
    }
    s.optional(asn1::ctx(1))?; // crls
    let set = s.expect(asn1::SET)?;
    let mut signers = Vec::new();
    let mut sr = set.reader();
    while !sr.is_empty() {
        signers.push(signer_info(&sr.next()?)?);
    }
    Ok(SignedData { econtent_type, econtent, certs, signers })
}

fn signer_info<'a>(t: &Tlv<'a>) -> Result<SignerInfo<'a>, Error> {
    let mut r = t.reader();
    r.expect(asn1::INTEGER)?;
    let sid_t = r.next()?;
    let sid = if sid_t.tag == asn1::SEQUENCE {
        let mut x = sid_t.reader();
        let issuer = x.expect(asn1::SEQUENCE)?.raw;
        let serial = x.expect(asn1::INTEGER)?.value;
        Sid::IssuerSerial { issuer, serial }
    } else if sid_t.tag == asn1::ctx_prim(0) {
        Sid::KeyId(sid_t.value)
    } else {
        return Err(Error::Malformed("bad signer identifier"));
    };
    let digest_alg = AlgId::parse(&r.next()?)?;
    let signed_attrs = r.optional(asn1::ctx(0))?;
    let sig_alg = AlgId::parse(&r.next()?)?;
    let signature = r.expect(asn1::OCTET_STRING)?.value;
    let unsigned_attrs = r.optional(asn1::ctx(1))?;
    Ok(SignerInfo { sid, digest_alg, signed_attrs, sig_alg, signature, unsigned_attrs })
}

/// The attributes of an attribute set: (type, first value).
pub fn attributes<'a>(set: &Tlv<'a>) -> Vec<(String, Tlv<'a>)> {
    let mut out = Vec::new();
    let mut r = set.reader();
    while let Ok(attr) = r.next() {
        let mut a = attr.reader();
        let (Ok(oid), Ok(values)) = (a.next().and_then(|o| o.oid()), a.expect(asn1::SET)) else { continue };
        if let Ok(v) = values.reader().next() {
            out.push((oid, v));
        }
    }
    out
}

fn same_serial(a: &[u8], b: &[u8]) -> bool {
    let strip = |s: &[u8]| -> Vec<u8> { s.iter().copied().skip_while(|&x| x == 0).collect() };
    strip(a) == strip(b)
}

/// The result of verifying one signer.
pub struct Verified {
    pub integrity: Integrity,
    pub signer_index: Option<usize>,
    pub algorithm: Option<Algorithm>,
    pub signing_time: Option<i64>,
    /// The encoded RFC 3161 token of the unsigned attributes.
    pub timestamp_token: Option<Vec<u8>>,
}

impl Verified {
    fn failed(integrity: Integrity) -> Self {
        Self { integrity, signer_index: None, algorithm: None, signing_time: None, timestamp_token: None }
    }
}

/// How the content of a signature is given.
pub enum Content<'a> {
    /// Detached: the digest of the signed data, with the digest algorithm it
    /// was computed with (computed on demand for the signer's algorithm).
    Detached(&'a dyn Fn(DigestAlg) -> Vec<u8>),
    /// The encapsulated content of the SignedData itself (adbe.pkcs7.sha1,
    /// time-stamp tokens).
    Encapsulated,
}

/// Verify the first signer of `sd` over `content`.
pub fn verify(sd: &SignedData<'_>, content: Content<'_>) -> Verified {
    let Some(si) = sd.signers.first() else {
        return Verified::failed(Integrity::Malformed("no signer".into()));
    };
    let digest = match crypto::digest_of(&si.digest_alg) {
        Ok(d) => d,
        Err(e) => return Verified::failed(Integrity::Unsupported(e.to_string())),
    };
    let content_digest = match &content {
        Content::Detached(f) => f(digest),
        Content::Encapsulated => match &sd.econtent {
            Some(c) => digest.digest(&[c]),
            None => return Verified::failed(Integrity::Malformed("no content".into())),
        },
    };

    // The signer's certificate.
    let parsed: Vec<Option<Cert>> = sd.certs.iter().map(|c| Cert::parse(c).ok()).collect();
    let signer_index = parsed.iter().position(|c| {
        c.as_ref().is_some_and(|c| match &si.sid {
            Sid::IssuerSerial { issuer, serial } => c.issuer == *issuer && same_serial(c.serial, serial),
            Sid::KeyId(k) => c.subject_key_id == Some(*k),
        })
    });

    // Signed attributes.
    let mut signing_time = None;
    let mut attr_list: Option<Vec<(String, Tlv<'_>)>> = None;
    let message: Vec<u8> = match &si.signed_attrs {
        Some(attrs) => {
            let list = attributes(attrs);
            let md = list.iter().find(|(o, _)| o == OID_MESSAGE_DIGEST).map(|(_, v)| v.value);
            match md {
                Some(md) if md == content_digest.as_slice() => {}
                Some(_) => return Verified { signer_index, ..Verified::failed(Integrity::DigestMismatch) },
                None => return Verified::failed(Integrity::Malformed("no message digest".into())),
            }
            if let Some((_, ct)) = list.iter().find(|(o, _)| o == OID_CONTENT_TYPE) {
                if ct.oid().ok().as_deref() != Some(sd.econtent_type.as_str()) {
                    return Verified::failed(Integrity::Malformed("content type attribute does not match".into()));
                }
            }
            signing_time = list.iter().find(|(o, _)| o == OID_SIGNING_TIME).and_then(|(_, v)| asn1::time(v).ok());
            if let Some(i) = signer_index {
                if !signing_cert_matches(&list, sd.certs[i]) {
                    return Verified { signer_index, ..Verified::failed(Integrity::CertificateMismatch) };
                }
            }
            attr_list = Some(list);
            // The signature is over the DER encoding of the SET OF, i.e.
            // the [0] element with the SET tag.
            let mut m = attrs.raw.to_vec();
            m[0] = asn1::SET;
            m
        }
        // Without signed attributes the signature is over the content.
        None => match (&content, &sd.econtent) {
            (Content::Encapsulated, Some(c)) => c.clone(),
            _ => return Verified::failed(Integrity::Unsupported("a detached signature without signed attributes".into())),
        },
    };

    // The identified signer; if the signature does not say which certificate
    // is the signer's in a way that matches, any embedded certificate whose
    // key verifies it.
    let candidates: Vec<usize> = match signer_index {
        Some(i) => vec![i],
        None => (0..parsed.len()).collect(),
    };
    let mut problem = None;
    let mut tried = false;
    let mut cert_mismatch = false;
    for i in candidates {
        let Some(c) = &parsed[i] else { continue };
        match crypto::verify(c.spki, &si.sig_alg, digest, &message, si.signature) {
            Ok(Ok(mut alg)) => {
                // The signer was found by its key, not by the identifier
                // (which is unsigned): the signed signing-certificate
                // attribute must still name this certificate.
                if signer_index.is_none() && attr_list.as_ref().is_some_and(|l| !signing_cert_matches(l, sd.certs[i])) {
                    cert_mismatch = true;
                    continue;
                }
                // The content digest is as much part of the signature as
                // the hash of the signature algorithm: report the weaker.
                alg.digest = alg.digest.weaker(digest);
                let timestamp_token = si.unsigned_attrs.as_ref().and_then(|u| {
                    attributes(u).into_iter().find(|(o, _)| o == OID_TIMESTAMP_TOKEN).map(|(_, v)| v.raw.to_vec())
                });
                return Verified {
                    integrity: Integrity::Valid,
                    signer_index: Some(i),
                    algorithm: Some(alg),
                    signing_time,
                    timestamp_token,
                };
            }
            Ok(Err(())) => tried = true,
            Err(e) => problem = problem.or(Some(e)),
        }
    }
    let integrity = match (tried, problem) {
        _ if cert_mismatch => Integrity::CertificateMismatch,
        (true, _) => Integrity::BadSignature,
        (false, Some(Error::Unsupported(e))) => Integrity::Unsupported(e),
        (false, Some(Error::Malformed(e))) => Integrity::Malformed(e.into()),
        (false, None) => Integrity::SignerNotFound,
    };
    Verified { integrity, signer_index, algorithm: None, signing_time, timestamp_token: None }
}

/// ESS signing-certificate(-v2): if present, the first certificate hash must
/// be the signer's certificate. An attribute that cannot be read fails (it
/// is signed, so the signer wrote it that way).
fn signing_cert_matches(attrs: &[(String, Tlv<'_>)], cert: &[u8]) -> bool {
    let check = |v: &Tlv<'_>, v2: bool| -> Option<bool> {
        // SigningCertificate(V2) ::= SEQUENCE { certs SEQUENCE OF ESSCertID(v2), ... }
        let certs = v.reader().next().ok()?;
        let id = certs.reader().next().ok()?;
        let mut r = id.reader();
        let mut digest = DigestAlg::Sha1;
        if v2 {
            digest = DigestAlg::Sha256;
            if r.peek_tag() == Some(asn1::SEQUENCE) {
                digest = crypto::digest_of(&AlgId::parse(&r.next().ok()?).ok()?).ok()?;
            }
        }
        let hash = r.expect(asn1::OCTET_STRING).ok()?.value;
        Some(hash == digest.digest(&[cert]).as_slice())
    };
    for (oid, v) in attrs {
        let r = match oid.as_str() {
            OID_SIGNING_CERT_V2 => check(v, true),
            OID_SIGNING_CERT => check(v, false),
            _ => continue,
        };
        if r != Some(true) {
            return false;
        }
    }
    true
}

/// TSTInfo of a time-stamp token: (digest algorithm, hashed message, genTime).
pub fn tst_info(econtent: &[u8]) -> Result<(DigestAlg, Vec<u8>, i64), Error> {
    let t = asn1::first(econtent)?;
    let mut r = t.reader();
    r.expect(asn1::INTEGER)?; // version
    r.expect(asn1::OID)?; // policy
    let imprint = r.expect(asn1::SEQUENCE)?;
    let mut i = imprint.reader();
    let alg = crypto::digest_of(&AlgId::parse(&i.next()?)?)?;
    let hashed = i.expect(asn1::OCTET_STRING)?.value.to_vec();
    r.expect(asn1::INTEGER)?; // serialNumber
    let gen = r.expect(asn1::GENERALIZED_TIME)?;
    Ok((alg, hashed, asn1::time(&gen)?))
}
