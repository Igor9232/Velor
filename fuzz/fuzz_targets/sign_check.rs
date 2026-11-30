#![no_main]

use libfuzzer_sys::fuzz_target;

// pdfrust-sign: full check of PDF bytes, incl. the incremental-update classifier.
fuzz_target!(|data: &[u8]| {
    pdfrust_fuzz::sign::check_pdf(data);
    pdfrust_fuzz::sign::pdf_date(data);
});
