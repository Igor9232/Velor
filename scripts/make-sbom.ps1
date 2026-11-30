<#
.SYNOPSIS
  SBOM of the shipped binary (pdfrust-app and everything it links) as
  CycloneDX 1.5 JSON, from `cargo metadata` alone (offline with
  -Offline once the dependencies are fetched; no extra tool needed).

.DESCRIPTION
  Components: every package in pdfrust-app's resolved dependency graph for
  x86_64-pc-windows-msvc (normal dependencies, not dev/build), with
  version, license expression, purl (pkg:cargo/<name>@<version>), and the
  vendored hayro crates marked as patched local copies. The dependency
  graph is included. The application itself is listed under
  AGPL-3.0-only (LICENSE); the full third-party license
  texts are in packaging\THIRD-PARTY-NOTICES.txt (scripts\make-notices.ps1).
#>
[CmdletBinding()]
param(
    [string]$Out,
    [string]$Package = 'pdfrust-app',
    [string]$Target = 'x86_64-pc-windows-msvc',
    [switch]$Offline
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
if (-not $Out) { New-Item -ItemType Directory -Force 'dist\release' | Out-Null; $Out = 'dist\release\sbom.cdx.json' }

$cargoArgs = @('metadata', '--format-version', '1', '--filter-platform', $Target, '--locked')
if ($Offline) { $cargoArgs += '--offline' }
$json = & cargo @cargoArgs
if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
$meta = $json | ConvertFrom-Json

$byId = @{}
foreach ($p in $meta.packages) { $byId[$p.id] = $p }
$nodes = @{}
foreach ($n in $meta.resolve.nodes) { $nodes[$n.id] = $n }
$rootPkg = $meta.packages | Where-Object { $_.name -eq $Package } | Select-Object -First 1
if (-not $rootPkg) { throw "package $Package not in the workspace" }
# Velor itself is GNU AGPL 3.0 (LICENSE): the SPDX expression the
# workspace Cargo.toml declares for every pdfrust-* crate.
$ProductLicense = 'AGPL-3.0-only'
if ($rootPkg.license -ne $ProductLicense) { Write-Warning "$Package declares license '$($rootPkg.license)', not $ProductLicense (workspace Cargo.toml)" }

# Walk normal (non-dev, non-build) dependencies.
$seen = @{}
$queue = New-Object System.Collections.Queue
$queue.Enqueue($rootPkg.id)
while ($queue.Count) {
    $id = $queue.Dequeue()
    if ($seen.ContainsKey($id)) { continue }
    $seen[$id] = $true
    foreach ($d in $nodes[$id].deps) {
        $normal = $d.dep_kinds | Where-Object { $null -eq $_.kind }
        if ($normal) { $queue.Enqueue($d.pkg) }
    }
}

function Get-Ref($p) { "pkg:cargo/$($p.name)@$($p.version)" }
$components = @()
$deps = @()
foreach ($id in ($seen.Keys | Sort-Object)) {
    $p = $byId[$id]
    if ($id -eq $rootPkg.id) { continue }
    $c = [ordered]@{
        type = 'library'; 'bom-ref' = (Get-Ref $p); name = $p.name; version = $p.version; purl = (Get-Ref $p)
    }
    if ($p.license) { $c.licenses = @(@{ expression = $p.license }) }
    if ($p.source -and $p.source -notlike 'registry+*') { $c.properties = @(@{ name = 'cargo:source'; value = $p.source }) }
    if (-not $p.source) {
        $dir = Split-Path $p.manifest_path -Parent
        $rel = if ($dir.StartsWith($root, [StringComparison]::OrdinalIgnoreCase)) { $dir.Substring($root.Length).TrimStart('\', '/') } else { $dir }
        $c.properties = @(@{ name = 'cargo:local-path'; value = $rel })
        if ($p.manifest_path -match '[\\/]vendor[\\/]') { $c.description = 'Vendored copy with local changes (vendor/*/README.pdfrust.md)' }
    }
    $components += $c
}
foreach ($id in ($seen.Keys | Sort-Object)) {
    $on = @($nodes[$id].deps | Where-Object { $seen.ContainsKey($_.pkg) -and ($_.dep_kinds | Where-Object { $null -eq $_.kind }) } | ForEach-Object { Get-Ref $byId[$_.pkg] })
    $deps += [ordered]@{ ref = (Get-Ref $byId[$id]); dependsOn = $on }
}
$bom = [ordered]@{
    bomFormat = 'CycloneDX'; specVersion = '1.5'; serialNumber = "urn:uuid:$([guid]::NewGuid())"; version = 1
    metadata = [ordered]@{
        timestamp = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
        tools = @(@{ name = 'scripts/make-sbom.ps1 (cargo metadata)' })
        component = [ordered]@{ type = 'application'; 'bom-ref' = (Get-Ref $rootPkg); name = 'Velor'; version = $rootPkg.version; licenses = @(@{ expression = $ProductLicense }) }
    }
    components = $components
    dependencies = $deps
}
$outPath = if ([IO.Path]::IsPathRooted($Out)) { $Out } else { Join-Path $root $Out }
[IO.File]::WriteAllText($outPath, ($bom | ConvertTo-Json -Depth 12), (New-Object Text.UTF8Encoding $false))
"SBOM: $Out ($($components.Count) components)"
