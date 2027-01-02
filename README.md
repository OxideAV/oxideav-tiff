# oxideav-tiff

[![CI](https://github.com/OxideAV/oxideav-tiff/actions/workflows/ci.yml/badge.svg)](https://github.com/OxideAV/oxideav-tiff/actions/workflows/ci.yml) [![crates.io](https://img.shields.io/crates/v/oxideav-tiff.svg)](https://crates.io/crates/oxideav-tiff) [![docs.rs](https://docs.rs/oxideav-tiff/badge.svg)](https://docs.rs/oxideav-tiff) [![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Pure-Rust TIFF 6.0 image decoder + encoder + container for the
[`oxideav`](https://github.com/OxideAV/oxideav) framework.

Implements the *Aldus TIFF Revision 6.0 (June 1992)* baseline plus the
universally-deployed Part 2 extensions (LZW + Deflate, tiles, YCbCr /
CMYK photometrics, CCITT Modified Huffman + T.4 1-D), the multi-IFD
chain (multi-page), the Adobe Pagemaker 6.0 *BigTIFF* design
(8-byte offsets, magic 43), and the de-facto registry extensions
`Compression = 50000` (Zstandard) and `Compression = 50001`
(WebP-in-TIFF, via the `oxideav-webp` sibling crate's public API).
Spec-only clean-room: no external library source was consulted.

[Engineering notes](ENGINEERING.md) cover compression methods, TIFF tags, interoperability checks, fuzzing and benchmarks.

## Standalone use

The crate follows the OxideAV image-crate contract (`IMAGE_CRATE_API`):
the same small root vocabulary every `oxideav-<format>` crate exposes,
usable with `default-features = false` and no `oxideav-core`.

```toml
[dependencies]
oxideav-tiff = { version = "0.0", default-features = false }
```

```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bytes = std::fs::read("in.tif")?;
    if oxideav_tiff::probe(&bytes) {
        let info = oxideav_tiff::info(&bytes)?;          // header + IFD chain only
        println!("{}x{} {:?}, {} page(s)", info.width, info.height, info.format, info.frames);

        let img = oxideav_tiff::decode(&bytes)?;         // TiffImage, native layout
        let rgba: Vec<u8> = img.to_rgba8();              // tightly packed RGBA, 4 × width per row
        let (w, h) = (img.width(), img.height());

        let opts = oxideav_tiff::EncodeOptions::default()
            .with_compression(oxideav_tiff::TiffCompression::Lzw)
            .with_predictor(true);
        let out = oxideav_tiff::encode_rgba8(w, h, &rgba, &opts)?;
        std::fs::write("out.tif", out)?;
    }
    Ok(())
}
```

| Item | Notes |
|---|---|
| `probe(&[u8]) -> bool` | `II*\0` / `MM\0*` (classic) or `II+\0` / `MM\0+` (BigTIFF); no allocation. |
| `info(&[u8]) -> ImageInfo` | Width / height (after `Orientation`), the layout `decode` returns, `frames` (IFDs on the chain), `has_alpha`, `color`, `has_icc` / `has_exif` / `has_xmp`, plus TIFF extras: `bits_per_sample`, `samples_per_pixel`, `photometric`, `compression`, `planar`, `tiled`, `big_tiff`, `orientation`. Never reads a strip or tile. |
| `decode` / `decode_with(&DecodeOptions)` | First IFD as a `TiffImage` (native layout, `color` + `metadata` filled). |
| `decode_rgb8` / `decode_rgba8` | `RgbImage` / `RgbaImage { width, height, data }`, tightly packed. |
| `decode_all` / `decode_all_with` | Every IFD on the next-IFD chain as `Frame { image, delay: None, index, page_number, new_subfile_type }`. |
| `encode_all(&[Frame], &EncodeOptions)` | Multi-page file, one IFD per frame in order, each written as `encode` would (`PageNumber = (i, n)` + `NewSubfileType` bit 1 unless the frame sets its own); `decode_all(encode_all(frames)) == frames` is pinned. `encode_pages` / `EncodePage` is the depth form. |
| `decode_from<R: Read>` | Reads to end, then `decode`. |
| `encode(&TiffImage, &EncodeOptions)` | Single-page file; every native layout is written as itself (no silent conversion). |
| `encode_rgb8` / `encode_rgba8` | `Rgb24` page / RGB + one unassociated-alpha `ExtraSamples` (TIFF carries alpha; nothing is dropped). |
| `encode_to<W: Write>` | Streaming variant of `encode`. |
| `TiffImage { width, height, format, planes, color, metadata, palette }` | `PixelFormat` (= `TiffPixelFormat`), one packed `Plane { stride, data }`, `ColorInfo`, `Metadata { icc, exif, xmp, gamma }`, `Palette { entries: Vec<[u8; 4]> }` for `Pal8`. `new(..) -> Result`, `from_rgb8(..) -> Result` / `from_rgba8(..) -> Result` validate geometry (`InvalidData` on a short buffer); `to_rgb8()` / `to_rgba8()` are exact and infallible; `as_bytes()` / `into_raw()`. |
| `TiffError` (= `Error`) | `InvalidData`, `Unsupported`, `LimitExceeded`, `Io(std::io::Error)`. |

For random access, `let reader = oxideav_tiff::TiffReader::open(&bytes)?;`
indexes the top-level directory offsets once. Use `reader.page_count()`,
`reader.page_info(i)?` or `reader.page_metadata(i)?` without decoding pixels.
`reader.decode_page(i)?` decodes just that page. Indices start at zero.
`reader.sub_ifd_offsets(i)?` lists its direct children for `decode_page_at`.
Indexing checks the chain and directory bounds. Tag values on other pages
are checked when those pages are requested.

The TIFF-specific functions `decode_page` /
`decode_page_at` / `decode_pages` return a `Page { image, metadata:
TiffMetadata, layout: TiffFormatInfo }` (the TIFF 6.0 §8 descriptive
fields, resolution, orientation, page tags, raw structural tags), and
`EncodePage` / `encode_page` / `encode_pages` expose every pixel kind,
sub-IFD and page option the writer has (see *Format specifics*).

The pre-contract names (`decode_tiff`, `decode_tiff_at`,
`decode_tiff_all`, `decode_tiff_all_pages`, `encode_tiff`,
`encode_tiff_multi`, `DecodedTiff`, `TiffPlane`) remain for one release
as `#[deprecated]` wrappers; the decode wrappers flatten `Pal8` / `Rgba`
/ `Cmyk` to the `Rgb24` bytes the historical decoder emitted.

## Framework use

With the default `registry` feature the crate plugs into `oxideav-core`:

```rust
let mut ctx = oxideav_core::RuntimeContext::new();
oxideav_tiff::register(&mut ctx);   // codec (decoder + encoder) + container (demuxer, muxer, probe)
```

`register_codecs(&mut CodecRegistry)` / `register_containers(&mut
ContainerRegistry)` install the two halves separately; `make_decoder` /
`make_encoder` are the codec factories (the framework `Decoder` /
`Encoder` call the standalone functions above — one implementation).
`From<TiffImage> for VideoFrame`, `TiffImage::from_video_frame(&VideoFrame,
&CodecParameters)` and `TryFrom<(&VideoFrame, &CodecParameters)>` bridge
the two layers; `Pal8` travels with the frame's palette side-channel
(plus the palette-alpha record when an entry is not opaque), a
specified `ColorInfo` as its colour-signal side-channel, and the
image's metadata as the frame's blobs record. The
encoder's options schema (`compression`, `quality`, `predictor`,
`planar`, `tile`, `rows_per_strip`, `bigtiff`) maps onto
`EncodeOptions`; `quality` (0..=100) is the framework's advisory knob
and governs JPEG-in-TIFF only — `1..=99` the DCT quantiser scale,
`100` the lossless `SOF3` process, `0` the lowest DCT quality — in any
option order; every other scheme is lossless and ignores it (it never
switches the scheme).

**Declared layouts:** the registry encoder declares exactly the
thirteen layouts it codes on `CodecCapabilities::accepted_pixel_formats`
(`ACCEPTED_PIXEL_FORMATS`, ladder order: `Rgb24`, `Rgba`, `Rgb48Le`,
`Rgba64Le`, `RgbF32Le`, `RgbaF32Le`, `Cmyk`, `Pal8`, `Gray8`, `Ya8`,
`Gray16Le`, `Ya16Le`, `GrayF32Le`), writes each as itself with the
output label equal to the input, and refuses anything else — and every
layout × scheme pair the writer cannot code (WebP with anything but
`Rgb24` / `Rgba`; JPEG with `Pal8`, an alpha layout or float, or with
`Gray16Le` / `Rgb48Le` under the DCT process) — with a typed
`Unsupported` from `make_encoder`, never a silent conversion. A `Pal8`
frame whose palette-alpha record has a transparent entry is refused the
same way (a TIFF `ColorMap` holds no alpha).

| Declared input | Written as | Schemes |
|---|---|---|
| `Rgb24` | RGB, 8-bit | all; WebP; JPEG (DCT / lossless) |
| `Rgba` | RGB + `ExtraSamples = [2]` | all; WebP |
| `Rgb48Le` | RGB, 16-bit | all; JPEG lossless (`quality = 100`) |
| `Rgba64Le` | RGB + `ExtraSamples = [2]`, 16-bit | all |
| `RgbF32Le` / `RgbaF32Le` | RGB (+ `ExtraSamples = [2]`), `SampleFormat = 3`, 32-bit | all |
| `Cmyk` | `PhotometricInterpretation = 5` | all; JPEG |
| `Pal8` | `PhotometricInterpretation = 3` + `ColorMap` | all |
| `Gray8` | `PhotometricInterpretation = 1`, 8-bit | all; JPEG |
| `Ya8` / `Ya16Le` | `PhotometricInterpretation = 1` + `ExtraSamples = [2]`, 8 / 16-bit | all |
| `Gray16Le` | `PhotometricInterpretation = 1`, 16-bit | all; JPEG lossless |
| `GrayF32Le` | `PhotometricInterpretation = 1`, `SampleFormat = 3` | all |

("all" = `none` / `packbits` / `lzw` / `deflate` / `zstd`.)

**Metadata blobs** (core 0.1.40 `oxideav_core::blob`): the four
payloads TIFF carries are framework `MetadataBlob`s —
`BlobKind::ICC` = tag 34675 (a complete profile), `BlobKind::EXIF` =
the Exif + GPS IFDs as a TIFF-structured Exif block starting at the
byte-order mark (`Metadata::exif`), `BlobKind::XMP` = tag 700,
`BlobKind::IPTC` = tag 33723 — converted by `metadata_to_blobs` /
`metadata_from_blobs`. The demuxer puts the first page of each stream's
blobs on `CodecParameters::blobs`; the decoder attaches every page's
own blobs to its frame record (pages differ); the encoder writes the
union, a frame blob overriding a stream blob of the same kind
(`merge_blobs`). Other kinds are ignored (TIFF has no tag for them);
`SaveOptions`-level replacement is the gateway's job.

**Multi-page files:** the demuxer declares one video stream per
distinct page geometry (`width × height × layout` after `Orientation`,
first-appearance order — a uniform multi-page file is one stream), each
carrying the whole file as its single packet; the decoder of a stream
returns the pages whose native layout equals the stream's declared one,
one frame per page (`pts` = the page's position on the IFD chain), so
every frame's label is truthful (a decoder built without a geometry
returns every page). The first page must be decodable; a later page
outside the decode table is left out of every stream.

**Muxer:** one or more `tiff` streams (the gateway's one per picture
geometry). A single packet is written verbatim; several packets become
the pages of one multi-page file in write order — pages may differ in
geometry — each page re-encoded under its stream's options
(compression / predictor / planar / tile / bigtiff, the same option bag
the encoder parsed) with its own metadata blobs and TIFF 6.0 §8 strings
/ resolution carried along and `PageNumber = (i, n)` written. Streams
must agree on the BigTIFF variant. A lossy JPEG stream is quantised a
second time through the same tables (use `encode_all` / `encode_pages`
for a single-pass multi-page JPEG file); every other scheme reproduces
the pixels exactly. Identical packet payloads — a multi-stream file
remuxed straight from the demuxer — are written once, so a remux is
byte-identical. JPEG-in-TIFF *decode* (`Compression = 7` / `6`) routes
through `oxideav-mjpeg` and therefore needs `registry`; everything else
— including WebP-in-TIFF (`Compression = 50001`, via `oxideav-webp`'s
framework-free surface) and the in-crate JPEG-in-TIFF *encoder* — works
standalone.

## Supported layouts

Native layouts (`PixelFormat`): `Gray8`, `Gray16Le`, `Ya8`, `Ya16Le`,
`Rgb24`, `Rgb48Le`, `Rgba`, `Rgba64Le` (straight alpha), `Pal8` +
palette, `Cmyk`, `GrayF32Le`, `RgbF32Le`, `RgbaF32Le` (little-endian
`f32` samples). All are packed (one plane, `stride = width × bytes per
pixel`).

**Decode** — what each on-disk shape becomes (the full matrix is in
*Format specifics → Decode*):

| On disk | `format` |
|---|---|
| Bilevel / 2..8-bit gray (`WhiteIsZero` inverted, `TransparencyMask` 0xFF = interior), 8-bit CIELab / ICCLab L\* | `Gray8` |
| 9..64-bit gray (unsigned; signed via offset-binary map), 16-bit L\* | `Gray16Le` |
| Gray + alpha extra sample, ≤ 8 / > 8 bits | `Ya8` / `Ya16Le` |
| 1..8-bit RGB; YCbCr (any §21 subsampling, chunky / planar, JPEG); 8-bit CIELab / ICCLab; RGB with unspecified extra samples (dropped) | `Rgb24` |
| 9..64-bit RGB; 9..16-bit JPEG RGB / YCbCr; 16-bit CIELab / ICCLab | `Rgb48Le` |
| RGB + alpha extra sample (`ExtraSamples` 1 or 2), ≤ 8 / > 8 bits | `Rgba` / `Rgba64Le` |
| 1- / 2- / 4- / 8-bit palette (`ColorMap`) | `Pal8` (indices verbatim, unpacked) + `palette` |
| CMYK (`InkSet = 1`) at any width, with or without extra samples, uncompressed / byte-stream / 8-bit JPEG | `Cmyk` |
| IEEE float gray / RGB / RGB + alpha (`SampleFormat = 3`, 16 / 32 / 64-bit) | `GrayF32Le` / `RgbF32Le` / `RgbaF32Le` — samples as stored (half widened, double narrowed to `f32`), `WhiteIsZero` re-expressed as `1 − x`; no display scaling. `SMinSampleValue` / `SMaxSampleValue` are reported on `TiffFormatInfo` (`Page.layout`) |

Rules that apply across the table:

- **Width.** A sample narrower than its layout is widened by bit
  replication (so 0 and the maximum map to 0 and the maximum); a wider
  one keeps its top bits (a 32-bit sample keeps 16, a 16-bit CMYK ink
  keeps 8). TIFF 6.0 fixes no rule; a reader that rounds instead
  differs by at most one step.
- **Alpha.** The first `ExtraSamples` entry of kind 1 or 2 is the
  alpha. Associated alpha (kind 1, TIFF 6.0 §18: the colour is stored
  multiplied by it) is divided back out — `c × max / α`, rounded,
  clamped; `α = 0` gives colour 0 — so every alpha layout is straight.
  Unspecified extras (kind 0, or no `ExtraSamples` field) and extras
  past the alpha are dropped. CMYK, palette and float-gray pages hand
  back no alpha.
- **Signed integers** (`SampleFormat = 2`) flip the sign bit
  (offset-binary: the signed minimum is black) and then follow the
  unsigned rules, on any colour model.

`to_rgb8` / `to_rgba8` kernels: gray replicated; 16-bit samples keep
the high byte (the same reduction the `ColorMap` words get); the alpha
layouts drop / keep their straight alpha (high byte at 16 bits,
tone-scaled for `RgbaF32Le`); `Pal8` looks up the palette (an index
past it is black); `Cmyk` applies the TIFF 6.0 §16 inversion
`R = (255−C)(255−K)/255` (and likewise G / B, integer division);
`GrayF32Le` / `RgbF32Le` are tone-scaled by clamping each sample to
`[0, 1]` and scaling to 255 (round half-up; NaN / ±Inf render 0) — a
caller wanting the file-declared `SMin` / `SMax` mapping applies it to
the native plane. Alpha is `255` for every other layout.

**Encode** — `encode` writes every native layout as itself:

| `format` | On disk |
|---|---|
| `Gray8` / `Gray16Le` | `PhotometricInterpretation = 1`, 8 / 16 bits |
| `Rgb24` / `Rgb48Le` | `PhotometricInterpretation = 2`, 8 / 16 bits |
| `Rgba` / `Rgba64Le` | RGB + `ExtraSamples = [2]`, 8 / 16 bits |
| `Ya8` / `Ya16Le` | BlackIsZero + `ExtraSamples = [2]`, 8 / 16 bits |
| `Pal8` | `PhotometricInterpretation = 3`, 8-bit indices, `ColorMap` from the palette (`Error::Unsupported` if an entry is not opaque — TIFF palettes carry no alpha) |
| `Cmyk` | `PhotometricInterpretation = 5`, `InkSet = 1` |
| `GrayF32Le` / `RgbF32Le` / `RgbaF32Le` | `PhotometricInterpretation = 1` / `2` / `2` + `ExtraSamples = [2]`, 32 bits, `SampleFormat = 3` (`Predictor` = the floating-point predictor when enabled) |

Compression: `None` (default), `PackBits`, `Lzw`, `Deflate`, `Zstd`
(50000) for every layout; `Webp` (50001) for `Rgb24` / `Rgba`; `Jpeg`
(7, in-crate T.81 writer) for `Gray8` / `Rgb24` / `Cmyk` (and
`Gray16Le` / `Rgb48Le` lossless). Bilevel, 4-bit, signed, float, YCbCr
and CIELab pages are written through `EncodePage` / `encode_page`.
`decode(encode(img)) == img` (planes, palette, colour and metadata) is
pinned for every native layout × compression in
`tests/image_crate_api.rs`.

## Options

`DecodeOptions` (`Default` + `with_*`): `max_width`, `max_height`,
`max_pixels` (default 256 Mi), `max_bytes` (assembled sample bytes,
default 1 GiB) — `None` lifts a limit, `unlimited()` lifts all; checked
against the IFD's claims before any allocation, failing with
`Error::LimitExceeded`. `threads` (default 1 = serial) grants a budget
for strip / tile decompression. `strict` (default `false`) rejects the
`SampleFormat` single-entry shorthand on multi-sample images; every
other malformed layout tag is already an error in both modes.

`EncodeOptions` (`Default` + `with_*`): `compression`
(`TiffCompression`, default `None`; JPEG quality / process live in
`TiffCompression::Jpeg(JpegOptions)`), `predictor` (§14 horizontal
differencing; takes effect with `Lzw` / `Deflate` / `Zstd` — §14 defines
it for the LZW family, and a page written with `None` / `PackBits`
carries none), `planar` (`PlanarConfiguration = 2`), `tiling`
(`(TileWidth, TileLength)`, multiples of 16), `rows_per_strip`,
`bigtiff`, `embed_icc` / `embed_xmp` / `embed_exif` / `embed_iptc`
(default `true`),
`software` (tag 305), `resolution` (`PageResolution`), `threads`
(default 1 = serial) and `level` (Deflate / Zstandard effort, default
the coder's).

## Metadata and colour

`TiffImage::metadata` carries the ICC profile (tag 34675, verbatim),
the XMP packet (tag 700, verbatim), the IPTC-IIM record stream (tag
33723, verbatim) and `exif`: the page's Exif IFD
(34665) and GPS IFD (34853) re-serialised as one little-endian Exif
TIFF payload (IFD0 holding the two pointer tags, child entries copied
with their values re-laid out; IFD-typed pointers such as
Interoperability are dropped). `encode` parses such a payload — either
byte order — back into the child IFDs. `gamma` is always `None` (TIFF
has no gamma tag; its §20 `TransferFunction` is a table). The TIFF 6.0
§8 descriptive strings, resolution, orientation and page tags are on
`Page::metadata` (`TiffMetadata`).

`TiffImage::color` is TIFF 6.0 §20 colorimetry as H.273 code points:
`ColorInfo { range: Full, primaries, transfer: 2, matrix: 0 }`. An image
"has a colorimetric interpretation if and only if both the WhitePoint
and PrimaryChromaticities fields are present", so `primaries` is set
only when both are present and match an H.273 Table 2 row (BT.709 → 1,
BT.470 M → 4, BT.470 B/G → 5, BT.601 525 → 6, BT.2020 → 9, P3 DCI → 11,
P3 D65 → 12, ±0.0015); `transfer` stays unspecified (no code point
exists for a `TransferFunction` table), `matrix` is identity because
every layout the decoder hands back is RGB / gray / palette / CMYK, and
integer samples are full range. Absent colorimetry is
`ColorInfo::tiff_default()` (Full / 2 / 2 / 0). The encoder does not yet
write `WhitePoint` / `PrimaryChromaticities`, so `color` is not part of
the lossless round-trip pin.

## Limits

- 256 megapixels and 1 GiB of assembled samples per IFD by default
  (`DecodeOptions`), checked from the IFD tags before allocation; with
  `registry` the framework's `DecoderLimits` can only tighten them.
- Layouts outside the decode table are `Error::Unsupported` /
  `InvalidData`: non-uniform `BitsPerSample`, palettes wider than 8
  bits, YCbCr at other than 8 bits (outside JPEG), float CMYK / palette
  / CIELab, `Compression = 34925` (LZMA2) and the other unlisted
  schemes, deep CMYK JPEG; see *Backlog*.
- One decompressed tile is held to the same `max_bytes` limit as the
  whole image; a strip or tile may be as large as that allows (a page
  stored as a single strip decodes whatever its size).
- A sample wider than the layout that carries it is narrowed: 17..64-bit
  integers keep their top 16 bits, CMYK inks wider than 8 bits their
  top 8.
- Float samples decode to `f32` (`GrayF32Le` / `RgbF32Le`); a 64-bit
  double is narrowed. The 16- and 64-bit float encode kinds are on
  `EncodePage`.
- `PlanarConfiguration = 2` pages are re-interleaved into the packed
  layout on decode (`planes` always has one entry).

## Backlog (not yet implemented)

The compression schemes, photometrics, and layout features described
above are all implemented on both decode and encode where stated. The
remaining gaps are:

- **JPEG-in-TIFF encode gaps** — the deprecated `Compression = 6`
  (§22) layouts are decode-only (TN2 discourages writing them);
  `[4,2]` chroma subsampling writes but the crate's own reader
  (`oxideav-mjpeg`) rejects 4×2 luma sampling and does not apply the
  T.81 H.1.2.1 restart rule to 2-D lossless predictors (so lossless +
  `restart_interval` stays a precise `Unsupported` while DCT restarts
  write and read back); arithmetic coding is not written (TN2
  discourages it).
- **Deep (>8-bit) CMYK JPEG-in-TIFF and sub-8-bit SOF3 precisions** —
  precise `Error::Unsupported` (no deployed layout to validate
  against); likewise per-component `Ss` / `Al` divergence within one
  interleaved §22 tables-form scan (would need one synthesized scan
  per component).
- **Unstaged compression schemes** — `Compression = 34925` (LZMA2),
  LERC, JBIG, SGILog / LogLuv and the other codes with no description
  under the project's staged documents are refused with a typed error.
- **`ReferenceBlackWhite` / `YCbCrCoefficients` on JPEG pages** — the
  byte-stream YCbCr paths honour both fields; JPEG-in-TIFF pages are
  still converted with the default transform (CCIR 601-1, no headroom).
- **Tag catalogues: write side and DNG.** Exif / GPS / Interoperability
  directories and the GeoTIFF GeoKey directory are *read* typed (see
  *Tag catalogues*); writing goes through raw `AuxIfdEntry` lists
  (Exif / GPS) and there is no GeoTIFF writer. DNG raw pages
  (`PhotometricInterpretation` 32803 / 34892, the DNG predictors, the
  colour pipeline of the DNG chapters) are not decoded, and the CFA
  pattern tags are defined by a document (TIFF/EP) that is not staged.
- **Chunky-subsampled YCbCr × `Predictor = 2`** — §14 differencing has
  no defined shape over the packed §21 data-unit stream (a 2-D luma
  block then single Cb / Cr samples per unit), so the combination
  stays a precise rejection on both sides; every other subsampled
  layout combination (chunky/planar × strip/tiled, per-plane
  predictor) is implemented.
- **Float (`SampleFormat = 3`) grayscale and 3-channel RGB** decode **and
  encode** (`EncodePixelFormat::{GrayF16, GrayF32, GrayF64, RgbF16,
  RgbF32, RgbF64}`, 16-/32-/64-bit), and the **floating-point predictor
  (`Predictor = 3`)** is
  reversed on decode for 16-/32-/64-bit float grayscale and RGB across
  strip / tile and chunky / per-plane layouts, and **written** on encode
  for the same 16-/32-/64-bit widths across strip / tile / BigTIFF /
  multi-page, and float RGB additionally encodes in
  `PlanarConfiguration = 2` (three component planes, §14 float predictor
  per-plane) — see the [SampleFormat and Predictor notes](ENGINEERING.md). f16 pages
  carry raw IEEE 754 binary16 bit patterns (Rust has no half type); the
  public `f32_to_f16_bits` (round-to-nearest-even narrowing) and
  `f16_bits_to_f32` (exact widening) helpers convert. The float
  encode + Predictor = 3 writer gives the subsystem a fully
  binary-independent self-roundtrip oracle. Remaining float gaps:
  float palette / CMYK / YCbCr / CIELab (no defensible display
  mapping — precise typed errors on both sides). `Predictor = 3` over
  non-float or non-16/32/64-bit data is rejected per the §14 "the reader
  must give up" rule.

## License

MIT. See [LICENSE](LICENSE).
