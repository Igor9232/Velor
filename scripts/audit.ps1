<#
.SYNOPSIS
  Dependency audit: licenses, RustSec advisories, banned crates and
  sources (cargo-deny with deny.toml), for the workspace and fuzz/.

.DESCRIPTION
  Needs cargo-deny (`cargo install cargo-deny --locked`). The advisories
  check downloads the RustSec database (network); -Offline skips it and
  runs licenses, bans and sources only.

.EXAMPLE
  .\scripts\audit.ps1
  .\scripts\audit.ps1 -Offline
#>
[CmdletBinding()]
param(
    [switch]$Offline,
    [switch]$IncludeFuzz
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

if (-not (Get-Command cargo-deny -ErrorAction SilentlyContinue)) {
    Write-Host 'cargo-deny is not installed. Install it with:' -ForegroundColor Yellow
    Write-Host '  cargo install cargo-deny --locked'
    exit 2
}

$checks = if ($Offline) { @('licenses', 'bans', 'sources') } else { @('advisories', 'licenses', 'bans', 'sources') }
$failed = $false
$manifests = @('Cargo.toml')
if ($IncludeFuzz) { $manifests += 'fuzz/Cargo.toml' }
foreach ($m in $manifests) {
    Write-Host "== cargo deny ($m): $($checks -join ', ')"
    $cargoArgs = @('deny', '--manifest-path', $m, 'check') + $checks
    if ($Offline) { $cargoArgs = @('deny', '--manifest-path', $m, '--offline', 'check') + $checks }
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) { $failed = $true }
}
if ($failed) { Write-Host 'Audit found problems (see above).' -ForegroundColor Red; exit 1 }
Write-Host 'Audit clean.' -ForegroundColor Green
