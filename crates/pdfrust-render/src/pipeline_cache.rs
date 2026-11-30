//! Persistent wgpu pipeline cache shared by Vello's renderer and the
//! compositor, so that a cold start does not compile every pipeline again.
//!
//! Off unless `PDFRUST_PIPELINE_CACHE_DIR` names a directory for it: on the
//! machine it was measured on (NVIDIA, whose driver keeps its own shader
//! cache) it saved nothing (renderer start 8-15 ms either way), and a library
//! should not write into the user's profile on its own; it also made two
//! timing-sensitive engine tests fail on the run that first created the
//! file. The file is named after the adapter (`wgpu::util::pipeline_cache_key`: backend, vendor
//! and device). It is our own small header around wgpu's data: magic,
//! length and an FNV-1a checksum. A missing, truncated or corrupt file is
//! ignored (a fresh cache is created); wgpu itself rejects data from another
//! wgpu version or driver (`fallback: true` then gives an empty cache).

use std::path::PathBuf;
use std::sync::Arc;

use pdfrust_core::wgpu;

use crate::Gpu;

const MAGIC: &[u8; 8] = b"PDFRPC01";
const HEADER: usize = 8 + 8 + 8;

#[derive(Clone)]
pub(crate) struct PersistentCache {
    pub cache: wgpu::PipelineCache,
    inner: Arc<Inner>,
}

struct Inner {
    path: PathBuf,
    /// What was found on disk (for the log).
    state: &'static str,
    /// Checksum of the data loaded, to skip rewriting an unchanged cache.
    loaded_hash: Option<u64>,
}

fn fnv1a(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Wrap wgpu's cache data in our header.
fn encode_file(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + data.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(data.len() as u64).to_le_bytes());
    out.extend_from_slice(&fnv1a(data).to_le_bytes());
    out.extend_from_slice(data);
    out
}

/// wgpu's cache data inside a file, if the file is intact.
fn decode_file(file: &[u8]) -> Option<&[u8]> {
    if file.len() < HEADER || &file[..8] != MAGIC {
        return None;
    }
    let len = u64::from_le_bytes(file[8..16].try_into().ok()?) as usize;
    let hash = u64::from_le_bytes(file[16..24].try_into().ok()?);
    let data = &file[HEADER..];
    (data.len() == len && fnv1a(data) == hash).then_some(data)
}

fn cache_dir() -> Option<PathBuf> {
    std::env::var_os("PDFRUST_PIPELINE_CACHE_DIR").filter(|d| !d.is_empty()).map(PathBuf::from)
}

impl PersistentCache {
    /// Open (or start) the cache for `gpu`'s adapter. `None` when the device
    /// lacks `PIPELINE_CACHE`, the backend has no cache support (only
    /// Vulkan has one) or the cache is disabled.
    pub fn open(gpu: &Gpu) -> Option<Self> {
        let dir = cache_dir()?;
        if !gpu.device.features().contains(wgpu::Features::PIPELINE_CACHE) {
            return None;
        }
        let key = wgpu::util::pipeline_cache_key(&gpu.adapter.get_info())?;
        let path = dir.join(format!("{key}.bin"));
        let file = std::fs::read(&path).ok();
        let data = file.as_deref().and_then(decode_file);
        let state = match (&file, data) {
            (None, _) => "new",
            (Some(_), None) => "corrupt file ignored",
            (Some(_), Some(_)) => "loaded",
        };
        if file.is_some() && data.is_none() {
            log::warn!("pipeline cache {} is corrupt; starting a new one", path.display());
        }
        // SAFETY: `data` is either `None` or bytes that `PipelineCache::get_data`
        // produced earlier (verified by our checksum); wgpu validates its own
        // header (version, adapter, driver) and falls back to an empty cache.
        let cache = unsafe {
            gpu.device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                label: Some("pdfrust pipelines"),
                data,
                fallback: true,
            })
        };
        let loaded_hash = data.map(fnv1a);
        Some(Self { cache, inner: Arc::new(Inner { path, state, loaded_hash }) })
    }

    pub fn state(&self) -> &'static str {
        self.inner.state
    }

    /// Write the cache to disk (atomically, on a short-lived thread) if its
    /// content changed since it was loaded.
    pub fn save(&self) {
        let Some(data) = self.cache.get_data() else { return };
        if self.inner.loaded_hash == Some(fnv1a(&data)) {
            return;
        }
        let path = self.inner.path.clone();
        let _ = std::thread::Builder::new().name("pdfrust-pipeline-cache".into()).spawn(move || {
            let write = || -> std::io::Result<()> {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                let tmp = path.with_extension(format!("tmp{}", std::process::id()));
                std::fs::write(&tmp, encode_file(&data))?;
                std::fs::rename(&tmp, &path).inspect_err(|_| {
                    let _ = std::fs::remove_file(&tmp);
                })
            };
            match write() {
                Ok(()) => log::debug!("pipeline cache saved: {} ({} KB)", path.display(), data.len() / 1024),
                Err(e) => log::warn!("could not save the pipeline cache {}: {e}", path.display()),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_format_round_trips_and_rejects_damage() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i * 7 % 251) as u8).collect();
        let file = encode_file(&data);
        assert_eq!(decode_file(&file), Some(&data[..]));
        // Truncated, extended, flipped bit, wrong magic, empty.
        assert_eq!(decode_file(&file[..file.len() - 1]), None);
        let mut ext = file.clone();
        ext.push(0);
        assert_eq!(decode_file(&ext), None);
        let mut flip = file.clone();
        flip[HEADER + 100] ^= 4;
        assert_eq!(decode_file(&flip), None);
        let mut magic = file.clone();
        magic[0] = b'X';
        assert_eq!(decode_file(&magic), None);
        assert_eq!(decode_file(&[]), None);
        assert_eq!(decode_file(&encode_file(&[])), Some(&[][..]));
    }
}
