#![no_main]

use libfuzzer_sys::fuzz_target;

// hayro-syntax with a password (first byte: its length, then the password).
fuzz_target!(|data: &[u8]| pdfrust_fuzz::syntax::open_with_password(data));
