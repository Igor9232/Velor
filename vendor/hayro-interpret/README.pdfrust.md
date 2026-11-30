# Vendored hayro-interpret 0.9.0

This is hayro-interpret 0.9.0 as published on crates.io (Apache-2.0 OR MIT,
https://github.com/LaurenzV/hayro), used through `[patch.crates-io]` in the
workspace `Cargo.toml`. It depends on the vendored `../hayro-syntax` and
`../hayro-font` by path (see their own README.pdfrust.md), so the vendored
crates also build on their own. Every local change is marked with a
`pdfrust:` comment. Output (pixels, colours, glyphs) is unchanged, except in
the one invalid-file case noted under "Shared cache".

## Changes

Colour (`src/color/icc.rs`):

* Black point compensation (RelativeColorimetric, the default intent) is
  part of the transform: the destination is sRGB with the compensation
  folded into its tone curve (`srgb_with_black_point`), and the source black
  point is measured through a float transform of the black the profile
  itself separates (perceptual table first, as Adobe's BPC and LittleCMS
  do). It was a 256-entry lookup on the 8-bit result with an 8-bit black
  point, which stretched the darkest codes 2..3x: deep shadows of a Coated
  FOGRA39 photo were red +2.6 / 255 against LittleCMS and Acrobat; now
  within 0.5. No per-pixel cost (one transform, no second pass).

Image decoding (`src/x_object/decode/`, `src/color/icc.rs`):

* `color/icc.rs`: `ICCProfile::convert` and `convert_in_place` process
  buffers of 262144 pixels or more in parallel chunks with rayon. The
  transform is per pixel, so the result is identical to the serial one.
  Reason: the CMYK to RGB conversion of a 240 megapixel print image took
  about 1.4 s on one core.
* `decode/image.rs`: the soft mask (`/SMask` or `/Mask` stream) of an image
  of 1 Mpx or more is decoded on another rayon thread while the colour data
  is decoded (same stream, same parameters, same result; it no longer waits
  for the JPEG decode). The decoder is split into `decode_planes` (samples)
  and `decode_alpha_parts` (alpha + matte) so the fused path can reuse them;
  `decode` does exactly what it did.
* `decode/mod.rs`, `decode/mask.rs`, `decode/image.rs`: the full-image passes
  run in parallel chunks for buffers of 1 MB or more: the `/Decode`
  inversion (`255 - v`, images and masks), the 8-bit and the 1/2/4-bit
  sample lookup, the bilevel mask expansion, the general mask decode and
  `unpremultiply` (matte). All are per sample or per pixel (chunks start on
  pixel / row boundaries), so the output is the same.
* New: `RasterImage::decode_rgba8_premultiplied` (fused output, see the doc
  comment): decodes into premultiplied RGBA8 in a caller-provided buffer,
  converting colour, transfer function, matte and premultiplication in
  parallel strips of 64 Ki pixels, without a full-size RGB buffer. The bytes
  equal `with_rgba` + the composition pdfrust-scene does (`to_image` /
  `compose_rgba` in crates/pdfrust-scene/src/record.rs). A CMYK/YCCK JPEG
  whose soft mask is not larger than the image is decoded by zune-jpeg
  straight into the caller's buffer (via hayro-syntax's
  `Stream::decode_dct_into`) and converted in place; its soft mask is decoded
  at the same time. Not covered (returns `None`, caller uses `with_rgba`):
  an ICC profile with an `sRGB` device model and other than 3 components
  (upstream then hands out a non-RGB buffer), and images that fail to decode.
  `alloc` returns the buffer and whether it is already zero-filled; the JPEG
  path passes that on to `decode_dct_into` (so a fresh mapped file is not
  zero-filled a second time), the generic path writes every byte anyway.
  For the JPEG path, the YCCK to CMYK conversion (`hayro_syntax`'s
  `ycck_to_cmyk`, requested with `keep_ycck`) and the `/Decode [1 0 1 0 1 0 1
  0]` inversion run per strip inside `FusedJob::strip` (`Prepare`), in that
  order, on the strip's copy of the samples, instead of as two passes over
  the whole buffer; `decoded_image` (the non-fused path) still gets CMYK from
  `decode_into` as before. Measured on a real 479 Mpx print roll-up (YCCK, no inversion): the
  zero pass was about 55 ms and the YCCK pass about 34 ms of a 0.9 s decode;
  with both removed the fused decode is no faster within the noise of the
  machine (min of 10 alternating runs: 498-530 ms per image for all four
  combinations), so the gain is a write pass less over the output, not time.
* New: `RgbaInfo` (size, colour plane size, scale factors, interpolation)
  and `RgbaInfo::scale()`.
* New: `RasterImage::decode_rgba8_preview(alloc)`
  (`decode_image_rgba8_preview` in `decode/image.rs`): premultiplied RGBA8
  at 1/8 size for baseline JPEGs: the DC image (hayro-syntax's
  `decode_dct_dc_into`, into the caller's buffer for 4 components) through
  the fused strip conversion of the full decode (YCCK and inversion per
  strip, colour space, transfer function, gray via `to_luma`), with the soft
  mask averaged to the same size (`preview_alpha`: an 8-bit Flate mask
  without predictor is inflated piecewise with `decode_flate_chunks` and
  averaged on the fly, `BoxAverage`; any other mask is decoded as for the
  full image and averaged) and the matte applied as in the full decode. Its
  `RgbaInfo` covers the image's unit square (scale factors `w / pw`) and asks
  for interpolation. `None` for other images, colour key masks,
  `/SMaskInData`, or an unusual `/Decode`. Compared with the full image
  averaged over 8x8 blocks (pdfrust-scene tests): mean difference 0.1-0.35
  per channel; large differences only where the soft mask has an edge
  inside a block (the mean of premultiplied pixels is not the product of
  the means).
* New: `RasterImage::decode_key()` and `StencilImage::decode_key()`
  (`ImageXObject::decode_key`): the image's `CacheKey` when the decoded
  pixels depend on nothing but the document (no active transfer function,
  and a colour space that is not a name resolved through the page's
  resources), for sharing decoded images between pages; `None` otherwise.
* New: `StencilImage::paint()` (the paint `with_stencil` passes, without
  decoding), `StencilImage::mask()` and `StencilMask::decode()` (the mask
  without the paint, which is not `Sync`, to decode on another thread; the
  same `LumaData` as `with_stencil`).
* New: `DeferredImage` (`src/deferred.rs`), from `RasterImage::deferred()`:
  an owned `Send + Sync + 'static` handle (object id, resolved colour space,
  transfer function, interpolation flag, object cache, warning sink, and a
  hash of the stream dictionary). `DeferredImage::resolve(&XRef)` gives the
  `RasterImage` back for any thread; `None` for an `XRef` in which that
  object is not the same image stream. Inline images (no object id) give no
  handle.

Interpreter:

* `interpret/mod.rs`: `interpret_page` lexes a page content stream of 1 MB
  or more on up to two other threads while interpreting it (hayro-syntax's
  `content::ParallelLexer` / `TypedIter::parallel`, which yield the same
  instructions as the sequential iterator; see hayro-syntax's
  README.pdfrust.md). The threads are scoped to the call (`std::thread::scope`,
  not rayon: they wait for the interpreter, which must not block pool
  threads) and stopped when the interpretation ends or unwinds.
  `PDFRUST_SERIAL_LEX=1` turns this off; `available_parallelism() - 1`
  caps the number of threads (none on one core).
* `color/mod.rs`: `ColorSpace` stores DeviceGray/RGB/CMYK inline instead of
  in an `Arc`; `g`/`rg`/`k`/`G`/`RG`/`K`/`cs` no longer allocate. A private
  `ty()` hands out the same `ColorSpaceType` (statics for the device spaces),
  `Debug` prints what it printed before.
* `interpret/text.rs`: `show_glyph_run` builds the fill and stroke draw
  properties only for the render modes that use them (fill-only text no
  longer clones stroke properties and stroke paint).
* `interpret/mod.rs`: `Tf` remembers each successfully resolved font per
  resource name for the content stream, so a repeated `Tf` does not clone and
  hash the font dictionary again (the font cache returned the same font).
  Fonts that failed are resolved again as before (warning, fallback).

Shading (`src/encode.rs`):

* `EncodedShadingPattern::sample_texture` samples textures of 16 Ki samples
  or more (and every mesh shading) in parallel bands of rows and then calls
  the callback in row-major order with the same values: row start points
  are accumulated serially as before, points within a row as before.
* Mesh shadings (types 4-7): `encode()` no longer rasterizes every triangle
  over its whole extent into a hash map. It keeps the transformed triangles;
  `sample_texture` rasterizes them only at the integer positions it samples
  (a flat grid of the distinct x and y keys, row bands in parallel, later
  triangles overwriting earlier ones as before), and `sample()` builds the
  full map lazily on first use (same map as upstream).

Shared cache (`src/context.rs`, `src/cache.rs`):

* New: `SharedObjectCache` (`Clone + Send + Sync + 'static`) and
  `InterpreterCache::with_shared_objects`: one document-wide cache of colour
  spaces, ICC profiles and parsed font programs (the latter via the vendored
  hayro-font's `FontPrograms`). Keys and why they are stable per document are
  documented on the type. `SharedObjectCache::clear` empties it (to bound
  its memory; `Cache::clear`, `FontPrograms::clear`).
* The colour-space-by-resource key is namespaced
  (`hash128(("color space resource", key))`), so a colour space resource that
  is (invalidly) a stream can never collide with the ICC profile cached
  under that stream's object number. Upstream has that collision within one
  page; with a shared cache it could depend on the order pages were
  interpreted. No valid file is affected.

Print-production access (output preview, separations, document info in
pdfrust-scene's `prepress`; hayro's own rendering is unchanged):

* `color/pdfrust_prepress.rs`: `ColorSpace::info()` (what a colour space is,
  with `Separation`/`DeviceN` colorant names, alternates, `Indexed` base),
  `indexed_entry`, `tint_to_alternate`, `normalize`, `to_rgb`,
  `convert_u8_to_rgb`, public device-space constructors, and the
  `ImageComponents` and `Overprint` types. `Separation` keeps its colorant
  name and `DeviceN` its names (`Arc<str>`, parsed once per colour space);
  `Indexed::parts`, `Separation::parts`, `DeviceN::parts` give the parts.
* Overprint: `/OP`, `/op` (defaulting to `/OP`) and `/OPM` are read from
  ExtGState into the graphics state (`CompositingState`) and handed to
  devices with every colour (`Color::overprint`) and image
  (`ImageDrawProps::overprint`). `Color` keeps its size (48 bytes).
* `x_object/decode/image/pdfrust_components.rs`:
  `RasterImage::decode_components(reduced)`: an image's samples in its own
  colour space (no conversion to RGB), optionally the 1/8 DC image of a
  baseline JPEG with its soft mask averaged to that size.

Spec coverage (rendering is unchanged unless noted; everything new is
additive: new fields with defaults, new trait methods with default impls):

* Transparency groups (`x_object/form.rs`, `types.rs`, `device.rs`): `/I`,
  `/K` and `/CS` of a form's `/Group` are read into `GroupAttributes` and
  handed to the new `Device::push_transparency_group_with` (default: calls
  `push_transparency_group`). Also for soft mask groups
  (`SoftMask::group_attributes`).
* Soft masks (`x_object/soft_mask.rs`): a luminosity mask whose group has no
  (valid) `/Group /CS`, or no `/Group` at all, is no longer dropped (which
  drew the content unmasked): the backdrop space falls back to one fitting
  the `/BC` component count, else DeviceRGB; a `/BC` with the wrong number
  of components gives the default black. `/TR` was already parsed
  (`transfer_function()`); new `apply_transfer_function` and `transfer_lut`.
* ExtGState / operators (`interpret/state.rs`): `/RI` and `ri`, `/AIS`,
  `/TK` (default true) are kept in the graphics state and handed to devices
  in the new `DrawProps::params: PaintParams` (with the paint's overprint,
  also for pattern paints) and `ImageDrawProps::{rendering_intent,
  alpha_is_shape}` (the image's `/Intent` wins). hayro does not use them.
* Default colour spaces (`color/mod.rs`, `interpret/mod.rs`,
  `x_object/image.rs`): `/DefaultGray`, `/DefaultRGB`, `/DefaultCMYK` of the
  current resources replace the device spaces selected by `g`/`rg`/`k`
  (and the stroke forms), `cs`/`CS` with a device name, and images whose
  `/ColorSpace` is a device name (`decode_key` is then `None`). The space
  is a new `Repr::Substituted`: conversions use the substitute, `info()`
  still says `DeviceGray`/`DeviceRGB`/`DeviceCMYK`,
  `ColorSpace::substitute_space()` gives the substitute. Not applied (left):
  shadings, nested spaces (Separation/DeviceN alternates, Indexed bases),
  JPEG/JPX images without `/ColorSpace` (now done, see the third wave).
* Output intent (`InterpreterSettings::cmyk_profile`,
  `ColorSpace::device_cmyk_with_profile(icc)`): the host can supply the
  document's output intent profile; DeviceCMYK (where no `/DefaultCMYK`
  applies, same places as above) is then converted through it instead of
  the built-in SWOP-like profile.
* Transfer functions (`context.rs`, `color/mod.rs`): a `/TR` colour keeps
  its space, components and overprint (new `Repr::Transferred`; `to_rgba`
  applies the function, so the RGB is what upstream drew).
  `Color::transfer_function`, `ColorSpace::transfer_function`,
  `ColorSpace::without_transfer_function`. Upstream replaced the colour by
  a DeviceRGB one, losing CMYK/spot colours and overprint.
* Annotations (`interpret/mod.rs`, `interpret/annotation.rs`): flags
  `Hidden`, `NoView`/`Print` (new `InterpreterSettings::render_target`,
  default `View`), `Invisible` (unknown subtypes), `NoRotate` (turned about
  the rectangle's upper-left corner by the page's `/Rotate`) and `NoZoom`
  (scale `1 / InterpreterSettings::zoom`, default 1.0, about that corner).
  New `Device::begin_annotation(&AnnotationInfo)` / `end_annotation`
  around every drawn appearance. Annotations without `/AP` get a made-up
  appearance: Highlight (Multiply), Underline, StrikeOut, Squiggly from
  `/QuadPoints`; Square, Circle, Line, Ink, Polygon, PolyLine from their
  geometry, `/BS` or `/Border`, `/C`, `/IC`; Text as a note icon; Link
  border only when `/BS` or `/Border` is given with a width > 0; FreeText
  from `/DA` (size, colour), `/C` (background) and `/Contents` in
  Helvetica, wrapped (see the third wave below for what replaced the
  ASCII-only text and the items listed as not done here).
* Fonts (`context.rs`): `InterpreterWarning::MissingFont(MissingFont)` with
  the font's name, subtype, kind (`NotEmbedded`, `LoadFailed`,
  `NotInResources`, `NoFontSelected`) and whether it is a standard-14 name,
  once per font and `Context`. `InterpreterWarning` is no longer `Copy`.
* `/UserUnit`: the interpreter computes no page transform or size: the
  host's initial transform (from hayro-syntax's `Page::initial_transform`
  and `render_dimensions`) is where UserUnit has to scale. Annotation
  rectangles, `NoRotate`/`NoZoom` anchors and `AnnotationInfo` are in
  default user space, so they follow that transform; `zoom` is relative to
  the page shown at 100 % (UserUnit included).
* `StencilMask::stream()`.

Tests: `pdfrust_spec_tests` (lib.rs) and `interpret::annotation::tests`.

Other:

* `Cargo.toml`: `rayon` dependency; path dependencies on the vendored
  hayro-syntax and hayro-font; the upstream examples and dev-dependencies are
  removed. `examples/` holds pdfrust's own measurement programs
  (`image_bench`, `font_bench`, `interp_bench`; no extra dependencies).

## Fonts, annotations, colour (third wave)

All additive (new fields with defaults, new methods, new enum
`AnnotationFilter`); see also hayro-font's README.pdfrust.md.

* Unembedded simple fonts (hayro-font `system.rs`): a `Type1` / `TrueType`
  font without a program whose `/BaseFont` is not literally one of the 14
  standard names asks the resolver `FontQuery::Fallback` with
  `FallbackFontQuery::simple == true`, the real name (`/BaseFont` without
  subset prefix, `/FontName`, `/FontFamily`), `/FontStretch`,
  `/FontWeight`, `/ItalicAngle`, the flags (FixedPitch, Serif, Script,
  Italic, ForceBold, Symbolic) and `needed_chars` (what the encoding can
  show). The glyphs of the returned font are found by code -> glyph name
  (`/Differences`, WinAnsi / MacRoman / MacExpert / Standard) -> Unicode ->
  `cmap` (then `post` names, then the code in a (3,0) symbol or (1,0)
  subtable for symbolic fonts); `/Widths` position them, they are not
  stretched. `None` from the resolver keeps upstream's stretched standard
  substitute. The default resolver returns `None` for these queries, so
  hayro's own output is unchanged.
* Per-glyph fallback (hayro-font `fallback.rs`): unembedded fonts (simple,
  standard substitutes, unembedded CID fonts) and synthesized appearances
  take a glyph the chosen font lacks, for a character with a known Unicode
  value, from `FontQuery::Fallback` with `fallback_script: Some(script)`
  (`FallbackScript::{Latin, Greek, Cyrillic, Armenian, Hebrew, Arabic,
  Indic, Thai, Han, Kana, Hangul, Emoji, Symbols, Other}`, style fields
  only, chain e.g. Emoji -> Symbols -> Other). Fallback glyphs keep the PDF
  advance and are not stretched. Embedded fonts never get one. The default
  resolver returns `None` (no fallback).
* `FontQuery::Fallback` field fix: `/FontName` is read from the descriptor
  (upstream read the font dictionary), `/FontFamily` as a string; the
  FixedPitch flag, ForceBold and weight >= 600 now set `is_fixed_pitch` /
  `is_bold`.
* Annotation appearances (`interpret/annotation.rs`): text (FreeText,
  stamps, icons, fields, redaction overlay) is laid out by the interpreter
  and drawn with `FontCache::unicode_font` (any Unicode, per-glyph
  fallback): FreeText `/Contents` (UTF-16BE/LE, UTF-8, PDFDocEncoding) or
  `/RC` text, `/DA` font name (Acrobat abbreviations, else the form's `/DR`
  font, else a family name) / size / colour, then `/DS` and `/RC` style
  attributes (font, font-size, font-family, font-weight, font-style,
  color, text-align), `/Q`, `/RD`, word wrap, callout `/CL` with its line
  ending. New: line endings `/LE` (Square, Circle, Diamond, OpenArrow,
  ClosedArrow, Butt, ROpenArrow, RClosedArrow, Slash; closed ones filled
  with `/IC`) for Line and PolyLine; cloudy borders `/BE /S /C /I` for
  Square, Circle, Polygon; Caret; Stamp (named stamps as rounded frames
  with their label, red / green / blue by name, `/C` wins); FileAttachment
  icons (PushPin, Paperclip, Graph, Tag); Text icons (Note, Comment, Key,
  Help, NewParagraph, Paragraph, Insert); Redact (outline `/OC` or `/C`,
  `/IC` fill, `/OverlayText`); widgets without appearance when the form
  has `/NeedAppearances true` (text fields with multiline, password and
  comb, choice values, push button captions, check box / radio marks for
  the on state per `/MK /CA`, `/MK /BG` and `/BC`). Dashed borders were
  already drawn (`/BS /D`, `/Border` dash). `synthesize` takes the `XRef`
  (for `/AcroForm`). All drawn as `AnnotationInfo::synthesized`.
* `InterpreterSettings::annotation_filter: AnnotationFilter` (default
  `All`; `None`, `Markup` = all but Widget and Link, `Widgets`), checked
  after the flags and optional content.
* Default colour spaces now also reach nested device spaces (`Indexed`
  base, `Separation` / `DeviceN` alternate) of `cs`/`CS` resources and of
  images (`DeviceDefaults::apply_nested`), shadings of `sh` and of shading
  patterns, and images without `/ColorSpace` whose `DCTDecode` frame header
  or raw JPX codestream (SIZ) gives 1, 3 or 4 components (a JP2 file's own
  colour specification wins). `ColorSpace::has_substitute` says so for
  nested spaces too (and such images have no `decode_key`).
* Rendering intent: `ColorSpace::to_rgba_with_intent` and
  `Color::to_rgba_with_intent(RenderingIntent)` convert ICCBased and
  DeviceCMYK (built-in, output intent, ICC `/Default*`) colours with a
  moxcms transform for that intent (made per profile and intent on first
  use; the profile is kept for it). moxcms selects the intent's A2B table
  for LUT profiles; matrix profiles and absolute colorimetric (treated as
  relative by moxcms 0.8) give the relative result; a profile without the
  intent's table falls back to `to_rgba`. `to_rgba` and all of hayro's own
  conversions (images included) are unchanged.

Tests: `pdfrust_font_tests` (simple-font queries and glyph selection,
standard 14 names, symbolic fonts, per-glyph fallback for simple and CID
fonts, none for embedded fonts), `pdfrust_annot_tests` (FreeText Unicode
and rich text, line endings, cloudy / dashed borders, icons, stamps,
caret, redaction, widgets, annotation filter), `pdfrust_spec_tests`
(nested default spaces, shadings, JPEG without colour space, intents),
`interpret::annotation::tests`, `color::icc::pdfrust_tests`.

## Tests

    cargo test --release --lib

from this directory (it is not a workspace member; delete `target/` and
`Cargo.lock` afterwards). If a parent directory has a `Cargo.toml` with a
`[workspace]`, cargo picks that one up; copy the three vendored crates (and
the workspace's `.cargo/` and `rust-toolchain.toml`) to a directory without
one and run the tests there. pdfrust's tests are in modules named
`pdfrust_tests` (and `in_place_tests`):

* `color::icc`: parallel ICC conversion equals the serial transform.
* `x_object::decode::pdfrust_tests`: each parallel pass against a copy of the
  original scalar code, at sizes below and above the threshold, odd sizes,
  partial pixels, truncated rows; the fused path against a copy of
  pdfrust-scene's `to_image`/`compose_rgba` on generated PDFs (RGB, gray,
  CMYK with inverted decode, indexed 4-bit, 1-bit, 2-bit RGB, short data,
  soft masks larger/smaller/wider than the image, `/Mask` image, colour key
  mask, matte for RGB and gray and with a mismatched size, transfer
  functions, images above all parallel thresholds), every image also through
  a `DeferredImage` resolved on another thread, through both paths; and a
  handle is rejected by another document.
* `x_object::decode::image::in_place_tests`: the in-place strip conversion
  (samples in the output buffer, as the JPEG path leaves them) equals the
  separate-buffer one, and with the per-strip YCCK conversion and inversion
  it equals the whole-buffer YCCK pass, inversion pass and conversion.
* `encode::pdfrust_tests`: `sample_texture` against the upstream loop (bit
  for bit) for function-based, axial and two mesh shadings, several scales
  and boxes left of / above the origin.
* `context::pdfrust_tests`: 8 threads interpreting 2 pages in both orders
  with one `SharedObjectCache` record exactly what fresh caches record (ICC,
  indexed, device colour spaces, a standard font), and the cache holds the
  expected entries.

The JPEG part of the fused path (no test JPEG can be generated without a
JPEG encoder) is checked on a real print file:

    cargo run --release --example image_bench -- compare <pdf>

decodes every image through both paths and compares the bytes;
`old-mapped` / `new-mapped` report time and peak memory of each path with
the output in a pagefile-backed section (like pdfrust-scene's mapped files).

To update: copy the new upstream release over this directory and re-apply
the changes above (search for `pdfrust:`), or drop the patch once upstream
has them.

## Explicit rendering intents, shading intents, text objects

* `src/types.rs`: `PaintParams::rendering_intent_explicit` and
  `ImageDrawProps::rendering_intent_explicit` (new public fields): the
  intent was named (`ri`, `/RI`, an image's `/Intent`), so an explicit
  `/RelativeColorimetric` can be told from a graphics state that never named
  one (`RenderingIntent::default()` is RelativeColorimetric, but hayro's own
  conversions use moxcms' default transform, perceptual). Set in
  `src/interpret/state.rs` (`/RI`) and `src/interpret/mod.rs` (`ri`),
  restored by `Q` with the rest of the state.
* The default transform is unchanged (decision): making it relative
  colorimetric would change every colour of ordinary print documents whose
  output intent (or ICCBased spaces) is a LUT profile with distinct
  perceptual and colorimetric tables (FOGRA, GRACoL, SWOP ...), images and
  shadings included; the existing tests pass either way (the built-in CMYK
  profile has one table, matrix profiles are intent independent). Devices
  apply a named intent themselves (pdfrust-scene does).
* `src/pattern.rs`: `ShadingPattern::rendering_intent` (new public field,
  `None` by hayro) and `with_rendering_intent`; part of its cache key.
  `src/encode.rs`, `src/gradient.rs`: the shading's colours (function
  outputs, mesh colours, `/Background`, native gradient stops) convert
  through `encode::convert` with that intent (`to_rgba_with_intent`), else
  as before (`to_rgba`).
* `src/device.rs`: `Device::begin_text_object` / `end_text_object` (default
  no-ops), called by `interpret` at `BT` and at `ET` (before the text clip
  is pushed; also at the end of a content stream that leaves a text object
  open, and before a `BT` inside an open one): for text knockout (`/TK`).

Tests: `pdfrust_spec_tests::explicit_rendering_intent_is_marked`,
`pdfrust_spec_tests::shading_patterns_take_a_rendering_intent`.

## Binary size: one interpreter for every device

`interpret` (the operator loop) and everything below it were generic over
the device (`&mut impl Device<'a>`), so each device type got its own copy of
the loop, the path / text / XObject / annotation helpers and the clip and
state handling: in pdfrust.exe about 15 copies of `interpret` at about 60 KB
each (hayro's renderer, pdfrust-scene's recorder and its print-production
devices, the inspector, and each wrapped again by the tiling pattern and
Type 3 wrappers). `Device` is dyn-compatible, so now:

* The public entry points keep their generic signatures, so hayro 0.9.0 and
  pdfrust compile unchanged: `interpret_page`, `interpret`,
  `TilingPattern::interpret`, `SoftMask::interpret` and
  `Type3Glyph::interpret` are `#[inline]` shims that pass the device on as
  `&mut dyn Device<'a>` (`interpret_page_dyn`, `interpret_dyn`, the private
  `interpret_dyn` methods, `type3::render_glyph`).
* Everything internal takes `&mut dyn Device<'a>`: `Context::push_clip_path`
  / `pop_clip` / `restore_state`, `interpret/path.rs`, `interpret/text.rs`,
  `annotation::draw_synthesized`, `XObject::draw`, `FormXObject::draw`,
  `ImageXObject::draw`, and every nested content stream (forms, patterns,
  Type 3 glyphs, soft masks, annotation appearances) goes through
  `interpret_dyn`.
* `StencilPatternDevice` (uncoloured tiling patterns) and
  `Type3ShapeGlyphDevice` (`d1` glyphs) wrap a `&mut dyn Device<'a>`
  instead of a generic device, so their content streams use the same single
  `interpret_dyn`.

Behaviour is unchanged: the same methods are called in the same order with
the same arguments (defaulted trait methods resolve to the same
implementations through the vtable); only device calls became indirect
calls, which is small next to the work each one does.

## Print-grade ICC colour management

* `Cargo.toml`: enable `moxcms` feature `"options"`.
* `src/color/icc.rs`: all ICC transforms use `InterpolationMethod::Tetrahedral`
  and `BarycentricWeightScale::High` (matching Adobe ACE / LittleCMS2 without
  dark-zone LUT quantization). The default ICC transform uses
  `RelativeColorimetric` with Adobe Black Point Compensation (ISO 32000-1
  §8.6.5.8 & Acrobat default), falling back to `Perceptual` for profiles that
  only provide `A2B0`. `AbsoluteColorimetric` skips BPC and applies true
  media-white-point (`wtpt/D50`) scaling in linear XYZ. `convert_with_intent`
  is parallelized across large buffers with `rayon`.
* `src/color/mod.rs`, `src/x_object/image.rs`, `src/x_object/decode/image.rs`,
  `src/deferred.rs`, `src/types.rs`: raster images (including fused/in-place
  CMYK JPEG decodes, 1/8 previews, deferred images, and `/SMask /Matte`)
  honour the image dictionary's `/Intent` and graphics-state `ri` / `/RI`
  rendering intent. Added `RasterImage::bits_per_component()`.
