//! Print the signature report of a PDF:
//! `cargo run --release -p pdfrust-sign --example sigcheck -- file.pdf`
//! (trust from the Windows store; `PDFRUST_SIGN_ROOTS`/`PDFRUST_SIGN_OFFLINE`
//! as in the application).

fn main() {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: sigcheck FILE.pdf");
        std::process::exit(64);
    };
    let data = std::fs::read(&path).expect("read the file");
    let pdf = hayro_syntax::Pdf::new(data).expect("a PDF");
    let t = std::time::Instant::now();
    let has = pdfrust_sign::has_signature_fields(&pdf);
    println!("signature fields: {has} ({:.3} ms)", t.elapsed().as_secs_f64() * 1000.0);
    let t = std::time::Instant::now();
    let store = pdfrust_sign::TrustStore::from_env();
    match pdfrust_sign::check(&pdf, &store) {
        None => println!("no signatures"),
        Some(r) => {
            println!("checked in {:.1} ms: {:?}, {} empty fields", t.elapsed().as_secs_f64() * 1000.0, r.status(), r.empty_fields);
            for s in &r.signatures {
                println!("--- {} ({:?}, {})", s.field, s.kind, s.sub_filter);
                println!("  signer:    {:?}", s.signer_name());
                if let Some(c) = &s.signer {
                    println!("  subject:   {}", c.subject.full);
                    println!("  issuer:    {}", c.issuer.full);
                    println!("  qualified: {} qscd {}", c.qualified, c.qscd);
                }
                println!("  status:    {:?}", s.status());
                println!("  integrity: {:?}", s.integrity);
                println!("  coverage:  {:?}", s.coverage);
                println!("  validity:  {:?} at {:?}", s.validity, s.checked_at.map(|(t, src)| (pdfrust_sign::time::format_local(t), src)));
                println!("  trust:     {:?}", s.trust);
                println!("  algorithm: {:?}", s.algorithm);
                if let Some(ts) = &s.timestamp {
                    println!("  timestamp: {:?} {:?} {:?} by {:?}", ts.time.map(pdfrust_sign::time::format_local), ts.integrity, ts.trust, ts.tsa.as_ref().map(|c| c.subject.display()));
                }
            }
        }
    }
}
