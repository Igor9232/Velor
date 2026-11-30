//! Reproducer for the engine test stall (see `wait_gpu` in worker.rs),
//! without the engine: `N` threads each own a device and submit small GPU
//! jobs, waiting for each by polling (`--poll-us` microseconds between
//! polls, yielding; 0 = spin), while one thread keeps creating and dropping
//! further devices. Prints progress; exits with code 2 and "STALL" when
//! nothing progressed for 10 s.
//!
//! `cargo run --release -p pdfrust-render --example device_race -- --threads 16 --poll-us 20 --seconds 60`

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pdfrust_core::wgpu;
use pdfrust_render::Gpu;

fn main() {
    let mut threads = 16usize;
    let mut poll_us = 20u64;
    let mut seconds = 60u64;
    let mut create = true;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut v = || it.next().expect("value").parse::<u64>().expect("number");
        match a.as_str() {
            "--threads" => threads = v() as usize,
            "--poll-us" => poll_us = v(),
            "--seconds" => seconds = v(),
            "--no-create" => create = false,
            _ => panic!("unknown argument {a}"),
        }
    }
    let jobs = Arc::new(AtomicU64::new(0));
    let devices = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();
    for _ in 0..threads {
        let (jobs, stop) = (jobs.clone(), stop.clone());
        handles.push(std::thread::spawn(move || {
            let gpu = Gpu::headless().expect("gpu");
            let buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 1 << 20,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let buf2 = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 1 << 20,
                usage: wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            while !stop.load(Ordering::Relaxed) {
                let mut enc = gpu.device.create_command_encoder(&Default::default());
                for _ in 0..8 {
                    enc.copy_buffer_to_buffer(&buf, 0, &buf2, 0, 1 << 20);
                }
                gpu.queue.submit([enc.finish()]);
                let done = Arc::new(AtomicBool::new(false));
                let d = done.clone();
                gpu.queue.on_submitted_work_done(move || d.store(true, Ordering::Release));
                loop {
                    let _ = gpu.device.poll(wgpu::PollType::Poll);
                    if done.load(Ordering::Acquire) {
                        break;
                    }
                    if poll_us == 0 {
                        std::hint::spin_loop();
                    } else {
                        let until = Instant::now() + Duration::from_micros(poll_us);
                        while Instant::now() < until {
                            std::thread::yield_now();
                        }
                    }
                }
                jobs.fetch_add(1, Ordering::Relaxed);
            }
        }));
    }
    if create {
        let (devices, stop) = (devices.clone(), stop.clone());
        handles.push(std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                drop(Gpu::headless().expect("gpu"));
                devices.fetch_add(1, Ordering::Relaxed);
            }
        }));
    }
    let t0 = Instant::now();
    let mut last = (0, 0);
    let mut last_change = Instant::now();
    while t0.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(Duration::from_secs(1));
        let now = (jobs.load(Ordering::Relaxed), devices.load(Ordering::Relaxed));
        println!("{:5.1} s: {} GPU jobs, {} devices created", t0.elapsed().as_secs_f64(), now.0, now.1);
        if now.0 != last.0 && (!create || now.1 != last.1) {
            last_change = Instant::now();
        }
        last = now;
        if last_change.elapsed() > Duration::from_secs(10) {
            println!("STALL: no GPU job finished or no device created for 10 s");
            std::process::exit(2);
        }
    }
    stop.store(true, Ordering::Relaxed);
    let t1 = Instant::now();
    while handles.iter().any(|h| !h.is_finished()) {
        if t1.elapsed() > Duration::from_secs(20) {
            let n = handles.iter().filter(|h| !h.is_finished()).count();
            println!("STALL at shutdown: {n} threads did not finish within 20 s");
            std::process::exit(3);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    println!("ok");
}
