//! Memory checkpoints (measurement only). With `PDFRUST_MEMLOG=1` each
//! [`mark`] logs the process's private bytes (commit) and working set and,
//! given a device, what wgpu's memory allocator holds (bytes in live
//! allocations / bytes in memory blocks, and the block count). Without the
//! variable a mark is one relaxed atomic load.

use std::sync::atomic::{AtomicU8, Ordering};

use pdfrust_core::wgpu;

/// 0: not read yet, 1: off, 2: on.
static STATE: AtomicU8 = AtomicU8::new(0);

/// Whether `PDFRUST_MEMLOG` asks for memory checkpoints.
pub fn enabled() -> bool {
    match STATE.load(Ordering::Relaxed) {
        0 => {
            let on = std::env::var_os("PDFRUST_MEMLOG").is_some_and(|v| !v.is_empty() && v != "0");
            STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
        s => s == 2,
    }
}

/// (private bytes, working set) of this process.
pub fn process_memory() -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct Counters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set: usize,
            working_set: usize,
            quota_peak_paged_pool: usize,
            quota_paged_pool: usize,
            quota_peak_non_paged_pool: usize,
            quota_non_paged_pool: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
            private_usage: usize,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> isize;
            fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, cb: u32) -> i32;
        }
        let mut c = Counters { cb: std::mem::size_of::<Counters>() as u32, ..Default::default() };
        // SAFETY: the pseudo handle of this process and a correctly sized
        // PROCESS_MEMORY_COUNTERS_EX the call fills in.
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
        (ok != 0).then_some((c.private_usage as u64, c.working_set as u64))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Installed physical memory of the machine, bytes.
pub fn system_memory() -> Option<u64> {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct MemoryStatusEx {
            length: u32,
            memory_load: u32,
            total_phys: u64,
            avail_phys: u64,
            total_page_file: u64,
            avail_page_file: u64,
            total_virtual: u64,
            avail_virtual: u64,
            avail_extended_virtual: u64,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
        }
        let mut m = MemoryStatusEx { length: std::mem::size_of::<MemoryStatusEx>() as u32, ..Default::default() };
        // SAFETY: a correctly sized MEMORYSTATUSEX with its length set.
        let ok = unsafe { GlobalMemoryStatusEx(&mut m) };
        (ok != 0 && m.total_phys > 0).then_some(m.total_phys)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// With `PDFRUST_MEMLOG_HOLD_MS=<ms>`: sleep that long (an outside sampler
/// sees the end state of a `--screenshot` run before it exits).
pub fn hold() {
    if let Some(ms) = std::env::var("PDFRUST_MEMLOG_HOLD_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
        std::thread::sleep(std::time::Duration::from_millis(ms.min(60_000)));
    }
}

/// Log a checkpoint named `label` (see the module docs).
pub fn mark(label: &str, device: Option<&wgpu::Device>) {
    if enabled() {
        mark_slow(label, device);
    }
}

#[cold]
fn mark_slow(label: &str, device: Option<&wgpu::Device>) {
    const MB: f64 = 1048576.0;
    let (private, ws) = process_memory().unwrap_or((0, 0));
    let gpu = device.and_then(wgpu::Device::generate_allocator_report).map_or(String::new(), |r| {
        format!(
            "; wgpu allocator {:.1} MB in {} allocations, {:.1} MB in {} blocks",
            r.total_allocated_bytes as f64 / MB,
            r.allocations.len(),
            r.total_reserved_bytes as f64 / MB,
            r.blocks.len()
        )
    });
    log::info!("memlog {label}: private {:.1} MB, working set {:.1} MB{gpu}", private as f64 / MB, ws as f64 / MB);
    // `PDFRUST_MEMLOG=2`: what the GPU allocations are, by label.
    if std::env::var_os("PDFRUST_MEMLOG").is_some_and(|v| v == "2") {
        if let Some(r) = device.and_then(wgpu::Device::generate_allocator_report) {
            let mut by_name: std::collections::HashMap<String, (u64, usize)> = std::collections::HashMap::new();
            for a in &r.allocations {
                let e = by_name.entry(a.name.clone()).or_default();
                e.0 += a.size;
                e.1 += 1;
            }
            let mut v: Vec<_> = by_name.into_iter().collect();
            v.sort_by_key(|(_, (b, _))| std::cmp::Reverse(*b));
            for (name, (bytes, n)) in v.into_iter().take(16) {
                log::info!("memlog   {:>8.1} MB in {n:>3} x {name:?}", bytes as f64 / MB);
            }
            // Which allocations hold each memory block.
            for b in &r.blocks {
                let inside = r.allocations.get(b.allocations.clone()).unwrap_or_default();
                let used: u64 = inside.iter().map(|a| a.size).sum();
                let mut names: Vec<&str> = inside.iter().map(|a| a.name.as_str()).collect();
                names.sort_unstable();
                names.dedup();
                log::info!(
                    "memlog   block {:>6.1} MB: {:>6.1} MB in {} allocations ({})",
                    b.size as f64 / MB,
                    used as f64 / MB,
                    inside.len(),
                    names.join(", ")
                );
            }
        }
    }
}
