# Contributing to Velor

Thank you for helping. A few things make it easy to take your work in.

## Bug reports

Attach the PDF that shows the problem (or a cut-down version of it), say what you expected and
what you saw, and include **Menu → About** (version, GPU, driver). Do not attach documents with
personal or confidential data.

## Pull requests

- One topic per pull request; describe what changes for the user.
- `cargo test --workspace` must pass. Add a test for a bug fix where one fits.
- Keep the style of the surrounding code (`rustfmt.toml`); new user-visible text goes through
  `crates/pdfrust-app/src/l10n` in English and Croatian.
- No new dependency without a reason in the description; its license must be permissive
  (see `deny.toml`).

## Contributor agreement

Velor is licensed under the GNU AGPL 3.0 and is also offered to companies under a separate
commercial license. To keep that possible, every contribution needs this agreement. By
submitting a contribution (code, text, images or anything else) to this repository, you agree
that:

1. You wrote the contribution yourself, or have the right to submit it, and it is not subject
   to terms that conflict with this agreement.
2. You license your contribution to everyone under the GNU AGPL 3.0, like the rest of Velor.
3. You also grant Igor Lihtar, the copyright holder of Velor, and his successors a perpetual,
   worldwide, non-exclusive, royalty-free and irrevocable license to use, copy, modify,
   distribute and sublicense your contribution, including under other license terms such as
   commercial licenses.
4. You keep the copyright in your contribution and may use it in any way you like.

Say so in the pull request ("I agree to the contributor agreement in CONTRIBUTING.md"); a pull
request without it cannot be merged.
