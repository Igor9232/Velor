#![no_main]

use libfuzzer_sys::fuzz_target;

// pdfrust-annot: PDFDocEncoding round trip, parse_da, read_trailer.
fuzz_target!(|data: &[u8]| {
    pdfrust_fuzz::annot::text_roundtrip(data);
    pdfrust_fuzz::annot::da(data);
    pdfrust_fuzz::annot::trailer(data);
});
