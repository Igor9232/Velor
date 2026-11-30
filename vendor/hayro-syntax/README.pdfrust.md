# Vendored hayro-syntax 0.9.0

hayro-syntax 0.9.0 as published on crates.io (Apache-2.0 OR MIT,
https://github.com/LaurenzV/hayro), used through `[patch.crates-io]` in the
workspace `Cargo.toml` (so hayro, hayro-interpret and hayro-font all use this
copy). Local changes are marked with `pdfrust:` comments.

## Changes

* `src/filter/dct.rs`: the YCCK to CMYK pass after the JPEG decode (a scalar
  float loop over every pixel, about 0.45 s for a 240 megapixel print image)
  runs in parallel chunks of 256 KB for buffers of 1 MB or more, and works on
  whole pixels (`as_chunks_mut::<4>`) so it vectorizes. Same per-pixel
  arithmetic, so the same bytes.
* `src/filter/dct.rs`: the decode is split into `decode_into`, which decodes
  into a buffer supplied for the header (zero-filled first unless the caller
  says it already is, as upstream decodes into a zeroed `Vec`); `decode`
  uses it with a zeroed `Vec`, exactly as before.
* `src/object/stream.rs`: new `Stream::decode_dct_into(&ImageDecodeParams,
  keep_ycck, alloc)` and `DctHeader`: for a stream whose only filter is
  `DCTDecode` (optionally after `Crypt`), decode the JPEG into the buffer
  `alloc` returns for the header; the same bytes `decoded_image` returns.
  `alloc` also says whether its buffer is already zero-filled (a fresh
  `vec![0; n]` or memory-mapped file): only a buffer that is not gets the
  zero pass. The zero fill itself is needed: zune-jpeg leaves the rest of the
  buffer untouched when a scan ends early (a premature EOI, a second SOS
  after all components, see `decode_mcu_ycbcr_baseline`), where upstream's
  zeroed `Vec` reads 0. With `keep_ycck` a YCCK JPEG is left as YCCK
  samples (`DctHeader::ycck` says so) for the caller to convert with the new
  public `ycck_to_cmyk` (same function as the pass above); hayro-interpret's
  fused path does that per strip. Used by hayro-interpret's fused RGBA path
  to decode print images straight into the output buffer.
* `src/filter/dct.rs`, module `parallel`: parallel decoding of JPEGs with
  restart markers. When every restart interval is a whole number of MCU rows
  and no component is subsampled (so no output row depends on another
  interval: no upsampling), the image is cut into runs of intervals, each
  made a complete JPEG of its own (the original header segments with the
  frame height set to the run's rows, its entropy-coded data unchanged, an
  EOI; restart markers stay as they are, zune-jpeg does not check their
  numbers), and these are decoded by zune-jpeg in parallel straight into
  their rows of the output buffer. Restart markers reset the entropy decoder
  and the DC predictors, so every interval decodes to the same samples on
  its own. Only for SOF0/SOF1 frames with 1, 3 or 4 components, one SOS with
  all components, nothing but RST0-7 in the scan before the EOI, exactly
  one restart marker less than intervals, and 4 Mpx or more (the test roll-up's two
  print images: restart interval 1264 MCUs = one MCU row, 2961 markers).
  The chunks are decoded in strict mode, so anything zune-jpeg would
  otherwise paper over fails the chunk; then the whole image is zeroed and
  decoded serially as before. `PDFRUST_SERIAL_JPEG=1` turns the parallel
  path off. On the roll-up: 0.76-0.82 s -> 0.35-0.41 s per image (`image_bench
  compare`, the JPEG itself about 0.5 s -> 0.11 s).
* `src/filter/dct.rs`, `decode_dc_into` and module `dc`, and
  `Stream::decode_dct_dc_into(&ImageDecodeParams, keep_ycck, alloc)`: a
  decode at 1/8 size from the DC coefficients only, for previews. Its own
  baseline Huffman entropy reader (11-bit lookahead tables, a table that
  steps over an AC code and its extra bits at once, 8-byte refills
  where no 0xFF follows) decodes each block's DC difference, skips the AC
  symbols, and writes one sample per block, `clamp((dc * q + 1028) >> 3)`:
  zune-jpeg's IDCT of a block without AC coefficients, i.e. the block mean.
  Output is `ceil(w / 8) x ceil(h / 8)` in the layout and colour space of
  the full decode (zune-jpeg's choice of output colour space, moved into
  `output_colorspace` so both use it; YCbCr is converted to RGB with integer
  arithmetic like zune-jpeg's, to within rounding; YCCK as in the full
  decode, or kept with `keep_ycck`). Restart intervals (any length, not only
  whole MCU rows: each MCU is one output pixel) are decoded in parallel
  runs, else in one pass. Only SOF0/SOF1, 8 bits, 1 to 4 components all
  1x1, one scan with all components; not 3 components with an Adobe marker
  (zune-jpeg switches those to its multi-band path while decoding).
  Anything else is `None`. Measured on a real 479 Mpx print roll-up: about 0.22 s of one core
  per 240 Mpx image (the full JPEG decode about 0.5 s), 20-50 ms on all
  cores. Accuracy (tests in this crate and pdfrust-scene's ignored
  `previews_of_a_real_file`): against the 8x8 means of the full decode, at
  most 1 (mean 0.12-0.20) in blocks without clamped samples (2 after the
  YCbCr conversion); with clamped or partial edge blocks at most 14 on
  the roll-up (mean 0.10; 17-31 % of its blocks contain a 0 or 255).
* `src/object/stream.rs`: `Stream::decode_flate_chunks(chunk)`: a
  `FlateDecode` stream (possibly after `Crypt`) without a predictor,
  inflated piecewise into a 256 KB buffer (flate2 / zlib-rs), the same bytes
  `decoded` returns; `None` for invalid zlib data. The roll-up's 240 MB soft masks
  inflate in about 20 ms that way, against 150 ms for `decoded` (growing a
  240 MB buffer).
* `src/filter/lzw_flate.rs` (`flate::decode_sized`), `src/filter/mod.rs`
  (`Filter::apply_last`), `src/object/stream.rs` (`decoded_image` calls
  `apply_last` for the last filter): a `FlateDecode` that is the last filter
  of an image stream gets the size the image dictionary implies (rows of
  `ceil(w * components * bpc / 8)` bytes, plus the PNG predictor's tag byte)
  as a hint; from 16 MB on, the output is allocated at that size with its
  pages touched in parallel and inflated into, then anything beyond is read
  as before (`read_to_end`), a shorter result truncated. Same decoder, same
  bytes, same failures (test `decode_flate_sized_matches`, run with
  `--features unsafe`). Effect: the test roll-up's 240 MB soft masks about 150 ms ->
  40 ms (they were the slower half of the concurrent JPEG + mask decode);
  `images.pdf` page 2 (72 MB Flate RGB) refine 165 -> 132 ms,
  `dense-image.pdf` refine 172 -> 133 ms (min of 7).
* `Cargo.toml`: `rayon` as an optional dependency enabled by the `std`
  feature; the example and the dev-dependencies (aes, cbc, md5, sha2) are
  removed, and the five crypto test modules that need them are compiled out
  (`#[cfg(all(test, any()))]`).
* `XRef::info_id()`: the object id of the trailer's `/Info` dictionary
  (print-production info reads `/GTS_PDFXVersion` and `/Trapped` from it).

## Tests

`filter::dct::pdfrust_tests::ycck_matches_upstream_loop` compares the new
pass with the upstream loop for every (Y, Cb, Cr) combination and for odd
buffer sizes that take the parallel path, including a trailing partial
pixel. `parallel_restart_decode_matches_serial` encodes baseline JPEGs with
restart markers with a small encoder in the test (1, 3 and 4 components,
Adobe CMYK and YCCK, sizes that are not multiples of 8, intervals of one and
several MCU rows, more and fewer intervals than chunks), checks that they
are decoded through the parallel path and give the bytes of the serial
decode (also with `keep_ycck`), that each chunk on its own decodes to its
rows, and that JPEGs it must not take (interval not a whole row, no restart
markers, an interval cut short, garbage in an interval, a truncated file)
decode exactly as serially:

    cargo test --release --lib pdfrust

`dc_decode_matches_block_means` compares the DC decode with the 8x8 block
means of the full decode on the test encoder's JPEGs (1, 3, 4 components,
YCCK kept and converted, restart intervals of one and several rows and of a
fraction of a row, none), and checks that parallel and serial DC decoding
agree and that progressive, subsampled and Adobe 3-component JPEGs are
rejected.

(the two `pdf::tests` read upstream test files that are not vendored and
fail here, as before). On the roll-up test file, hayro-interpret's `image_bench compare`
decodes both images through both paths with and without
`PDFRUST_SERIAL_JPEG=1`: the same hashes (61b08aac82cfb4ff,
01792dc10c686052) in all four cases.

`decode_dct_into` is the code path of every JPEG decode now (`decode` calls
it), so the workspace tests and renders cover it; hayro-interpret's
`image_bench` example compares it against the `decoded_image` route on a
real CMYK JPEG. Delete `target/` and `Cargo.lock` after building here.

## Content stream lexing and Flate (load_page work)

These changes make interpreting dense vector pages faster; the
instructions handed to the interpreter are exactly the same.

* `src/content/fast.rs` (new): `lex_numbers` reads an instruction whose
  operator is one of the 70 known ones (not `BI`) and whose operands are
  all numbers `Number::read_simple` reads, with the same steps as
  `read_instruction` (whitespace and comment skipping, number parser, the
  33-operand limit, operator reader), but keeps the numbers as `Number`s
  instead of pushing `Object`s onto the operand stack; `dispatch_numbers`
  builds the `TypedInstruction` `dispatch` would build from them (the last
  `n` operands, like the `op*!` macros). Every other case returns `None` and
  is read by the ordinary path from the same offset. `TypedIter::next` takes
  this path first (`UntypedIter::fast`, only switched off in tests).
* `src/content/parallel.rs` (new, `std` only): `ParallelLexer` lexes a large
  content stream on worker threads while it is interpreted. The stream is
  cut into chunks of about 128 KB at guessed positions (after a line break);
  a worker lexes a chunk from its start until it has passed the next one,
  keeping operator index and numbers for instructions `lex_numbers` reads
  and only the end offset for the others. The consumer (inside
  `UntypedIter`/`TypedIter`, made with `TypedIter::parallel(data, &lexer)`)
  hands these out and reads every other instruction itself. Exactness: the
  lexer's state between instructions is only the read offset, so lexing from
  an offset where the sequential lexer starts an instruction gives the same
  instructions; the consumer continues in a chunk only at an offset where it
  (sequentially) ended an instruction and the chunk's worker started one, so
  garbage from a chunk start inside a string, comment or inline image is
  never used; without such an offset it lexes sequentially until it reaches
  one. Where the lexer stops (end of data, operand overflow, unreadable
  operator) the consumer leaves the instruction to the sequential lexer,
  which stops the same way. Workers stay at most `2 * workers + 2` chunks
  ahead and reuse the consumer's finished chunk buffers; a chunk no worker
  has started is lexed by the consumer itself (no deadlock without workers);
  a panicking worker only loses its chunk (the consumer lexes sequentially
  there). A clone of a parallel iterator continues sequentially.
* `src/content/mod.rs`: the iterator fields and the two paths above in
  `UntypedIter::next` / `TypedIter::next` (`TypedIter::typed` is the old
  tail of `next`).
* `src/filter/lzw_flate.rs`: Flate (zlib) streams are decoded with
  `flate2::bufread::ZlibDecoder` straight from the input slice (the `read`
  decoder copies through a 32 KB `BufReader`; same decoder otherwise), into a
  `Vec` with room for 4 times the input (at most 64 MB) instead of one that
  doubles from empty; more than 25 % unused room is given back
  (`shrink_to_fit`). testdata/poster.pdf's 22 MB content stream: about 42 ->
  35 ms; vectors.pdf (28 MB): 55 -> 45 ms.

Tests (`cargo test --release --lib content::`, in a copy outside the
workspace as described above): `content::fast::pdfrust_tests` (the fast
path against the stack path on every operator with 0 to 8 operands and on
edge cases: too few operands for path operators, operand overflow at 33/34,
numbers only the full parser reads, names, strings, escaped operators,
inline images, unbalanced delimiters, empty input; `dispatch_numbers`
against `dispatch` for every operator and operand count; the operator index
table), `content::parallel::pdfrust_tests` (parallel against sequential,
untyped and typed, including what the iterator yields after its first
`None`, on a stream with strings containing line breaks and operators,
comments, dictionaries, inline images with binary data and `EI` inside,
malformed numbers, operand overflow, unterminated strings and dictionaries,
with chunk sizes from 1 byte to 1000 and 0, 1, 2 or 3 workers; 300 random
token streams; and that on a plain stream nearly every instruction comes
from the workers).

## Object overlay (editing)

* `src/xref.rs`: `XRef::with_overlay(data, objects)` gives a copy of the
  table (sharing the file data, its decoded object streams, the
  cross-reference map and the trailer) whose lookups first check an overlay:
  complete `N G obj ... endobj` objects in a separate buffer, by identifier.
  `get_with` reads an overlay object from that buffer (not decrypted, not
  inside an object stream); everything else is looked up as before. Without
  an overlay (every document as opened) the only extra work per lookup is
  one `Option` check. `XRef::is_encrypted` says whether objects are
  decrypted when read.
* `src/pdf.rs`: `Pdf::with_overlay(data, objects)`: the same file as an
  incremental update holding those objects would make it, with the page
  tree resolved anew; refused for encrypted files. Used by pdfrust's editor
  (`crates/pdfrust-edit`) to show annotations and filled-in fields before
  they are saved, without copying the file.

## Hardening (untrusted input)

* `src/filter/mod.rs`: `MAX_DECODED_LEN` (2 GiB on 64-bit, 512 MiB on
  32-bit), the most any filter decodes one stream to, and
  `flate_output_bound(n)` (deflate's 1032:1 maximum plus 64 KB, capped at
  that). `apply_last`'s size hint is computed with saturating arithmetic.
* `src/filter/lzw_flate.rs`: `decode_sized` never pre-allocates beyond
  `flate_output_bound(data.len())` (the image dictionary's size is only a
  hint: a 1-byte stream with `/Width 1000000 /Height 1000000` allocated and
  touched 10^12 bytes before reading any data); every inflate path (zlib,
  raw deflate, the pdf.js fallback) fails beyond `MAX_DECODED_LEN`, and a
  stream that is too large is not retried with the other decoders. LZW
  fails beyond the limit. Predictor parameters: bits per pixel in `usize`
  (`/Colors 255` x 16 bits overflowed the `u8`, a debug panic and a
  division by zero in release), `/Columns` overflow is `None`, rows of 0
  bytes are `None`, rows longer than the data give no rows without
  allocating a row-sized buffer. Same bytes for valid data (tests
  `decode_flate_absurd_size_hint`, `predictor_untrusted_params`, the
  existing `decode_flate_sized_matches`).
* `src/filter/run_length.rs`, `ascii_85.rs`: fail beyond `MAX_DECODED_LEN`
  (a Flate stream's output run through RunLength is another 64:1); a run
  is written with `resize` instead of a temporary `Vec`.
* `src/filter/ccitt.rs`: `Columns` x height beyond `MAX_DECODED_LEN` is
  refused before the output is allocated (one bit can encode a fax row);
  rows of a stream without `/Rows` stop at the limit. `jbig2.rs`: the same
  for the page size from the page information segment.
* `src/filter/dct.rs`: `plausible_jpeg_output`: a JPEG whose frame header
  claims more than `MAX_DECODED_LEN` or more than 4096 output bytes per
  input byte (plus 16 MB) is refused before `alloc` is called (every block
  takes at least a DC code, so valid JPEGs stay far below that); the DC
  preview decode checks the same.
* `src/object/stream.rs`: `Stream::try_raw_data()` (new public API) fails
  with `DecodeFailure::Decryption` where `raw_data()` silently returned an
  empty buffer; `decoded_image` (and so `decoded`/`decoded_data`) now
  report that failure instead of decoding nothing. Not decrypted:
  cross-reference streams (upstream compared `/Type` as a string, so the
  check never matched) and `/Type /Metadata` streams when the encryption
  dictionary (V 4 or later) says `/EncryptMetadata false` (they were
  "decrypted" into garbage). Empty streams stay empty. `decode_flate_chunks`
  stops (`None`) beyond `MAX_DECODED_LEN`.
* `src/xref.rs`, `src/crypto/mod.rs`: the password is no longer copied
  into the table and kept for the document's lifetime: it is only used to
  derive the file key while opening; a later `repair` reuses the derived
  `Decryptor` (`KeySource`). The file key is wiped (volatile writes) when
  the last `Decryptor` is dropped, `Decryptor`'s `Debug` no longer prints
  it (`XRef` is `Debug`), and the padded password buffers of the key
  derivation are wiped after use. `XRef::encrypts_metadata()` (crate
  internal). `ObjectStream` offsets add `/First` with saturation.
* `src/page.rs`: `Page::user_unit()` (new public API): the page's
  `/UserUnit`, 1.0 if absent or not positive and finite. No box or
  dimension of `Page` includes it (they are in user space units; the
  physical size in points is `render_dimensions()` times `user_unit()`).
  An explicit `/MediaBox null`, `/Resources null` or `/Rotate null` already
  inherited like a missing entry (`get` of a `null` is `None`); test
  `page::pdfrust_tests::null_entries_inherit` pins that.
* Not changed (checked): object nesting is already bounded
  (`MAX_OBJECT_NESTING_DEPTH` 512 in skipping, which every array and
  dictionary read goes through; values are parsed lazily), reference cycles
  are cut by the reader context's parent chain (object streams and
  indirect objects), the xref `Prev` chain is bounded (256) and cycle
  checked, `Reader` arithmetic is checked.

Tests: `cargo test --release --features unsafe --lib` and `cargo test
--lib` in a copy outside the workspace: all pass except the two
`pdf::tests` that read upstream test files that are not vendored. New:
`crypto::pdfrust_tests` (an RC4 crypt-filter file built in the test, with
`EncryptMetadata` false and true: plain and encrypted metadata, content
decrypted, `UserUnit`; the key is not in `Debug` output; an undecryptable
stream is `None`; `wipe`), `page::pdfrust_tests`, `filter::dct::
pdfrust_tests::implausible_output_sizes`, `filter::ccitt::tests::
absurd_size_is_refused`, `filter::run_length::tests::run_length_edges`.

## Reopening an earlier revision with the same key (signature checks)

* `src/pdf.rs`: `Pdf::reopen_prefix(&self, len) -> Result<Pdf, LoadPdfError>`
  (new public API): the first `len` bytes of the file (an earlier revision
  of an incrementally updated file) opened with the file key already
  derived for `self`; no password is needed or kept (the `Decryptor` is
  shared through its `Arc`, still wiped on the last drop). The data is
  shared, not copied.
* `src/xref.rs`: `KeySource::Reuse` and `ReuseKey` (crate internal):
  `XRef::new` reuses the key only when the earlier revision's trailer has
  the same encryption fingerprint as the trailer the key was derived from
  (`SomeRepr::fingerprint`), otherwise `Decryption(PasswordProtected)`; a
  revision without `/Encrypt` opens unencrypted. `root_xref_reusing`,
  `fallback_reusing`.
* `src/crypto/mod.rs`: `fingerprint(dict, id)`: the first `/ID` string and
  the encryption dictionary's public entries (`/Filter /V /R /Length /P
  /O /U /OE /UE /EncryptMetadata /StmF /StrF`, crypt filters' `/CFM
  /Length`).

Test: `crypto::pdfrust_tests::reopen_prefix_reuses_the_key` (same
dictionary: opens and decrypts; a later dictionary differing only by an
explicit default `/EncryptMetadata true`: refused).
