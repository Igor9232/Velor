#![no_main]

use libfuzzer_sys::fuzz_target;

// pdfrust-sign: the lenient DER/BER reader and every accessor.
fuzz_target!(|data: &[u8]| pdfrust_fuzz::sign::asn1_reader(data));
