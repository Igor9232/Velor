# Releasing PDFRUST

End-to-end checklist. Everything up to "Publish" can be done by CI
(`.github/workflows/release.yml` on a `v*.*.*` tag) or by hand with the
same scripts; publishing is always a manual click.

Artifacts of a release `X.Y.Z` (in `dist/release/`):

| File | What |
|---|---|
| `PDFRUST-X.Y.Z-x64-peruser.msi` | MSI, per user (`%LOCALAPPDATA%\Programs\PDFRUST`, no UAC) - the default download, used by winget and the updater |
| `PDFRUST-X.Y.Z-x64-permachine.msi` | MSI, all users (`%ProgramFiles%\PDFRUST`, elevated; for IT deployment) |
| `PDFRUST-X.Y.Z-x64.msix` | MSIX (signed with the same certificate; its Publisher must equal the certificate subject) |
| `PDFRUST-X.Y.Z-x64-portable.zip` | portable copy (`pdfrust.exe` + README; registers nothing) |
| `PDFRUST-X.Y.Z-x64-symbols.zip` | `pdfrust.pdb` + the matching `pdfrust.exe` (**not** for users; keep forever) |
| `pdfrust-X.Y.Z-sbom.cdx.json` | CycloneDX SBOM of the shipped binary |
| `stable.json`, `stable.json.sig` | signed update manifest (docs/release/updates.md) |
| `SHA256SUMS.txt` | SHA-256 of every file above |

## 0. Once per machine / repository

* Toolchain: `rust-toolchain.toml` (rustup installs it). Windows SDK
  (signtool, makeappx; "Debugging Tools" for symstore/cdb). WiX v5:
  `dotnet tool install --global wix --version 5.0.2` and
  `wix extension add --global WixToolset.Util.wixext/5.0.2`.
* cargo-deny: `cargo install cargo-deny --locked`.
* GitHub settings: a `release` environment with required reviewers holding
  the signing secrets (see the header of `release.yml`); branch protection
  on `main`; Actions allowed to create releases (the draft job has
  `contents: write`, everything else is read-only).
* Code-signing certificate (not in this repository; none exists yet):
  an OV/EV Authenticode certificate on a hardware token or in Azure
  Trusted Signing / Key Vault. Until one exists, every build is unsigned:
  `scripts/sign.ps1` says so and leaves files untouched. Unsigned MSIs work
  but SmartScreen warns; unsigned MSIX install only in developer mode.
* Update signing key(s): ECDSA P-256, generated offline
  (`docs/release/updates.md`, "Keys"); public points compiled into the app.
  The repository ships the update check **unconfigured** (the app then
  says "Updates are not configured in this build" and never makes a
  request). A release that offers updates sets, in
  `crates/pdfrust-app/src/updater.rs`: `UPDATE_BASE` (the https folder of
  `stable.json`/`beta.json`, ending in `/`), `UPDATE_KEYS` (id + 65-byte
  point per key; a test checks that each id matches its point) and, once
  there is a code-signing certificate, `UPDATE_PUBLISHER` (the
  certificate's CN as Windows shows it under "Signer"). Never commit a
  placeholder key or URL.

## 1. Version bump

The version lives in one place that matters: `[workspace.package] version`
in the root `Cargo.toml` (every crate inherits it; `pdfrust.exe`'s version
resource comes from `CARGO_PKG_VERSION` in `crates/pdfrust-app/build.rs`,
the installer's `DisplayVersion` from `install/mod.rs` `VERSION`).

1. `Cargo.toml`: `version = "X.Y.Z"` (MSI needs plain `X.Y.Z`, each part ≤ 255.255.65535).
2. `cargo update -w` (refreshes the workspace entries in `Cargo.lock`).
3. Release notes: what changed, known issues, minimum requirements.
4. Packaging needs no edit: `packaging/wix/PDFRUST.wxs`, the MSIX manifest
   and the winget templates take the version from the scripts' `-Version`.
   Never change the WiX `UpgradeCode`s.
5. Commit "Release X.Y.Z", tag `vX.Y.Z` (signed tag if possible), push the tag.

## 2. Checks (CI does them on the tag; by hand:)

```powershell
cargo fmt --all -- --check              # see "CI: format and clippy" below
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
.\scripts\audit.ps1                     # cargo-deny: advisories, licenses, bans, sources
```

### CI: format and clippy are non-blocking for now

The code base has never been formatted with rustfmt and has clippy
warnings, so `.github/workflows/ci.yml` runs both as **non-blocking** steps
(`continue-on-error: true`, named "... non-blocking until ..."): their
findings are visible in the log but do not fail the job. To make them
blocking again:

1. Formatting: `rustfmt.toml` (root) describes the code base's real style
   (max_width 145, `use_small_heuristics = "Max"`), so the remaining diff
   is mostly the order of names in `use` lists. Run `cargo fmt --all` once,
   at a moment when no other branch has large pending edits, as a commit
   of its own ("Format with rustfmt"), and add that commit to
   `.git-blame-ignore-revs`.
2. Clippy: fix or explicitly `#[allow]` (with a reason) the warnings, crate
   by crate; `cargo clippy --workspace --all-targets` lists them.
3. Remove `continue-on-error` from the two steps in `ci.yml`.

The actions in both workflows are referenced by tag (`@v4.2.2`), each with
the comment "pin to a commit SHA before first use": the SHAs written
earlier could not be verified. Before the first CI run, replace each tag
with the commit SHA it points to (`gh api repos/<owner>/<repo>/git/ref/tags/<tag>`;
for an annotated tag follow `.object.url` once more) and keep the tag as a
comment; Dependabot then keeps the pins current.

Fuzz smoke (the always-on mutation tests, a few seconds each, fixed seeds):

```powershell
cargo test -p pdfrust-scene --test fuzz_syntax --test fuzz_scene
cargo test -p pdfrust-sign  --test fuzz_sign
cargo test -p pdfrust-edit  --test fuzz_edit
cargo test -p pdfrust-annot --test fuzz_annot
```

For a major release also run each cargo-fuzz target for an hour on Linux/WSL
(`fuzz/README.md`) and look at `fuzz/regressions/*/open-*.bin`: every known
crash should be fixed or consciously accepted in the release notes.

Manual smoke on a clean Windows 10 and 11 VM (not the build machine): install
the per-user MSI, open `testdata/*.pdf` and the user's real print file, print
preview, fill a form and save, check a signed PDF, uninstall (with and
without `REMOVEDATA=1`), confirm nothing is left in the registry under
`Software\Classes\PDFRUST.Document` and `Software\PDFRUST`.

## 3. Build

```powershell
.\build-windows.ps1     # dist\PDFRUST\pdfrust.exe (profile dist, static CRT, x86-64-v2)
```

The PDB is `target\windows\dist\pdfrust.pdb`.

## 4. Sign the executable (before packaging)

```powershell
# certificate in the store (hardware token / EV):
.\scripts\sign.ps1 -Files dist\PDFRUST\pdfrust.exe -Thumbprint <SHA-1 thumbprint>
# or a PFX:        -PfxPath C:\secure\sign.pfx -PfxPassword (Read-Host -AsSecureString | ConvertFrom-SecureString -AsPlainText)
# or Azure Trusted Signing: -TrustedSigningEndpoint https://weu.codesigning.azure.net -TrustedSigningAccount <acct>
#                           -TrustedSigningProfile <profile> -TrustedSigningDlib <...\Azure.CodeSigning.Dlib.dll>
```

SHA-256 file digest, RFC 3161 time-stamp (`-TimestampUrl`, default
DigiCert's; Trusted Signing uses Microsoft's), then `signtool verify /pa
/all /tw` must pass. Azure Key Vault certificates: use
`AzureSignTool sign -kvu <vault> -kvc <cert> -kvi/-kvs/-kvt ... -tr <tsa> -fd sha256 <file>`
then `signtool verify /pa` as in the script. In CI, Trusted Signing also
needs a step that fetches `Microsoft.Trusted.Signing.Client` (NuGet) and
sets `PDFRUST_TS_DLIB`; add it when the account exists.

The executable must be signed **before** it goes into the MSI/MSIX/ZIP, and
the MSI/MSIX themselves are signed after packaging.

## 5. Packages

```powershell
$v = 'X.Y.Z'
.\scripts\make-zip.ps1  -Version $v
.\scripts\make-msi.ps1  -Version $v -Scope perUser
.\scripts\make-msi.ps1  -Version $v -Scope perMachine
.\scripts\make-msix.ps1 -Version $v -Publisher '<exact certificate subject>' -PublisherDisplay '<name>'
.\scripts\sign.ps1 -Files dist\release\PDFRUST-$v-x64-peruser.msi, dist\release\PDFRUST-$v-x64-permachine.msi   # + -Thumbprint etc.
```

(`make-msix.ps1` signs the MSIX itself unless `-NoSign`.) The optional
Explorer shell extension: `build-windows.ps1` builds `pdfrust_shell.dll`
into `dist\PDFRUST\`; `make-msi.ps1` then includes it as an optional
feature that is **off by default** (like the self-installer's opt-in
checkbox; users enable it with `msiexec /i ... SHELLEXTENSION=1` or the
feature tree; `-NoShellExt` leaves it out, `-WithShellExt` fails without
the DLL). Its CLSIDs are WiX variables that must equal
`crates/pdfrust-app/src/install/shellext.rs`. `make-zip.ps1` puts the DLL
into the portable ZIP too (unused and unregistered there; it fails without
it unless `-AllowMissingShellExt`).

MSIX: the package identity `PDFRUST.Reader` equals the app's explicit
AppUserModelID, but Windows gives a packaged app the AUMID
`PDFRUST.Reader_<publisher hash>!PDFRUST`; `startup.rs` sets the explicit
ID unconditionally, so in a package the windows may not group with the
Start tile / pinned icon. Check this on the test VM before shipping the
MSIX (the fix: skip `SetCurrentProcessExplicitAppUserModelID` when
`GetCurrentPackageFullName` succeeds).

Check the MSI: `msiexec /i PDFRUST-$v-x64-peruser.msi /l*v install.log` on
the test VM; upgrading from the previous version must leave one entry in
Settings > Apps.

## 6. Symbols, SBOM, update manifest, checksums

```powershell
.\scripts\make-symbols.ps1 -Version $v [-SymbolStore \\server\symbols]
.\scripts\make-sbom.ps1 -Out dist\release\pdfrust-$v-sbom.cdx.json
.\scripts\make-update-manifest.ps1 -Artifact dist\release\PDFRUST-$v-x64-peruser.msi -Version $v `
    -Url https://github.com/<owner>/<repo>/releases/download/v$v/PDFRUST-$v-x64-peruser.msi `
    -NotesUrl https://github.com/<owner>/<repo>/releases/tag/v$v -KeyPem <offline key>
.\scripts\checksums.ps1 -Dir dist\release      # last: it hashes everything above
```

The manifest's URL must be where the file will really be once published;
upload `stable.json` + `.sig` to the update host only after step 8.

Before uploading, check the pair with the app's own verification (not
openssl): the unit test `updater::tests::the_release_scripts_output_verifies`
shows the exact algorithm; for a real release key, temporarily put the key
into a scratch copy of `UPDATE_KEYS` and run the app's "Check for updates…"
against a staging host. Only a real signed release on a real update host
exercises the whole chain (TLS, redirects, the MSI's Authenticode signature,
`msiexec`).

## 7. Draft release

CI creates a draft GitHub release with every file. By hand:
`gh release create vX.Y.Z dist/release/* --draft --verify-tag --title "PDFRUST X.Y.Z" --notes-file notes.md`.
Review: file list, sizes, `SHA256SUMS.txt` matches (`sha256sum -c`), the
signatures (`Get-AuthenticodeSignature *.msi, *.msix`), the release notes.

## 8. Publish

1. Press "Publish release" on the draft.
2. Upload `stable.json` and `stable.json.sig` to the update host (the
   files that are there now are the rollback point: keep a copy).
3. winget: fill the manifests from the published MSI and submit a pull
   request to `microsoft/winget-pkgs`:
   ```powershell
   .\scripts\make-winget.ps1 -Msi dist\release\PDFRUST-$v-x64-peruser.msi `
       -Url https://github.com/<owner>/<repo>/releases/download/v$v/PDFRUST-$v-x64-peruser.msi `
       -NotesUrl https://github.com/<owner>/<repo>/releases/tag/v$v
   winget validate --manifest dist\release\winget\$v
   wingetcreate submit dist\release\winget\$v     # or a fork + PR under manifests/p/PDFRUST/PDFRUST/$v/
   ```
   The first submission needs the package identifier `PDFRUST.PDFRUST`
   accepted by the winget moderators; the URL must be public and permanent.
4. Symbols: copy `PDFRUST-$v-x64-symbols.zip` to the symbol archive (and
   `symstore add`, step 6) - a release without archived symbols cannot be
   debugged later.

## Crash dumps: symbolication of `pdfrust-crash.dmp`

The reader writes a minidump `pdfrust-crash.dmp` (the previous two as
`.1.dmp`, `.2.dmp`) next to `pdfrust.log` in `%LOCALAPPDATA%\pdfrust\`
when it crashes (not when history is off). Users send the `.dmp` and
the log; never ask for the whole folder (it holds caches and recent files).

1. Find the version: `pdfrust.log` names it; or in the dump: `lmv m pdfrust`.
2. Get the symbols of exactly that version (`PDFRUST-X.Y.Z-x64-symbols.zip`
   from the release, or the symbol store).
3. WinDbg (or `cdb` from the SDK's Debugging Tools):
   ```
   windbg -z pdfrust-crash.dmp -y "srv*C:\symcache*https://msdl.microsoft.com/download/symbols;C:\symbols\pdfrust-X.Y.Z" -i C:\symbols\pdfrust-X.Y.Z
   ```
   then `!analyze -v`, `.ecxr`, `k` (stack of the faulting thread), `~*k` (all threads).
   With a symbol store: `-y "srv*C:\symcache*\\server\symbols;srv*C:\symcache*https://msdl.microsoft.com/download/symbols"`.
4. A mismatched PDB (rebuilt later, even from the same commit) is
   rejected (`!sym noisy` shows it): only the archived one works.
5. GPU driver crashes show frames in `nvwgf2umx`, `amdxx64`, `igd*`, `d3d12`:
   note the driver version from the log and whether `--backend vulkan|dx12`
   avoids it.

## Rollback

* **A bad release published:** do not delete tags or reuse version numbers.
  1. Stop offering it: publish a manifest of the previous release **with a
     new, higher `sequence`** (run `make-update-manifest.ps1` again for the
     previous artifact; never upload the old `stable.json` itself: every
     app that already saw the newer sequence refuses a lower one as a
     replay). Users who already installed the bad version are not
     downgraded (the updater never offers a lower version, by design):
     publish a fixed `X.Y.Z+1` quickly, possibly the previous code with a
     new version number.
  2. Mark the GitHub release as pre-release (or edit its notes with a
     warning); keep its files available for diagnosis.
  3. winget: submit a PR removing the version (`wingetcreate` / manual PR)
     or replacing it with the fixed one.
* **A leaked signing key:** revoke the code-signing certificate with the
  CA (time-stamped signatures from before the revocation date stay valid);
  rotate the update key as described in `docs/release/updates.md`
  ("Compromise").
* Users can always go back by hand: uninstall, install the older MSI (MSI
  refuses a downgrade over a newer version: uninstall first).
