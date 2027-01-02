//! Pure-Rust TIFF 6.0 image decoder + encoder + container.
//!
//! Implements the *Aldus TIFF Revision 6.0 (June 1992)* baseline plus
//! the universally-deployed Part 2 extensions (LZW with optional
//! horizontal-differencing predictor; Adobe Deflate; YCbCr / CMYK
//! photometrics; tiles), the multi-IFD chain (multi-page), the
//! Adobe Pagemaker 6.0 *BigTIFF* design (8-byte offsets, magic 43),
//! and the de-facto registry extensions Compression = 50000
//! (Zstandard) and Compression = 50001 (WebP-in-TIFF — each strip /
//! tile payload is one complete WebP file, decoded / encoded through
//! the `oxideav-webp` sibling crate's public API; see the README's
//! "WebP (Compression = 50001)" section).
//! Spec-only clean-room: no external library source was consulted at
//! any point.
//!
//! Decode-side coverage:
//!
//! * Byte order: `II` (little-endian) and `MM` (big-endian)
//! * Variants: classic TIFF (32-bit offsets) + BigTIFF (64-bit offsets)
//! * Photometric: WhiteIsZero / BlackIsZero / RGB / Palette / CMYK /
//!   YCbCr / TransparencyMask / CIELab and ICCLab (3-sample L*a*b*
//!   and 1-sample L*-only at 8 or 16 bits, decoded to display RGB /
//!   gray via Lab → XYZ under the page white → D65 → BT.709 → sRGB)
//! * Bit depths: any `BitsPerSample` from 1 to 64 for grayscale / RGB
//!   / CMYK (unsigned or signed, with extra samples; widened or
//!   narrowed onto the 8- or 16-bit layout), 1..8-bit palettes, IEEE
//!   float at 16 / 32 / 64 bits, plus the deep 9..=16-bit JPEG-in-TIFF
//!   precisions (12-bit SOF1, 9..16-bit SOF3 lossless)
//! * Alpha: unassociated and associated alpha extra samples decode to
//!   the straight-alpha layouts (`Ya8`, `Ya16Le`, `Rgba`, `Rgba64Le`,
//!   `RgbaF32Le`)
//! * Compression: 1 None / 2 CCITT Modified Huffman / 3 CCITT T.4
//!   (1-D and 2-D) / 4 CCITT T.6 / 32773 PackBits / 5 LZW /
//!   8 Deflate (zlib) / 50000 Zstandard (de-facto registry
//!   extension; one RFC 8478 frame per strip or tile) /
//!   50001 WebP-in-TIFF (one complete WebP file per strip or tile,
//!   VP8L lossless or VP8 lossy, 8-bit chunky RGB / RGBA; routed
//!   through `oxideav-webp`) /
//!   7 JPEG-in-TIFF (TIFF Tech Note 2; routes each strip/tile through
//!   `oxideav-mjpeg`; chunky and TN2 `PlanarConfiguration = 2`
//!   single-channel segments)
//! * Predictor: 1 (none), 2 (horizontal differencing at every sample
//!   width, offset SamplesPerPixel on chunky data) and 3 (the
//!   floating-point predictor)
//! * `FillOrder` 1 and 2
//! * Tag catalogues: typed Exif / GPS / Interoperability directories
//!   and GeoTIFF georeferencing on every [`Page`] ([`tags`])
//! * Opt-in strip / tile threads ([`DecodeOptions::with_threads`];
//!   serial by default)
//! * Strip OR tile layout
//! * Multi-page (full next-IFD chain walk via [`decode_all`], or
//!   [`decode_pages`] to keep each page's metadata)
//! * Metadata: every decode result carries a [`TiffMetadata`]
//!   (`DecodedTiff::metadata`) with the TIFF 6.0 §8 ASCII descriptive
//!   fields (DocumentName / ImageDescription / Make / Model / PageName /
//!   Software / DateTime / Artist / HostComputer / Copyright), the
//!   resolution triple (XResolution / YResolution raw RATIONALs +
//!   ResolutionUnit) and the page-level tags (Orientation, PageNumber,
//!   NewSubfileType, SubfileType) and the registered opaque payloads
//!   — the XMP packet (tag 700), the embedded ICC profile (tag
//!   34675 InterColorProfile) and the IPTC-IIM record stream (tag
//!   33723), each surfaced byte-for-byte (BYTE or
//!   UNDEFINED typed; never byte-swapped — see
//!   `docs/image/tiff/tiff-icc-xmp-tags.md`); plus a [`TiffFormatInfo`]
//!   (`DecodedTiff::format`) with the raw structural / codec tags
//!   (photometric, compression, bit depth, planar / tiled layout).
//!   Extraction is total — a malformed informational tag leaves that
//!   field empty and never gates the pixel decode.
//!
//! Encode-side coverage (classic II / single or multi page):
//!
//! * Photometric: WhiteIsZero (1-bit bilevel) / BlackIsZero (4/8/16-bit
//!   greyscale, plus 8/16-bit **signed** two's-complement greyscale
//!   with `SampleFormat = 2` per TIFF 6.0 §SampleFormat) / RGB (8-bit
//!   and 16-bit `Rgb48`, plus 8-bit RGBA with the §ExtraSamples tag
//!   via [`EncodePixelFormat::Rgba32`]) / Palette (4- and 8-bit
//!   indexed) /
//!   TransparencyMask (1-bit, sets PhotometricInterpretation = 4 and
//!   NewSubfileType bit 2 per TIFF 6.0 §"PhotometricInterpretation"
//!   value 4 + §"NewSubfileType" bit 2) / CIELab (8-bit chunky
//!   `(L*, a*, b*)` and 1-sample L*-only, PhotometricInterpretation = 8
//!   per TIFF 6.0 §23 "CIE L*a*b* Images") / CMYK (8-bit chunky
//!   `(C, M, Y, K)`, PhotometricInterpretation = 5 per TIFF 6.0 §16
//!   "CMYK Images") / YCbCr (8-bit chunky `(Y, Cb, Cr)` at
//!   `YCbCrSubSampling = [1, 1]` chunky 4:4:4,
//!   PhotometricInterpretation = 6 per TIFF 6.0 §21 "YCbCr Images")
//! * Compression: None / PackBits / LZW / Deflate / Zstandard
//!   (Compression=50000) / WebP-in-TIFF (Compression=50001 — one
//!   lossless VP8L file per strip / tile, Rgb24 / Rgba32 input only) /
//!   JPEG-in-TIFF (Compression=7, TN2 — in-crate T.81 writer; 8-bit
//!   baseline, 12-bit extended sequential via the `Gray12` / `Rgb36`
//!   inputs, lossless at 8 / 12 / 16 bits) /
//!   CCITT Modified Huffman (Compression=2) /
//!   CCITT T.4 1-D and 2-D (Compression=3, with optional T4Options
//!   bit 2 byte-aligned EOLs) / CCITT T.6 (Compression=4) — the 2-D
//!   variants with opt-in uncompressed-mode emission (§11 options
//!   bit 1; per-row cheapest-form selection)
//! * Layout: strips (single or multi via
//!   [`encoder::PageExtras::rows_per_strip`], TIFF 6.0 §"RowsPerStrip"),
//!   `PlanarConfiguration = 2` (separate planes, chunky-source), or
//!   tiled (TIFF 6.0 §15, chunky) — see [`EncodePage::planar`] /
//!   [`EncodePage::tiling`]
//! * Predictor: 2 (horizontal differencing) and 3 (floating-point)
//!   via [`EncodePage::predictor`]
//! * Multi-page chain via [`encode_pages`]; SubIFDs (330) child
//!   image trees, Exif (34665) / GPS (34853) verbatim child IFDs,
//!   PageNumber / NewSubfileType bits, resolution + the full TIFF 6.0
//!   §8 ASCII metadata set (DocumentName / ImageDescription / Make /
//!   Model / PageName / Software / DateTime / Artist / HostComputer /
//!   Copyright) plus the XMP packet (tag 700), embedded ICC
//!   profile (tag 34675, header/size-validated, stored verbatim) and
//!   IPTC record stream (tag 33723, verbatim) via
//!   [`encoder::PageExtras`] (children decode through
//!   [`decode_page_at`]) — everything the decoder's [`TiffMetadata`]
//!   exposes round-trips
//!
//! The deprecated TIFF 6.0 §22 old-style JPEG (Compression=6) decodes
//! in **both** §22 layouts: the interchange-format layout
//! (`JPEGInterchangeFormat`, tag 513, points at a complete SOI..EOI
//! bitstream) and the tables-form layout (raw
//! JPEGQTables/JPEGDCTables/JPEGACTables + entropy-coded strips),
//! rebuilt per strip through the ISO 10918-1 / T.81 Annex B marker
//! syntax — see [`jpeg_old`]. Encode-side JPEG-in-TIFF
//! (Compression=7) is written by the crate's own T.81 encoder
//! ([`TiffCompression::Jpeg`]: baseline `SOF0`, 12-bit `SOF1`,
//! lossless `SOF3`; strips / tiles / planar; `JPEGTables` shared or
//! per-segment tables). YCbCr encodes chunky 4:4:4,
//! chroma-subsampled chunky (§21 data-unit packing, strip + tiled)
//! and chroma-subsampled `PlanarConfiguration = 2` in both strip and
//! tiled layouts (full-resolution Y plane + reduced §21 "chroma
//! image" Cb / Cr planes per the TN2-amended §21 tile geometry,
//! per-plane §14 predictor); the §14 predictor over the packed
//! *chunky* data-unit stream stays rejected (no defined shape across
//! §21 data-unit boundaries).
//!
//! ## Standalone vs registry-integrated
//!
//! The root of the crate is the image-crate contract shared by every
//! `oxideav-<format>` crate (`IMAGE_CRATE_API`): [`probe`], [`info`],
//! [`decode`] / [`decode_with`] / [`decode_rgb8`] / [`decode_rgba8`] /
//! [`decode_all`] / [`decode_from`], [`encode`] / [`encode_rgb8`] /
//! [`encode_rgba8`] / [`encode_to`], the [`TiffImage`] native-layout
//! type with [`Plane`] / [`ColorInfo`] / [`Metadata`] / [`Palette`],
//! [`RgbImage`] / [`RgbaImage`], [`Frame`], [`ImageInfo`],
//! [`DecodeOptions`] / [`EncodeOptions`], and [`TiffError`] (alias
//! [`Error`]). All of it builds with `default-features = false` and no
//! `oxideav-core`. TIFF-specific depth keeps its own names: [`Page`]
//! ([`decode_page`] / [`decode_page_at`] / [`decode_pages`]) carries the
//! descriptive [`TiffMetadata`] and structural [`TiffFormatInfo`] with
//! the image, and [`EncodePage`] / [`encode_page`] / [`encode_pages`]
//! expose every pixel kind, sub-IFD and page option the writer has.
//!
#![cfg_attr(
    feature = "registry",
    doc = r#"
The default `registry` Cargo feature pulls in `oxideav-core` (and
`oxideav-mjpeg`, which the JPEG-in-TIFF *decode* path routes
through) and exposes the framework adapters: [`register`] (fleet
signature, `&mut RuntimeContext`), [`register_codecs`] /
[`register_containers`], [`make_decoder`] / [`make_encoder`], the
TIFF container demuxer + muxer + probe, and the
`TiffImage` ⇄ `VideoFrame` bridge. The framework `Decoder` /
`Encoder` call the standalone functions — one implementation.
"#
)]
#![cfg_attr(
    not(feature = "registry"),
    doc = "Enable `registry` for the TIFF container and conversions between [`TiffImage`] and framework frames."
)]

// internal — exposed for tests/fuzz; not part of the stable API
#[doc(hidden)]
pub mod ccitt;
// internal — exposed for tests/fuzz; not part of the stable API
mod api;
#[doc(hidden)]
pub mod compress;
pub mod decoder;
pub mod encoder;
pub mod error;
mod exif;
mod generic;
// internal — exposed for tests/fuzz; not part of the stable API
#[doc(hidden)]
pub mod ifd;
pub mod image;
pub mod metadata;
mod options;
mod par;
mod reader;
pub mod tags;
// internal — exposed for tests/fuzz; not part of the stable API
#[doc(hidden)]
pub mod types;

// Compression = 50001 (WebP-in-TIFF) codec-in-container carriage.
// Not registry-gated: the `oxideav-webp` sibling is consumed through
// its framework-free public surface (`default-features = false`), so
// Compression=50001 decodes and encodes in every build configuration,
// exactly like Compression=50000 (Zstandard).
mod webp;

// internal — exposed for tests/fuzz; not part of the stable API
#[cfg(feature = "registry")]
#[doc(hidden)]
pub mod container;

// internal — exposed for tests/fuzz; not part of the stable API
#[cfg(feature = "registry")]
#[doc(hidden)]
pub mod jpeg;

// TIFF 6.0 §22 old-style JPEG (Compression = 6) field parsing. Not
// registry-gated: the §22 field validation and the precise
// recognition / rejection semantics have no `oxideav-mjpeg`
// dependency; only the actual interchange-stream decode (in
// `decoder`) does.
// internal — exposed for tests/fuzz; not part of the stable API
#[doc(hidden)]
pub mod jpeg_enc;
#[doc(hidden)]
pub mod jpeg_old;
#[doc(hidden)]
pub mod jpeg_wrap;

#[cfg(feature = "registry")]
pub mod registry;

/// Codec id for TIFF image frames.
pub const CODEC_ID_STR: &str = "tiff";

// ---- The image-crate contract (IMAGE_CRATE_API) ---------------------------
// Root vocabulary, identical across every oxideav image crate; works
// with `default-features = false`.
pub use api::{
    decode, decode_all, decode_all_with, decode_from, decode_rgb8, decode_rgba8, decode_with,
    encode, encode_all, encode_rgb8, encode_rgba8, encode_to, info, probe,
};
pub use error::{Error, Result, TiffError};
pub use image::{
    ColorInfo, ColorRange, Frame, ImageInfo, Metadata, Page, Palette, PixelFormat, Plane, RgbImage,
    RgbaImage, TiffImage, TiffPixelFormat,
};
pub use options::{DecodeOptions, EncodeOptions};
pub use reader::TiffReader;

// ---- TIFF-specific depth (the contract is a floor, not a ceiling) ---------
pub use api::{decode_page, decode_page_at, decode_pages};
pub use decoder::{decode_page_at_with, decode_page_with, decode_pages_with};
pub use encoder::{
    AuxIfdEntry, EncodePage, EncodePixelFormat, ExtraSampleKind, PageExtras, PageResolution,
    RgbColor, TiffCompression, encode_page, encode_pages, f16_bits_to_f32, f32_to_f16_bits,
    rgb24_to_ycbcr24,
};
pub use jpeg_enc::JpegProcess;
pub use jpeg_wrap::{JpegOptions, JpegTablesLayout};
pub use metadata::{ResolutionUnit, TiffFormatInfo, TiffMetadata};
pub use tags::{ExifData, GeoKey, GeoKeyValue, GeoTiff, GpsPosition, TagEntry, TagGroup, TagValue};

// ---- Deprecated pre-contract entry points (one release) -------------------
#[allow(deprecated)]
pub use api::{
    decode_tiff, decode_tiff_all, decode_tiff_all_pages, decode_tiff_at, encode_tiff,
    encode_tiff_multi,
};
#[allow(deprecated)]
pub use decoder::DecodedTiff;
#[allow(deprecated)]
pub use image::TiffPlane;

// Framework-integrated API (`oxideav-core`-dependent). Gated behind
// `registry` so image-library callers can build the crate without
// dragging in `oxideav-core`.
#[cfg(feature = "registry")]
#[allow(deprecated)]
pub use registry::register_into;
#[cfg(feature = "registry")]
pub use registry::{
    __oxideav_entry, ACCEPTED_PIXEL_FORMATS, TiffDecoder, TiffEncoder, from_color_signal,
    make_decoder, make_encoder, merge_blobs, metadata_from_blobs, metadata_to_blobs, register,
    register_codecs, register_containers, to_color_signal,
};
