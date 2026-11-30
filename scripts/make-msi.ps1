<#
.SYNOPSIS
  Builds the PDFRUST MSI (WiX v4/v5) from dist\PDFRUST into dist\release.

.DESCRIPTION
  Needs the WiX .NET tool: `dotnet tool install --global wix --version 5.0.2`
  and the util extension: `wix extension add --global WixToolset.Util.wixext/5.0.2`.
  Without WiX the script stops with a message (nothing is installed).

.PARAMETER Scope
  perUser (default; %LOCALAPPDATA%\Programs\PDFRUST, no elevation) or
  perMachine (%ProgramFiles%\PDFRUST, elevated).

.PARAMETER NoShellExt
  Leave the optional Explorer shell extension feature out of the MSI. By
  default it is included whenever dist\PDFRUST\pdfrust_shell.dll exists
  (build-windows.ps1 builds it) - as a feature that is OFF unless chosen at
  install time (msiexec ... SHELLEXTENSION=1), like the self-installer's
  opt-in checkbox.

.PARAMETER WithShellExt
  Require the shell extension feature (fail when the DLL is missing).

.EXAMPLE
  .\scripts\make-msi.ps1 -Scope perUser
#>
[CmdletBinding()]
param(
    [string]$Version,
    [ValidateSet('perUser', 'perMachine')][string]$Scope = 'perUser',
    [switch]$WithShellExt,
    [switch]$NoShellExt,
    [string]$SourceDir,
    [string]$OutDir
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
if (-not $Version) { $Version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value }
if (-not $SourceDir) { $SourceDir = Join-Path $root 'dist\PDFRUST' }
if (-not $OutDir) { $OutDir = Join-Path $root 'dist\release' }
# MSI versions are major.minor.build (each <= 255.255.65535); a pre-release
# suffix is not allowed.
if ($Version -notmatch '^\d{1,3}\.\d{1,3}\.\d{1,5}$') { throw "MSI needs a plain x.y.z version, got '$Version'" }

if (-not (Get-Command wix -ErrorAction SilentlyContinue)) {
    Write-Host 'WiX is not installed (dotnet tool install --global wix --version 5.0.2). MSI not built.' -ForegroundColor Yellow
    exit 2
}
$exe = Join-Path $SourceDir 'pdfrust.exe'
if (-not (Test-Path $exe)) { throw "$exe not found: run .\build-windows.ps1 first" }
$hasDll = Test-Path (Join-Path $SourceDir 'pdfrust_shell.dll')
if ($WithShellExt -and $NoShellExt) { throw '-WithShellExt and -NoShellExt exclude each other' }
if ($WithShellExt -and -not $hasDll) { throw 'pdfrust_shell.dll not found next to pdfrust.exe' }
$shell = if ($hasDll -and -not $NoShellExt) { 'yes' } else { 'no' }
if (-not $hasDll -and -not $NoShellExt) { Write-Warning 'pdfrust_shell.dll not found: the MSI is built without the optional shell extension feature' }
New-Item -ItemType Directory -Force $OutDir | Out-Null
$suffix = $Scope.ToLower()
$msi = Join-Path $OutDir "PDFRUST-$Version-x64-$suffix.msi"
$wxs = Join-Path $root 'packaging\wix\PDFRUST.wxs'
# The license texts installed next to the program.
$notices = Join-Path $root 'packaging'
foreach ($f in 'THIRD-PARTY-NOTICES.txt', 'LICENSE.txt', 'LICENCA-hr.txt') {
    if (-not (Test-Path (Join-Path $notices $f))) { throw "packaging\$f not found (THIRD-PARTY-NOTICES.txt: run scripts\make-notices.ps1)" }
}
& wix build $wxs -arch x64 -ext WixToolset.Util.wixext `
    -d "Scope=$Scope" -d "Version=$Version" -d "SourceDir=$SourceDir" -d "WithShellExt=$shell" -d "NoticesDir=$notices" `
    -o $msi
if ($LASTEXITCODE -ne 0) { throw "wix build failed ($LASTEXITCODE)" }
Remove-Item ([IO.Path]::ChangeExtension($msi, '.wixpdb')) -ErrorAction SilentlyContinue
$f = Get-Item $msi
'{0}  {1:N1} MB' -f $f.FullName, ($f.Length / 1MB)
