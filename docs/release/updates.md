# Updates: signed manifest and verification

Status: implemented. The release side is `scripts/make-update-manifest.ps1`,
`scripts/release-github.ps1` (GitHub Releases, one-click program updates:
see [GitHub Releases](#github-releases-kind-exe)) and
`.github/workflows/release.yml`; the app side is
`crates/pdfrust-app/src/updater.rs` (the algorithm below, pure functions
with unit tests) and `updater_ui.rs` (Help menu "Check for updates…", the
setting, the notice). The repository ships it **unconfigured**: no update
URL and no key are compiled in, so the app says "Updates are not configured
in this build" and never makes a request (see RELEASING.md, step 0).
`UPDATE_KEYS` (public keys) are pasted into `updater.rs`; `UPDATE_BASE` and
`UPDATE_PUBLISHER` can also come from the build environment
(`PDFRUST_UPDATE_BASE`, `PDFRUST_UPDATE_PUBLISHER`), so everyday builds
stay inert while a release build is configured.

The setting "Check for updates" (Settings > Updates): **Never** (the
default until the user chooses), **On request only** (Help > "Check for
updates…"; the dialog names the host before anything is requested),
**Automatically** (not while history is off - `--no-history` or "remember
recent documents" off - unless the user also ticked "Also when recent
documents are not remembered").

Automatic schedule (`updater::next_auto_check`, a pure function):

* **Once per start**, `START_DELAY` = 4 s after the program starts (the
  window and the first document are up first), even if an earlier run
  checked today: a version published since is found on the next start.
  Not within `RESTART_COOLDOWN` = 60 s of the last check, so a program
  started again and again does not ask each time.
* **Then every `AUTO_INTERVAL` = 10 min** while the program stays open, so
  a version published meanwhile is offered within minutes.
* **When the window comes to the front** (`updater::focus_check_due`), at
  once, unless the last check was within `FOCUS_COOLDOWN` = 120 s.
* A clock set back (last check "in the future") waits one gap at most.
* The result wakes the idle window (`updater_ui::set_wake`), and the
  schedule asks egui for a run when the next check is due in every egui
  run, so the notice appears without any input.

When an automatic check finds a newer version, a card at the bottom right
says "Velor X is available" with **Update now** (when it downloads here:
the download starts at once and the dialog shows its progress, then
"Update and restart" or "Run installer"), **Details** and **Later**.

The first-run Setup wizard of a configured build shows "Check for updates
automatically" **ticked** unless the user already chose a mode
(`update_check_chosen=yes` in `settings.txt`; any mode other than
"never" counts as chosen too): answering the wizard (installing, or
running without installing) stores what the box shows as the user's
choice. A build without an update source offers nothing and changes
nothing.

`last_sequence` and the time of the last check are kept in `settings.txt`
(`update_sequence_stable`, `update_sequence_beta`, `update_last_check`);
"Reset to defaults" keeps them. The channel is `update_channel=stable|beta`
in that file (no interface yet).

Principles:

* **Opt-in and quiet.** The reader makes no network request unless the user
  enabled update checks (Settings, or the Setup wizard's ticked box), or
  chose "Check for updates". Opening a
  document never triggers one. The check sends nothing but an HTTP GET of
  a fixed URL (no identifiers, no version in the query string).
* **TLS is transport, not trust.** Authenticity comes only from the
  manifest signature, verified with public keys compiled into the binary;
  integrity of the download only from the SHA-256 inside the signed
  manifest.
* **The user decides.** The app downloads and verifies, and then runs an
  installer (MSI, MSIX) only when the user clicks "Run installer"; a
  program update (`kind: "exe"`) replaces the program file only when the
  user clicks "Update and restart" (the program closes as with its close
  button, so unsaved changes are asked about first), through a separate
  helper process, never while the old program still runs.

## Signature algorithm: ECDSA P-256 with SHA-256 ("ES256")

Chosen because the repository already verifies it: `pdfrust-sign` depends on
`p256 0.13` (features `ecdsa`, `std`) and `sha2 0.10`, and
`crates/pdfrust-sign/src/crypto.rs` verifies P-256 signatures with
`p256::ecdsa::VerifyingKey::from_sec1_bytes` + `PrehashVerifier::verify_prehash`.
Ed25519 would need a new dependency (`ed25519-dalek`); there is none in the
tree. The updater uses the same two crates, so no new dependency is added.

## Files

A channel is served as two files at a fixed HTTPS base URL compiled into the
app (`UPDATE_BASE`, e.g. `https://<downloads host>/pdfrust/`):

| File | Content | Max size |
|---|---|---|
| `<channel>.json` | the manifest (UTF-8 JSON, no BOM) | 64 KiB |
| `<channel>.json.sig` | the detached signature document (UTF-8 JSON) | 16 KiB |

Channels: `stable`, `beta`.

### Manifest `<channel>.json`

```json
{
    "schema": 1,
    "product": "Velor",
    "channel": "stable",
    "version": "0.2.0",
    "sequence": 3625247,
    "published": "2026-11-22T12:47:58Z",
    "expires": "2027-02-20T12:47:58Z",
    "arch": "x64",
    "minimum_os": "10.0.17763",
    "kind": "msi-peruser",
    "url": "https://example.invalid/PDFRUST-0.2.0-x64-peruser.msi",
    "size": 10612736,
    "sha256": "a48742653620d8aeee06f9aef53889980ead41a44aeb11c5b0996dfc4fbc127b",
    "release_notes_url": "https://example.invalid/releases/tag/v0.2.0"
}
```

| Field | Type | Meaning / rule |
|---|---|---|
| `schema` | integer | `1`. Any other value: ignore the manifest (an older app cannot read a newer schema). |
| `product` | string | exactly `"Velor"` |
| `channel` | string | must equal the channel the app requested |
| `version` | string | `MAJOR.MINOR.PATCH`, each 0..=65535, no prefix, no pre-release suffix |
| `sequence` | integer | strictly increases with every manifest published on this channel (the release script uses minutes since 2020-01-01 UTC). 0 < sequence < 2^53. |
| `published` | string | RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`), informational |
| `expires` | string | RFC 3339 UTC; after this instant the manifest is not acted on (freeze protection). Re-signed with a new `sequence` before it expires even when there is no new version. |
| `arch` | string | `"x64"` |
| `minimum_os` | string | `MAJOR.MINOR.BUILD` of Windows; compare with `RtlGetVersion` |
| `kind` | string | `exe` (the standalone `Velor.exe`, replaced in place), `msi-peruser`, `msi-permachine`, `msix`, `zip`; the app accepts only a kind that matches how it was installed (step 7) |
| `url` | string | `https://` URL of the artifact, at most 2048 bytes |
| `size` | integer | exact artifact size in bytes, 1 ..= 1 GiB |
| `sha256` | string | 64 lowercase hex digits |
| `release_notes_url` | string | `https://` URL or empty; opened in the browser only on the user's click |

Unknown fields are ignored (forward compatible within schema 1). Missing
or ill-typed required fields: reject the manifest. Duplicate keys: reject.

JSON as the app reads it (clarification): RFC 8259, UTF-8 without BOM, any
JSON white space and layout (Windows PowerShell 5.1 and PowerShell 7 lay
out `ConvertTo-Json` differently, and 5.1 escapes `&`, `<`, `>`, `'` as
`\u0026` etc.; both are read), `\uXXXX` escapes with surrogate pairs, no
comments or trailing commas, nesting at most 8, at most 4096 values, 8 KiB
per string. Integers (`schema`, `sequence`, `size`) are plain digits: no
sign, fraction or exponent (`100.0` is rejected). `version` and
`minimum_os` parts are decimal digits; `published` must be well-formed too
although it is informational. `url` and a non-empty `release_notes_url`
must be `https://` without user info, white space or `"`.

### Signature document `<channel>.json.sig`

```json
{
    "schema": 1,
    "signatures": [
        { "key_id": "e8c8c839a62850bf", "alg": "ES256", "sig": "f1Xe8uT5...fbR5Cg==" }
    ]
}
```

* `key_id`: the first 8 bytes, lowercase hex, of SHA-256 of the signer's
  public key as a SEC1 **uncompressed** point (65 bytes `04 || X || Y`).
* `alg`: `"ES256"`; others are skipped.
* `sig`: standard base64 (with padding) of the 64-byte signature `r || s`
  (each a 32-byte big-endian integer; IEEE P1363 form, not DER).
* Several entries are allowed (key rotation); at most 8 are examined.
* Standard base64 is read strictly: padding required, no white space, no
  non-zero bits after the data. A DER signature in `sig` is not accepted
  (the script converts DER to r||s).

### Signed message

```
message = ASCII("Velor-update-manifest-v1\n") || <the exact bytes of <channel>.json as downloaded>
digest  = SHA-256(message)
```

The manifest bytes are verified as received: never parse and re-serialize
before verifying, never verify a "canonical" form. The prefix separates
this use of the key from any other.

## Keys

The app embeds a key list (a `const` table in the updater module):

```rust
struct UpdateKey { id: &'static str, sec1: [u8; 65], status: KeyStatus }
enum KeyStatus { Active, Retired }
```

* **Active** keys verify manifests. **Retired** keys are listed only so
  that their `key_id` is recognized and logged ("signed by a retired key");
  they never verify anything.
* Release keys live offline (hardware token or a CI secret restricted to the
  release environment), one key pair per year or per compromise. The
  private key never enters the repository.
* Key generation: `openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out update-YYYY.pem`;
  the public point for the table: `openssl pkey -in update-YYYY.pem -pubout -outform DER` (the last 65 bytes).

### Rotation

1. Release N embeds the old key K1 (Active) and the new key K2 (Active).
2. From release N on, every manifest is signed by **both** K1 and K2 (two
   entries). Installed versions older than N accept K1's signature; N and
   later accept either.
3. Once update telemetry-free judgement says old versions are rare (or after
   a fixed period, e.g. 12 months), release M marks K1 Retired; manifests
   from then on carry only K2's signature. Versions older than N then stop
   seeing updates and must be updated manually (the release notes say so).

### Compromise

If an Active key leaks: publish at once a release signed by a remaining
Active key whose table marks the leaked key Retired, and re-sign the
channel manifests without it. Versions that still trust the leaked key can
be attacked until they update; the `expires` field limits how long a
captured *genuine* manifest can be replayed, not what a forged one claims,
so keep at least two Active keys stored separately so that a leak of one
never leaves the project without a valid signer.

## Verification algorithm (what the app must do, in this order)

Inputs: `installed` (the running version, `CARGO_PKG_VERSION`), `channel`,
the embedded key table, the persisted state `last_sequence[channel]`
(0 initially; stored in the settings file, not in the cache folder), the
installation kind (see "Installation kind as implemented" below) and
whether the running program file's folder can be written.

1. GET `UPDATE_BASE + channel + ".json"` and `... + ".json.sig"` over
   HTTPS (system certificate validation on; no redirects to `http:`; at
   most 3 redirects). Abort if a body exceeds its maximum size (read with a
   limit, do not trust `Content-Length`). Timeout 30 s each.
2. Parse the signature document as JSON. `schema` must be 1.
3. For each entry (at most 8): skip unless `alg == "ES256"`, `key_id` is
   16 lowercase hex digits and names an **Active** key of the table, and
   `sig` base64-decodes to exactly 64 bytes. Then:
   ```rust
   let vk = p256::ecdsa::VerifyingKey::from_sec1_bytes(&key.sec1)?;      // table is trusted
   let sig = p256::ecdsa::Signature::from_slice(&sig64)?;               // rejects r or s = 0 or >= n
   let mut h = sha2::Sha256::new();
   h.update(b"Velor-update-manifest-v1\n");
   h.update(&manifest_bytes);
   use p256::ecdsa::signature::hazmat::PrehashVerifier;
   let ok = vk.verify_prehash(&h.finalize(), &sig).is_ok();
   ```
   (High-S signatures are accepted: the manifest, not the signature, is
   what must be unforgeable, and .NET / Key Vault produce either form.)
   The manifest is **authentic** if at least one entry verifies. Otherwise
   stop: "the update information could not be verified" (logged with the
   key ids seen; no retry with other URLs).
4. Only now parse the manifest JSON. Check every rule of the field table.
   `product`, `channel`, `arch`, `schema` mismatch: stop.
5. Freshness and rollback, with `now` = system UTC time:
   * `expires` must be later than `now - 24 h` (tolerated clock skew);
     otherwise stop ("update information is out of date").
   * `sequence` must be `>= last_sequence[channel]`; lower: stop (a replayed
     older manifest). If greater, store it as the new `last_sequence`
     (after step 3 and 4 succeeded, before anything is downloaded).
6. Downgrade protection: compare `version` with `installed` numerically
   (major, minor, patch). Offer an update only if `version > installed`.
   Equal or lower: "Velor is up to date" (never offer a downgrade, even if
   the manifest is authentic; a rollback of a bad release is done by
   publishing a higher version).
7. `minimum_os` greater than the running Windows version: show "requires
   Windows <x>" and stop. A `kind` the installation does not take: show
   the release notes link only. Taken (`updater::downloadable`):

   | Installed as | Downloads |
   |---|---|
   | `exe` (self-installed) | `exe` when its folder can be written; `msi-peruser` (what the self-installer counted as before `exe` existed) |
   | `zip` (portable) | `exe` when its folder can be written; nothing else |
   | `msi-peruser`, `msi-permachine`, `msix` | only the same kind (an MSI/MSIX installation is never patched behind its back) |
8. Ask the user (version, release notes link, size). On confirmation:
   download `url` (HTTPS only; same redirect rules), reading at most
   `size` bytes + 1. Fail if the length differs from `size`.
   *As implemented:* the body is held in memory until steps 8 and 9 pass
   and only then written, with `CREATE_NEW` semantics (never over an
   existing file: `name (1).msi`, ...), to the user's **Downloads** folder
   under the URL's file name when that is a plain name with the kind's
   extension (else `Velor-<version>-update.<ext>`), with the zone mark
   (`Zone.Identifier`, ZoneId=3) browsers give downloads. The file stays
   there (it is the user's download; it is not deleted at the next start).
   *A program update (`exe`)* must also be an x64 PE file, and is staged as
   `velor-<version>.exe` in the data folder's `updates` folder
   (`%LOCALAPPDATA%\Velor\updates`, else `%TEMP%\pdfrust-updates`; an
   earlier attempt's file of that name is replaced), without a zone mark:
   the user never opens it, the app starts it itself after checking its
   size and SHA-256 again.
9. Compute SHA-256 of the download; compare with `sha256` in constant
   time. Mismatch: discard it (nothing was written), stop.
10. When Authenticode signing is in use (releases are signed): additionally
    check the file with `WinVerifyTrust` (`WINTRUST_ACTION_GENERIC_VERIFY_V2`,
    revocation check of the whole chain off-line allowed) and that the
    signer's subject equals the expected publisher string compiled into the
    app. A failure here stops even though the hash matched (defence in
    depth against a signing-key-only compromise of the manifest key).
    *As implemented* (`updater::authenticode_rule`): `WinVerifyTrust` with
    no UI, `WTD_REVOKE_WHOLECHAIN` with `WTD_CACHE_ONLY_URL_RETRIEVAL` (no
    request of its own); `CERT_E_REVOCATION_FAILURE` (revocation unknown
    offline) passes, `CERT_E_REVOKED` fails. `TRUST_E_NOSIGNATURE` counts
    as "not signed" only when `GetLastError` says so too (else a signature
    is there but unreadable: refused), and never when the PE header has a
    certificate table. The publisher is the signer certificate's simple
    display name (CN; `CertGetNameString`, `CERT_NAME_SIMPLE_DISPLAY_TYPE`).
    * `UPDATE_PUBLISHER` set: a valid signature by exactly that publisher
      is required; unsigned is refused (no weakening for signed releases).
    * `UPDATE_PUBLISHER` empty (no code-signing certificate): an
      **unsigned** file is accepted, because steps 1-9 already
      authenticated it (pinned ECDSA P-256 manifest key, anti-rollback
      sequence, exact size, constant-time SHA-256); the dialog says
      "Verified with update key (SHA-256 + ECDSA P-256)". A valid signature
      passes and the dialog names the signer.
    * Always refused: a signature that is present but broken (changed
      after signing, revoked, expired, untrusted root, unreadable). So do
      not self-sign: either leave the file unsigned or sign it with a
      trusted certificate.

    On failure the file is deleted and the dialog says why ("it is not
    digitally signed", "it was signed by X, not by the expected
    publisher", ...).
11. Act **only on the user's click**. An installer: "Run installer" (the
    dialog also offers "Open folder"): `msiexec.exe /i "<file>" /passive`
    for MSI (per-user: no elevation; per-machine: `ShellExecute` with
    `runas`), or opening the `.msix` (App Installer) for MSIX; the
    installer asks to close the reader (MSI's Restart Manager). A program
    update: "Update and restart" (see [In-place update](#in-place-update-apply-update)).

Installation kind as implemented: `msix` when `GetCurrentPackageFullName`
reports a package; when the running exe is the one in
`%LOCALAPPDATA%\Programs\Velor\Velor.exe`: `exe` if the self-installer's own
uninstall entry (`HKCU\...\Uninstall\Velor`, which the MSI does not
write) is there, else `msi-peruser`; `msi-permachine` when it runs from
`%ProgramFiles%\PDFRUST\`; otherwise `zip` (portable).

## In-place update (`--apply-update`)

For a verified `exe` download the dialog shows "Update and restart"
(with "Open folder" and "Close") and the note "Save any open edits before
restarting". On the click the app

1. saves its settings and checks the staged file's size and SHA-256 once more;
2. starts it: `velor-<version>.exe --apply-update <pid> <program file>
   --target-version <version> --sha256 <hex>`;
3. closes its windows as their close button does (unsaved changes are
   asked about; cancelling keeps the program open).

The helper (`updater::command_line`, called in `main.rs` right after
`install::command_line`, before any window) runs only from a staged file
(`velor-*.exe`, or `pdfrust-*.exe` from builds before the rename, directly
in an updates folder) and only on an existing
`.exe` given with its full path:

1. waits up to 15 s for `<pid>` to end; still running: "Velor is still
   open… Retry / Cancel" (Cancel changes nothing);
2. refuses a staged program whose version is not `--target-version`;
3. replaces the program file (`updater::replace_exe`, each step retried
   for about 10 s while an antivirus scanner holds the file): copy to
   `<file>.new` and check its SHA-256, rename `<file>` to `<file>.old`
   (a running program file may be renamed), rename `.new` to `<file>`, on
   any failure rename `.old` back (the installation is never left
   broken; if even that fails, the message names both files), delete
   `.old` (still in use: deleted at the next start);
4. sets `DisplayVersion` of `HKCU\...\Uninstall\Velor` when that key
   exists and its `InstallLocation` is the program's folder (never creates
   a key);
5. starts the program (updated, or unchanged after a failure, which a
   message box explains) with `PDFRUST_CLEANUP_STAGED_UPDATE=<staged file>`
   in its environment, and exits. The command line of the program stays
   as always; at the start it removes the variable from its environment
   and, in the background, deletes that file (only if it passes the same
   staged-file guard) and a leftover `.old` / `.new` next to itself.

Only `Velor.exe` is replaced: the Explorer shell extension
(`pdfrust_shell.dll`) of an installation stays as it is until the next
`Velor.exe --install`.

## GitHub Releases (kind `exe`)

The quickest live setup: the update files are assets of the repository's
releases, read from `https://github.com/<owner>/<repo>/releases/latest/download/`
(GitHub redirects twice to its download host: within the transport's
3-redirect limit).

```powershell
# Once: the update key. The private key stays outside the repository
# (default %USERPROFILE%\.pdfrust-keys\update-<year>.pem); back it up offline.
.\scripts\release-github.ps1 -InitKey
#   -> paste the printed UpdateKey entry into UPDATE_KEYS (updater.rs), commit, push.

# Each release (version from Cargo.toml; commit and push first):
.\scripts\release-github.ps1 -KeyPem $env:USERPROFILE\.pdfrust-keys\update-2026.pem            # builds, signs the manifest, verifies, prints the gh commands
.\scripts\release-github.ps1 -KeyPem $env:USERPROFILE\.pdfrust-keys\update-2026.pem -Publish   # ... and runs them (gh auth login first)

# Before a manifest expires (90 days) without a new version: re-sign it in place.
.\scripts\release-github.ps1 -KeyPem ... -Refresh -Version 0.2.0 -Publish
```

A release run builds `dist\Velor\Velor.exe` with
`PDFRUST_UPDATE_BASE` set (and `PDFRUST_UPDATE_PUBLISHER` with
`-Publisher`), refuses an exe that lacks the update source or the signing
keys, copies it to `dist\release\v<version>\Velor-<version>-x64.exe`,
signs it with `scripts\sign.ps1` when a certificate is configured there,
writes `stable.json`, `stable.json.sig` (`make-update-manifest.ps1 -Kind
exe`) and `SHA256SUMS.txt`, checks them with the app's own verifier
(`cargo test -p pdfrust-app --bin pdfrust -- --ignored --exact
updater::tests::verify_release_files`), and creates the release `v<version>`
(`--latest`) with those four files. A beta (`-Channel beta`) is a
pre-release; its `beta.json` is uploaded to the latest stable release,
where the app looks for it. Without a code-signing certificate leave
`-Publisher` empty: the app then accepts the unsigned exe on the update
key and SHA-256 alone (step 10). Windows SmartScreen may still warn on
the very first download of an unsigned exe from the browser; the in-place
updates after that are not browser downloads and carry no zone mark.

Everything that fails is logged (`pdfrust.log`) with the step number; the
UI shows one sentence and never a raw error.

## Producing a manifest

```powershell
# Signed (openssl reads the PEM key; several -KeyPem during a rotation):
.\scripts\make-update-manifest.ps1 -Artifact dist\release\PDFRUST-0.2.0-x64-peruser.msi -Version 0.2.0 `
    -Url https://<host>/PDFRUST-0.2.0-x64-peruser.msi -NotesUrl https://<host>/notes/0.2.0 `
    -KeyPem D:\keys\update-2026.pem, D:\keys\update-2027.pem

# Offline / HSM signing: write the bytes to sign, sign them elsewhere, attach:
.\scripts\make-update-manifest.ps1 -Artifact ... -Url ... -Unsigned     # writes stable.json and stable.json.tbs
#   sign stable.json.tbs with ES256 (output r||s or DER), e.g. Key Vault "sign" with alg ES256 over SHA-256(tbs)
.\scripts\make-update-manifest.ps1 -Signature sig.bin -PublicKey update-2026.pub.der   # same -OutDir / -Channel
```

The second run does not regenerate the manifest: it checks that the `.tbs`
belongs to the `stable.json` next to it and only writes `stable.json.sig`.
Checked while writing this spec: 40 manifests signed by the script with a
throwaway key all verified with the exact `p256 0.13` / `sha2 0.10` calls
above (Rust, offline), and a manifest with one flipped byte was rejected.
The app's test `updater::tests::the_release_scripts_output_verifies`
rebuilds the script's output in-test (the ordered fields through
`ConvertTo-Json`'s 5.1 layout and escapes, CRLF -> LF, a final LF; the
signature as openssl's DER converted by the script's DER -> r||s routine;
the key id from the public point) and verifies it with the app's
implementation, also in PowerShell 7's layout.
