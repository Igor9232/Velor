<p align="center">
  <img src="site/assets/logo.png" width="112" height="112" alt="Velor icon" />
</p>

<h1 align="center">Velor</h1>

<p align="center">
  <strong>A GPU-first PDF reader, editor and CMYK prepress studio for Windows, written in Rust.</strong><br/>
  Free · open source (GNU AGPL 3.0) · no account · no telemetry · English &amp; Hrvatski
</p>

<p align="center">
  <a href="https://velor.voidown.com"><strong>Website</strong></a>
  &nbsp;·&nbsp;
  <a href="https://github.com/Igor9232/Velor/releases/latest"><strong>Download for Windows x64</strong></a>
  &nbsp;·&nbsp;
  <a href="#for-companies">Engine licensing &amp; custom work</a>
</p>

---

Velor renders PDF pages on the GPU: [hayro](https://github.com/LaurenzV/hayro) interprets the
PDF, a display list with a spatial index feeds [Vello](https://github.com/linebender/vello)
compute shaders on wgpu (DirectX 12 / Vulkan), and the UI ([egui](https://github.com/emilk/egui))
draws in the same render pass. The UI thread never parses, decodes or waits on the GPU; it
composites tiles that are already in video memory.

On the files it was built for (a 85 × 205 cm CMYK roll-up with two 10110 × 23693 px images,
182k-vector sheets) Velor shows a draft of the page in about 85 ms and scrolls at 240 Hz.

## What it does

- **Read:** tabs, search (regex, diacritics), text selection, outline, layers, attachments,
  reading modes, reflow, presentation, read aloud, screen-reader support.
- **Edit:** text and images on the page, 25+ annotation tools, forms (design, fill, FDF/XFDF,
  flatten), page organizer (merge, split, crop, rotate, watermarks, bookmarks), OCR (Windows OCR,
  local), redaction, sanitizing, encryption, PDF/A, optimization, export (DOCX, Markdown, HTML,
  CSV, SVG, images), compare.
- **Sign:** PAdES signatures with certificates, Windows CNG and smart cards, time-stamps, LTV,
  validation against the EU trusted lists.
- **Print production:** output preview with CMYK and spot plates, total area coverage,
  overprint simulation, ICC soft-proof, object inspector, page boxes, calibrated measurement,
  preflight profiles and fixups.

Everything is free, for commercial use too.

## Building

Windows 10 1809 or newer, x64, a GPU with DirectX 12 or Vulkan. The toolchain is pinned in
`rust-toolchain.toml` (rustup installs it on the first build).

```powershell
cargo run --release -p pdfrust-app -- path\to\file.pdf
cargo test --workspace
.\build-windows.ps1        # dist\Velor\Velor.exe and the shell extension
```

Internal crate and binary names are still `pdfrust` (the project's working name); the
product is Velor. `docs/release/RELEASING.md` describes releases and updates.

| Crate | What it is |
|---|---|
| `pdfrust-core` | Shared types, engine configuration, re-exports of wgpu / kurbo / peniko |
| `pdfrust-scene` | PDF → display list, spatial index, colour management, prepress analysis |
| `pdfrust-render` | GPU tile engine: scheduler, Vello rasterization, tile cache, compositor |
| `pdfrust-edit`, `pdfrust-annot` | Writing PDFs: content editing, annotations, forms, encryption |
| `pdfrust-sign` | PAdES signing and validation, X.509, EU trusted lists |
| `pdfrust-ocr` | Windows OCR text layers |
| `pdfrust-app` | The Velor application (winit + egui) |
| `pdfrust-shellext` | Explorer thumbnails and preview |
| `pdfrust-cli` | Command-line tools and test-data generator |

`vendor/` holds patched copies of three hayro crates (see `README.pdfrust.md` in each).

## License

Velor is free software under the **GNU Affero General Public License, version 3**
([LICENSE](LICENSE)). Copyright © 2026 Igor Lihtar. Third-party components keep their own
licenses ([packaging/THIRD-PARTY-NOTICES.txt](packaging/THIRD-PARTY-NOTICES.txt)).

The name "Velor" and its logo are not covered by the license: please give a modified version
you distribute a different name.

## For companies

The AGPL requires software that includes Velor, or is offered over a network with it, to be
released under the AGPL too. If you want to build Velor or its rendering engine into a product
you do not release that way, a **commercial license** is available. I also take **custom work**:
integrations, high-performance Rust and GPU systems, and prepress tooling for print shops.

Contact: **support@voidown.com**

## Contributing

Bug reports with the PDF that shows the problem help most. Pull requests are welcome; see
[CONTRIBUTING.md](CONTRIBUTING.md) (contributions need the contributor agreement there, so that
the commercial license above stays possible).

Code signing: [CODE_SIGNING.md](CODE_SIGNING.md).
