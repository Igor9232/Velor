#![no_main]

use libfuzzer_sys::fuzz_target;

// hayro-syntax: open, walk xref and pages, decode every stream, lex content.
fuzz_target!(|data: &[u8]| pdfrust_fuzz::syntax::open_walk_decode(data));
