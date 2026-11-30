# Builds the Windows application, Velor, into dist\Velor\Velor.exe (Cargo's
# binary target keeps its internal name, pdfrust.exe; it is copied out under
# the product name) and the Explorer shell extension next to it
# (dist\Velor\pdfrust_shell.dll): optimized (profile `dist`: fat LTO, one
# codegen unit), with the C runtime linked in so it runs without the
# Visual C++ Redistributable, with its icon and version information
# (crates/pdfrust-app/build.rs). Next to them: THIRD-PARTY-NOTICES.txt (the
# licenses of everything the program includes, regenerated first by
# scripts\make-notices.ps1 so that the copy compiled into Velor.exe is
# current; commit packaging\THIRD-PARTY-NOTICES.txt when it changes),
# LICENSE.txt and LICENCA-hr.txt.
#
# Usage (from the repository root, in PowerShell):
#   .\build-windows.ps1
#
# The executable needs a 64-bit CPU with SSE4.2 (x86-64-v2: Intel Nehalem / AMD Bulldozer
# or newer, about 2009 on) and a GPU with Vulkan or DirectX 12.

$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

# RUSTFLAGS replaces the flags of .cargo/config.toml, so the CPU level is
# repeated here. A separate target directory keeps these flags from forcing
# the everyday builds in target\ to rebuild.
# /OPT:REF drops functions and data nothing references; /OPT:ICF folds
# identical functions into one (generic code monomorphized for different
# types often compiles to the same machine code). Both only make the binary
# smaller: no code that runs changes. rustc already passes /OPT:REF,ICF for
# optimized builds; they are stated here so the size settings stay explicit
# and cannot be lost to a profile change (link.exe defaults to NOREF/NOICF
# when it writes a PDB).
$env:RUSTFLAGS = '-C target-cpu=x86-64-v2 -C target-feature=+crt-static -C link-arg=/OPT:REF -C link-arg=/OPT:ICF'
# The third-party notices of the dependency graph being built (Velor.exe
# embeds them; About > Open-source licenses).
& (Join-Path $PSScriptRoot 'scripts\make-notices.ps1')
cargo build --profile dist -p pdfrust-app --target-dir target\windows
if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }

$out = Join-Path $PSScriptRoot 'dist\Velor'
New-Item -ItemType Directory -Force $out | Out-Null
Copy-Item 'target\windows\dist\pdfrust.exe' (Join-Path $out 'Velor.exe') -Force
$exe = Get-Item (Join-Path $out 'Velor.exe')
'{0}  {1:N1} MB  version {2}' -f $exe.FullName, ($exe.Length / 1MB), $exe.VersionInfo.FileVersion

# The Explorer shell extension (PDF thumbnails and preview pane,
# crates/pdfrust-shellext), next to Velor.exe. Built on its own so its
# features are not unified with the app's; same flags (static C runtime:
# it loads into explorer's thumbnail host and prevhost.exe).
cargo build --profile dist -p pdfrust-shellext --target-dir target\windows
if ($LASTEXITCODE -ne 0) { throw "cargo build (shell extension) failed ($LASTEXITCODE)" }
Copy-Item 'target\windows\dist\pdfrust_shell.dll' (Join-Path $out 'pdfrust_shell.dll') -Force
$dll = Get-Item (Join-Path $out 'pdfrust_shell.dll')
'{0}  {1:N1} MB  version {2}' -f $dll.FullName, ($dll.Length / 1MB), $dll.VersionInfo.FileVersion

# The license texts next to the program (the same files an installation
# writes from the copies in Velor.exe: crates/pdfrust-app/src/install/legal.rs).
foreach ($f in 'THIRD-PARTY-NOTICES.txt', 'LICENSE.txt', 'LICENCA-hr.txt') {
    Copy-Item (Join-Path $PSScriptRoot "packaging\$f") (Join-Path $out $f) -Force
}
'{0}  THIRD-PARTY-NOTICES.txt, LICENSE.txt, LICENCA-hr.txt' -f $out
