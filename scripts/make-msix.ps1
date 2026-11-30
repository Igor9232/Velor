<#
.SYNOPSIS
  Builds dist\release\PDFRUST-<version>-x64.msix with makeappx (Windows SDK),
  and signs it with scripts\sign.ps1 when a certificate is configured.

.DESCRIPTION
  * Stages dist\PDFRUST\pdfrust.exe with packaging\msix\AppxManifest.xml.
    pdfrust_shell.dll is not packaged: a COM shell extension in MSIX needs
    com:/desktop3: extension declarations (not written yet).
  * Tile and file-type logos (packaging\msix\assets.md lists them) are
    scaled from crates\pdfrust-app\assets\icon-256.png unless
    packaging\msix\Assets\ holds designed ones.
  * -Publisher must equal the signing certificate's Subject exactly, or
    the signed package will not install. Unsigned packages install only
    in developer mode via Add-AppxPackage -AllowUnsigned (Windows 11).

.EXAMPLE
  .\scripts\make-msix.ps1 -Publisher 'CN=Example d.o.o., O=Example d.o.o., C=HR' -PublisherDisplay 'Example d.o.o.'
#>
[CmdletBinding()]
param(
    [string]$Version,
    [string]$Publisher = $env:PDFRUST_MSIX_PUBLISHER,
    [string]$PublisherDisplay = $env:PDFRUST_MSIX_PUBLISHER_DISPLAY,
    [string]$SourceDir,
    [string]$OutDir,
    [switch]$NoSign
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
if (-not $Version) { $Version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value }
if (-not $SourceDir) { $SourceDir = Join-Path $root 'dist\PDFRUST' }
if (-not $OutDir) { $OutDir = Join-Path $root 'dist\release' }
if (-not $Publisher) {
    # A syntactically valid placeholder for local test packages only.
    $Publisher = 'CN=PDFRUST Unsigned Test'
    Write-Host "No -Publisher given: using '$Publisher' (test package; must match the certificate for release)." -ForegroundColor Yellow
}
if (-not $PublisherDisplay) { $PublisherDisplay = 'PDFRUST' }
if ($Version -notmatch '^(\d+)\.(\d+)\.(\d+)$') { throw "MSIX needs x.y.z, got '$Version'" }
$msixVersion = "$Version.0"

function Find-SdkTool([string]$name) {
    $c = Get-Command $name -ErrorAction SilentlyContinue
    if ($c) { return $c.Source }
    $kits = 'C:\Program Files (x86)\Windows Kits\10\bin'
    if (Test-Path $kits) {
        $hit = Get-ChildItem $kits -Directory | Where-Object Name -match '^10\.' | Sort-Object { [version]$_.Name } -Descending |
            ForEach-Object { Join-Path $_.FullName "x64\$name" } | Where-Object { Test-Path $_ } | Select-Object -First 1
        if ($hit) { return $hit }
    }
    return $null
}
$makeappx = Find-SdkTool 'makeappx.exe'
if (-not $makeappx) { Write-Host 'makeappx.exe not found (Windows SDK). MSIX not built.' -ForegroundColor Yellow; exit 2 }

$exe = Join-Path $SourceDir 'pdfrust.exe'
if (-not (Test-Path $exe)) { throw "$exe not found: run .\build-windows.ps1 first" }

$stage = Join-Path ([IO.Path]::GetTempPath()) "pdfrust-msix-$PID"
Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force (Join-Path $stage 'Assets') | Out-Null
try {
    Copy-Item $exe $stage
    $manifest = [IO.File]::ReadAllText((Join-Path $root 'packaging\msix\AppxManifest.xml'))
    $esc = { param($s) [Security.SecurityElement]::Escape($s) }
    $manifest = $manifest.Replace('__VERSION__', $msixVersion).Replace('__PUBLISHER__', (& $esc $Publisher)).Replace('__PUBLISHER_DISPLAY__', (& $esc $PublisherDisplay))
    [IO.File]::WriteAllText((Join-Path $stage 'AppxManifest.xml'), $manifest, (New-Object Text.UTF8Encoding $false))

    # Logos: name, width, height (packaging\msix\assets.md).
    $assets = @(
        @('StoreLogo.png', 50, 50), @('Square44x44Logo.png', 44, 44), @('Square150x150Logo.png', 150, 150),
        @('Wide310x150Logo.png', 310, 150), @('SmallTile.png', 71, 71), @('LargeTile.png', 310, 310), @('FileIcon.png', 44, 44)
    )
    $designed = Join-Path $root 'packaging\msix\Assets'
    Add-Type -AssemblyName System.Drawing
    $src = [Drawing.Image]::FromFile((Join-Path $root 'crates\pdfrust-app\assets\icon-256.png'))
    try {
        foreach ($a in $assets) {
            $target = Join-Path $stage "Assets\$($a[0])"
            $own = Join-Path $designed $a[0]
            if (Test-Path $own) { Copy-Item $own $target; continue }
            $bmp = New-Object Drawing.Bitmap $a[1], $a[2]
            $g = [Drawing.Graphics]::FromImage($bmp)
            $g.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            $side = [Math]::Min($a[1], $a[2])
            $g.DrawImage($src, [int](($a[1] - $side) / 2), [int](($a[2] - $side) / 2), $side, $side)
            $g.Dispose(); $bmp.Save($target, [Drawing.Imaging.ImageFormat]::Png); $bmp.Dispose()
        }
    }
    finally { $src.Dispose() }

    New-Item -ItemType Directory -Force $OutDir | Out-Null
    $msix = Join-Path $OutDir "PDFRUST-$Version-x64.msix"
    Remove-Item $msix -ErrorAction SilentlyContinue
    & $makeappx pack /o /h SHA256 /d $stage /p $msix
    if ($LASTEXITCODE -ne 0) { throw "makeappx failed ($LASTEXITCODE)" }
    if (-not $NoSign) { & (Join-Path $PSScriptRoot 'sign.ps1') -Files $msix }
    $f = Get-Item $msix
    '{0}  {1:N1} MB' -f $f.FullName, ($f.Length / 1MB)
}
finally {
    Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
}
