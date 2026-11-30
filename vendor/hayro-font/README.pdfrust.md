# Vendored hayro-font 0.5.0

hayro-font 0.5.0 as published on crates.io (Apache-2.0 OR MIT,
https://github.com/LaurenzV/hayro), used through `[patch.crates-io]` in the
workspace `Cargo.toml`. It depends on the vendored `../hayro-syntax` by path.
Local changes are marked with `pdfrust:` comments.

## Why

`FontCache` is `Rc<RefCell<..>>` and holds `Font<'a>` (also `Rc`), so it
cannot be shared between threads, and pdfrust creates one per page load.
Every page then decodes, hashes (SipHash over the whole file) and parses its
embedded font programs again: on testdata/long.pdf (one 1 MB TrueType font)
about 2.5 ms of the 3 ms a page takes to interpret. The parsed program
(`FontProgram`, an `Arc` around the font data and the skrifa font) is
immutable and `Send + Sync`; only the `Font` wrapper around it (encoding,
widths, cmaps) is `Rc`-based and cheap to rebuild.

## Changes

* `src/lib.rs`: new `FontPrograms` (`Clone + Send + Sync`, an
  `Arc<Mutex<map>>` of parsed programs) and `FontCache::with_programs`. A
  cache made that way looks programs up in its own map first, then in the
  shared one, and adds the programs it loads to both. Keys are upstream's:
  embedded programs by the object number of the font file stream, resolved
  ones by the `FontQuery`, so a `FontPrograms` must stay within one document
  and one font resolver. `FontCache::new` behaves exactly as before.
  `FontPrograms::clear` empties it (programs already handed out stay valid;
  glyph identifiers hash the program's content, so a program parsed again
  gives the same identifiers). pdfrust-scene uses it to bound the cache of a
  document with very many fonts.

hayro-interpret exposes this through `SharedObjectCache` /
`InterpreterCache::with_shared_objects`; its `context::pdfrust_tests`
check that pages interpreted on several threads with one shared cache draw
exactly what they draw with their own caches. `examples/font_bench.rs` in
hayro-interpret measures the effect (long.pdf: about 2.8-3.0 ms per page with
a fresh cache, 0.44-0.52 ms with a shared one).

## Hardening and text extraction

* `src/cid.rs`: `/W` and `/W2` ranges are clipped to the CID space
  (0..=65535) and the whole array to 2^20 insertions (`[0 4294967295 500]`
  looped 4.29 billion times; repeated full ranges cost 65536 each). Tests
  `cid::pdfrust_tests`.
* `src/cid.rs`: embedded CID fonts without `/ToUnicode` (or without an
  entry for a code) extracted no text. `char_code_to_unicode` now falls
  back to the character collection's predefined UCS2 `CMap` (by CID,
  loaded lazily through the `CMapResolverFn`, so only with hayro-cmap's
  embedded CMaps, i.e. hayro-interpret's `embed-cmaps`) and to the
  reverse of the font's own character mapping (by glyph). TrueType fonts
  try their own `cmap` first (their CIDs often are not the collection's),
  CFF fonts the collection first. Non-embedded (fallback) fonts behave as
  before. Rendering is unchanged (only `as_unicode` uses this).
* `src/program/mod.rs`: `FontProgram::glyph_unicode(glyph)`: glyph ->
  Unicode from the font's `cmap` (symbol subtables' U+F020..U+F0FF as
  0x20..0xFF; the lowest non-private-use character wins) and, for glyphs
  it does not cover, from glyph names through the AGL (Type 1 and
  name-keyed CFF fonts). Built once per program on first use, so shared
  by every page (`FontPrograms`). Test `program::pdfrust_tests`.

## Installed fonts for unembedded fonts, per-glyph fallback

* `src/system.rs`: unembedded simple fonts whose name is not one of the 14
  standard names (`standard_font::is_standard_14_name`) first ask the
  resolver a `FontQuery::Fallback` with `simple: true` and use the font it
  returns (`Kind::System` in `type1.rs` / `true_type.rs`; glyphs by
  encoding -> name -> Unicode -> `cmap`, `/Widths` for advances, no
  stretch). Order: embedded, literal standard 14 name (standard query),
  system, heuristic standard match, standard substitute.
* `FallbackFontQuery`: new fields `is_symbolic`, `is_script`,
  `italic_angle`, `simple`, `needed_chars`, `fallback_script`; `Hash` by
  hand (the `f32` by bits); `from_font_dict`; `FontStretch: PartialEq`.
  `/FontName` from the descriptor, `/FontFamily` as a string, FixedPitch,
  Script, Symbolic, ForceBold and weight read.
* `src/fallback.rs`: `GlyphFallback` (per font, `Font`'s new second field,
  `None` for embedded fonts): for a code whose glyph is `.notdef` (CID
  fonts: whose Unicode the resolved font lacks), a glyph of the font the
  resolver gives for `FallbackScript::of(char)` (programs cached per
  script, and in the shared `FontPrograms` under the same key as
  `ProgramLoader::resolve`; decisions cached per code). `Font::glyph`
  returns the fallback program's outline, `glyph_stretch` 1.0.
  `Font::has_glyph_fallback`, `Font::glyph_source` (tests).
* `FontCache::unicode_font(query, resolver)`: a font whose codes are
  Unicode scalars (4 bytes big-endian), for text the interpreter lays out
  (synthesized annotation appearances), with the per-glyph fallback.
