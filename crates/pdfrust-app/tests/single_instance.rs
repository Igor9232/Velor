//! Single instance with two real processes, without a visible window: the
//! first runs offscreen (`--screenshot`) and serves a test pipe
//! (`--instance-test`), the second hands its document over and exits, and
//! the first shows it as a second tab before it takes its screenshot.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_pdfrust");

fn testdata(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

fn wait_until(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(windows)]
#[test]
fn a_second_start_opens_its_document_as_a_tab_of_the_first() {
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("pdfrust-instance-test-{pid}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let name = format!("it{pid}");
    let log = dir.join("received.txt");
    let shot = dir.join("shot.png");

    let first = Command::new(EXE)
        .arg(testdata("text.pdf"))
        .arg("--screenshot")
        .arg(&shot)
        .args(["--size", "900x600", "--max-wait-ms", "60000", "--no-preview-cache", "--instance-test", &name, "--instance-log"])
        .arg(&log)
        .env("PDFRUST_CACHE_DIR", &dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("first instance");
    wait_until("the first instance to serve", Duration::from_secs(30), || {
        std::fs::read_to_string(&log).is_ok_and(|s| s.contains("listening"))
    });

    let t = Instant::now();
    let second = Command::new(EXE)
        .arg(testdata("patterns.pdf"))
        .args(["--instance-test", &name])
        .env("PDFRUST_CACHE_DIR", &dir)
        .output()
        .expect("second instance");
    assert_eq!(second.status.code(), Some(0), "the second instance hands over and exits: {second:?}");
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());

    let out = first.wait_with_output().expect("first instance output");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stdout}\n{stderr}");
    assert!(stderr.contains("2 tab(s) open"), "{stderr}");
    assert!(stdout.contains("status: ready patterns.pdf"), "the handed-over document is shown: {stdout}");
    let received = std::fs::read_to_string(&log).unwrap();
    assert!(received.lines().any(|l| l.ends_with("patterns.pdf")), "{received}");

    // Nobody serves this name: a test client exits instead of opening a window.
    let lone = Command::new(EXE)
        .arg(testdata("patterns.pdf"))
        .args(["--instance-test", &format!("{name}-none")])
        .env("PDFRUST_CACHE_DIR", &dir)
        .output()
        .expect("lone instance");
    assert_eq!(lone.status.code(), Some(5));
    let _ = std::fs::remove_dir_all(&dir);
}
