//! `Velor.exe --install` / `--uninstall` end to end (the binary Cargo builds
//! is `pdfrust.exe`; it installs itself as `Velor.exe`), in a scratch folder
//! and a test registry key (`PDFRUST_INSTALL_TEST_ROOT`,
//! `PDFRUST_INSTALL_TEST_KEY`): never the machine's real Start menu,
//! program folder or `HKCU\Software\Classes`.
//!
//! The uninstall is run by the installed program itself, as Settings > Apps
//! does: it cannot delete its own file, so a copy in the test root's `Temp`
//! finishes and deletes itself; the test waits for both to happen.

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_pdfrust");

struct Scratch {
    root: PathBuf,
    key: String,
}

impl Scratch {
    fn reg(&self) -> String {
        format!(r"HKCU\Software\PDFRUST-InstallTest\{}", self.key)
    }

    fn run(&self, exe: &Path, args: &[&str]) -> i32 {
        Command::new(exe)
            .args(args)
            .env("PDFRUST_INSTALL_TEST_ROOT", &self.root)
            .env("PDFRUST_INSTALL_TEST_KEY", &self.key)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run pdfrust")
            .code()
            .unwrap_or(-1)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Only the test key (and its parent when nothing else is in it).
        let _ = Command::new("reg").args(["delete", &self.reg(), "/f"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        let parent = r"HKCU\Software\PDFRUST-InstallTest";
        let out = Command::new("reg").args(["query", parent]).stderr(Stdio::null()).output();
        if let Ok(o) = out {
            let lines = String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.trim().is_empty()).count();
            if o.status.success() && lines <= 1 {
                let _ = Command::new("reg").args(["delete", parent, "/f"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// `reg query KEY [/v NAME | /ve]`: the output, `None` when it fails.
fn reg_query(key: &str, name: Option<&str>) -> Option<String> {
    let mut c = Command::new("reg");
    c.args(["query", key]);
    match name {
        Some(n) => c.args(["/v", n]),
        None => c.arg("/ve"),
    };
    let out = c.stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn install_update_and_self_removing_uninstall() {
    let id = format!("exe-{}", std::process::id());
    let s = Scratch { root: std::env::temp_dir().join(format!("pdfrust-install-test-{id}")), key: id };
    let _ = std::fs::remove_dir_all(&s.root);
    std::fs::create_dir_all(&s.root).unwrap();
    let exe = Path::new(EXE);

    assert_eq!(s.run(exe, &["--install", "--bogus"]), 64);
    // Nothing installed yet.
    assert_eq!(s.run(exe, &["--uninstall", "--quiet"]), 1);

    assert_eq!(s.run(exe, &["--install", "--quiet", "--desktop-shortcut"]), 0);
    let dir = s.root.join(r"Programs\Velor");
    let installed = dir.join("Velor.exe");
    assert_eq!(std::fs::read(&installed).unwrap(), std::fs::read(exe).unwrap());
    let start = s.root.join(r"StartMenu\Programs\Velor.lnk");
    let desktop = s.root.join(r"Desktop\Velor.lnk");
    assert!(start.is_file() && desktop.is_file());
    let classes = format!(r"{}\Software\Classes", s.reg());
    let cmd = reg_query(&format!(r"{classes}\Velor.Document\shell\open\command"), None).expect("open command");
    assert!(cmd.contains(&format!("\"{}\" \"%1\"", installed.display())), "{cmd}");
    assert!(reg_query(&format!(r"{classes}\.pdf\OpenWithProgids"), Some("Velor.Document")).is_some());
    let un = format!(r"{}\Software\Microsoft\Windows\CurrentVersion\Uninstall\Velor", s.reg());
    let u = reg_query(&un, Some("UninstallString")).expect("uninstall entry");
    assert!(u.contains(&format!("\"{}\" --uninstall", installed.display())), "{u}");
    assert!(reg_query(&format!(r"{}\Software\RegisteredApplications", s.reg()), Some("Velor")).is_some());

    // Installing again replaces the program.
    assert_eq!(s.run(exe, &["--install", "--quiet"]), 0);
    assert!(installed.is_file() && desktop.is_file());

    // Data of earlier runs.
    let data = s.root.join(r"LocalAppData\Velor");
    std::fs::create_dir_all(data.join("previews")).unwrap();
    std::fs::write(data.join("recent.txt"), "0\tC:\\x.pdf\n").unwrap();

    // The installed program removes itself.
    assert_eq!(s.run(&installed, &["--uninstall", "--quiet", "--remove-data"]), 0);
    assert!(!start.exists() && !desktop.exists(), "shortcuts");
    assert!(!data.exists(), "data folder");
    assert!(reg_query(&format!(r"{classes}\Velor.Document"), None).is_none(), "ProgID");
    assert!(reg_query(&un, Some("DisplayName")).is_none(), "uninstall entry");
    assert!(reg_query(&format!(r"{}\Software\RegisteredApplications", s.reg()), Some("Velor")).is_none());
    wait_until("the program folder to be deleted by the helper", || !dir.exists());
    let temp = s.root.join("Temp");
    wait_until("the helper in Temp to delete itself", || {
        std::fs::read_dir(&temp).map_or(true, |rd| rd.flatten().all(|e| !e.file_name().to_string_lossy().starts_with("pdfrust-uninstall-")))
    });
}
