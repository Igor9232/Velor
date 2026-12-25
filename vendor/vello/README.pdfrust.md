# Vendored vello 0.12.0

vello 0.12.0 as published on crates.io (Apache-2.0 OR MIT,
https://github.com/linebender/vello), used through `[patch.crates-io]` in the
workspace `Cargo.toml`. Local changes are marked with `pdfrust:` comments.

## Why

Vello sizes its line, tile, segment and command-list buffers with constants
made for its heaviest test scenes: 160 MB of GPU memory for every renderer,
also for a page of plain text that uses a few percent of it. (On the NVIDIA
driver measured, GPU memory also counts as the process's private memory.)

## Changes

* `Renderer::set_small_buffers` / `small_buffers`: render with a quarter of
  those buffers (40 MB). A scene that does not fit is rendered incompletely,
  as with the full ones, so only for scenes known to fit:
  `pdfrust_scene::RegionCost::fits_small` decides, with the margin of
  `fits_vello`. Off by default.
* `WgpuEngine::release_pooled_buffers` (internal): the buffers of the old
  size are not kept when the size changes.
