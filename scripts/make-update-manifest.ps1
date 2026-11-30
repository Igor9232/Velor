<#
.SYNOPSIS
  Writes the signed update manifest for a built artifact (format and
  verification: docs/release/updates.md):
    <OutDir>\<channel>.json       the manifest (signed as these exact bytes)
    <OutDir>\<channel>.json.sig   detached signature file (ECDSA P-256, SHA-256)

.DESCRIPTION
  Signing, one of:
    -KeyPem <file>         EC P-256 private key (PEM, PKCS #8 or SEC1), signed
                           with openssl (Git for Windows ships one). Several
                           -KeyPem files (key rotation) give several signatures.
    -Signature <file>      a signature made elsewhere (HSM, Azure Key Vault
                           "ES256" sign of the .tbs file this script writes with
                           -Unsigned): 64 raw bytes r||s, or DER; with -PublicKey.
    -Unsigned              only write <channel>.json and <channel>.json.tbs (the
                           exact bytes to sign) for an offline signing ceremony.
  -Sequence must grow with every manifest of a channel (the app refuses a
  lower one: rollback protection); by default it is the UTC time in
  minutes since 2020-01-01, which only grows.

  -Kind: what the artifact is. 'exe' is the standalone Velor.exe that
  replaces the self-installed copy (%LOCALAPPDATA%\Programs\Velor) or a
  portable copy in place ("Update and restart"); scripts\release-github.ps1
  uses it for GitHub Releases. The others are installers the user runs.

.EXAMPLE
  .\scripts\make-update-manifest.ps1 -Artifact dist\release\PDFRUST-0.2.0-x64-peruser.msi -Version 0.2.0 `
     -Url https://example.invalid/PDFRUST-0.2.0-x64-peruser.msi -KeyPem C:\keys\update-2026.pem

.EXAMPLE
  .\scripts\make-update-manifest.ps1 -Kind exe -Artifact dist\release\Velor-0.2.0-x64.exe -Version 0.2.0 `
     -Url https://github.com/<owner>/<repo>/releases/download/v0.2.0/Velor-0.2.0-x64.exe -KeyPem C:\keys\update-2026.pem
#>
[CmdletBinding(DefaultParameterSetName = 'key')]
param(
    [Parameter(ParameterSetName = 'key', Mandatory)][Parameter(ParameterSetName = 'unsigned', Mandatory)][string]$Artifact,
    [Parameter(ParameterSetName = 'key', Mandatory)][Parameter(ParameterSetName = 'unsigned', Mandatory)][string]$Url,
    [string]$Version,
    [ValidateSet('stable', 'beta')][string]$Channel = 'stable',
    [string]$NotesUrl = '',
    [string]$MinimumOs = '10.0.17763',
    [ValidateSet('exe', 'msi-peruser', 'msi-permachine', 'msix', 'zip')][string]$Kind = 'msi-peruser',
    [long]$Sequence = 0,
    [int]$ValidDays = 90,
    [string]$OutDir,
    [Parameter(ParameterSetName = 'key')][string[]]$KeyPem,
    [Parameter(ParameterSetName = 'external', Mandatory)][string]$Signature,
    [Parameter(ParameterSetName = 'external', Mandatory)][string]$PublicKey,
    [Parameter(ParameterSetName = 'unsigned')][switch]$Unsigned,
    [string]$OpenSsl
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
if (-not $OutDir) { $OutDir = Join-Path $root 'dist\release' }
New-Item -ItemType Directory -Force $OutDir | Out-Null
$utf8 = New-Object Text.UTF8Encoding $false
$manifestPath = Join-Path $OutDir "$Channel.json"
$tbs = Join-Path $OutDir "$Channel.json.tbs"
# Domain separation and product name: exactly updater::SIG_PREFIX and
# updater::PRODUCT (crates\pdfrust-app\src\updater.rs).
$prefix = [Text.Encoding]::ASCII.GetBytes("Velor-update-manifest-v1`n")

if ($PSCmdlet.ParameterSetName -eq 'external') {
    # Attach a signature made elsewhere to the manifest an earlier -Unsigned
    # run wrote (its bytes must not change).
    if (-not (Test-Path $manifestPath) -or -not (Test-Path $tbs)) { throw "Run with -Unsigned first: $manifestPath and $tbs are needed" }
    $manifestBytes = [IO.File]::ReadAllBytes($manifestPath)
    $message = [IO.File]::ReadAllBytes($tbs)
    $expect = [byte[]]($prefix + $manifestBytes)
    if ($message.Length -ne $expect.Length -or (Compare-Object $message $expect -SyncWindow 0)) { throw "$tbs does not belong to $manifestPath" }
}
else {
    if (-not $Version) { $Version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value }
    if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "Version must be x.y.z, got '$Version'" }
    if ($Url -notmatch '^https://[^\s"]+$') { throw 'The artifact URL must be https://' }
    if ($NotesUrl -and $NotesUrl -notmatch '^https://[^\s"]+$') { throw 'The release notes URL must be https://' }
    if (-not (Test-Path $Artifact)) { throw "Not found: $Artifact" }
    if ($Kind -eq 'exe') {
        # The app refuses an `exe` that is not a Windows program; say so now.
        $head = New-Object byte[] 2
        $fs = [IO.File]::OpenRead((Resolve-Path $Artifact).Path)
        try { [void]$fs.Read($head, 0, 2) } finally { $fs.Dispose() }
        if ($Artifact -notmatch '\.exe$' -or $head[0] -ne 0x4D -or $head[1] -ne 0x5A) { throw "-Kind exe needs the program file (Velor.exe), got $Artifact" }
    }
    if ($Sequence -le 0) { $Sequence = [long][Math]::Floor(((Get-Date).ToUniversalTime() - [datetime]'2020-01-01').TotalMinutes) }
    $file = Get-Item $Artifact
    $now = (Get-Date).ToUniversalTime()
    # Field order is fixed and the text is written once: the signature
    # covers these exact bytes, so nothing may reformat the file afterwards.
    $manifest = [ordered]@{
        schema            = 1
        product           = 'Velor'
        channel           = $Channel
        version           = $Version
        sequence          = $Sequence
        published         = $now.ToString('yyyy-MM-ddTHH:mm:ssZ')
        expires           = $now.AddDays($ValidDays).ToString('yyyy-MM-ddTHH:mm:ssZ')
        arch              = 'x64'
        minimum_os        = $MinimumOs
        kind              = $Kind
        url               = $Url
        size              = $file.Length
        sha256            = (Get-FileHash $file.FullName -Algorithm SHA256).Hash.ToLower()
        release_notes_url = $NotesUrl
    }
    $json = (($manifest | ConvertTo-Json -Depth 3) -replace "`r`n", "`n") + "`n"
    [IO.File]::WriteAllText($manifestPath, $json, $utf8)
    $manifestBytes = [IO.File]::ReadAllBytes($manifestPath)
    # The signed message: a domain-separation prefix, then the manifest bytes.
    $message = [byte[]]($prefix + $manifestBytes)
    [IO.File]::WriteAllBytes($tbs, $message)
}
if ($PSCmdlet.ParameterSetName -eq 'unsigned' -or ($PSCmdlet.ParameterSetName -eq 'key' -and -not $KeyPem)) {
    Write-Host "Unsigned manifest: $manifestPath; sign the exact bytes of $tbs (ECDSA P-256, SHA-256) and run again with -Signature <sig> -PublicKey <pub> (same -OutDir and -Channel)." -ForegroundColor Yellow
    exit 0
}

function Get-OpenSsl {
    if ($OpenSsl) { return $OpenSsl }
    $c = Get-Command openssl -ErrorAction SilentlyContinue
    if ($c) { return $c.Source }
    $git = 'C:\Program Files\Git\usr\bin\openssl.exe'
    if (Test-Path $git) { return $git }
    throw 'openssl not found (pass -OpenSsl)'
}

# DER ECDSA-Sig-Value -> 64-byte r||s (each left-padded to 32 bytes).
function ConvertFrom-DerSignature([byte[]]$der) {
    if ($der.Length -eq 64) { return $der }
    $i = 0
    if ($der[$i++] -ne 0x30) { throw 'signature: not a DER SEQUENCE' }
    $len = $der[$i++]; if ($len -band 0x80) { $i += ($len -band 0x7f) }
    $out = New-Object byte[] 64
    foreach ($half in 0, 1) {
        if ($der[$i++] -ne 0x02) { throw 'signature: INTEGER expected' }
        $n = $der[$i++]
        [byte[]]$v = @($der[$i..($i + $n - 1)]); $i += $n
        while ($v.Length -gt 32 -and $v[0] -eq 0) { [byte[]]$v = @($v[1..($v.Length - 1)]) }
        if ($v.Length -gt 32) { throw 'signature: integer longer than 32 bytes' }
        [Array]::Copy([byte[]]$v, 0, $out, $half * 32 + (32 - $v.Length), $v.Length)
    }
    return $out
}

# SEC1 uncompressed public point (65 bytes, 0x04 || X || Y) from a PEM/DER
# SubjectPublicKeyInfo or a raw point; key id = first 8 bytes of its SHA-256.
function Get-PublicPoint([byte[]]$b) {
    if ($b.Length -eq 65 -and $b[0] -eq 4) { return $b }
    $text = [Text.Encoding]::ASCII.GetString($b)
    if ($text -match '-----BEGIN PUBLIC KEY-----([\s\S]+?)-----END') { $b = [Convert]::FromBase64String(($Matches[1] -replace '\s', '')) }
    if ($b.Length -lt 65) { throw 'public key too short' }
    $p = $b[($b.Length - 65)..($b.Length - 1)]
    if ($p[0] -ne 4) { throw 'public key: not an uncompressed P-256 point' }
    return [byte[]]$p
}
function Get-KeyId([byte[]]$point) {
    $h = [Security.Cryptography.SHA256]::Create().ComputeHash($point)
    return (($h[0..7] | ForEach-Object { $_.ToString('x2') }) -join '')
}

$sigs = @()
if ($PSCmdlet.ParameterSetName -eq 'external') {
    $point = Get-PublicPoint ([IO.File]::ReadAllBytes($PublicKey))
    $raw = ConvertFrom-DerSignature ([IO.File]::ReadAllBytes($Signature))
    $sigs += [ordered]@{ key_id = (Get-KeyId $point); alg = 'ES256'; sig = [Convert]::ToBase64String($raw) }
}
else {
    $ossl = Get-OpenSsl
    foreach ($k in $KeyPem) {
        $tmpSig = Join-Path ([IO.Path]::GetTempPath()) "pdfrust-upd-$PID.sig"
        $tmpPub = Join-Path ([IO.Path]::GetTempPath()) "pdfrust-upd-$PID.pub"
        try {
            & $ossl pkey -in $k -pubout -outform DER -out $tmpPub 2>$null
            if ($LASTEXITCODE -ne 0) { throw "openssl could not read the key $k" }
            $point = Get-PublicPoint ([IO.File]::ReadAllBytes($tmpPub))
            & $ossl dgst -sha256 -sign $k -out $tmpSig $tbs
            if ($LASTEXITCODE -ne 0) { throw "openssl signing failed with $k" }
            $raw = ConvertFrom-DerSignature ([IO.File]::ReadAllBytes($tmpSig))
            $sigs += [ordered]@{ key_id = (Get-KeyId $point); alg = 'ES256'; sig = [Convert]::ToBase64String($raw) }
        }
        finally { Remove-Item $tmpSig, $tmpPub -ErrorAction SilentlyContinue }
    }
}
$sigDoc = [ordered]@{ schema = 1; signatures = @($sigs) }
$sigPath = "$manifestPath.sig"
[IO.File]::WriteAllText($sigPath, ((($sigDoc | ConvertTo-Json -Depth 4) -replace "`r`n", "`n") + "`n"), $utf8)
Remove-Item $tbs -ErrorAction SilentlyContinue
Write-Host "Manifest $manifestPath signed by key(s) $(($sigs | ForEach-Object key_id) -join ', ')"
