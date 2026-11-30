//! Signed test documents, made from scratch: a test PKI (root, intermediate,
//! signers, a time-stamping authority), certificates and CMS SignedData
//! built by hand, and small PDFs with signature fields and incremental
//! updates. Shared by the tests and the `make-signed` example.

#![allow(dead_code)]

use std::sync::OnceLock;

use pdfrust_sign::asn1::{
    self, bit_string, explicit, generalized_time, null, octets, oid, seq, set_of, small, tlv, uint,
    utc_time, utf8,
};
use rsa::rand_core::{CryptoRng, RngCore};
use rsa::traits::PublicKeyParts;
use rsa::{Pkcs1v15Sign, Pss, RsaPrivateKey};
use sha2::{Digest, Sha256, Sha384};

/// Deterministic generator (splitmix64): test keys are the same every run.
pub struct TestRng(u64);

impl RngCore for TestRng {
    fn next_u32(&mut self) -> u32 {
        self.next_u64() as u32
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        for chunk in dest.chunks_mut(8) {
            let v = self.next_u64().to_le_bytes();
            chunk.copy_from_slice(&v[..chunk.len()]);
        }
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rsa::rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}

impl CryptoRng for TestRng {}

pub enum Key {
    Rsa(RsaPrivateKey),
    P256(p256::ecdsa::SigningKey),
    P384(p384::ecdsa::SigningKey),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Hash {
    Sha256,
    Sha384,
}

impl Hash {
    pub fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Hash::Sha256 => Sha256::digest(data).to_vec(),
            Hash::Sha384 => Sha384::digest(data).to_vec(),
        }
    }
    pub fn oid(self) -> &'static str {
        match self {
            Hash::Sha256 => "2.16.840.1.101.3.4.2.1",
            Hash::Sha384 => "2.16.840.1.101.3.4.2.2",
        }
    }
    pub fn alg_id(self) -> Vec<u8> {
        seq(&[&oid(self.oid())])
    }
}

impl Key {
    pub fn rsa(seed: u64, bits: usize) -> Key {
        Key::Rsa(RsaPrivateKey::new(&mut TestRng(seed), bits).expect("rsa key"))
    }
    pub fn p256(seed: u8) -> Key {
        let mut b = [seed; 32];
        b[0] = 1;
        Key::P256(p256::ecdsa::SigningKey::from_slice(&b).unwrap())
    }
    pub fn p384(seed: u8) -> Key {
        let mut b = [seed; 48];
        b[0] = 1;
        Key::P384(p384::ecdsa::SigningKey::from_slice(&b).unwrap())
    }

    pub fn spki(&self) -> Vec<u8> {
        match self {
            Key::Rsa(k) => {
                let pk = seq(&[&uint(&k.n().to_bytes_be()), &uint(&k.e().to_bytes_be())]);
                seq(&[
                    &seq(&[&oid("1.2.840.113549.1.1.1"), &null()]),
                    &bit_string(&pk),
                ])
            }
            Key::P256(k) => {
                let p = k.verifying_key().to_encoded_point(false);
                seq(&[
                    &seq(&[&oid("1.2.840.10045.2.1"), &oid("1.2.840.10045.3.1.7")]),
                    &bit_string(p.as_bytes()),
                ])
            }
            Key::P384(k) => {
                let p = k.verifying_key().to_encoded_point(false);
                seq(&[
                    &seq(&[&oid("1.2.840.10045.2.1"), &oid("1.3.132.0.34")]),
                    &bit_string(p.as_bytes()),
                ])
            }
        }
    }

    /// The signature algorithm identifier for `hash` (`pss`: RSASSA-PSS).
    pub fn alg_id(&self, hash: Hash, pss: bool) -> Vec<u8> {
        match self {
            Key::Rsa(_) if pss => {
                let params = seq(&[
                    &explicit(0, &hash.alg_id()),
                    &explicit(1, &seq(&[&oid("1.2.840.113549.1.1.8"), &hash.alg_id()])),
                    &explicit(2, &small(32)),
                ]);
                seq(&[&oid("1.2.840.113549.1.1.10"), &params])
            }
            Key::Rsa(_) => seq(&[
                &oid(if hash == Hash::Sha256 {
                    "1.2.840.113549.1.1.11"
                } else {
                    "1.2.840.113549.1.1.12"
                }),
                &null(),
            ]),
            _ => seq(&[&oid(if hash == Hash::Sha256 {
                "1.2.840.10045.4.3.2"
            } else {
                "1.2.840.10045.4.3.3"
            })]),
        }
    }

    pub fn sign(&self, hash: Hash, msg: &[u8], pss: bool) -> Vec<u8> {
        let h = hash.digest(msg);
        match self {
            Key::Rsa(k) if pss => {
                let scheme = if hash == Hash::Sha256 {
                    Pss::new_with_salt::<Sha256>(32)
                } else {
                    Pss::new_with_salt::<Sha384>(32)
                };
                k.sign_with_rng(&mut TestRng(7), scheme, &h).unwrap()
            }
            Key::Rsa(k) => {
                let scheme = if hash == Hash::Sha256 {
                    Pkcs1v15Sign::new::<Sha256>()
                } else {
                    Pkcs1v15Sign::new::<Sha384>()
                };
                k.sign(scheme, &h).unwrap()
            }
            Key::P256(k) => {
                use p256::ecdsa::signature::hazmat::PrehashSigner;
                let s: p256::ecdsa::Signature = k.sign_prehash(&h).unwrap();
                s.to_der().as_bytes().to_vec()
            }
            Key::P384(k) => {
                use p384::ecdsa::signature::hazmat::PrehashSigner;
                let s: p384::ecdsa::Signature = k.sign_prehash(&h).unwrap();
                s.to_der().as_bytes().to_vec()
            }
        }
    }

    pub fn hash(&self) -> Hash {
        match self {
            Key::P384(_) => Hash::Sha384,
            _ => Hash::Sha256,
        }
    }
}

/// A distinguished name: C=HR, O=org, CN=cn.
pub fn name(cn: &str, org: Option<&str>) -> Vec<u8> {
    let atv = |o: &str, v: &[u8]| set_of(&[&seq(&[&oid(o), v])]);
    let mut parts = vec![atv("2.5.4.6", &tlv(asn1::PRINTABLE_STRING, b"HR"))];
    if let Some(o) = org {
        parts.push(atv("2.5.4.10", &utf8(o)));
    }
    parts.push(atv("2.5.4.3", &utf8(cn)));
    let refs: Vec<&[u8]> = parts.iter().map(|p| p.as_slice()).collect();
    seq(&refs)
}

#[derive(Default)]
pub struct CertSpec<'a> {
    pub subject: Vec<u8>,
    pub serial: u64,
    pub not_before: i64,
    pub not_after: i64,
    pub ca: bool,
    pub qualified: bool,
    pub issuer: Option<(&'a Key, &'a [u8])>, // key, issuer certificate (None: self-signed)
    /// basicConstraints pathLenConstraint (with `ca`).
    pub path_len: Option<u64>,
    /// No keyUsage extension.
    pub omit_key_usage: bool,
    /// Further extensions (whole Extension elements, see [`ext`]).
    pub extra: Vec<Vec<u8>>,
}

/// An Extension element.
pub fn ext(o: &str, critical: bool, v: &[u8]) -> Vec<u8> {
    if critical {
        seq(&[&oid(o), &tlv(asn1::BOOLEAN, &[0xff]), &octets(v)])
    } else {
        seq(&[&oid(o), &octets(v)])
    }
}

/// An extendedKeyUsage extension with these purposes.
pub fn eku(critical: bool, purposes: &[&str]) -> Vec<u8> {
    let list: Vec<Vec<u8>> = purposes.iter().map(|p| oid(p)).collect();
    let refs: Vec<&[u8]> = list.iter().map(|p| p.as_slice()).collect();
    ext("2.5.29.37", critical, &seq(&refs))
}

fn key_id(spki: &[u8]) -> Vec<u8> {
    let t = asn1::first(spki).unwrap();
    let mut r = t.reader();
    r.next().unwrap();
    let bits = r.next().unwrap().bits().unwrap();
    sha1::Sha1::digest(bits).to_vec()
}

/// Subject and SubjectPublicKeyInfo of a certificate (for issuing).
fn subject_and_spki(cert: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let c = asn1::first(cert).unwrap();
    let tbs = c.reader().next().unwrap();
    let mut r = tbs.reader();
    r.next().unwrap(); // version
    r.next().unwrap(); // serial
    r.next().unwrap(); // algorithm
    r.next().unwrap(); // issuer
    r.next().unwrap(); // validity
    let subject = r.next().unwrap().raw.to_vec();
    let spki = r.next().unwrap().raw.to_vec();
    (subject, spki)
}

pub fn cert(spec: &CertSpec<'_>, key: &Key) -> Vec<u8> {
    let spki = key.spki();
    let (issuer_name, issuer_spki, signer) = match spec.issuer {
        Some((k, c)) => {
            let (s, p) = subject_and_spki(c);
            (s, p, k)
        }
        None => (spec.subject.clone(), spki.clone(), key),
    };
    let alg = signer.alg_id(signer.hash(), false);
    let time = |t: i64| {
        if (-631_152_000..2_524_608_000).contains(&t) {
            utc_time(t)
        } else {
            generalized_time(t)
        }
    };
    let mut exts = vec![
        ext("2.5.29.14", false, &octets(&key_id(&spki))),
        ext(
            "2.5.29.35",
            false,
            &seq(&[&tlv(asn1::ctx_prim(0), &key_id(&issuer_spki))]),
        ),
    ];
    if spec.ca {
        let bc = match spec.path_len {
            Some(n) => seq(&[&tlv(asn1::BOOLEAN, &[0xff]), &small(n)]),
            None => seq(&[&tlv(asn1::BOOLEAN, &[0xff])]),
        };
        exts.push(ext("2.5.29.19", true, &bc));
        if !spec.omit_key_usage {
            exts.push(ext(
                "2.5.29.15",
                true,
                &tlv(asn1::BIT_STRING, &[0x01, 0x06]),
            ));
        }
    } else if !spec.omit_key_usage {
        exts.push(ext(
            "2.5.29.15",
            true,
            &tlv(asn1::BIT_STRING, &[0x06, 0xc0]),
        ));
    }
    exts.extend(spec.extra.iter().cloned());
    if spec.qualified {
        exts.push(ext(
            "1.3.6.1.5.5.7.1.3",
            false,
            &seq(&[
                &seq(&[&oid("0.4.0.1862.1.1")]),
                &seq(&[&oid("0.4.0.1862.1.4")]),
                // QcType: esign
                &seq(&[&oid("0.4.0.1862.1.6"), &seq(&[&oid("0.4.0.1862.1.6.1")])]),
            ]),
        ));
    }
    let ext_refs: Vec<&[u8]> = exts.iter().map(|e| e.as_slice()).collect();
    let tbs = seq(&[
        &explicit(0, &small(2)),
        &small(spec.serial),
        &alg,
        &issuer_name,
        &seq(&[&time(spec.not_before), &time(spec.not_after)]),
        &spec.subject,
        &spki,
        &explicit(3, &seq(&ext_refs)),
    ]);
    let sig = signer.sign(signer.hash(), &tbs, false);
    seq(&[&tbs, &alg, &bit_string(&sig)])
}

/// 2026-11-21 10:00:00 UTC and friends.
pub const NOW: i64 = 1_795_255_200;
pub const YEAR: i64 = 365 * 86_400;

pub struct Pki {
    pub root_key: Key,
    pub root: Vec<u8>,
    pub inter_key: Key,
    pub inter: Vec<u8>,
    pub signer_key: Key,
    pub signer: Vec<u8>,
    /// Same key, a certificate that expired in 2021.
    pub expired: Vec<u8>,
    pub ec_key: Key,
    pub ec_signer: Vec<u8>,
    pub ec384_key: Key,
    pub ec384_signer: Vec<u8>,
    pub tsa_key: Key,
    pub tsa: Vec<u8>,
    /// Another root, which issued nothing here.
    pub other_root: Vec<u8>,
}

pub fn pki() -> &'static Pki {
    static PKI: OnceLock<Pki> = OnceLock::new();
    PKI.get_or_init(|| {
        let root_key = Key::p384(3);
        let root = cert(
            &CertSpec {
                subject: name("PDFRUST Test Root CA", Some("PDFRUST Test")),
                serial: 1,
                not_before: NOW - 10 * YEAR,
                not_after: NOW + 20 * YEAR,
                ca: true,
                qualified: false,
                issuer: None,
                ..Default::default()
            },
            &root_key,
        );
        let inter_key = Key::p256(5);
        let inter = cert(
            &CertSpec {
                subject: name("PDFRUST Test Qualified CA", Some("PDFRUST Test")),
                serial: 2,
                not_before: NOW - 8 * YEAR,
                not_after: NOW + 10 * YEAR,
                ca: true,
                qualified: false,
                issuer: Some((&root_key, &root)),
                ..Default::default()
            },
            &inter_key,
        );
        let signer_key = Key::rsa(11, 2048);
        let issue = |cn: &str, serial: u64, from: i64, to: i64, key: &Key| {
            cert(
                &CertSpec {
                    subject: name(cn, Some("Primjer d.o.o.")),
                    serial,
                    not_before: from,
                    not_after: to,
                    ca: false,
                    qualified: true,
                    issuer: Some((&inter_key, &inter)),
                    ..Default::default()
                },
                key,
            )
        };
        let signer = issue("Ivana Horvat", 100, NOW - YEAR, NOW + 2 * YEAR, &signer_key);
        let expired = issue(
            "Ivana Horvat",
            101,
            NOW - 6 * YEAR,
            NOW - 5 * YEAR,
            &signer_key,
        );
        let ec_key = Key::p256(9);
        let ec_signer = issue("Marko Kovač", 102, NOW - YEAR, NOW + 2 * YEAR, &ec_key);
        let ec384_key = Key::p384(13);
        let ec384_signer = issue("Ana Babić", 103, NOW - YEAR, NOW + 2 * YEAR, &ec384_key);
        let tsa_key = Key::p256(17);
        let tsa = cert(
            &CertSpec {
                subject: name("PDFRUST Test Time-Stamping Authority", Some("PDFRUST Test")),
                serial: 104,
                not_before: NOW - 9 * YEAR,
                not_after: NOW + 9 * YEAR,
                ca: false,
                qualified: false,
                issuer: Some((&inter_key, &inter)),
                extra: vec![eku(true, &["1.3.6.1.5.5.7.3.8"])],
                ..Default::default()
            },
            &tsa_key,
        );
        let other_key = Key::p256(21);
        let other_root = cert(
            &CertSpec {
                subject: name("Some Other Root", None),
                serial: 9,
                not_before: NOW - 10 * YEAR,
                not_after: NOW + 10 * YEAR,
                ca: true,
                qualified: false,
                issuer: None,
                ..Default::default()
            },
            &other_key,
        );
        Pki {
            root_key,
            root,
            inter_key,
            inter,
            signer_key,
            signer,
            expired,
            ec_key,
            ec_signer,
            ec384_key,
            ec384_signer,
            tsa_key,
            tsa,
            other_root,
        }
    })
}

// ------------------------------------------------------------------ CMS

pub struct SignOpts<'a> {
    pub key: &'a Key,
    pub cert: &'a [u8],
    /// Further certificates to embed.
    pub chain: Vec<&'a [u8]>,
    pub signing_time: Option<i64>,
    pub pss: bool,
    /// Sign a wrong message digest attribute.
    pub wrong_digest: bool,
    /// Flip a bit of the signature value.
    pub corrupt_signature: bool,
    /// A signing-certificate-v2 attribute naming another certificate.
    pub wrong_cert_ref: bool,
    /// An RFC 3161 time-stamp at this time.
    pub timestamp_at: Option<i64>,
    /// The time-stamping authority (key, certificate) instead of the test TSA.
    pub tsa: Option<(&'a Key, &'a [u8])>,
    /// A signer identifier that names no embedded certificate.
    pub wrong_sid: bool,
    /// A signing-certificate-v2 attribute that cannot be read.
    pub malformed_cert_ref: bool,
    /// Digest the document with SHA-1 (the signature algorithm keeps its own hash).
    pub sha1_content: bool,
    pub sub_filter: &'static str,
    /// Further signed attributes (whole Attribute elements).
    pub extra_signed_attrs: Vec<Vec<u8>>,
    /// The SignedData `crls` field (RevocationInfoChoice elements).
    pub crls: Vec<Vec<u8>>,
}

impl<'a> SignOpts<'a> {
    pub fn new(key: &'a Key, cert: &'a [u8]) -> Self {
        let p = pki();
        SignOpts {
            key,
            cert,
            chain: vec![&p.inter, &p.root],
            signing_time: Some(NOW),
            pss: false,
            wrong_digest: false,
            corrupt_signature: false,
            wrong_cert_ref: false,
            timestamp_at: None,
            tsa: None,
            wrong_sid: false,
            malformed_cert_ref: false,
            sha1_content: false,
            sub_filter: "adbe.pkcs7.detached",
            extra_signed_attrs: Vec::new(),
            crls: Vec::new(),
        }
    }
}

fn attr(o: &str, value: &[u8]) -> Vec<u8> {
    seq(&[&oid(o), &set_of(&[value])])
}

fn issuer_and_serial(cert: &[u8]) -> Vec<u8> {
    let c = asn1::first(cert).unwrap();
    let tbs = c.reader().next().unwrap();
    let mut r = tbs.reader();
    r.next().unwrap(); // version
    let serial = r.next().unwrap().raw.to_vec();
    r.next().unwrap();
    let issuer = r.next().unwrap().raw.to_vec();
    seq(&[&issuer, &serial])
}

/// ContentInfo(SignedData) with one signer. `content_digest` is the digest
/// of the detached content; `econtent` is encapsulated content instead.
pub fn signed_data(
    o: &SignOpts<'_>,
    econtent_type: &str,
    content_digest: Option<Vec<u8>>,
    econtent: Option<&[u8]>,
) -> Vec<u8> {
    let hash = if o.key.hash() == Hash::Sha384 {
        Hash::Sha384
    } else {
        Hash::Sha256
    };
    let mut md = content_digest.unwrap_or_else(|| hash.digest(econtent.unwrap_or_default()));
    if o.wrong_digest {
        md[0] ^= 0x55;
    }
    let mut attrs = vec![
        attr("1.2.840.113549.1.9.3", &oid(econtent_type)),
        attr("1.2.840.113549.1.9.4", &octets(&md)),
    ];
    if let Some(t) = o.signing_time {
        attrs.push(attr("1.2.840.113549.1.9.5", &utc_time(t)));
    }
    let cert_hash = if o.wrong_cert_ref {
        Sha256::digest(b"another certificate").to_vec()
    } else {
        Sha256::digest(o.cert).to_vec()
    };
    if o.malformed_cert_ref {
        attrs.push(attr("1.2.840.113549.1.9.16.2.47", &seq(&[])));
    } else {
        attrs.push(attr(
            "1.2.840.113549.1.9.16.2.47",
            &seq(&[&seq(&[&seq(&[&octets(&cert_hash)])])]),
        ));
    }
    attrs.extend(o.extra_signed_attrs.iter().cloned());
    let refs: Vec<&[u8]> = attrs.iter().map(|a| a.as_slice()).collect();
    let set = set_of(&refs);
    let mut sig = o.key.sign(hash, &set, o.pss);
    if o.corrupt_signature {
        let n = sig.len() / 2;
        sig[n] ^= 0x01;
    }
    let signed_attrs = {
        let mut s = set.clone();
        s[0] = asn1::ctx(0);
        s
    };
    let mut unsigned = Vec::new();
    if let Some(at) = o.timestamp_at {
        let token = match o.tsa {
            Some((k, c)) => timestamp_token_by(&hash.digest(&sig), hash, at, k, c),
            None => timestamp_token(&hash.digest(&sig), hash, at),
        };
        unsigned = tlv(asn1::ctx(1), &attr("1.2.840.113549.1.9.16.2.14", &token));
    }
    let sid = if o.wrong_sid {
        let c = asn1::first(o.cert).unwrap();
        let tbs = c.reader().next().unwrap();
        let mut r = tbs.reader();
        r.next().unwrap();
        r.next().unwrap();
        r.next().unwrap();
        let issuer = r.next().unwrap().raw.to_vec();
        seq(&[&issuer, &small(999_999)])
    } else {
        issuer_and_serial(o.cert)
    };
    let digest_alg = if o.sha1_content {
        seq(&[&oid("1.3.14.3.2.26")])
    } else {
        hash.alg_id()
    };
    let signer_info = seq(&[
        &small(1),
        &sid,
        &digest_alg,
        &signed_attrs,
        &o.key.alg_id(hash, o.pss),
        &octets(&sig),
        &unsigned,
    ]);
    let mut certs: Vec<u8> = o.cert.to_vec();
    for c in &o.chain {
        certs.extend_from_slice(c);
    }
    let econtent_info = match econtent {
        Some(c) => seq(&[&oid(econtent_type), &explicit(0, &octets(c))]),
        None => seq(&[&oid(econtent_type)]),
    };
    let crls = if o.crls.is_empty() {
        Vec::new()
    } else {
        tlv(asn1::ctx(1), &o.crls.concat())
    };
    let sd = seq(&[
        &small(1),
        &set_of(&[&hash.alg_id()]),
        &econtent_info,
        &tlv(asn1::ctx(0), &certs),
        &crls,
        &set_of(&[&signer_info]),
    ]);
    seq(&[&oid("1.2.840.113549.1.7.2"), &explicit(0, &sd)])
}

/// An RFC 3161 token by the test TSA stamping `imprint` (a `hash` digest).
pub fn timestamp_token(imprint: &[u8], hash: Hash, at: i64) -> Vec<u8> {
    let p = pki();
    timestamp_token_by(imprint, hash, at, &p.tsa_key, &p.tsa)
}

/// An RFC 3161 token by the authority `key`/`cert` (with the test
/// intermediate embedded).
pub fn timestamp_token_by(imprint: &[u8], hash: Hash, at: i64, key: &Key, cert: &[u8]) -> Vec<u8> {
    let p = pki();
    let tst = seq(&[
        &small(1),
        &oid("1.2.3.4.1"),
        &seq(&[&hash.alg_id(), &octets(imprint)]),
        &small(4242),
        &generalized_time(at),
    ]);
    let o = SignOpts {
        chain: vec![&p.inter],
        signing_time: None,
        ..SignOpts::new(key, cert)
    };
    signed_data(&o, "1.2.840.113549.1.9.16.1.4", None, Some(&tst))
}

// ------------------------------------------------------------------ PDF

/// Room for the signature value (bytes).
const CONTENTS_CAP: usize = 12_000;
const BR_PLACEHOLDER: &str = "/ByteRange [0 ********** ********** **********]";

/// Objects written one after the other, with an xref section at the end.
pub struct Writer {
    pub buf: Vec<u8>,
    offsets: Vec<(u32, usize)>,
}

impl Writer {
    pub fn new() -> Self {
        Writer {
            buf: b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec(),
            offsets: Vec::new(),
        }
    }

    /// Continue `prev` with an incremental update.
    pub fn update(prev: Vec<u8>) -> Self {
        let mut buf = prev;
        if !buf.ends_with(b"\n") {
            buf.push(b'\n');
        }
        Writer {
            buf,
            offsets: Vec::new(),
        }
    }

    pub fn obj(&mut self, num: u32, body: &str) -> &mut Self {
        self.offsets.push((num, self.buf.len()));
        self.buf
            .extend_from_slice(format!("{num} 0 obj\n{body}\nendobj\n").as_bytes());
        self
    }

    pub fn stream(&mut self, num: u32, content: &str) -> &mut Self {
        let body = format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        );
        self.obj(num, &body)
    }

    /// The xref section and trailer; `prev` is the previous section's offset.
    pub fn finish(mut self, size: u32, prev: Option<usize>) -> Vec<u8> {
        let xref = self.buf.len();
        let mut s = String::from("xref\n");
        if prev.is_none() {
            s.push_str("0 1\n0000000000 65535 f\r\n");
        }
        self.offsets.sort();
        for (num, off) in &self.offsets {
            s.push_str(&format!("{num} 1\n{off:010} 00000 n\r\n"));
        }
        let prev = prev.map_or(String::new(), |p| format!(" /Prev {p}"));
        s.push_str(&format!(
            "trailer\n<< /Size {size} /Root 1 0 R{prev} >>\nstartxref\n{xref}\n%%EOF\n"
        ));
        self.buf.extend_from_slice(s.as_bytes());
        self.buf
    }
}

/// Offset of the last xref section of `pdf`.
pub fn last_xref(pdf: &[u8]) -> usize {
    let at = pdf.windows(9).rposition(|w| w == b"startxref").unwrap();
    let s = String::from_utf8_lossy(&pdf[at + 9..]);
    s.split_whitespace().next().unwrap().parse().unwrap()
}

/// A signature dictionary with placeholders for the byte range and value.
pub fn sig_dict(sub_filter: &str, doc_timestamp: bool) -> String {
    let ty = if doc_timestamp {
        "/DocTimeStamp"
    } else {
        "/Sig"
    };
    let extra = if doc_timestamp {
        String::new()
    } else {
        "/M (D:20261121110000+01'00') /Name (Ivana Horvat) /Reason (Ugovor o suradnji) /Location (Zagreb) /ContactInfo (ivana@example.hr)".into()
    };
    format!("<< /Type {ty} /Filter /Adobe.PPKLite /SubFilter /{sub_filter} {BR_PLACEHOLDER} /Contents <{}> {extra} >>", "0".repeat(CONTENTS_CAP * 2))
}

const PAGE_CONTENT: &str = "BT /F1 24 Tf 72 720 Td (Ugovor br. 2026-117) Tj ET\nBT /F1 12 Tf 72 690 Td (Iznos: 12.500,00 EUR) Tj ET";

/// One page, one signature field (5) whose value (7) is still to be signed.
pub fn unsigned_doc(sub_filter: &str, doc_timestamp: bool) -> Vec<u8> {
    let mut w = Writer::new();
    w.obj(1, "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /SigFlags 3 >> >>")
        .obj(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R /Resources << /Font << /F1 6 0 R >> >> /Annots [5 0 R] >>")
        .stream(4, PAGE_CONTENT)
        .obj(5, "<< /FT /Sig /Type /Annot /Subtype /Widget /Rect [0 0 0 0] /F 132 /T (Signature1) /P 3 0 R /V 7 0 R >>")
        .obj(6, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
        .obj(7, &sig_dict(sub_filter, doc_timestamp));
    w.finish(8, None)
}

/// Fill the last placeholder of `pdf`: byte range, then the value `make`
/// returns for the ranges' bytes.
pub fn fill(mut pdf: Vec<u8>, make: impl FnOnce(&[&[u8]]) -> Vec<u8>) -> Vec<u8> {
    let find = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).rposition(|w| w == needle);
    let br = find(&pdf, BR_PLACEHOLDER.as_bytes()).expect("placeholder");
    let lt = br + find(&pdf[br..], b"/Contents <").unwrap() + "/Contents ".len();
    let gt = lt + 1 + CONTENTS_CAP * 2;
    assert_eq!(pdf[gt], b'>');
    let (a, b) = (lt, gt + 1);
    let c = pdf.len() - b;
    let text = format!("/ByteRange [0 {a:<10} {b:<10} {c:<10}]");
    assert_eq!(text.len(), BR_PLACEHOLDER.len());
    pdf[br..br + text.len()].copy_from_slice(text.as_bytes());
    let value = make(&[&pdf[..a], &pdf[b..]]);
    assert!(value.len() <= CONTENTS_CAP, "signature too large");
    let hex: String = value.iter().map(|x| format!("{x:02X}")).collect();
    pdf[a + 1..a + 1 + hex.len()].copy_from_slice(hex.as_bytes());
    pdf
}

fn concat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

/// Sign the last placeholder of `pdf` as `o` says.
pub fn sign(pdf: Vec<u8>, o: &SignOpts<'_>) -> Vec<u8> {
    fill(pdf, |parts| {
        let data = concat(parts);
        let hash = o.key.hash();
        match o.sub_filter {
            "adbe.pkcs7.sha1" => {
                let d = sha1::Sha1::digest(&data).to_vec();
                signed_data(o, "1.2.840.113549.1.7.1", None, Some(&d))
            }
            _ if o.sha1_content => signed_data(
                o,
                "1.2.840.113549.1.7.1",
                Some(sha1::Sha1::digest(&data).to_vec()),
                None,
            ),
            _ => signed_data(o, "1.2.840.113549.1.7.1", Some(hash.digest(&data)), None),
        }
    })
}

/// A document signed by `o`.
pub fn signed_doc(o: &SignOpts<'_>) -> Vec<u8> {
    sign(unsigned_doc(o.sub_filter, false), o)
}

/// A document with a document time-stamp.
pub fn doc_timestamped(at: i64) -> Vec<u8> {
    fill(unsigned_doc("ETSI.RFC3161", true), |parts| {
        timestamp_token(&Sha256::digest(concat(parts)), Hash::Sha256, at)
    })
}

/// An incremental update of `prev` with these objects.
pub fn update(prev: Vec<u8>, objects: &[(u32, &str)], size: u32) -> Vec<u8> {
    let p = last_xref(&prev);
    let mut w = Writer::update(prev);
    for (n, body) in objects {
        if body.starts_with("stream:") {
            w.stream(*n, &body["stream:".len()..]);
        } else {
            w.obj(*n, body);
        }
    }
    w.finish(size, Some(p))
}

/// Sign `prev` a second time (a new field 8 with value 9), as a second
/// signer's software does: catalog, page and the form get the new field.
pub fn countersign(prev: Vec<u8>, o: &SignOpts<'_>) -> Vec<u8> {
    let page = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R /Resources << /Font << /F1 6 0 R >> >> /Annots [5 0 R 8 0 R] >>";
    let pdf = update(
        prev,
        &[
            (1, "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R 8 0 R] /SigFlags 3 >> >>"),
            (3, page),
            (8, "<< /FT /Sig /Type /Annot /Subtype /Widget /Rect [0 0 0 0] /F 132 /T (Signature2) /P 3 0 R /V 9 0 R >>"),
            (9, &sig_dict(o.sub_filter, false)),
        ],
        10,
    );
    sign(pdf, o)
}

/// An update that changes the page's text.
pub fn change_content(prev: Vec<u8>) -> Vec<u8> {
    let changed = PAGE_CONTENT.replace("12.500,00", "92.500,00");
    update(prev, &[(4, &format!("stream:{changed}"))], 8)
}

/// An update that adds a comment (text annotation) to the page.
pub fn add_comment(prev: Vec<u8>) -> Vec<u8> {
    let page = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R /Resources << /Font << /F1 6 0 R >> >> /Annots [5 0 R 10 0 R] >>";
    update(
        prev,
        &[(3, page), (10, "<< /Type /Annot /Subtype /Text /Rect [100 100 120 120] /Contents (Pregledano) /P 3 0 R >>")],
        11,
    )
}
