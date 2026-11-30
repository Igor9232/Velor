<#
.SYNOPSIS
  Velor releases on GitHub with signed one-click self-updates (manifest
  kind "exe"): the update key once (-InitKey), then each release. The
  default -Repo, Igor9232/Velor, holds only releases (the source is
  elsewhere): the tag is made there by GitHub, at its default branch.

.DESCRIPTION
  One-time setup, -InitKey:
    Makes an ECDSA P-256 update-signing key (openssl; without openssl,
    Windows CNG) and stores the private key OUTSIDE the repository (default
    %USERPROFILE%\.pdfrust-keys\update-<year>.pem, readable only by you).
    Prints:
      * the UpdateKey entry to paste into UPDATE_KEYS in
        crates\pdfrust-app\src\updater.rs (a public key: commit it);
      * the update source https://github.com/<Repo>/releases/latest/download/,
        which this script compiles into release builds (PDFRUST_UPDATE_BASE;
        everyday builds stay unconfigured and never contact anything).
    Keep the .pem backed up offline: whoever has it can sign updates, and
    without it no installed copy accepts a new manifest.

  A release (default):
    1. Builds dist\Velor\Velor.exe with build-windows.ps1 and
       PDFRUST_UPDATE_BASE (and PDFRUST_UPDATE_PUBLISHER with -Publisher),
       unless -Exe <file> or -NoBuild uses an exe built that way already.
       The exe must contain the update source and every -KeyPem public key.
    2. Copies it to dist\release\v<version>\Velor-<version>-x64.exe and
       signs it with scripts\sign.ps1 when a certificate is configured there
       (otherwise it stays unsigned: with no -Publisher the app accepts it on
       the strength of the update key and SHA-256 alone).
    3. Writes <channel>.json and <channel>.json.sig (make-update-manifest.ps1
       -Kind exe; the artifact address is
       https://github.com/<Repo>/releases/download/v<version>/Velor-<version>-x64.exe)
       and SHA256SUMS.txt.
    4. Checks those files with the app's own verifier (cargo test
       updater::tests::verify_release_files; -SkipVerify skips it).
    5. Prints the gh commands, or runs them with -Publish (nothing is
       uploaded without -Publish). The release is titled "Velor <version>";
       its notes are -NotesFile, else a short text written next to the
       files (notes.md).

  -Refresh: re-sign the manifest of the release v<version> that is already
  on GitHub (new sequence and expiry: the app does not act on a manifest
  past its expiry, -ValidDays, default 90) and replace it there. The exe is
  downloaded from the release (never rebuilt: its SHA-256 is in the
  manifest).

  Requires: openssl (Git for Windows has one), the GitHub CLI `gh` (logged
  in: gh auth login) for -Publish / -Refresh.

.EXAMPLE
  .\scripts\release-github.ps1 -InitKey
.EXAMPLE
  .\scripts\release-github.ps1 -KeyPem $env:USERPROFILE\.pdfrust-keys\update-2026.pem
.EXAMPLE
  .\scripts\release-github.ps1 -KeyPem $env:USERPROFILE\.pdfrust-keys\update-2026.pem -Publish
.EXAMPLE
  .\scripts\release-github.ps1 -KeyPem $env:USERPROFILE\.pdfrust-keys\update-2026.pem -Refresh -Version 0.2.0 -Publish
#>
[CmdletBinding(DefaultParameterSetName = 'release')]
param(
    [Parameter(ParameterSetName = 'init', Mandatory)][switch]$InitKey,
    [Parameter(ParameterSetName = 'init')][string]$KeyOut,
    [string]$Repo = 'Igor9232/Velor',
    [Parameter(ParameterSetName = 'release', Mandatory)][string[]]$KeyPem,
    [Parameter(ParameterSetName = 'release')][string]$Version,
    [Parameter(ParameterSetName = 'release')][ValidateSet('stable', 'beta')][string]$Channel = 'stable',
    [Parameter(ParameterSetName = 'release')][string]$Exe,
    [Parameter(ParameterSetName = 'release')][switch]$NoBuild,
    [Parameter(ParameterSetName = 'release')][string]$Publisher = '',
    [Parameter(ParameterSetName = 'release')][string]$NotesFile,
    [Parameter(ParameterSetName = 'release')][int]$ValidDays = 90,
    [Parameter(ParameterSetName = 'release')][switch]$Refresh,
    [Parameter(ParameterSetName = 'release')][switch]$SkipVerify,
    [Parameter(ParameterSetName = 'release')][switch]$Publish,
    [string]$OpenSsl
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$utf8 = New-Object Text.UTF8Encoding $false
if ($Repo -notmatch '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$') { throw "-Repo must be <owner>/<name>, got '$Repo'" }
$base = "https://github.com/$Repo/releases/latest/download/"
$updaterRs = Join-Path $root 'crates\pdfrust-app\src\updater.rs'

function Find-OpenSsl {
    if ($OpenSsl) { return $OpenSsl }
    $c = Get-Command openssl -ErrorAction SilentlyContinue
    if ($c) { return $c.Source }
    foreach ($p in 'C:\Program Files\Git\usr\bin\openssl.exe', 'C:\Program Files\Git\mingw64\bin\openssl.exe') {
        if (Test-Path $p) { return $p }
    }
    return $null
}

# The 65-byte SEC1 uncompressed point (04 || X || Y) of a PEM key.
function Get-PublicPoint([string]$ossl, [string]$pem) {
    $tmp = Join-Path ([IO.Path]::GetTempPath()) "pdfrust-pub-$PID.der"
    try {
        & $ossl pkey -in $pem -pubout -outform DER -out $tmp 2>$null
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path $tmp)) { throw "openssl could not read the key $pem" }
        $b = [IO.File]::ReadAllBytes($tmp)
    }
    finally { Remove-Item $tmp -ErrorAction SilentlyContinue }
    if ($b.Length -lt 65) { throw "$pem : public key too short" }
    [byte[]]$p = $b[($b.Length - 65)..($b.Length - 1)]
    if ($p[0] -ne 4) { throw "$pem : not an uncompressed P-256 point" }
    return , $p
}

# updater::key_id: the first 8 bytes of SHA-256 of the point, lowercase hex.
function Get-KeyId([byte[]]$point) {
    $h = [Security.Cryptography.SHA256]::Create().ComputeHash($point)
    return (($h[0..7] | ForEach-Object { $_.ToString('x2') }) -join '')
}

function Get-Hex([byte[]]$b) { return (($b | ForEach-Object { $_.ToString('x2') }) -join '') }

# The bytes of `needle` occur in `haystack` (both read as Latin-1: one char per byte).
function Test-Contains([byte[]]$haystack, [byte[]]$needle) {
    $latin1 = [Text.Encoding]::GetEncoding(28591)
    return $latin1.GetString($haystack).Contains($latin1.GetString($needle))
}

# A command line as it can be pasted into PowerShell.
function Format-Command([string[]]$a) {
    return (($a | ForEach-Object { if ($_ -match '[\s"''`$]') { "'" + ($_ -replace "'", "''") + "'" } else { $_ } }) -join ' ')
}

function Invoke-Gh([string[]]$a) {
    Write-Host ('  gh ' + (Format-Command $a)) -ForegroundColor Cyan
    if ($Publish) {
        & gh @a
        if ($LASTEXITCODE -ne 0) { throw "gh $($a[0]) $($a[1]) failed ($LASTEXITCODE)" }
    }
}

# ------------------------------------------------------------------ -InitKey
if ($InitKey) {
    if (-not $KeyOut) { $KeyOut = Join-Path $env:USERPROFILE (".pdfrust-keys\update-{0}.pem" -f (Get-Date).Year) }
    $KeyOut = [IO.Path]::GetFullPath($KeyOut)
    if ($KeyOut.StartsWith($root.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) { throw "Keep the private key outside the repository ($root): choose another -KeyOut" }
    if (Test-Path $KeyOut) { throw "$KeyOut exists: a key is never overwritten (choose another -KeyOut)" }
    New-Item -ItemType Directory -Force (Split-Path $KeyOut -Parent) | Out-Null
    $ossl = Find-OpenSsl
    if ($ossl) {
        & $ossl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out $KeyOut 2>$null
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path $KeyOut)) { throw 'openssl could not make the key' }
        $point = Get-PublicPoint $ossl $KeyOut
        $how = "openssl ($ossl)"
    }
    else {
        # Windows CNG: an exportable P-256 key, written as PKCS #8 PEM.
        $cp = New-Object Security.Cryptography.CngKeyCreationParameters
        $cp.ExportPolicy = [Security.Cryptography.CngExportPolicies]::AllowPlaintextExport
        $key = [Security.Cryptography.CngKey]::Create([Security.Cryptography.CngAlgorithm]::ECDsaP256, $null, $cp)
        try {
            $pkcs8 = $key.Export([Security.Cryptography.CngKeyBlobFormat]::Pkcs8PrivateBlob)
            # BCRYPT_ECCPUBLIC_BLOB: magic (4), cbKey (4), X (32), Y (32).
            $blob = $key.Export([Security.Cryptography.CngKeyBlobFormat]::EccPublicBlob)
            [byte[]]$point = @([byte]4) + $blob[8..71]
        }
        finally { $key.Dispose() }
        $b64 = [Convert]::ToBase64String($pkcs8)
        $lines = for ($i = 0; $i -lt $b64.Length; $i += 64) { $b64.Substring($i, [Math]::Min(64, $b64.Length - $i)) }
        [IO.File]::WriteAllText($KeyOut, "-----BEGIN PRIVATE KEY-----`n$($lines -join "`n")`n-----END PRIVATE KEY-----`n", [Text.Encoding]::ASCII)
        $how = 'Windows CNG (no openssl found; signing releases needs openssl)'
    }
    # Only the current user may read the private key.
    try {
        & icacls $KeyOut /inheritance:r /grant:r "$($env:USERDOMAIN)\$($env:USERNAME):F" | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "icacls exit code $LASTEXITCODE" }
    }
    catch { Write-Warning "Could not restrict access to $KeyOut ($_); do it by hand." }
    $id = Get-KeyId $point
    $hexBytes = @($point | ForEach-Object { '0x{0}' -f $_.ToString('x2') })
    $rows = for ($i = 0; $i -lt 65; $i += 13) { '            ' + (($hexBytes[$i..([Math]::Min($i + 12, 64))]) -join ', ') + ',' }
    $made = (Get-Date).ToUniversalTime().ToString('yyyy-MM-dd')
    $entry = @(
        "    // $(Split-Path $KeyOut -Leaf), made $made. A public key: commit it; the .pem stays offline.",
        '    UpdateKey {',
        "        id: ""$id"",",
        '        sec1: [',
        ($rows -join "`n"),
        '        ],',
        '        status: KeyStatus::Active,',
        '    },'
    ) -join "`n"
    $snippet = "pub const UPDATE_KEYS: &[UpdateKey] = &[`n$entry`n];"
    $public = @(
        "Velor update key $id ($made)",
        "SEC1 point (PDFRUST_VERIFY_RELEASE_KEY): $(Get-Hex $point)",
        '',
        "Paste into $updaterRs (replacing the empty table; during a rotation add the entry):",
        '',
        $snippet,
        '',
        "Update source of $Repo (compiled in by scripts\release-github.ps1 as PDFRUST_UPDATE_BASE):",
        "  $base"
    ) -join "`n"
    [IO.File]::WriteAllText("$KeyOut.public.txt", $public + "`n", $utf8)
    Write-Host "Private key: $KeyOut (made with $how)" -ForegroundColor Green
    Write-Host 'Back it up offline (two copies, apart). Never commit it, never paste it anywhere.' -ForegroundColor Yellow
    Write-Host ''
    Write-Host $public
    Write-Host ''
    Write-Host "Saved the public part to $KeyOut.public.txt. Next: paste the entry, commit, then run"
    Write-Host "  .\scripts\release-github.ps1 -KeyPem '$KeyOut'" -ForegroundColor Cyan
    exit 0
}

# ------------------------------------------------------------------ a release
if (-not $Version) { $Version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value }
if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "Version must be x.y.z, got '$Version'" }
$tag = "v$Version"
$assetName = "Velor-$Version-x64.exe"
$outDir = Join-Path $root "dist\release\$tag"
$asset = Join-Path $outDir $assetName
$url = "https://github.com/$Repo/releases/download/$tag/$assetName"
$notesUrl = "https://github.com/$Repo/releases/tag/$tag"
if (($Publish -or $Refresh) -and -not (Get-Command gh -ErrorAction SilentlyContinue)) { throw 'gh (GitHub CLI) not found: https://cli.github.com, then gh auth login' }
$ossl = Find-OpenSsl
if (-not $ossl) { throw 'openssl not found (Git for Windows ships one; or pass -OpenSsl)' }

# Every signing key must be one the app embeds, or no copy accepts the manifest.
$source = [IO.File]::ReadAllText($updaterRs)
$points = @()
foreach ($k in $KeyPem) {
    if (-not (Test-Path $k)) { throw "Not found: $k" }
    $p = Get-PublicPoint $ossl $k
    $id = Get-KeyId $p
    if ($source -notmatch ('id:\s*"' + $id + '"')) {
        throw "Key $id ($k) is not in UPDATE_KEYS of $updaterRs. Paste the entry that -InitKey printed (see $k.public.txt), commit it, then release."
    }
    $points += , $p
    Write-Host "Signing key $id ($k)"
}
New-Item -ItemType Directory -Force $outDir | Out-Null

if ($Refresh) {
    # The exe exactly as published (its SHA-256 goes into the manifest).
    if ($Exe) { Copy-Item $Exe $asset -Force }
    else {
        & gh release download $tag --repo $Repo --pattern $assetName --dir $outDir --clobber
        if ($LASTEXITCODE -ne 0) { throw "could not download $assetName of $tag from $Repo" }
    }
}
else {
    if ($Exe) { $built = (Resolve-Path $Exe).Path }
    else {
        $built = Join-Path $root 'dist\Velor\Velor.exe'
        if (-not $NoBuild) {
            $saved = @{ Base = $env:PDFRUST_UPDATE_BASE; Publisher = $env:PDFRUST_UPDATE_PUBLISHER; Flags = $env:RUSTFLAGS }
            Push-Location $root
            try {
                $env:PDFRUST_UPDATE_BASE = $base
                $env:PDFRUST_UPDATE_PUBLISHER = $Publisher
                Write-Host "Building with PDFRUST_UPDATE_BASE=$base$(if ($Publisher) { " and PDFRUST_UPDATE_PUBLISHER=$Publisher" })"
                & (Join-Path $root 'build-windows.ps1')
            }
            finally {
                Pop-Location
                $env:PDFRUST_UPDATE_BASE = $saved.Base
                $env:PDFRUST_UPDATE_PUBLISHER = $saved.Publisher
                $env:RUSTFLAGS = $saved.Flags
            }
        }
    }
    if (-not (Test-Path $built)) { throw "Not found: $built (build it, or pass -Exe)" }
    # The exe must check this repository, with these keys, and be this version.
    $bytes = [IO.File]::ReadAllBytes($built)
    if (-not (Test-Contains $bytes ([Text.Encoding]::ASCII.GetBytes($base)))) {
        throw "$built was not built with PDFRUST_UPDATE_BASE=${base}: it would never look for updates (run without -NoBuild / -Exe)"
    }
    foreach ($p in $points) {
        if (-not (Test-Contains $bytes $p)) { throw "$built does not contain the key $(Get-KeyId $p): rebuild after pasting it into UPDATE_KEYS" }
    }
    $fileVersion = (Get-Item $built).VersionInfo.ProductVersion
    if ($fileVersion -and -not $fileVersion.StartsWith($Version)) { throw "$built is version $fileVersion, not $Version" }
    Copy-Item $built $asset -Force
    # Authenticode when a certificate is configured (scripts\sign.ps1 leaves
    # the file unsigned otherwise).
    & (Join-Path $PSScriptRoot 'sign.ps1') -Files $asset -Description 'Velor' -DescriptionUrl "https://github.com/$Repo"
    if ($Publisher) {
        $sig = Get-AuthenticodeSignature $asset
        $cn = if ($sig.SignerCertificate) { $sig.SignerCertificate.GetNameInfo([Security.Cryptography.X509Certificates.X509NameType]::SimpleName, $false) } else { '' }
        if ($sig.Status -ne 'Valid' -or $cn -ne $Publisher) {
            throw "With -Publisher '$Publisher' the app accepts only updates signed by it; $asset is $($sig.Status) (signer '$cn')"
        }
    }
}

# The manifest, its signature and the checksums.
$m = @{ Artifact = $asset; Url = $url; Version = $Version; Channel = $Channel; NotesUrl = $notesUrl; Kind = 'exe'; ValidDays = $ValidDays; OutDir = $outDir; KeyPem = $KeyPem; OpenSsl = $ossl }
& (Join-Path $PSScriptRoot 'make-update-manifest.ps1') @m
$manifest = Join-Path $outDir "$Channel.json"
$sigFile = "$manifest.sig"
$sums = Join-Path $outDir 'SHA256SUMS.txt'
$sumLines = foreach ($f in $asset, $manifest, $sigFile) { '{0}  {1}' -f (Get-FileHash $f -Algorithm SHA256).Hash.ToLower(), (Split-Path $f -Leaf) }
[IO.File]::WriteAllText($sums, (($sumLines -join "`n") + "`n"), $utf8)

# The app's own verifier on exactly these files.
if (-not $SkipVerify) {
    Push-Location $root
    try {
        $env:PDFRUST_VERIFY_RELEASE_DIR = $outDir
        $env:PDFRUST_VERIFY_RELEASE_CHANNEL = $Channel
        cargo test -p pdfrust-app --bin pdfrust -- --ignored --exact updater::tests::verify_release_files --nocapture
        if ($LASTEXITCODE -ne 0) { throw "The release files in $outDir did not verify with the app's own code: nothing was published" }
    }
    finally {
        Pop-Location
        Remove-Item Env:PDFRUST_VERIFY_RELEASE_DIR, Env:PDFRUST_VERIFY_RELEASE_CHANNEL -ErrorAction SilentlyContinue
    }
}

Write-Host ''
Write-Host "Release files ($outDir):" -ForegroundColor Green
Get-ChildItem $outDir -File | ForEach-Object { '  {0,-28} {1,12:N0} bytes' -f $_.Name, $_.Length }
Write-Host ''
if ($Publish) { Write-Host 'Publishing:' -ForegroundColor Yellow } else { Write-Host 'To publish, run these (or this script again with -Publish):' -ForegroundColor Yellow }

# The tag: the existing one (git tag v<version>; git push origin v<version>),
# else made by GitHub at the commit that was built (push it first). Only when
# this repository is the release repository: a releases-only -Repo (the
# default; the source is elsewhere) has none of these commits, so GitHub
# makes the tag at its default branch.
function Get-TagArgs {
    $remotes = @()
    try { $remotes = @(& git -C $root remote 2>$null | ForEach-Object { (& git -C $root remote get-url $_ 2>$null | Out-String).Trim() }) } catch { }
    $here = $remotes | Where-Object { $_ -match ('github\.com[:/]' + [regex]::Escape($Repo) + '(\.git)?/?$') }
    if (-not $here) { return @() }
    & git -C $root rev-parse -q --verify "refs/tags/$tag" | Out-Null
    if ($LASTEXITCODE -eq 0) { return @('--verify-tag') }
    $head = (& git -C $root rev-parse HEAD | Out-String).Trim()
    if (& git -C $root status --porcelain --untracked-files=no) { Write-Warning 'The working tree has uncommitted changes: the exe may differ from the tagged commit.' }
    return @('--target', $head)
}

# The release where the app reads the manifests (UPDATE_BASE is
# .../releases/latest/download/): the latest non-prerelease one.
function Get-LatestTag {
    if (-not $Publish) { return '<tag of the latest stable release>' }
    $t = (& gh release view --repo $Repo --json tagName --jq .tagName | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or -not $t) { throw "no stable release of $Repo to carry $Channel.json" }
    return $t
}

$feed = @($manifest, $sigFile)
if (-not $NotesFile) {
    # The release page's text (also what the update dialog's "Release notes"
    # opens).
    $NotesFile = Join-Path $outDir 'notes.md'
    $text = @(
        "Velor $Version for Windows 10 and 11 (x64).",
        '',
        "Download **$assetName** and run it. It opens PDF files right away and offers to install itself for your user account (no administrator rights needed).",
        '',
        "Updates are signed: Velor checks them with its built-in update key and SHA-256 before anything changes. Use **Check for updates** in the main menu; a program update is applied with **Update and restart**.",
        '',
        'SHA-256 checksums of the files: `SHA256SUMS.txt`.'
    ) -join "`n"
    [IO.File]::WriteAllText($NotesFile, $text + "`n", $utf8)
}
$notes = @('--notes-file', $NotesFile)
if ($Channel -eq 'stable') {
    if ($Refresh) { Invoke-Gh (@('release', 'upload', $tag) + $feed + @($sums, '--repo', $Repo, '--clobber')) }
    else { Invoke-Gh (@('release', 'create', $tag, $asset) + $feed + @($sums, '--repo', $Repo, '--title', "Velor $Version", '--latest') + (Get-TagArgs) + $notes) }
}
else {
    # A beta is a pre-release (never "latest"); its manifest rides on the
    # latest stable release, where the app looks for it.
    if (-not $Refresh) { Invoke-Gh (@('release', 'create', $tag, $asset, $sums, '--repo', $Repo, '--title', "Velor $Version (beta)", '--prerelease') + (Get-TagArgs) + $notes) }
    Invoke-Gh (@('release', 'upload', (Get-LatestTag)) + $feed + @('--repo', $Repo, '--clobber'))
}
Write-Host ''
Write-Host "Installed copies (self-installed, or portable in a folder they may write) offer Velor $Version at their next start or automatic check (every 10 minutes from 0.2.2 on, every 6 hours before) or at once (Check for updates)."
