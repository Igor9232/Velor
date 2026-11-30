#![no_main]

use libfuzzer_sys::fuzz_target;

// pdfrust-sign: CMS SignedData + X.509 parsing, as the /Contents of a signature.
fuzz_target!(|data: &[u8]| pdfrust_fuzz::sign::cms_in_pdf(data));
