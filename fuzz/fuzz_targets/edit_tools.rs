#![no_main]

use libfuzzer_sys::fuzz_target;

// pdfrust-edit: every page tool, with the reopen-and-count oracle.
fuzz_target!(|data: &[u8]| pdfrust_fuzz::edit::tools(&pdfrust_fuzz::edit_dir(), data));
