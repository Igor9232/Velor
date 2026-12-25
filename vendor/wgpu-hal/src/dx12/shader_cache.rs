//! pdfrust: compiled shaders kept on disk (see README.pdfrust.md).

use alloc::{format, vec::Vec};
use core::sync::atomic::{AtomicU32, Ordering};
use std::path::PathBuf;
use std::sync::OnceLock;

static DIR: OnceLock<PathBuf> = OnceLock::new();
static SERIAL: AtomicU32 = AtomicU32::new(0);

const MAGIC: &[u8; 8] = b"PDFRSH01";
const HEADER: usize = 40;

/// Keep the shaders FXC compiles in `dir` (made on first use) and take them
/// from there instead of compiling them again. Call before a device is
/// created; only the first call counts.
pub fn set_shader_cache_dir(dir: PathBuf) {
    let _ = DIR.set(dir);
}

fn fnv1a(seed: u64, parts: &[&[u8]]) -> u64 {
    let mut h = seed;
    for p in parts {
        for &b in (p.len() as u64).to_le_bytes().iter().chain(p.iter()) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

/// Everything the compiled shader depends on, as a file name.
pub(super) struct Key(u64, u64);

impl Key {
    pub(super) fn new(source: &str, entry: &str, stage: &str, flags: u32) -> Self {
        let flags = flags.to_le_bytes();
        let parts = [source.as_bytes(), entry.as_bytes(), stage.as_bytes(), &flags[..]];
        Key(fnv1a(0xcbf2_9ce4_8422_2325, &parts), fnv1a(0x9e37_79b9_7f4a_7c15, &parts))
    }

    fn path(&self) -> Option<PathBuf> {
        Some(DIR.get()?.join(format!("{:016x}{:016x}.dxbc", self.0, self.1)))
    }

    /// The stored shader, if its file is intact.
    pub(super) fn load(&self) -> Option<Vec<u8>> {
        let file = std::fs::read(self.path()?).ok()?;
        let (head, code) = file.split_at_checked(HEADER)?;
        (head == self.header(code) && code.starts_with(b"DXBC")).then(|| code.to_vec())
    }

    /// Store `code` (a failure only means compiling again next time).
    pub(super) fn store(&self, code: &[u8]) {
        let Some(path) = self.path() else { return };
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let n = SERIAL.fetch_add(1, Ordering::Relaxed);
            let tmp = path.with_extension(format!("{}-{n}.tmp", std::process::id()));
            let mut data = self.header(code);
            data.extend_from_slice(code);
            std::fs::write(&tmp, data)
                .and_then(|()| std::fs::rename(&tmp, &path))
                .inspect_err(|_| {
                    let _ = std::fs::remove_file(&tmp);
                })
        };
        if let Err(e) = write() {
            log::warn!("shader cache: {}: {e}", path.display());
        }
    }

    fn header(&self, code: &[u8]) -> Vec<u8> {
        let mut h = MAGIC.to_vec();
        for v in [self.0, self.1, code.len() as u64, fnv1a(self.0, &[code])] {
            h.extend_from_slice(&v.to_le_bytes());
        }
        h
    }
}
