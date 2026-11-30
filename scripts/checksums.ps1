<#
.SYNOPSIS
  Writes SHA256SUMS.txt for every release file in -Dir (sha256sum format:
  "<hex>  <name>", verifiable with `sha256sum -c` or Get-FileHash).
#>
[CmdletBinding()]
param([string]$Dir)
$ErrorActionPreference = 'Stop'
if (-not $Dir) { $Dir = Join-Path (Split-Path $PSScriptRoot -Parent) 'dist\release' }
$out = Join-Path $Dir 'SHA256SUMS.txt'
$lines = Get-ChildItem $Dir -File | Where-Object { $_.Name -ne 'SHA256SUMS.txt' } | Sort-Object Name | ForEach-Object {
    '{0}  {1}' -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower(), $_.Name
}
[IO.File]::WriteAllText($out, (($lines -join "`n") + "`n"), (New-Object Text.UTF8Encoding $false))
Get-Content $out
