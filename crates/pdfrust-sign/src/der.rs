//! DER encoding for what this crate creates (CMS SignedData, time-stamp and
//! OCSP requests). The element writers of [`crate::asn1`] are reused; this
//! module adds the few encodings they lack and an OID writer that does not
//! panic on input from outside.

pub use crate::asn1::{bit_string, explicit, generalized_time, null, octets, oid, seq, set_of, small, tlv, uint, utc_time, utf8};
use crate::asn1::{self, BOOLEAN, IA5_STRING};

/// BOOLEAN (DER: TRUE is 0xFF).
pub fn boolean(v: bool) -> Vec<u8> {
    tlv(BOOLEAN, &[if v { 0xff } else { 0 }])
}

/// IA5String.
pub fn ia5(s: &str) -> Vec<u8> {
    tlv(IA5_STRING, s.as_bytes())
}

/// Implicitly tagged `[n]`, constructed: the contents of `inner` (a whole
/// element) under the tag `[n]`.
pub fn implicit(n: u8, inner: &[u8]) -> Vec<u8> {
    match asn1::first(inner) {
        Ok(t) => tlv(asn1::ctx(n), t.value),
        Err(_) => tlv(asn1::ctx(n), &[]),
    }
}

/// A SET (not sorted: for a single element or an order already DER).
pub fn set(parts: &[&[u8]]) -> Vec<u8> {
    tlv(asn1::SET, &parts.concat())
}

/// An OBJECT IDENTIFIER from its dotted form; `None` if it is not one.
pub fn try_oid(dotted: &str) -> Option<Vec<u8>> {
    let arcs: Vec<u64> = dotted.split('.').map(|a| a.parse().ok()).collect::<Option<_>>()?;
    if arcs.len() < 2 || arcs[0] > 2 || (arcs[0] < 2 && arcs[1] >= 40) {
        return None;
    }
    arcs[0].checked_mul(40)?.checked_add(arcs[1])?;
    Some(oid(dotted))
}

/// AlgorithmIdentifier without parameters.
pub fn alg(dotted: &str) -> Vec<u8> {
    seq(&[&oid(dotted)])
}

/// AlgorithmIdentifier with NULL parameters.
pub fn alg_null(dotted: &str) -> Vec<u8> {
    seq(&[&oid(dotted), &null()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings() {
        assert_eq!(boolean(true), [0x01, 0x01, 0xff]);
        assert_eq!(ia5("ab"), [0x16, 0x02, b'a', b'b']);
        assert_eq!(implicit(1, &octets(b"x")), [0xa1, 0x01, b'x']);
        assert_eq!(try_oid("1.2.840.113549.1.7.2"), Some(oid("1.2.840.113549.1.7.2")));
        assert_eq!(try_oid("1.2.x"), None);
        assert_eq!(try_oid("5.1"), None);
        assert_eq!(small(0), [0x02, 0x01, 0x00]);
        assert_eq!(uint(&[0x80]), [0x02, 0x02, 0x00, 0x80]);
    }
}
