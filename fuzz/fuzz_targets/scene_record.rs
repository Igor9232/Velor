#![no_main]

use libfuzzer_sys::fuzz_target;

// hayro-interpret via pdfrust-scene: display lists, CPU scene encoding, text, navigation.
fuzz_target!(|data: &[u8]| pdfrust_fuzz::scene::record_and_text(data));
