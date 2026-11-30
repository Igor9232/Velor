<#
.SYNOPSIS
  Portable ZIP: dist\release\Velor-<version>-x64-portable.zip.

.DESCRIPTION
  Layout (one top-level folder, so "Extract all" does not spill files):

    Velor-<version>-x64-portable\
      Velor.exe              the reader (also its own installer: Velor.exe --install)
      pdfrust_shell.dll      the Explorer shell extension (thumbnails, preview pane);
                             registered only by an installation that opts in, never
                             by the ZIP (-AllowMissingShellExt builds without it)
      THIRD-PARTY-NOTICES.txt  the licenses of the open-source software Velor
                             includes (also in the program: About > Open-source licenses)
      LICENSE.txt, LICENCA-hr.txt  the Velor license: GNU AGPL 3.0 (English), Croatian summary
      README.txt             what the portable copy does and does not do

  Everything but the README comes from build-windows.ps1's output
  (dist\Velor). The portable copy registers nothing; it keeps its caches and
  settings in %LOCALAPPDATA%\Velor like an installed copy (PDFRUST_CACHE_DIR
  moves them).
#>
[CmdletBinding()]
param(
    [string]$Version,
    [string]$SourceDir,
    [string]$OutDir,
    [switch]$AllowMissingShellExt
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
if (-not $Version) { $Version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value }
if (-not $SourceDir) { $SourceDir = Join-Path $root 'dist\Velor' }
if (-not $OutDir) { $OutDir = Join-Path $root 'dist\release' }
$exe = Join-Path $SourceDir 'Velor.exe'
if (-not (Test-Path $exe)) { throw "$exe not found: run .\build-windows.ps1 first" }

$name = "Velor-$Version-x64-portable"
$stage = Join-Path ([IO.Path]::GetTempPath()) "pdfrust-zip-$PID\$name"
Remove-Item (Split-Path $stage -Parent) -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null
try {
    Copy-Item $exe $stage
    $dll = Join-Path $SourceDir 'pdfrust_shell.dll'
    if (Test-Path $dll) { Copy-Item $dll $stage }
    elseif ($AllowMissingShellExt) { Write-Warning "$dll not found: the ZIP is built without the shell extension" }
    else { throw "$dll not found: run .\build-windows.ps1 first (or pass -AllowMissingShellExt)" }
    # The license texts (required: the open-source licenses want their
    # notices to travel with the program).
    foreach ($l in 'THIRD-PARTY-NOTICES.txt', 'LICENSE.txt', 'LICENCA-hr.txt') {
        $p = Join-Path $SourceDir $l
        if (-not (Test-Path $p)) { throw "$p not found: run .\build-windows.ps1 first" }
        Copy-Item $p $stage
    }
    @"
Velor $Version (portable)

Run Velor.exe. Nothing is installed or registered: no Start menu entry,
no "Open with" entry, no file association.

Portable mode: this folder can live anywhere (a USB stick, a network share).
Velor.exe runs from here and never changes the system. The update check
(Settings > Updates, off by default) only tells a portable copy that a new
version exists and links the release notes; it never downloads or replaces
anything here - replace the folder yourself.

pdfrust_shell.dll is the optional Explorer extension (PDF thumbnails and the
preview pane). The portable copy does not use or register it; it is here so
that "Velor.exe --install" can offer it (an opt-in checkbox). It is
harmless to delete if you never install.

To install for the current user (Start menu, Open with, Settings > Default
apps), run:   Velor.exe --install
To remove such an installation: Settings > Apps, or Velor.exe --uninstall

Caches and settings: %LOCALAPPDATA%\Velor (set PDFRUST_CACHE_DIR to use
another folder, e.g. next to the executable on a USB stick).

Velor is free software under the GNU AGPL 3.0 (LICENSE.txt; in Croatian: LICENCA-hr.txt). The open-source
software it includes, and the licenses it is used under, are listed in
THIRD-PARTY-NOTICES.txt (also in Velor: About Velor > Open-source licenses).

Requirements: Windows 10 1809 or later, 64-bit CPU with SSE4.2, a GPU with
DirectX 12 or Vulkan.
"@ | Set-Content -Path (Join-Path $stage 'README.txt') -Encoding utf8

    New-Item -ItemType Directory -Force $OutDir | Out-Null
    $zip = Join-Path $OutDir "$name.zip"
    Remove-Item $zip -ErrorAction SilentlyContinue
    Compress-Archive -Path $stage -DestinationPath $zip -CompressionLevel Optimal
    $f = Get-Item $zip
    '{0}  {1:N1} MB' -f $f.FullName, ($f.Length / 1MB)
}
finally {
    Remove-Item (Split-Path $stage -Parent) -Recurse -Force -ErrorAction SilentlyContinue
}
