<#
.SYNOPSIS
  Fills the winget manifest templates (packaging\winget) from a built
  per-user MSI: version, SHA-256, MSI ProductCode, release date, and the
  public URLs given as parameters. Output: dist\release\winget\<version>\.

.DESCRIPTION
  Offline. The URL cannot be derived from the artifact: pass the public,
  permanent download URL (e.g. the GitHub release asset). Submitting the
  result is a manual step (a pull request to microsoft/winget-pkgs, e.g.
  with `wingetcreate submit <folder>` or `winget validate <folder>` first);
  see docs/release/RELEASING.md.

.EXAMPLE
  .\scripts\make-winget.ps1 -Msi dist\release\PDFRUST-0.2.0-x64-peruser.msi `
     -Url https://github.com/<owner>/<repo>/releases/download/v0.2.0/PDFRUST-0.2.0-x64-peruser.msi `
     -NotesUrl https://github.com/<owner>/<repo>/releases/tag/v0.2.0
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Msi,
    [Parameter(Mandatory)][string]$Url,
    [string]$NotesUrl = '',
    [string]$Version,
    [string]$OutDir
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
if (-not (Test-Path $Msi)) { throw "Not found: $Msi" }
if ($Url -notmatch '^https://') { throw 'The installer URL must be https://' }

function Get-MsiProperty([string]$path, [string]$name) {
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $db = $installer.GetType().InvokeMember('OpenDatabase', 'InvokeMethod', $null, $installer, @((Resolve-Path $path).Path, 0))
    $view = $db.GetType().InvokeMember('OpenView', 'InvokeMethod', $null, $db, @("SELECT Value FROM Property WHERE Property = '$name'"))
    $view.GetType().InvokeMember('Execute', 'InvokeMethod', $null, $view, $null) | Out-Null
    $rec = $view.GetType().InvokeMember('Fetch', 'InvokeMethod', $null, $view, $null)
    $v = if ($rec) { $rec.GetType().InvokeMember('StringData', 'GetProperty', $null, $rec, 1) } else { $null }
    $view.GetType().InvokeMember('Close', 'InvokeMethod', $null, $view, $null) | Out-Null
    [Runtime.InteropServices.Marshal]::ReleaseComObject($db) | Out-Null
    return $v
}

$productCode = Get-MsiProperty $Msi 'ProductCode'
$msiVersion = Get-MsiProperty $Msi 'ProductVersion'
if (-not $Version) { $Version = $msiVersion }
if ($Version -ne $msiVersion) { throw "Version $Version does not match the MSI's ProductVersion $msiVersion" }
$sha = (Get-FileHash $Msi -Algorithm SHA256).Hash.ToUpper()
if (-not $OutDir) { $OutDir = Join-Path $root "dist\release\winget\$Version" }
New-Item -ItemType Directory -Force $OutDir | Out-Null

$map = @{
    '{{VERSION}}' = $Version; '{{INSTALLER_URL}}' = $Url; '{{INSTALLER_SHA256}}' = $sha
    '{{PRODUCT_CODE}}' = $productCode; '{{RELEASE_DATE}}' = (Get-Date -Format 'yyyy-MM-dd'); '{{RELEASE_NOTES_URL}}' = $NotesUrl
}
foreach ($t in Get-ChildItem (Join-Path $root 'packaging\winget') -Filter '*.yaml') {
    $text = [IO.File]::ReadAllText($t.FullName)
    foreach ($k in $map.Keys) { $text = $text.Replace($k, $map[$k]) }
    if (-not $NotesUrl) { $text = ($text -split "`n" | Where-Object { $_ -notmatch '^ReleaseNotesUrl:' }) -join "`n" }
    if ($text -match '\{\{[A-Z_]+\}\}') { throw "Unfilled placeholder in $($t.Name): $($Matches[0])" }
    [IO.File]::WriteAllText((Join-Path $OutDir $t.Name), $text, (New-Object Text.UTF8Encoding $false))
}
Write-Host "winget manifests for $Version in $OutDir (ProductCode $productCode, SHA-256 $sha)"
if (Get-Command winget -ErrorAction SilentlyContinue) {
    winget validate --manifest $OutDir
}
