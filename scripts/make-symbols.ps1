<#
.SYNOPSIS
  Packs the release build's symbols (pdfrust.pdb, matching
  dist\PDFRUST\pdfrust.exe) as dist\release\PDFRUST-<version>-x64-symbols.zip,
  and optionally adds them to a symbol store (symstore layout) for
  debuggers and crash-dump symbolication.

.DESCRIPTION
  The PDB is not shipped to users. Keep the symbols ZIP of every released
  version (it is attached to the draft GitHub release); without the exact
  PDB, a minidump (pdfrust-crash.dmp) cannot be symbolicated.
  -SymbolStore <folder> also runs `symstore add` (Debugging Tools for
  Windows, part of the Windows SDK), which files the PDB and the EXE under
  <name>\<signature>\ as debuggers expect (`.sympath` / _NT_SYMBOL_PATH).
#>
[CmdletBinding()]
param(
    [string]$Version,
    [string]$Pdb,
    [string]$OutDir,
    [string]$SymbolStore
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
if (-not $Version) { $Version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value }
if (-not $Pdb) { $Pdb = Join-Path $root 'target\windows\dist\pdfrust.pdb' }
if (-not $OutDir) { $OutDir = Join-Path $root 'dist\release' }
$exe = Join-Path $root 'dist\PDFRUST\pdfrust.exe'
if (-not (Test-Path $Pdb)) { throw "$Pdb not found: run .\build-windows.ps1 first" }
if ((Get-Item $Pdb).LastWriteTimeUtc -lt (Get-Item (Join-Path $root 'target\windows\dist\pdfrust.exe')).LastWriteTimeUtc.AddMinutes(-10)) {
    Write-Warning 'pdfrust.pdb is older than the executable it should belong to'
}
New-Item -ItemType Directory -Force $OutDir | Out-Null
$zip = Join-Path $OutDir "PDFRUST-$Version-x64-symbols.zip"
Remove-Item $zip -ErrorAction SilentlyContinue
Compress-Archive -Path $Pdb, $exe -DestinationPath $zip -CompressionLevel Optimal
'{0}  {1:N1} MB' -f $zip, ((Get-Item $zip).Length / 1MB)

if ($SymbolStore) {
    $symstore = Get-Command symstore.exe -ErrorAction SilentlyContinue
    if (-not $symstore) {
        $c = 'C:\Program Files (x86)\Windows Kits\10\Debuggers\x64\symstore.exe'
        if (Test-Path $c) { $symstore = Get-Item $c }
    }
    if (-not $symstore) { throw 'symstore.exe not found (Windows SDK: Debugging Tools for Windows)' }
    & $symstore.Source add /f $Pdb /f $exe /s $SymbolStore /t PDFRUST /v $Version /c "release $Version"
    if ($LASTEXITCODE -ne 0) { throw "symstore failed ($LASTEXITCODE)" }
}
