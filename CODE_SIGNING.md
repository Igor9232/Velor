# Code signing policy

Velor's Windows releases are built from this repository by GitHub Actions
(`.github/workflows/release.yml`) and signed in the same pipeline. Releases before signing
was set up (0.1.0 – 0.2.3) are unsigned; their SHA-256 checksums are published with each
release (`SHA256SUMS.txt`), and update manifests are signed with an ECDSA P-256 key that the
app verifies before it installs an update.

Once the project's application to the SignPath Foundation is accepted, releases will carry:
*Free code signing provided by [SignPath.io](https://signpath.io), certificate by
[SignPath Foundation](https://signpath.org).*

## Team roles

- Committers and reviewers: [Igor Lihtar (Igor9232)](https://github.com/Igor9232)
- Approvers (release signing): [Igor Lihtar (Igor9232)](https://github.com/Igor9232)

All team members use multi-factor authentication on GitHub and SignPath.

## What is signed

`Velor-<version>-x64.exe` (the program and its built-in installer) and `pdfrust_shell.dll`
(the Explorer extension), built from the tagged commit, unchanged. Nothing else is signed with
the project's certificate.

## Privacy

This program will not transfer any information to other networked systems unless specifically
requested by the user or the person installing or operating it. In detail: the update check
runs only when it is turned on (first-run setup or Settings) and sends no identifiers; online
signature validation and time-stamping run only when the user turns them on or asks for them;
documents are never sent anywhere. The full statement is in `packaging/LICENSE.txt` (section
"Privacy and network access").
