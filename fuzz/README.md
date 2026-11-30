# Fuzzing PDFRUST

Two layers over the same entry points:

| Layer | Where | Runs | Finds |
|---|---|---|---|
| Always-on mutation tests | `crates/<crate>/tests/fuzz_*.rs` | every `cargo test`, a few seconds each, fixed seeds | regressions of the hardening (Flate OOM, `/W` loops, recursion limits, name-tree DAGs, SMask amplification), panics, hangs, absurd allocations |
| Coverage-guided fuzzing (libFuzzer via cargo-fuzz) | `fuzz/` (this folder) | on demand / nightly CI, minutes to days | new bugs |

The target bodies are shared: `fuzz/shared/targets/*.rs` is compiled into
both the cargo-fuzz binaries (`src/lib.rs`) and the tests (`#[path]`), so a
crash found here reproduces in the test harness and vice versa.

```
fuzz/
  Cargo.toml          own [workspace] and [patch.crates-io] for vendor/hayro-*
  src/lib.rs          re-exports shared/ as pdfrust_fuzz::{syntax, scene, sign, edit, annot}
  fuzz_targets/*.rs   one libFuzzer target each (list below)
  shared/
    mutate.rs         xorshift64* + PDF/DER-aware mutators + token tables (no deps)
    seeds.rs          hand-made PDFs: valid minimal files and hostile structures (no deps)
    harness.rs        test-only: counting allocator, per-case thread + timeout, panic hook, minimizer
    targets/*.rs      the entry points
  seeds/pdf/          read-only seed corpus for every PDF target (from shared/seeds.rs)
  seeds/der/          certificates and CMS blobs (openssl-made, throwaway keys)
  dict/pdf.dict       libFuzzer dictionary: PDF keywords, keys, operators, evil numbers
  dict/asn1.dict      libFuzzer dictionary: DER tags, length forms, CMS/X.509 OIDs
  regressions/<crate>/  minimized crash inputs (open-*.bin: known, unfixed; fixed-*.bin: must stay fixed)
```

## Targets

| Target | Entry point | Seeds | Dictionary |
|---|---|---|---|
| `syntax_open` | hayro-syntax: open bytes, walk xref + objects + page tree, decode every stream (192 MB total budget per input on top of the library's own 2 GiB per-stream cap), lex every content stream | `seeds/pdf` + small `testdata/` files | `pdf.dict` |
| `syntax_password` | the same with a password (byte 0 = password length) | `seeds/pdf` | `pdf.dict` |
| `scene_record` | hayro-interpret via pdfrust-scene: display list of each page (all images decoded), CPU-side Vello encoding, text extraction + search (incl. regex), outline, links, named destinations, actions | `seeds/pdf` | `pdf.dict` |
| `sign_asn1` | pdfrust-sign `asn1`: `Reader`, `read_tlv` (all depths), every accessor | `seeds/der` | `asn1.dict` |
| `sign_cms` | CMS SignedData + X.509 (private modules) through `check_at`, the blob as a signature's `/Contents` with an exact `/ByteRange` (byte 0 picks the sub-filter unless it is `0x30`) | `seeds/der` | `asn1.dict` |
| `sign_check` | `has_signature_fields` + `check_at` on whole PDFs (incremental-update classifier), PDF date parser | `seeds/pdf` + signed test documents | `pdf.dict` |
| `edit_tools` | pdfrust-edit: open, extract/delete/rotate/insert/merge/split with an oracle (a tool that succeeds must write a file that reopens with the promised page count) | `seeds/pdf` | `pdf.dict` |
| `edit_range` | `parse_pages` (bytes 0-1 = page count) + `describe_pages` round trip | - | - |
| `annot_session` | pdfrust-annot: `EditSession`, fields, annotations, set values, toggle, markup/note/ink, `update_bytes`, reopen the saved file | `seeds/pdf` | `pdf.dict` |
| `annot_text` | PDFDocEncoding round trip, `parse_da`, `incr::read_trailer` | - | - |

Seeds made from the signed test documents of `crates/pdfrust-sign/tests/common`
are not checked in (they are regenerated deterministically by the tests);
`sign_check` still gets signed shapes from `seeds/pdf` and the dictionary.

## Prerequisites

* A nightly toolchain (libFuzzer instrumentation needs `-Z` flags):
  `rustup toolchain install nightly` (the repository pins 1.100.0 in
  `rust-toolchain.toml`; `cargo +nightly` overrides that for these commands).
* cargo-fuzz: `cargo install cargo-fuzz --locked`.
* The first build creates `fuzz/Cargo.lock` (this folder is its own
  workspace) and downloads `libfuzzer-sys`; commit that lock file.

Every PDF target can allocate a lot for a hostile input by design (the
library's cap is 2 GiB per decoded stream), so always pass
`-rss_limit_mb` and `-malloc_limit_mb`, and `-timeout` for hangs.

## Linux / WSL (primary; what CI runs)

```sh
cd fuzz
# One target, until stopped (Ctrl+C), with ASan (the default sanitizer):
cargo +nightly fuzz run syntax_open corpus/syntax_open seeds/pdf ../testdata -- \
    -dict=dict/pdf.dict -max_len=262144 -rss_limit_mb=4096 -malloc_limit_mb=3072 -timeout=20

# Short smoke run of every target (what the nightly CI job does):
for t in $(cargo +nightly fuzz list); do
  case $t in
    sign_asn1|sign_cms) seeds=seeds/der; dict=dict/asn1.dict ;;
    edit_range|annot_text) seeds=; dict= ;;
    *) seeds=seeds/pdf; dict=dict/pdf.dict ;;
  esac
  mkdir -p corpus/$t
  cargo +nightly fuzz run $t corpus/$t $seeds -- ${dict:+-dict=$dict} \
      -max_total_time=60 -max_len=262144 -rss_limit_mb=4096 -malloc_limit_mb=3072 -timeout=20 || exit 1
done

# Reproduce / minimize a crash:
cargo +nightly fuzz run syntax_open artifacts/syntax_open/crash-<hash>
cargo +nightly fuzz tmin syntax_open artifacts/syntax_open/crash-<hash>
# Shrink a grown corpus:
cargo +nightly fuzz cmin syntax_open corpus/syntax_open
# Coverage report (needs llvm-tools-preview):
cargo +nightly fuzz coverage syntax_open corpus/syntax_open
```

`../testdata` holds multi-megabyte files; libFuzzer skips inputs larger
than `-max_len` for mutation but still runs them once, so it is a useful
first pass. Drop it for long runs.

## Windows (MSVC)

libFuzzer works on `x86_64-pc-windows-msvc` with nightly. The default
`--sanitizer address` uses MSVC's AddressSanitizer, whose runtime DLL must
be on `PATH` (it ships with Visual Studio's C++ workload, "C++
AddressSanitizer" component):

```powershell
cd fuzz
# Put clang_rt.asan_dynamic-x86_64.dll on PATH (adjust edition / version):
$msvc = Get-ChildItem 'C:\Program Files\Microsoft Visual Studio\2022\*\VC\Tools\MSVC\*\bin\Hostx64\x64' | Select-Object -Last 1
$env:PATH = "$($msvc.FullName);$env:PATH"

cargo +nightly fuzz run syntax_open corpus\syntax_open seeds\pdf -- `
    -dict=dict\pdf.dict -max_len=262144 -rss_limit_mb=4096 -malloc_limit_mb=3072 -timeout=20

# Without ASan (no DLL needed; still finds panics, hangs, OOM, stack overflows):
cargo +nightly fuzz run -s none sign_cms corpus\sign_cms seeds\der -- -dict=dict\asn1.dict -timeout=20
```

Notes for Windows: `-fork=N` / `-jobs=N` work but `-workers` defaults to
half the cores; pass `-close_fd_mask=3` to silence the targets' stderr.
`edit_tools` writes into `%TEMP%\pdfrust-fuzz-edit-<pid>\` (and nothing
else); delete those folders after a run.

## Panics the library contains

pdfrust-scene and pdfrust-edit wrap parsing and interpretation in
`catch_unwind` so that one malformed page cannot take the application down.
`libfuzzer-sys` installs a panic hook that aborts on *every* panic, so under
cargo-fuzz a contained panic is reported as a crash too. That is intended:
a contained panic is still a bug in the parser (and a lost page for the
user). The always-on tests list contained panics without failing
(`PDFRUST_FUZZ_STRICT=1` makes them fail).

## The always-on tests

```
cargo test -p pdfrust-scene --test fuzz_syntax --test fuzz_scene
cargo test -p pdfrust-sign  --test fuzz_sign
cargo test -p pdfrust-edit  --test fuzz_edit
cargo test -p pdfrust-annot --test fuzz_annot
```

Each test prints (uncaptured, on stderr) its base seed and where it records
the case in progress, then a summary line: cases, time, slowest case, peak
heap of one case, contained panics. Environment variables:

| Variable | Effect |
|---|---|
| `PDFRUST_FUZZ_ITERS=n` | cases per test (default 80-4000 depending on the target's cost) |
| `PDFRUST_FUZZ_SECS=s` | wall-clock budget per test (default 4-6 s; the loop stops at whichever limit comes first) |
| `PDFRUST_FUZZ_SEED=x` | base seed (decimal or `0x..`); the test name is mixed in |
| `PDFRUST_FUZZ_ONLY=i` | run only case `i` (as printed by a failure) |
| `PDFRUST_FUZZ_STRICT=1` | contained panics fail the test |

A failure panics with the seed, the case number, the panic message and
location (or "hang" / "memory: peak N MiB"), and writes the input and an
in-process minimized copy to `target/tmp/fuzz-failures/`. A process abort
(stack overflow, failed allocation above the hard limit) cannot be caught:
`target/tmp/fuzz-failures/<test>.progress` then names the case that was
running.

Long soak run (release build, ten minutes per test):

```
$env:PDFRUST_FUZZ_ITERS=1000000; $env:PDFRUST_FUZZ_SECS=600
cargo test --release -p pdfrust-scene --test fuzz_syntax -- --nocapture
```

## When something is found

1. Minimize (`cargo fuzz tmin`, or take the `.min.bin` the test harness wrote).
2. Save it as `fuzz/regressions/<crate>/open-<short-description>.bin` and add
   an `#[ignore]`d test that runs it, with the panic message and location in
   a comment (the crate owner fixes the source).
3. After the fix, rename it to `fixed-<description>.bin` and drop the
   ignored test: the `*_regressions` test of the crate runs every `fixed-*`
   input on each `cargo test`.
