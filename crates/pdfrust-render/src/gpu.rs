use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use pdfrust_core::{wgpu, EngineConfig};

/// Callback run once when the device is lost (see [`Health::on_lost`]).
type LostListener = Arc<dyn Fn() + Send + Sync>;

/// Whether a device still works, shared by every clone of a [`Gpu`].
///
/// Set by wgpu's device-lost callback (Windows TDR, driver reset, sleep and
/// resume, `Device::destroy`) and by the engine when its renderer cannot be
/// used. Uncaptured wgpu errors are logged here instead of panicking (the
/// default handler of wgpu panics on the first validation error).
#[derive(Default)]
pub(crate) struct Health {
    lost: AtomicBool,
    reason: Mutex<Option<String>>,
    listeners: Mutex<Vec<(u64, LostListener)>>,
    next_listener: AtomicU64,
    errors: AtomicU64,
}

/// Uncaptured errors logged in full; after that only every 1000th.
const LOGGED_ERRORS: u64 = 20;

impl Health {
    pub(crate) fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    pub(crate) fn reason(&self) -> Option<String> {
        self.reason.lock().clone()
    }

    /// Mark the device lost (first call only) and run the listeners. Never
    /// calls into wgpu: it runs inside wgpu's device-lost callback.
    pub(crate) fn lose(&self, reason: String) {
        {
            let mut r = self.reason.lock();
            if self.lost.swap(true, Ordering::AcqRel) {
                return;
            }
            log::error!("GPU device lost: {reason}");
            *r = Some(reason);
        }
        let listeners: Vec<LostListener> = self.listeners.lock().iter().map(|(_, f)| f.clone()).collect();
        for f in listeners {
            f();
        }
    }

    /// Run `f` once the device is lost (right away if it already is).
    /// Returns an id for [`Health::remove_listener`].
    pub(crate) fn on_lost(&self, f: LostListener) -> u64 {
        let id = self.next_listener.fetch_add(1, Ordering::Relaxed);
        self.listeners.lock().push((id, f.clone()));
        if self.is_lost() {
            f();
        }
        id
    }

    pub(crate) fn remove_listener(&self, id: u64) {
        self.listeners.lock().retain(|(i, _)| *i != id);
    }

    /// An error no error scope captured: logged (rate limited), never fatal
    /// by itself (a real loss arrives through the device-lost callback).
    fn uncaptured(&self, e: &wgpu::Error) {
        let n = self.errors.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= LOGGED_ERRORS || n.is_multiple_of(1000) {
            let kind = match e {
                wgpu::Error::OutOfMemory { .. } => "out of memory",
                wgpu::Error::Validation { .. } => "validation",
                wgpu::Error::Internal { .. } => "internal",
            };
            log::error!("wgpu {kind} error (#{n}): {e}");
        }
    }

    /// Uncaptured errors seen so far.
    pub(crate) fn error_count(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum GpuError {
    #[error("failed to create surface: {0}")]
    Surface(#[from] wgpu::CreateSurfaceError),
    #[error("no compatible GPU adapter found: {0}")]
    NoAdapter(String),
    #[error("failed to create device: {0}")]
    Device(#[from] wgpu::RequestDeviceError),
    #[error("surface supports neither Rgba8Unorm nor Bgra8Unorm")]
    UnsupportedSurfaceFormat,
}

/// The one wgpu device shared by Vello (tile rasterization), the compositor
/// and egui. `Device` and `Queue` are cheaply cloneable handles.
///
/// The device reports its own loss (Windows TDR, driver update, sleep and
/// resume): see [`Gpu::is_lost`] and [`Gpu::recreate`]. Uncaptured wgpu
/// errors are logged instead of panicking.
#[derive(Clone)]
pub struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub(crate) health: Arc<Health>,
}

impl Gpu {
    /// Whether the device has been lost. A lost device never comes back:
    /// create a new one with [`Gpu::recreate`] and move the engine to it
    /// with [`crate::Engine::rebuild`].
    pub fn is_lost(&self) -> bool {
        self.health.is_lost()
    }

    /// Why the device was lost (`None` while it works).
    pub fn lost_reason(&self) -> Option<String> {
        self.health.reason()
    }

    /// Uncaptured wgpu errors (validation, out of memory, internal) seen on
    /// this device so far. They are logged, not fatal.
    pub fn error_count(&self) -> u64 {
        self.health.error_count()
    }

    /// Mark the device as lost, as the driver would (tests of the recovery
    /// path; also usable by the application when it detects a dead device
    /// by other means, e.g. `SurfaceError::Lost` that does not go away).
    pub fn mark_lost(&self, reason: impl Into<String>) {
        self.health.lose(reason.into());
    }

    /// The same device with its own loss state, so that [`Gpu::mark_lost`]
    /// affects only engines built on the returned handle (tests that share
    /// devices).
    #[doc(hidden)]
    pub fn with_separate_health(&self) -> Self {
        Self { health: Arc::new(Health::default()), ..self.clone() }
    }

    /// A new device on the same instance, after this one was lost. Adapters
    /// are enumerated again (after a driver reset the old adapter may be
    /// gone). `surface`: the window surface the device must be able to
    /// present to (created from `self.instance`; it stays valid, but must
    /// be configured again with the new device).
    pub fn recreate(&self, surface: Option<&wgpu::Surface<'_>>) -> Result<Self, GpuError> {
        crate::diag::event(|| "device re-creation starts".into());
        let t0 = std::time::Instant::now();
        let r = pollster::block_on(Self::create(self.instance.clone(), surface));
        crate::diag::event(|| format!("device re-created in {:.0} ms", t0.elapsed().as_secs_f64() * 1e3));
        crate::diag::set(crate::diag::St::UiIdle);
        r
    }

    /// Create the device together with a surface for `target` (a window),
    /// with the graphics APIs `backends` (`None`: `WGPU_BACKEND` or wgpu's
    /// default). The surface is returned unconfigured; use
    /// [`Gpu::surface_config`].
    pub fn with_surface(
        target: impl Into<wgpu::SurfaceTarget<'static>> + Clone,
        backends: Option<wgpu::Backends>,
    ) -> Result<(Self, wgpu::Surface<'static>), GpuError> {
        Self::with_surface_from(None, target, backends)
    }

    /// [`Gpu::with_surface`] with a device begun earlier ([`Gpu::prestart`]),
    /// which is used if it can show the window.
    pub fn with_surface_from(
        early: Option<EarlyGpu>,
        target: impl Into<wgpu::SurfaceTarget<'static>> + Clone,
        backends: Option<wgpu::Backends>,
    ) -> Result<(Self, wgpu::Surface<'static>), GpuError> {
        crate::memlog::mark("before the GPU instance", None);
        let early = match early {
            Some(e) => e.wait(),
            None => first_choice(backends).and_then(early_device),
        };
        if let Some(gpu) = early {
            match gpu.instance.create_surface(target.clone()) {
                Ok(surface) if gpu.adapter.is_surface_supported(&surface) => {
                    crate::memlog::mark("GPU device", Some(&gpu.device));
                    return Ok((gpu, surface));
                }
                Ok(_) => log::warn!("the first GPU cannot show the window; trying every graphics API"),
                Err(e) => log::warn!("no surface on the first GPU ({e}); trying every graphics API"),
            }
        }
        let instance = new_instance(backends);
        let surface = instance.create_surface(target)?;
        crate::memlog::mark("GPU instance and surface", None);
        let gpu = pollster::block_on(Self::create(instance, Some(&surface)))?;
        crate::memlog::mark("GPU device", Some(&gpu.device));
        Ok((gpu, surface))
    }

    /// Begin creating the device on a thread of its own, before there is a
    /// window (it takes most of a program start). `backends` as for
    /// [`Gpu::with_surface`].
    pub fn prestart(backends: Option<wgpu::Backends>) -> Option<EarlyGpu> {
        let choice = first_choice(backends)?;
        let thread = std::thread::Builder::new().name("pdfrust-gpu-start".into()).spawn(move || early_device(choice)).ok()?;
        Some(EarlyGpu { thread })
    }

    /// Create a device without any surface (tests, CLI, benchmarks).
    pub fn headless() -> Result<Self, GpuError> {
        crate::diag::init();
        crate::diag::set(crate::diag::St::GpuCreate);
        crate::diag::event(|| "device creation starts".into());
        let t0 = std::time::Instant::now();
        let r = pollster::block_on(Self::create(new_instance(None), None));
        crate::diag::event(|| format!("device created in {:.0} ms", t0.elapsed().as_secs_f64() * 1e3));
        crate::diag::set(crate::diag::St::UiIdle);
        crate::diag::progress();
        r
    }

    async fn create(
        instance: wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
    ) -> Result<Self, GpuError> {
        crate::diag::set(crate::diag::St::GpuAdapter);
        // wgpu's pick first, then every other adapter that can show the
        // surface (another GPU, the same GPU through another API): a driver
        // that refuses the device must not end the program while another
        // way to the GPU works.
        let mut candidates: Vec<wgpu::Adapter> = Vec::new();
        let picked = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: surface,
                ..Default::default()
            })
            .await;
        let picked_err = picked.as_ref().err().map(|e| e.to_string());
        candidates.extend(picked.ok());
        let mut others = instance.enumerate_adapters(wgpu::Backends::all()).await;
        // Vello does not work through GL (its shader setup fails there), so
        // a GL adapter is only used when it is all the instance offers.
        let only_gl = others.iter().all(|a| a.get_info().backend == wgpu::Backend::Gl);
        others.retain(|a| surface.is_none_or(|s| a.is_surface_supported(s)) && (only_gl || a.get_info().backend != wgpu::Backend::Gl));
        if !only_gl {
            candidates.retain(|a| a.get_info().backend != wgpu::Backend::Gl);
        }
        // Hardware before software, Vulkan and DirectX 12 before GL.
        let rank = |a: &wgpu::Adapter| {
            let i = a.get_info();
            let kind = match i.device_type {
                wgpu::DeviceType::DiscreteGpu => 0,
                wgpu::DeviceType::IntegratedGpu => 1,
                wgpu::DeviceType::VirtualGpu => 2,
                wgpu::DeviceType::Other => 3,
                wgpu::DeviceType::Cpu => 4,
            };
            (kind, (i.backend == wgpu::Backend::Gl) as u8)
        };
        others.sort_by_key(rank);
        for a in others {
            let i = a.get_info();
            if !candidates.iter().any(|c| {
                let ci = c.get_info();
                ci.name == i.name && ci.backend == i.backend
            }) {
                candidates.push(a);
            }
        }
        if candidates.is_empty() {
            return Err(GpuError::NoAdapter(picked_err.unwrap_or_else(|| "no graphics adapter found".into())));
        }
        let mut failures = Vec::new();
        for adapter in candidates {
            let info = adapter.get_info();
            log::info!("GPU: {} ({:?}, {:?}, driver {} {})", info.name, info.backend, info.device_type, info.driver, info.driver_info);
            match Self::device(&adapter).await {
                Ok((device, queue)) => {
                    let health = Arc::new(Health::default());
                    install_handlers(&device, &health);
                    return Ok(Self { instance, adapter, device, queue, health });
                }
                Err(e) => {
                    log::warn!("GPU {} ({:?}) cannot be used: {e}", info.name, info.backend);
                    failures.push(format!("{} ({:?}): {e}", info.name, info.backend));
                }
            }
        }
        Err(GpuError::NoAdapter(failures.join("; ")))
    }

    async fn device(adapter: &wgpu::Adapter) -> Result<(wgpu::Device, wgpu::Queue), wgpu::RequestDeviceError> {
        // IMMEDIATES lets the compositor pass per-quad data inside the render
        // pass, so the UI thread never touches queue-level locks that the
        // raster thread's submissions hold (see `compositor.rs`).
        let optional = wgpu::Features::CLEAR_TEXTURE
            | wgpu::Features::PIPELINE_CACHE
            | wgpu::Features::TIMESTAMP_QUERY
            | wgpu::Features::IMMEDIATES;
        let features = adapter.features() & optional;
        let immediates = if features.contains(wgpu::Features::IMMEDIATES) {
            adapter.limits().max_immediate_size.min(128)
        } else {
            0
        };
        crate::diag::set(crate::diag::St::GpuDevice);
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("pdfrust"),
                required_features: features,
                required_limits: wgpu::Limits {
                    max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d,
                    max_immediate_size: immediates,
                    ..wgpu::Limits::default()
                },
                memory_hints: memory_hints(),
                ..Default::default()
            })
            .await?;
        Ok((device, queue))
    }

    /// Memory the adapter has of its own (dedicated video memory), when the
    /// graphics API tells: DXGI's `DedicatedVideoMemory`, or the largest
    /// device-local Vulkan heap. `None` on other APIs.
    pub fn dedicated_memory(&self) -> Option<u64> {
        #[cfg(windows)]
        if self.adapter.get_info().backend == wgpu::Backend::Dx12 {
            // SAFETY: a read-only query of the adapter wgpu made; the guard
            // is dropped right away.
            let desc = unsafe {
                let hal = self.adapter.as_hal::<wgpu::hal::api::Dx12>()?;
                hal.raw_adapter().GetDesc2().ok()?
            };
            return Some(desc.DedicatedVideoMemory as u64).filter(|&b| b > 0);
        }
        #[cfg(any(windows, target_os = "linux"))]
        if self.adapter.get_info().backend == wgpu::Backend::Vulkan {
            // SAFETY: as above; `vkGetPhysicalDeviceMemoryProperties` of
            // the physical device wgpu enumerated.
            let props = unsafe {
                let hal = self.adapter.as_hal::<wgpu::hal::api::Vulkan>()?;
                hal.shared_instance().raw_instance().get_physical_device_memory_properties(hal.raw_physical_device())
            };
            const DEVICE_LOCAL: u32 = 0x1;
            let n = (props.memory_heap_count as usize).min(props.memory_heaps.len());
            return props.memory_heaps[..n]
                .iter()
                .filter(|h| h.flags.as_raw() & DEVICE_LOCAL != 0)
                .map(|h| h.size)
                .max()
                .filter(|&b| b > 0);
        }
        None
    }

    /// `config` with its cache budgets fitted to this machine: see
    /// [`fit_budgets`]. Logs what it chose.
    pub fn fit_budgets(&self, config: EngineConfig) -> EngineConfig {
        let info = self.adapter.get_info();
        // An integrated GPU's "video memory" is system memory.
        let shared_memory = matches!(info.device_type, wgpu::DeviceType::IntegratedGpu | wgpu::DeviceType::Cpu);
        let ram = crate::memlog::system_memory();
        let vram = if shared_memory { None } else { self.dedicated_memory() };
        let out = fit_budgets(config, ram, vram, shared_memory);
        const MB: u64 = 1 << 20;
        log::info!(
            "memory: {} MB RAM, {} video memory -> tile cache {} MB, page cache {} MB",
            ram.map_or(0, |b| b / MB),
            match (shared_memory, vram) {
                (true, _) => "shared".to_string(),
                (false, Some(v)) => format!("{} MB", v / MB),
                (false, None) => "unknown".to_string(),
            },
            out.vram_budget / MB,
            out.page_cache_budget / MB
        );
        out
    }

    /// A surface configuration in a non-sRGB 8-bit format. Vello tiles and
    /// egui both produce gamma-encoded sRGB values, so everything is composited
    /// in gamma space and written to the surface unchanged.
    pub fn surface_config(
        &self,
        surface: &wgpu::Surface<'_>,
        width: u32,
        height: u32,
        present_mode: wgpu::PresentMode,
    ) -> Result<wgpu::SurfaceConfiguration, GpuError> {
        let caps = surface.get_capabilities(&self.adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| {
                matches!(f, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm)
            })
            .ok_or(GpuError::UnsupportedSurfaceFormat)?;
        let mut config = surface
            .get_default_config(&self.adapter, width.max(1), height.max(1))
            .ok_or(GpuError::UnsupportedSurfaceFormat)?;
        config.format = format;
        config.present_mode = present_mode;
        config.desired_maximum_frame_latency = 1;
        Ok(config)
    }
}

/// Device-lost callback and uncaptured-error handler of a new device. Both
/// hold only `health` (never the device: no reference cycle).
fn install_handlers(device: &wgpu::Device, health: &Arc<Health>) {
    let h = health.clone();
    device.set_device_lost_callback(move |reason, msg| {
        h.lose(match reason {
            wgpu::DeviceLostReason::Destroyed => format!("device destroyed {msg}").trim_end().to_string(),
            wgpu::DeviceLostReason::Unknown => if msg.is_empty() { "unknown reason".into() } else { msg },
        });
    });
    let h = health.clone();
    device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| h.uncaptured(&e)));
}

/// Smallest tile cache / page cache budget [`fit_budgets`] gives.
const MIN_BUDGET: u64 = 256 << 20;

/// `config`'s VRAM (tile cache) and page cache budgets for a machine with
/// `ram` bytes of memory and an adapter with `vram` bytes of its own
/// (`shared_memory`: an integrated GPU, whose textures live in system
/// memory). The budgets are only ever lowered from `config`'s (the
/// defaults are tuned for a desktop discrete GPU, and on one with 6 GB or
/// more and 12 GB of RAM or more they stay as they are):
/// - page cache: a sixteenth of the RAM;
/// - tile cache: a quarter of the dedicated video memory, or with shared
///   memory a sixteenth of the RAM (it competes with everything else);
///   unchanged when the video memory is unknown;
///
/// each at least [`MIN_BUDGET`].
pub(crate) fn fit_budgets(mut config: EngineConfig, ram: Option<u64>, vram: Option<u64>, shared_memory: bool) -> EngineConfig {
    let fit = |budget: u64, share: Option<u64>| share.map_or(budget, |s| budget.min(s.max(MIN_BUDGET)));
    config.page_cache_budget = fit(config.page_cache_budget, ram.map(|r| r / 16));
    let tiles = if shared_memory { ram.map(|r| r / 16) } else { vram.map(|v| v / 4) };
    config.vram_budget = fit(config.vram_budget, tiles);
    config
}

/// How wgpu's memory allocator (gpu-allocator, Vulkan and DirectX 12) sizes
/// the memory blocks it sub-allocates buffers and textures from.
///
/// wgpu's default (`Performance`) reserves a 128 MB device block and a
/// 64 MB host block as soon as the device exists (for its 0.5 MB of
/// internal buffers), grows them to 256 / 128 MB, and always keeps the last
/// block of each kind. On the NVIDIA driver measured all of it also counts
/// as the process's private bytes: an idle reader with no document held
/// 192 MB of blocks for 0.5 MB of allocations (+250 MB private).
///
/// Here device blocks start at 32 MB and double up to 256 MB (host blocks,
/// wgpu's half: 16 to 128 MB); a larger allocation gets a block of its own.
///
/// Smaller blocks reserve less but cost smoothness: frames over twice the
/// refresh interval in a `--bench-zoom` run on the print file (CMYK images,
/// the VRAM budget filled), GPU otherwise idle: 25-50 with 4-16 MB or
/// wgpu's `MemoryUsage` (8-64 MB), 4 on average with 16-64 MB (up to 74 ms
/// long), 3 with 16-128 MB, 1 with these (probably block allocations and
/// frees, some of them on the UI thread). Compare on a quiet GPU only: with
/// another program keeping it busy they all look the same.
///
/// Measurement override: `PDFRUST_MEMORY_HINTS=performance|memory|<min>-<max>`
/// (device block sizes in MB).
pub fn memory_hints() -> wgpu::MemoryHints {
    const MB: u64 = 1 << 20;
    match std::env::var("PDFRUST_MEMORY_HINTS").ok().as_deref() {
        Some("performance") => wgpu::MemoryHints::Performance,
        Some("memory") => wgpu::MemoryHints::MemoryUsage,
        Some(r) if r.contains('-') => {
            let (a, b) = r.split_once('-').unwrap_or_default();
            let (a, b) = (a.parse::<u64>().unwrap_or(32), b.parse::<u64>().unwrap_or(256));
            wgpu::MemoryHints::Manual { suballocated_device_memory_block_size: a * MB..b.max(a) * MB }
        }
        _ => wgpu::MemoryHints::Manual { suballocated_device_memory_block_size: 32 * MB..256 * MB },
    }
}

/// A device being created before there is a window ([`Gpu::prestart`]).
pub struct EarlyGpu {
    thread: std::thread::JoinHandle<Option<Gpu>>,
}

impl EarlyGpu {
    fn wait(self) -> Option<Gpu> {
        self.thread.join().unwrap_or_else(|_| {
            log::warn!("the early GPU setup panicked");
            None
        })
    }
}

/// Keep the shaders compiled for DirectX 12 in `dir` between starts (the
/// other APIs' drivers have caches of their own). Call before a [`Gpu`] is
/// made; only the first call counts.
pub fn set_shader_cache_dir(dir: std::path::PathBuf) {
    #[cfg(windows)]
    wgpu::hal::dx12::set_shader_cache_dir(dir);
    #[cfg(not(windows))]
    drop(dir);
}

/// The one graphics API worth trying before all others. Loading an API
/// costs a good part of a program start (DirectX 12 next to Vulkan took
/// 0.5 to 3 s on the machine measured), so the others are only loaded when
/// this one has no usable GPU. `None`: `WGPU_BACKEND` decides, or several
/// APIs were asked for.
fn first_choice(backends: Option<wgpu::Backends>) -> Option<wgpu::Backends> {
    match backends {
        Some(b) => (b.iter().count() == 1).then_some(b),
        None if wgpu::Backends::from_env().is_some() => None,
        // Also what wgpu picks when both work.
        None if cfg!(target_os = "macos") => Some(wgpu::Backends::METAL),
        None => Some(wgpu::Backends::VULKAN),
    }
}

/// The device of the fastest hardware GPU `backend` offers; `None` when
/// there is none or it refuses (the caller then tries every API).
fn early_device(backend: wgpu::Backends) -> Option<Gpu> {
    let instance = new_instance(Some(backend));
    let options = wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, ..Default::default() };
    let adapter = pollster::block_on(instance.request_adapter(&options)).ok()?;
    let info = adapter.get_info();
    if info.device_type == wgpu::DeviceType::Cpu || info.backend == wgpu::Backend::Gl {
        return None;
    }
    log::info!("GPU: {} ({:?}, {:?}, driver {} {})", info.name, info.backend, info.device_type, info.driver, info.driver_info);
    match pollster::block_on(Gpu::device(&adapter)) {
        Ok((device, queue)) => {
            let health = Arc::new(Health::default());
            install_handlers(&device, &health);
            Some(Gpu { instance, adapter, device, queue, health })
        }
        Err(e) => {
            log::warn!("GPU {} ({:?}) cannot be used: {e}", info.name, info.backend);
            None
        }
    }
}

fn new_instance(backends: Option<wgpu::Backends>) -> wgpu::Instance {
    wgpu::Instance::new(wgpu::InstanceDescriptor {
        display: None,
        // Vulkan, DirectX 12, Metal: the APIs with the compute shaders Vello
        // needs (GL only on request).
        backends: backends.or_else(wgpu::Backends::from_env).unwrap_or(wgpu::Backends::PRIMARY),
        flags: wgpu::InstanceFlags::from_build_config().with_env(),
        memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
        backend_options: wgpu::BackendOptions::from_env_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn budgets_fit_the_machine_and_never_grow() {
        const MB: u64 = 1 << 20;
        const GB: u64 = 1 << 30;
        let d = EngineConfig::default();
        let budgets = |ram, vram, shared| {
            let c = fit_budgets(EngineConfig::default(), ram, vram, shared);
            (c.vram_budget / MB, c.page_cache_budget / MB)
        };
        let defaults = (d.vram_budget / MB, d.page_cache_budget / MB);
        // A desktop with a discrete GPU keeps the defaults.
        assert_eq!(budgets(Some(32 * GB), Some(12 * GB), false), defaults);
        assert_eq!(budgets(Some(16 * GB), Some(6 * GB), false), defaults);
        // Nothing known: the defaults.
        assert_eq!(budgets(None, None, false), defaults);
        // Small discrete GPUs, small machines.
        assert_eq!(budgets(Some(16 * GB), Some(4 * GB), false), (1024, 768));
        assert_eq!(budgets(Some(8 * GB), Some(2 * GB), false), (512, 512));
        assert_eq!(budgets(Some(4 * GB), Some(GB), false), (256, 256));
        // Integrated GPUs: tiles live in system memory.
        assert_eq!(budgets(Some(16 * GB), None, true), (1024, 768));
        assert_eq!(budgets(Some(8 * GB), None, true), (512, 512));
        assert_eq!(budgets(Some(2 * GB), None, true), (256, 256));
        // Never above what was asked for.
        let small = EngineConfig { vram_budget: 64 * MB, page_cache_budget: 32 * MB, ..EngineConfig::default() };
        let c = fit_budgets(small, Some(64 * GB), Some(24 * GB), false);
        assert_eq!((c.vram_budget, c.page_cache_budget), (64 * MB, 32 * MB));
    }

    #[test]
    fn loss_is_reported_once_to_every_listener() {
        let h = Health::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let a = h.on_lost(Arc::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        }));
        let c = calls.clone();
        let b = h.on_lost(Arc::new(move || {
            c.fetch_add(10, Ordering::SeqCst);
        }));
        h.remove_listener(b);
        assert!(!h.is_lost() && h.reason().is_none());
        h.lose("TDR".into());
        h.lose("again".into());
        assert!(h.is_lost());
        assert_eq!(h.reason().as_deref(), Some("TDR"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // A listener registered after the loss runs right away.
        let c = calls.clone();
        h.on_lost(Arc::new(move || {
            c.fetch_add(100, Ordering::SeqCst);
        }));
        assert_eq!(calls.load(Ordering::SeqCst), 101);
        h.remove_listener(a);
    }
}
