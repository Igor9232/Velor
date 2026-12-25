# Vendored wgpu-hal 30.0.2

wgpu-hal 30.0.2 as published on crates.io (MIT OR Apache-2.0,
https://github.com/gfx-rs/wgpu), used through `[patch.crates-io]` in the
workspace `Cargo.toml`. Local changes are marked with `pdfrust:` comments.

## Why

On DirectX 12 the shaders are compiled from HLSL by d3dcompiler_47.dll at
every start (drivers cache only what comes after that step): 2.5 to 5 s for
Vello's pipelines before the first page shows, on every PC without a Vulkan
driver.

## Changes

* `dx12::set_shader_cache_dir` (`src/dx12/shader_cache.rs`): the compiled
  shaders are kept in that folder, named after a 128-bit hash of the HLSL
  source, entry point, target and flags, with a checksum. Without a call
  nothing is read or written.
