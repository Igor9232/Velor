<#
.SYNOPSIS
  Third-party notices of the shipped binaries (Velor.exe and
  pdfrust_shell.dll): packaging\THIRD-PARTY-NOTICES.txt.

.DESCRIPTION
  Walks the resolved Cargo dependency graph of pdfrust-app and
  pdfrust-shellext for x86_64-pc-windows-msvc (normal dependencies only:
  no dev or build dependencies; `cargo metadata --offline`, so nothing is
  downloaded) and, for every registry package and every vendored copy
  (vendor/), records its name, version, license expression and
  repository, and the full text of its LICENSE*, COPYING*, NOTICE*,
  COPYRIGHT* and UNLICENSE* files. Packages that ship none are listed
  under the standard text of their license, and scripts\notices-data.psd1
  adds what Cargo does not know (built-in fonts, CMaps, code ported from
  other projects, license choices). Texts that are the same (after line
  endings and trailing spaces) are written once and referred to as [Lnnn].

  The output depends only on the dependency graph, the package files and
  the data file: running the script twice gives the same bytes (sorted
  ordinally, LF line endings, UTF-8 without BOM, no dates). Velor.exe
  embeds the file (crates/pdfrust-app/src/install/legal.rs), so run this
  after every dependency change and before every release.

.PARAMETER Out
  Where to write (default packaging\THIRD-PARTY-NOTICES.txt).

.PARAMETER Check
  Write nothing; exit 1 when the file on disk differs from what would be
  written (for a release check).

.EXAMPLE
  .\scripts\make-notices.ps1
#>
[CmdletBinding()]
param(
    [string]$Out,
    [switch]$Check
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
if (-not $Out) { $Out = Join-Path $root 'packaging\THIRD-PARTY-NOTICES.txt' }
elseif (-not [IO.Path]::IsPathRooted($Out)) { $Out = Join-Path $root $Out }
$data = Import-PowerShellDataFile (Join-Path $PSScriptRoot 'notices-data.psd1')
$Roots = @('pdfrust-app', 'pdfrust-shellext')
$Target = 'x86_64-pc-windows-msvc'
$Ordinal = [StringComparer]::Ordinal
$LicenseFile = '^(LICEN[CS]E|COPYING|NOTICE|COPYRIGHT|UNLICENSE)'
$Rule = '-' * 78
$warnings = New-Object System.Collections.Generic.List[string]

# ------------------------------------------------------------------ helpers

# `cargo metadata` read as UTF-8 whatever the console's code page.
function Get-Metadata {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = 'cargo'
    $psi.Arguments = "metadata --format-version 1 --offline --filter-platform $Target"
    $psi.WorkingDirectory = $root
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = New-Object Text.UTF8Encoding $false
    $p = [Diagnostics.Process]::Start($psi)
    $err = $p.StandardError.ReadToEndAsync()
    $json = $p.StandardOutput.ReadToEnd()
    $p.WaitForExit()
    if ($p.ExitCode -ne 0) { throw "cargo metadata --offline failed ($($p.ExitCode); run ``cargo fetch`` once if dependencies are missing): $($err.Result)" }
    $json | ConvertFrom-Json
}

function Sort-Ordinal([string[]]$items) {
    $l = New-Object System.Collections.Generic.List[string]
    foreach ($i in $items) { if ($null -ne $i -and -not $l.Contains($i)) { $l.Add($i) } }
    $l.Sort($Ordinal)
    , $l.ToArray()
}

# Sort key of a version: numeric parts zero-padded ("0.10.0" after "0.9.0").
function Get-VersionKey([string]$v) {
    ($v -split '([.+-])' | ForEach-Object { if ($_ -match '^\d+$') { $_.PadLeft(10, '0') } else { $_ } }) -join ''
}

# A text file as text: UTF-8 (without its BOM), else Windows-1252; LF line
# endings, no trailing spaces, no blank lines at either end.
function Read-Text([string]$path) {
    $bytes = [IO.File]::ReadAllBytes($path)
    try { $t = (New-Object Text.UTF8Encoding($false, $true)).GetString($bytes) }
    catch { $t = [Text.Encoding]::GetEncoding(1252).GetString($bytes) }
    Format-Text $t
}

function Format-Text([string]$t) {
    $t = $t.TrimStart([char]0xFEFF) -replace "`r`n?", "`n"
    $lines = $t -split "`n" | ForEach-Object { $_.TrimEnd() }
    ($lines -join "`n").Trim([char]10)
}

function Get-Hash([string]$t) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { -join ($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($t)) | ForEach-Object { $_.ToString('x2') }) }
    finally { $sha.Dispose() }
}

# `text` wrapped at `width` columns, every line after the first indented by
# `indent`, the first by `first`.
function Format-Wrapped([string]$text, [int]$width, [string]$indent, [string]$first = '') {
    $out = New-Object System.Collections.Generic.List[string]
    $line = $first
    foreach ($w in ($text -split ' ' | Where-Object { $_ })) {
        if ($line.Trim() -and ($line.Length + 1 + $w.Length) -gt $width) { $out.Add($line); $line = $indent + $w }
        elseif ($line.Trim()) { $line += ' ' + $w }
        else { $line += $w }
    }
    if ($line.Trim()) { $out.Add($line) }
    $out -join "`n"
}

# --------------------------------------------------------- the dependency graph

$meta = Get-Metadata
$byId = @{}
foreach ($p in $meta.packages) { $byId[$p.id] = $p }
$nodes = @{}
foreach ($n in $meta.resolve.nodes) { $nodes[$n.id] = $n }
$workspace = @{}
foreach ($id in $meta.workspace_members) { $workspace[$id] = $true }

$queue = New-Object System.Collections.Queue
foreach ($name in $Roots) {
    $r = $meta.packages | Where-Object { $_.name -eq $name -and $workspace.ContainsKey($_.id) } | Select-Object -First 1
    if (-not $r) { throw "package $name is not in the workspace" }
    $queue.Enqueue($r.id)
}
$seen = @{}
while ($queue.Count) {
    $id = $queue.Dequeue()
    if ($seen.ContainsKey($id)) { continue }
    $seen[$id] = $true
    foreach ($d in $nodes[$id].deps) {
        if ($d.dep_kinds | Where-Object { $null -eq $_.kind }) { $queue.Enqueue($d.pkg) }
    }
}

$vendor = [IO.Path]::Combine($root, 'vendor') + [IO.Path]::DirectorySeparatorChar
$packages = New-Object System.Collections.Generic.List[object]
foreach ($id in $seen.Keys) {
    $p = $byId[$id]
    $registry = $p.source -and $p.source.StartsWith('registry+')
    $vendored = (-not $p.source) -and $p.manifest_path.StartsWith($vendor, [StringComparison]::OrdinalIgnoreCase)
    if ($workspace.ContainsKey($id) -and -not $vendored) { continue }
    if (-not ($registry -or $vendored)) { throw "$($p.name) $($p.version) comes from $($p.source): not handled" }
    $features = @()
    if ($nodes[$id].features) { $features = @($nodes[$id].features) }
    $packages.Add([pscustomobject]@{
            Name = $p.name; Version = $p.version; License = $p.license; Repository = $p.repository; Homepage = $p.homepage
            Authors = @($p.authors); Dir = Split-Path $p.manifest_path -Parent; Features = $features
            Key = "$($p.name)`0$(Get-VersionKey $p.version)"
        })
}
$sorted = New-Object 'System.Collections.Generic.SortedDictionary[string,object]' ($Ordinal)
foreach ($p in $packages) { $sorted[$p.Key] = $p }
$packages = @($sorted.Values)

# The highest version in the graph of package `name` that has `file`.
function Find-Package([string]$name, [string]$file) {
    $c = @($packages | Where-Object { $_.Name -eq $name -and (-not $file -or (Test-Path -LiteralPath (Join-Path $_.Dir $file) -PathType Leaf)) })
    if (-not $c) { throw "notices-data.psd1: no package $name$(if ($file) { " with $file" }) in the dependency graph" }
    $c[-1]
}

# --------------------------------------------------------------- the texts

# Every distinct text once: id (in order of first use), title, users.
$texts = @{}
$textOrder = New-Object System.Collections.Generic.List[object]
function Add-Text([string]$title, [string]$body, [string]$user) {
    $h = Get-Hash $body
    $t = $texts[$h]
    if (-not $t) {
        $t = [pscustomobject]@{ Id = ''; Titles = (New-Object System.Collections.Generic.List[string]); Body = $body; Users = (New-Object System.Collections.Generic.List[string]) }
        $texts[$h] = $t
    }
    if (-not $t.Titles.Contains($title)) { $t.Titles.Add($title) }
    if ($user -and -not $t.Users.Contains($user)) { $t.Users.Add($user) }
    if (-not $t.Id) {
        $textOrder.Add($t)
        $t.Id = 'L{0:000}' -f $textOrder.Count
    }
    $t.Id
}

# The standard text of license `id` with copyright line `holder`.
function Get-StandardText([string]$id, [string]$holder) {
    $s = $data.StandardTexts[$id]
    if (-not $s) { throw "notices-data.psd1: no standard text for $id" }
    $src = Find-Package $s.Package $s.File
    $body = Read-Text (Join-Path $src.Dir $s.File)
    if ($s.Holder) {
        $lines = $body -split "`n"
        $first = -1
        for ($i = 0; $i -lt $lines.Count; $i++) { if ($lines[$i] -match $s.Holder) { $first = $i; break } }
        if ($first -lt 0) { throw "notices-data.psd1: $($s.Package) $($s.File) has no line matching $($s.Holder)" }
        if ($holder) { $lines[$first] = $holder } else { $lines = @($lines | Select-Object -Skip ($first + 1)) }
        Format-Text ($lines -join "`n")
    }
    elseif ($holder) { "$holder`n`n$body" }
    else { $body }
}

# The license a package without license files is listed under.
function Select-License($p) {
    $tokens = @(($p.License -replace '[()]', ' ') -split '\s+OR\s+|/' | ForEach-Object { $_.Trim() } | Where-Object { $_ })
    if ($p.License -match '\sAND\s|\sWITH\s') { throw "$($p.Name) $($p.Version): license '$($p.License)' needs Use = ... in NoLicenseFile" }
    foreach ($l in $data.Preferred) { if ($tokens -contains $l) { return $l } }
    throw "$($p.Name) $($p.Version): no standard text for '$($p.License)'"
}

$entries = New-Object System.Collections.Generic.List[object]
foreach ($p in $packages) {
    $user = "$($p.Name) $($p.Version)"
    $skip = @()
    if ($data.Exclude[$p.Name]) { $skip = @($data.Exclude[$p.Name]) }
    $files = Sort-Ordinal @(Get-ChildItem -LiteralPath $p.Dir -File | Where-Object { $_.Name -match $LicenseFile -and $skip -notcontains $_.Name } | ForEach-Object { $_.Name })
    $ids = New-Object System.Collections.Generic.List[string]
    $standard = ''
    $listed = $data.NoLicenseFile[$user]
    if ($files.Count) {
        if ($null -ne $listed) { $warnings.Add("$user ships license files now: remove it from NoLicenseFile") }
        foreach ($f in $files) { $ids.Add((Add-Text $f (Read-Text (Join-Path $p.Dir $f)) $user)) }
    }
    else {
        if ($null -eq $listed) { $warnings.Add("$user ships no license file: check it and add it to NoLicenseFile"); $listed = @{} }
        $use = if ($listed.Use) { $listed.Use } else { Select-License $p }
        $holder = if ($listed.Copyright) { $listed.Copyright } elseif ($p.Authors.Count) { 'Copyright (c) ' + ($p.Authors -join ', ') } else { throw "$user has no authors: give its Copyright in NoLicenseFile" }
        $ids.Add((Add-Text "$use (standard license text; package ships none)" (Get-StandardText $use $holder) $user))
        $standard = $use
    }
    $entries.Add([pscustomobject]@{ Package = $p; User = $user; Ids = $ids; Standard = $standard })
}
foreach ($k in $data.NoLicenseFile.Keys) {
    if (-not ($entries | Where-Object { $_.User -eq $k })) { $warnings.Add("NoLicenseFile: $k is not in the dependency graph any more") }
}

$sections = New-Object System.Collections.Generic.List[object]
foreach ($s in $data.Sections) {
    $refs = New-Object System.Collections.Generic.List[string]
    foreach ($t in @($s.Texts)) {
        if (-not $t) { continue }
        if ($t.Standard) { $body = Get-StandardText $t.Standard $t.Copyright }
        elseif ($t.Path) { $body = Read-Text (Join-Path $root $t.Path) }
        else {
            $body = Read-Text (Join-Path (Find-Package $t.Package $t.File).Dir $t.File)
            if ($t.Lines) {
                $from, $to = $t.Lines -split '-' | ForEach-Object { [int]$_ }
                $lines = @($body -split "`n")[($from - 1)..($to - 1)]
                if ($t.Strip) { $lines = $lines | ForEach-Object { $_ -replace ('^' + [regex]::Escape($t.Strip) + ' ?'), '' } }
                $body = Format-Text ($lines -join "`n")
            }
        }
        $title = $t.Title
        if ($t.Feature) {
            $pkg, $feature = $t.Feature -split '/'
            $on = @((Find-Package $pkg '').Features) -contains $feature
            if ($on) { $title += ' (built in)' } else { $title += " (not built in: feature $feature is off)" }
        }
        $refs.Add("[$(Add-Text $t.Title $body $s.Title)] $title")
    }
    $sections.Add([pscustomobject]@{ Title = $s.Title; Text = (Format-Text $s.Text); Refs = $refs })
}

# ------------------------------------------------------------------ output

$o = New-Object System.Text.StringBuilder
function Add-Line([string]$s = '') { [void]$o.Append($s).Append("`n") }

$intro = @'
Velor is free software under the GNU Affero General Public License 3.0
(LICENSE.txt). It includes the open-source software listed below. Each
component remains the property of its authors and is used under its own
license, whose full text is reproduced in this file; nothing in Velor's
license limits the rights these licenses give you.

A package that ships no license file is listed under the standard text of
the license it declares, marked "(standard license text; package ships
none)", with the copyright holder its Cargo.toml or its sources name.
'@
Add-Line 'THIRD-PARTY SOFTWARE NOTICES FOR VELOR'
Add-Line ('=' * 38)
Add-Line
Add-Line (Format-Text $intro)
Add-Line
Add-Line 'Contents'
Add-Line "  1. Components ($($entries.Count) packages)"
Add-Line "  2. Additional notices ($($sections.Count) sections)"
Add-Line "  3. License texts ($($textOrder.Count) distinct texts, referred to as [Lnnn])"
Add-Line
Add-Line 'Generated by scripts/make-notices.ps1 from the Rust dependency graph of'
Add-Line 'Velor.exe and pdfrust_shell.dll and from scripts/notices-data.psd1.'
Add-Line
Add-Line
Add-Line '1. COMPONENTS'
Add-Line ('=' * 13)
foreach ($e in $entries) {
    $p = $e.Package
    Add-Line
    Add-Line "$($e.User)  ($(if ($p.License) { $p.License } else { 'no license given' }))"
    $where = if ($p.Repository) { $p.Repository } elseif ($p.Homepage) { $p.Homepage } else { "https://crates.io/crates/$($p.Name)" }
    Add-Line "    $where"
    $what = ($e.Ids | ForEach-Object { "[$_]" }) -join ' '
    if ($e.Standard) { $what += " (standard $($e.Standard) text: the package ships no license file)" }
    Add-Line "    License: $what"
    if ($data.Notes[$p.Name]) { Add-Line (Format-Wrapped $data.Notes[$p.Name] 78 '    ' '    ') }
}
Add-Line
Add-Line
Add-Line '2. ADDITIONAL NOTICES'
Add-Line ('=' * 21)
foreach ($s in $sections) {
    Add-Line
    Add-Line $s.Title
    Add-Line ('-' * $s.Title.Length)
    Add-Line $s.Text
    if ($s.Refs.Count) {
        Add-Line
        foreach ($r in $s.Refs) { Add-Line "License: $r" }
    }
}
Add-Line
Add-Line
Add-Line '3. LICENSE TEXTS'
Add-Line ('=' * 16)
foreach ($t in $textOrder) {
    Add-Line
    Add-Line $Rule
    Add-Line "[$($t.Id)] $(($t.Titles) -join ' / ')"
    Add-Line (Format-Wrapped ('Used by: ' + ((Sort-Ordinal $t.Users) -join ', ')) 78 '         ')
    Add-Line $Rule
    Add-Line
    Add-Line $t.Body
}

$text = $o.ToString()
$bytes = (New-Object Text.UTF8Encoding $false).GetBytes($text)
foreach ($w in $warnings) { Write-Warning $w }
if ($Check) {
    # (A checkout with core.autocrlf may have turned the LF line endings into
    # CRLF: the same notices.)
    $old = if (Test-Path -LiteralPath $Out) { [IO.File]::ReadAllText($Out, (New-Object Text.UTF8Encoding $false)) -replace "`r`n", "`n" } else { '' }
    if ($old -cne $text) {
        Write-Host "$Out is out of date: run scripts\make-notices.ps1" -ForegroundColor Yellow
        exit 1
    }
    "$Out is up to date"
    exit 0
}
New-Item -ItemType Directory -Force (Split-Path $Out -Parent) | Out-Null
[IO.File]::WriteAllBytes($Out, $bytes)
'{0}: {1} packages, {2} sections, {3} distinct license texts, {4:N0} KB' -f $Out, $entries.Count, $sections.Count, $textOrder.Count, ($bytes.Length / 1KB)
