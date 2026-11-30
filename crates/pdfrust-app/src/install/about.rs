//! What the About dialog shows about this run: the graphics card and API
//! (noted once when the GPU is set up) and how the program was built.

use std::sync::OnceLock;

use pdfrust_core::wgpu;

#[derive(Debug, Clone)]
pub struct GpuInfo {
    pub name: String,
    pub api: &'static str,
    pub driver: String,
}

static GPU: OnceLock<GpuInfo> = OnceLock::new();

/// Called once the adapter is chosen.
pub fn set_gpu(info: &wgpu::AdapterInfo) {
    let api = match info.backend {
        wgpu::Backend::Dx12 => "DirectX 12",
        wgpu::Backend::Vulkan => "Vulkan",
        wgpu::Backend::Metal => "Metal",
        wgpu::Backend::Gl => "OpenGL",
        _ => "other",
    };
    let driver = [info.driver.trim(), info.driver_info.trim()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    let _ = GPU.set(GpuInfo { name: info.name.clone(), api, driver });
}

pub fn gpu() -> Option<&'static GpuInfo> {
    GPU.get()
}

/// "release, x86_64 windows, AVX2, static C runtime"-style build summary.
pub fn build() -> String {
    let mut parts = vec![
        if cfg!(debug_assertions) { "debug" } else { "release" }.to_owned(),
        format!("{} {}", std::env::consts::ARCH, std::env::consts::OS),
    ];
    // The CPU level built for (x86-64-v2 by default, see .cargo/config.toml).
    if cfg!(target_feature = "avx2") {
        parts.push("AVX2".to_owned());
    } else if cfg!(target_feature = "sse4.2") {
        parts.push("SSE4.2".to_owned());
    }
    if cfg!(target_feature = "crt-static") {
        parts.push("static C runtime".to_owned());
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn build_names_the_profile_and_target() {
        let b = super::build();
        assert!(b.starts_with("debug") || b.starts_with("release"), "{b}");
        assert!(b.contains(std::env::consts::ARCH), "{b}");
        assert!(super::gpu().is_none());
    }
}
