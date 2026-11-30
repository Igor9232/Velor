<#
.SYNOPSIS
  Authenticode-signs files (exe, dll, msi, msix) with signtool: SHA-256
  file digest, RFC 3161 time-stamp, then `signtool verify /pa` on each.

.DESCRIPTION
  Exactly one certificate source is used, in this order:

  1. Certificate store:  -Thumbprint <SHA-1 thumbprint>   (env PDFRUST_SIGN_THUMBPRINT)
     The certificate with its private key in CurrentUser\My (or
     LocalMachine\My with -MachineStore), e.g. on a hardware token / EV
     certificate whose CSP is installed.
  2. PFX file:           -PfxPath <file> -PfxPassword <pw>
     (env PDFRUST_SIGN_PFX, PDFRUST_SIGN_PFX_PASSWORD). CI writes the file
     from a secret and deletes it afterwards.
  3. Azure Trusted Signing: -TrustedSigningEndpoint, -TrustedSigningAccount,
     -TrustedSigningProfile (env PDFRUST_TS_ENDPOINT/_ACCOUNT/_PROFILE) and
     -TrustedSigningDlib (path to Azure.CodeSigning.Dlib.dll from the
     Microsoft.Trusted.Signing.Client package; env PDFRUST_TS_DLIB).
     Authentication via the Azure identity environment
     (AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET) or az login.
     (Azure Key Vault certificates: use AzureSignTool instead; see
     docs/release/RELEASING.md.)

  With none configured the script prints a notice and exits 0 without
  touching the files (unsigned builds stay usable for testing).

.PARAMETER TimestampUrl
  RFC 3161 time-stamp server (default http://timestamp.digicert.com; for
  Trusted Signing http://timestamp.acs.microsoft.com is used by default).

.EXAMPLE
  .\scripts\sign.ps1 -Files dist\PDFRUST\pdfrust.exe -Thumbprint 0123...ABCD
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string[]]$Files,
    [string]$Thumbprint = $env:PDFRUST_SIGN_THUMBPRINT,
    [switch]$MachineStore,
    [string]$PfxPath = $env:PDFRUST_SIGN_PFX,
    [string]$PfxPassword = $env:PDFRUST_SIGN_PFX_PASSWORD,
    [string]$TrustedSigningEndpoint = $env:PDFRUST_TS_ENDPOINT,
    [string]$TrustedSigningAccount = $env:PDFRUST_TS_ACCOUNT,
    [string]$TrustedSigningProfile = $env:PDFRUST_TS_PROFILE,
    [string]$TrustedSigningDlib = $env:PDFRUST_TS_DLIB,
    [string]$TimestampUrl,
    [string]$Description = 'PDFRUST',
    [string]$DescriptionUrl = ''
)
$ErrorActionPreference = 'Stop'

$mode = if ($Thumbprint) { 'store' } elseif ($PfxPath) { 'pfx' } elseif ($TrustedSigningEndpoint -and $TrustedSigningAccount -and $TrustedSigningProfile) { 'trusted' } else { $null }
if (-not $mode) {
    Write-Host 'sign.ps1: no code-signing certificate configured (Thumbprint, PFX or Azure Trusted Signing); files left unsigned:' -ForegroundColor Yellow
    $Files | ForEach-Object { Write-Host "  $_" }
    exit 0
}

function Find-SignTool {
    $c = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($c) { return $c.Source }
    $kits = 'C:\Program Files (x86)\Windows Kits\10\bin'
    if (Test-Path $kits) {
        return Get-ChildItem $kits -Directory | Where-Object Name -match '^10\.' | Sort-Object { [version]$_.Name } -Descending |
            ForEach-Object { Join-Path $_.FullName 'x64\signtool.exe' } | Where-Object { Test-Path $_ } | Select-Object -First 1
    }
}
$signtool = Find-SignTool
if (-not $signtool) { throw 'signtool.exe not found (install the Windows SDK "Signing Tools" component)' }

foreach ($f in $Files) { if (-not (Test-Path $f)) { throw "Not found: $f" } }

$common = @('sign', '/fd', 'SHA256', '/td', 'SHA256', '/d', $Description)
if ($DescriptionUrl) { $common += @('/du', $DescriptionUrl) }
$metadata = $null
switch ($mode) {
    'store' {
        if (-not $TimestampUrl) { $TimestampUrl = 'http://timestamp.digicert.com' }
        $common += @('/sha1', $Thumbprint.Replace(' ', ''), '/tr', $TimestampUrl)
        if ($MachineStore) { $common += '/sm' }
    }
    'pfx' {
        if (-not $TimestampUrl) { $TimestampUrl = 'http://timestamp.digicert.com' }
        if (-not (Test-Path $PfxPath)) { throw "PFX not found: $PfxPath" }
        $common += @('/f', $PfxPath, '/tr', $TimestampUrl)
        if ($PfxPassword) { $common += @('/p', $PfxPassword) }
    }
    'trusted' {
        if (-not $TimestampUrl) { $TimestampUrl = 'http://timestamp.acs.microsoft.com' }
        if (-not $TrustedSigningDlib -or -not (Test-Path $TrustedSigningDlib)) {
            throw 'Azure Trusted Signing needs -TrustedSigningDlib (Azure.CodeSigning.Dlib.dll from the Microsoft.Trusted.Signing.Client NuGet package)'
        }
        $metadata = Join-Path ([IO.Path]::GetTempPath()) "pdfrust-ts-$PID.json"
        @{ Endpoint = $TrustedSigningEndpoint; CodeSigningAccountName = $TrustedSigningAccount; CertificateProfileName = $TrustedSigningProfile } |
            ConvertTo-Json | Set-Content -Path $metadata -Encoding utf8
        $common += @('/tr', $TimestampUrl, '/dlib', $TrustedSigningDlib, '/dmdf', $metadata)
    }
}

try {
    foreach ($f in $Files) {
        Write-Host "Signing $f ($mode)"
        & $signtool @common $f
        if ($LASTEXITCODE -ne 0) { throw "signtool sign failed for $f ($LASTEXITCODE)" }
        # /pa: the default Authenticode policy (not the driver policy); /all
        # checks every signature; /tw warns if a signature has no time-stamp.
        & $signtool verify /pa /all /tw $f
        if ($LASTEXITCODE -ne 0) { throw "signtool verify failed for $f ($LASTEXITCODE)" }
    }
}
finally {
    if ($metadata) { Remove-Item $metadata -ErrorAction SilentlyContinue }
}
Write-Host "Signed and verified $($Files.Count) file(s)." -ForegroundColor Green
