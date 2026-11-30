#![no_main]

use libfuzzer_sys::fuzz_target;

// pdfrust-edit: page-range parser (first two bytes: page count).
fuzz_target!(|data: &[u8]| pdfrust_fuzz::edit::range(data));
