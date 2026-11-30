#![no_main]

use libfuzzer_sys::fuzz_target;

// pdfrust-annot: edit session, fields, annotations, incremental save, reopen.
fuzz_target!(|data: &[u8]| pdfrust_fuzz::annot::session(data));
