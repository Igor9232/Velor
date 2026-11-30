//! Write the signed test documents of the tests into a folder, with the
//! test root certificate (for `PDFRUST_SIGN_ROOTS`):
//! `cargo run --release -p pdfrust-sign --example make-signed -- OUTDIR`

#[path = "../tests/common/mod.rs"]
mod common;

use common::*;

fn main() {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "signed".into()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = pki();
    let write = |name: &str, data: &[u8]| {
        std::fs::write(dir.join(name), data).unwrap();
        println!("{}", dir.join(name).display());
    };
    write("test-root.der", &p.root);
    let valid = signed_doc(&SignOpts { timestamp_at: Some(NOW - 60), ..SignOpts::new(&p.signer_key, &p.signer) });
    write("signed-valid.pdf", &valid);
    write("signed-changed.pdf", &change_content(valid.clone()));
    write("signed-comment.pdf", &add_comment(valid.clone()));
    write("signed-two.pdf", &countersign(valid.clone(), &SignOpts::new(&p.ec_key, &p.ec_signer)));
    write("signed-invalid.pdf", &signed_doc(&SignOpts { corrupt_signature: true, ..SignOpts::new(&p.signer_key, &p.signer) }));
    write("signed-expired.pdf", &signed_doc(&SignOpts::new(&p.signer_key, &p.expired)));
    write("signed-doc-timestamp.pdf", &doc_timestamped(NOW));
}
