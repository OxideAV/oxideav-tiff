//! The image-crate contract surface (`IMAGE_CRATE_API`): root
//! vocabulary, native layouts, `to_rgb8` / `to_rgba8` kernels, limits,
//! metadata round-trips and the deprecated pre-contract wrappers.
//!
//! Everything here builds with `default-features = false`; the
//! registry-gated bridge has its own tests in `src/registry.rs`.

use std::io::Cursor;

use oxideav_tiff::{
    ColorInfo, ColorRange, DecodeOptions, EncodeOptions, EncodePage, EncodePixelFormat, Error,
    ExtraSampleKind, Frame, Metadata, PageExtras, Palette, PixelFormat, Plane, TiffCompression,
    TiffImage, decode, decode_all, decode_from, decode_page, decode_rgb8, decode_rgba8,
    decode_with, encode, encode_all, encode_page, encode_rgb8, encode_rgba8, encode_to, info,
    probe,
};

fn ramp(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| (i as u8).wrapping_mul(7).wrapping_add(seed))
        .collect()
}

/// A minimal ICC profile: 128-byte header whose size field matches.
fn icc_blob() -> Vec<u8> {
    let mut p = vec![0u8; 140];
    p[..4].copy_from_slice(&(140u32).to_be_bytes());
    p[36..40].copy_from_slice(b"acsp");
    p
}

/// A hand-built Exif TIFF payload: little-endian classic TIFF, IFD0
/// with the ExifIFDPointer only, Exif IFD with `DateTimeOriginal`
/// (0x9003, ASCII × 20) and `ExposureTime` (0x829A, RATIONAL 1/125).
fn exif_blob() -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"II");
    v.extend_from_slice(&42u16.to_le_bytes());
    v.extend_from_slice(&8u32.to_le_bytes());
    // IFD0: one entry → Exif IFD at 26.
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&34665u16.to_le_bytes());
    v.extend_from_slice(&4u16.to_le_bytes());
    v.extend_from_slice(&1u32.to_le_bytes());
    v.extend_from_slice(&26u32.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(v.len(), 26);
    // Exif IFD: 2 entries = 2 + 24 + 4 = 30 bytes → data at 56.
    v.extend_from_slice(&2u16.to_le_bytes());
    v.extend_from_slice(&0x829Au16.to_le_bytes());
    v.extend_from_slice(&5u16.to_le_bytes());
    v.extend_from_slice(&1u32.to_le_bytes());
    v.extend_from_slice(&56u32.to_le_bytes());
    v.extend_from_slice(&0x9003u16.to_le_bytes());
    v.extend_from_slice(&2u16.to_le_bytes());
    v.extend_from_slice(&20u32.to_le_bytes());
    v.extend_from_slice(&64u32.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(v.len(), 56);
    v.extend_from_slice(&1u32.to_le_bytes());
    v.extend_from_slice(&125u32.to_le_bytes());
    v.extend_from_slice(b"2026:10:04 12:00:00\0");
    v
}

/// A classic little-endian TIFF with its IFD at offset 8 and `tail`
/// appended right after it (so callers know the tail starts at
/// `8 + 2 + 12 × entries + 4`).
fn classic(entries: &[(u16, u16, u32, u32)], tail: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"II");
    v.extend_from_slice(&42u16.to_le_bytes());
    v.extend_from_slice(&8u32.to_le_bytes());
    v.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for &(tag, ty, cnt, val) in entries {
        v.extend_from_slice(&tag.to_le_bytes());
        v.extend_from_slice(&ty.to_le_bytes());
        v.extend_from_slice(&cnt.to_le_bytes());
        v.extend_from_slice(&val.to_le_bytes());
    }
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(tail);
    v
}

fn first_ifd_offset(tiff: &[u8]) -> u64 {
    u32::from_le_bytes([tiff[4], tiff[5], tiff[6], tiff[7]]) as u64
}

fn image(format: PixelFormat, w: u32, h: u32) -> TiffImage {
    let bpp = format.bytes_per_pixel();
    let data = if format.is_float() {
        // Finite f32 samples (a byte ramp would also spell NaN patterns).
        (0..w as usize * h as usize * bpp / 4)
            .flat_map(|i| ((i as f32) * 0.37 - 2.5).to_le_bytes())
            .collect()
    } else {
        ramp(w as usize * h as usize * bpp, 3)
    };
    let mut img = TiffImage::new(w, h, format, vec![Plane::new(w as usize * bpp, data)]).unwrap();
    if format == PixelFormat::Pal8 {
        img.palette = Some(Palette::new(
            (0..=255u8).map(|i| [i, 255 - i, i ^ 0x55, 255]).collect(),
        ));
    }
    img
}

// ---- probe / info -----------------------------------------------------------

#[test]
fn probe_recognises_every_header_and_nothing_else() {
    assert!(probe(b"II\x2a\x00\x08\x00\x00\x00"));
    assert!(probe(b"MM\x00\x2a\x00\x00\x00\x08"));
    assert!(probe(b"II\x2b\x00"));
    assert!(probe(b"MM\x00\x2b"));
    assert!(!probe(b"II\x2a"));
    assert!(!probe(b""));
    assert!(!probe(b"\x89PNG\r\n\x1a\n"));
    assert!(!probe(b"MM\x2a\x00"));
}

#[test]
fn info_matches_decode_without_touching_pixels() {
    for format in [
        PixelFormat::Gray8,
        PixelFormat::Gray16Le,
        PixelFormat::Rgb24,
        PixelFormat::Rgb48Le,
        PixelFormat::Rgba,
        PixelFormat::Pal8,
        PixelFormat::Cmyk,
    ] {
        let img = image(format, 5, 3);
        let bytes = encode(&img, &EncodeOptions::default()).unwrap();
        let i = info(&bytes).unwrap();
        let d = decode(&bytes).unwrap();
        assert_eq!((i.width, i.height), (5, 3), "{format:?}");
        assert_eq!(i.format, d.format, "{format:?}");
        assert_eq!(i.frames, 1);
        assert_eq!(i.has_alpha, format == PixelFormat::Rgba, "{format:?}");
        assert_eq!(i.color, d.color);
        assert!(!i.has_icc && !i.has_exif && !i.has_xmp);
        assert_eq!(i.compression, 1);
        assert!(!i.planar && !i.tiled && !i.big_tiff);
    }
    // A page whose strip lies past EOF: `info` succeeds (header + IFD
    // only), `decode` fails — the pixels are never read by `info`.
    let dangling = classic(
        &[
            (256, 4, 1, 1),
            (257, 4, 1, 1),
            (258, 3, 1, 8),
            (259, 3, 1, 1),
            (262, 3, 1, 1),
            (273, 4, 1, 5000),
            (277, 3, 1, 1),
            (278, 4, 1, 1),
            (279, 4, 1, 1),
        ],
        &[],
    );
    let i = info(&dangling).unwrap();
    assert_eq!((i.width, i.height, i.format), (1, 1, PixelFormat::Gray8));
    assert!(matches!(decode(&dangling), Err(Error::InvalidData(_))));
}

#[test]
fn info_counts_pages_and_sees_metadata() {
    let a = image(PixelFormat::Gray8, 4, 4).with_metadata(
        Metadata::new()
            .with_icc(icc_blob())
            .with_xmp(b"<x:xmpmeta/>".to_vec())
            .with_exif(exif_blob()),
    );
    let one = encode(&a, &EncodeOptions::default()).unwrap();
    let i = info(&one).unwrap();
    assert!(i.has_icc && i.has_xmp && i.has_exif);
    // Multi-page through the depth API.
    let px = ramp(16, 1);
    let page = EncodePage::new(
        4,
        4,
        EncodePixelFormat::Gray8 { pixels: &px },
        TiffCompression::Lzw,
        true,
        false,
        None,
        true,
        PageExtras::default()
            .with_page_number(Some((0, 2)))
            .with_multi_page(true),
    );
    let two = oxideav_tiff::encode_pages(&[page.clone(), page]).unwrap();
    let i = info(&two).unwrap();
    assert_eq!(i.frames, 2);
    assert!(i.big_tiff);
    assert_eq!(i.compression, 5);
    let frames = decode_all(&two).unwrap();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[1].index, 1);
    assert_eq!(frames[1].page_number, Some((0, 2)));
    assert_eq!(frames[1].new_subfile_type, Some(2));
    assert!(frames.iter().all(|f| f.delay.is_none()));
    assert_eq!(frames[0].image.planes[0].data, px);
}

// ---- decode / convenience paths -----------------------------------------------

#[test]
fn rgb8_and_rgba8_paths_match_to_rgb8() {
    let img = image(PixelFormat::Rgba, 6, 2);
    let bytes = encode(&img, &EncodeOptions::default()).unwrap();
    let rgb = decode_rgb8(&bytes).unwrap();
    let rgba = decode_rgba8(&bytes).unwrap();
    assert_eq!((rgb.width, rgb.height), (6, 2));
    assert_eq!(rgb.data, img.to_rgb8());
    assert_eq!(rgba.data, img.to_rgba8());
    assert_eq!(rgba.data, img.planes[0].data, "Rgba source copies through");
    assert_eq!(rgb.stride(), 18);
    assert_eq!(rgba.as_bytes().len(), 48);
    let from_reader = decode_from(Cursor::new(&bytes)).unwrap();
    assert_eq!(from_reader, decode(&bytes).unwrap());
}

#[test]
fn to_rgb8_kernels_are_exact() {
    // Gray8 / Gray16Le: replicate; 16-bit keeps the high byte.
    let g8 = TiffImage::new(2, 1, PixelFormat::Gray8, vec![Plane::new(2, vec![7, 200])]).unwrap();
    assert_eq!(g8.to_rgb8(), vec![7, 7, 7, 200, 200, 200]);
    assert_eq!(g8.to_rgba8(), vec![7, 7, 7, 255, 200, 200, 200, 255]);
    let g16 = TiffImage::new(
        1,
        1,
        PixelFormat::Gray16Le,
        vec![Plane::new(2, vec![0xFF, 0x12])],
    )
    .unwrap();
    assert_eq!(g16.to_rgb8(), vec![0x12, 0x12, 0x12]);
    // Rgb48Le: high byte per channel.
    let r48 = TiffImage::new(
        1,
        1,
        PixelFormat::Rgb48Le,
        vec![Plane::new(6, vec![0x01, 0xAA, 0x02, 0xBB, 0x03, 0xCC])],
    )
    .unwrap();
    assert_eq!(r48.to_rgb8(), vec![0xAA, 0xBB, 0xCC]);
    // Rgba: alpha dropped / kept.
    let rgba = TiffImage::from_rgba8(1, 1, vec![1, 2, 3, 4]).unwrap();
    assert_eq!(rgba.to_rgb8(), vec![1, 2, 3]);
    assert_eq!(rgba.to_rgba8(), vec![1, 2, 3, 4]);
    // Pal8: lookup; out-of-range index is black (opaque).
    let pal = TiffImage::new(3, 1, PixelFormat::Pal8, vec![Plane::new(3, vec![1, 0, 9])])
        .unwrap()
        .with_palette(Palette::new(vec![[10, 11, 12, 255], [20, 21, 22, 128]]));
    assert_eq!(pal.to_rgb8(), vec![20, 21, 22, 10, 11, 12, 0, 0, 0]);
    assert_eq!(
        pal.to_rgba8(),
        vec![20, 21, 22, 128, 10, 11, 12, 255, 0, 0, 0, 255]
    );
    assert!(pal.has_alpha());
    // Cmyk: §16 inversion. Pure cyan → (0, 255, 255); K = 255 → black;
    // C = M = Y = K = 0 → white; half ink everywhere → 127·127/255.
    let cmyk = TiffImage::new(
        4,
        1,
        PixelFormat::Cmyk,
        vec![Plane::new(
            16,
            vec![255, 0, 0, 0, 0, 0, 0, 255, 0, 0, 0, 0, 128, 128, 128, 128],
        )],
    )
    .unwrap();
    let v = (127u32 * 127 / 255) as u8;
    assert_eq!(
        cmyk.to_rgb8(),
        vec![0, 255, 255, 0, 0, 0, 255, 255, 255, v, v, v]
    );
    // Row padding is honoured.
    let padded = TiffImage::new(
        1,
        2,
        PixelFormat::Gray8,
        vec![Plane::new(3, vec![1, 9, 9, 2, 9, 9])],
    )
    .unwrap();
    assert_eq!(padded.to_rgb8(), vec![1, 1, 1, 2, 2, 2]);
    assert_eq!(padded.clone().into_raw(), vec![1, 9, 9, 2, 9, 9]);
    assert_eq!(padded.as_bytes().map(|b| b.len()), Some(6));
}

#[test]
fn new_validates_geometry() {
    assert!(matches!(
        TiffImage::new(0, 1, PixelFormat::Gray8, vec![Plane::new(1, vec![0])]),
        Err(Error::InvalidData(_))
    ));
    assert!(matches!(
        TiffImage::new(2, 1, PixelFormat::Rgb24, vec![Plane::new(5, vec![0; 5])]),
        Err(Error::InvalidData(_))
    ));
    assert!(matches!(
        TiffImage::new(2, 2, PixelFormat::Rgb24, vec![Plane::new(6, vec![0; 11])]),
        Err(Error::InvalidData(_))
    ));
    assert!(matches!(
        TiffImage::new(1, 1, PixelFormat::Gray8, vec![]),
        Err(Error::InvalidData(_))
    ));
    assert!(TiffImage::new(2, 2, PixelFormat::Rgb24, vec![Plane::new(8, vec![0; 16])]).is_ok());
    // The raw constructors are fallible: a short buffer or a zero
    // dimension is InvalidData, so an invalid image cannot exist.
    assert!(matches!(
        TiffImage::from_rgb8(2, 1, vec![1, 2, 3]),
        Err(Error::InvalidData(_))
    ));
    assert!(matches!(
        TiffImage::from_rgba8(1, 1, vec![1, 2, 3]),
        Err(Error::InvalidData(_))
    ));
    assert!(matches!(
        TiffImage::from_rgb8(0, 1, vec![]),
        Err(Error::InvalidData(_))
    ));
    // Over-long buffers are accepted (stride × height is the floor).
    assert!(TiffImage::from_rgb8(1, 1, vec![1, 2, 3, 4]).is_ok());
    assert!(matches!(
        encode_rgb8(2, 1, &[1, 2, 3], &EncodeOptions::default()),
        Err(Error::InvalidData(_))
    ));
}

// ---- encode -------------------------------------------------------------------

#[test]
fn lossless_round_trip_every_native_layout_with_metadata() {
    let meta = Metadata::new()
        .with_icc(icc_blob())
        .with_xmp(b"<x:xmpmeta xmlns:x='adobe:ns:meta/'/>".to_vec())
        .with_exif(exif_blob());
    for format in [
        PixelFormat::Gray8,
        PixelFormat::Gray16Le,
        PixelFormat::Rgb24,
        PixelFormat::Rgb48Le,
        PixelFormat::Rgba,
        PixelFormat::Pal8,
        PixelFormat::Cmyk,
        PixelFormat::GrayF32Le,
        PixelFormat::RgbF32Le,
    ] {
        let img = image(format, 7, 5).with_metadata(meta.clone());
        let single_sample = matches!(
            format,
            PixelFormat::Gray8 | PixelFormat::Gray16Le | PixelFormat::Pal8 | PixelFormat::GrayF32Le
        );
        for (label, opts) in [
            ("none", EncodeOptions::default()),
            (
                "raw strips",
                EncodeOptions::default().with_rows_per_strip(2),
            ),
            (
                "single compressed strip",
                EncodeOptions::default().with_compression(TiffCompression::Lzw),
            ),
            (
                "lzw+predictor+strips",
                EncodeOptions::default()
                    .with_compression(TiffCompression::Lzw)
                    .with_predictor(true)
                    .with_rows_per_strip(2),
            ),
            (
                "zstd tiled bigtiff",
                EncodeOptions::default()
                    .with_compression(TiffCompression::Zstd)
                    .with_tiling((16, 16))
                    .with_bigtiff(true),
            ),
            (
                "deflate planar",
                EncodeOptions::default()
                    .with_compression(TiffCompression::Deflate)
                    // PlanarConfiguration = 2 is undefined for one
                    // sample per pixel (TIFF 6.0 §PlanarConfiguration).
                    .with_planar(!single_sample),
            ),
        ] {
            let bytes = encode(&img, &opts).unwrap_or_else(|e| panic!("{format:?} {label}: {e}"));
            let back = decode(&bytes).unwrap_or_else(|e| panic!("{format:?} {label}: {e}"));
            assert_eq!(back, img, "{format:?} {label}");
            // Streaming variant writes the same bytes.
            let mut out = Vec::new();
            encode_to(&img, &opts, &mut out).unwrap();
            assert_eq!(out, bytes);
        }
    }
}

#[test]
fn encode_all_writes_one_page_per_frame_losslessly() {
    // Mixed native layouts across pages, each round-tripping exactly;
    // the page tags are stamped (i, n) + multi-page unless the frame
    // sets its own.
    let frames = vec![
        Frame::new(image(PixelFormat::Rgb24, 5, 4), 0),
        Frame::new(image(PixelFormat::Gray16Le, 3, 3), 1),
        Frame::new(image(PixelFormat::GrayF32Le, 4, 2), 2)
            .with_page_number(Some((7, 9)))
            .with_new_subfile_type(Some(0b11)),
        Frame::new(image(PixelFormat::Pal8, 2, 6), 3),
    ];
    for opts in [
        EncodeOptions::default(),
        EncodeOptions::default()
            .with_compression(TiffCompression::Lzw)
            .with_predictor(true),
    ] {
        let bytes = encode_all(&frames, &opts).unwrap();
        assert_eq!(info(&bytes).unwrap().frames, 4);
        let back = decode_all(&bytes).unwrap();
        assert_eq!(back.len(), 4);
        for (i, (b, f)) in back.iter().zip(&frames).enumerate() {
            assert_eq!(b.image, f.image, "page {i}");
            assert_eq!(b.index, i as u32);
            assert_eq!(b.delay, None);
        }
        assert_eq!(back[0].page_number, Some((0, 4)));
        assert_eq!(back[0].new_subfile_type, Some(0b10));
        assert_eq!(back[2].page_number, Some((7, 9)));
        assert_eq!(back[2].new_subfile_type, Some(0b11));
        // Frames that came out of decode_all round-trip exactly.
        let again = decode_all(&encode_all(&back, &opts).unwrap()).unwrap();
        assert_eq!(again, back, "decode_all(encode_all(frames)) == frames");
        // The first page is what `decode` sees.
        assert_eq!(decode(&bytes).unwrap(), frames[0].image);
    }
    assert!(matches!(
        encode_all(&[], &EncodeOptions::default()),
        Err(Error::InvalidData(_))
    ));
}

#[test]
fn float_layouts_decode_natively_and_tone_scale_in_to_rgb8() {
    let samples = [-0.5f32, 0.0, 0.25, 1.0, 1.5, f32::NAN];
    let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let img = TiffImage::new(
        6,
        1,
        PixelFormat::GrayF32Le,
        vec![Plane::new(24, data.clone())],
    )
    .unwrap();
    let bytes = encode(&img, &EncodeOptions::default()).unwrap();
    let i = info(&bytes).unwrap();
    assert_eq!(i.format, PixelFormat::GrayF32Le);
    let back = decode(&bytes).unwrap();
    assert_eq!(back.format, PixelFormat::GrayF32Le);
    assert_eq!(back.as_bytes().unwrap(), &data[..]);
    // clamp [0, 1] × 255, half-up; NaN → 0.
    let g = [0u8, 0, 64, 255, 255, 0];
    assert_eq!(
        back.to_rgb8(),
        g.iter().flat_map(|&v| [v, v, v]).collect::<Vec<u8>>()
    );
    assert_eq!(
        back.to_rgba8(),
        g.iter().flat_map(|&v| [v, v, v, 255]).collect::<Vec<u8>>()
    );
    let rgb = TiffImage::new(2, 1, PixelFormat::RgbF32Le, vec![Plane::new(24, data)]).unwrap();
    let back = decode(&encode(&rgb, &EncodeOptions::default()).unwrap()).unwrap();
    assert_eq!(back, rgb);
    assert_eq!(back.to_rgb8(), vec![0u8, 0, 64, 255, 255, 0]);
}

#[test]
fn encode_rgb8_and_rgba8_pick_the_natural_layouts() {
    let rgb = ramp(4 * 3 * 3, 9);
    let bytes = encode_rgb8(4, 3, &rgb, &EncodeOptions::default()).unwrap();
    let img = decode(&bytes).unwrap();
    assert_eq!(img.format, PixelFormat::Rgb24);
    assert_eq!(img.planes[0].data, rgb);
    assert_eq!(info(&bytes).unwrap().samples_per_pixel, 3);

    let rgba = ramp(4 * 3 * 4, 11);
    let bytes = encode_rgba8(4, 3, &rgba, &EncodeOptions::default()).unwrap();
    let img = decode(&bytes).unwrap();
    assert_eq!(
        img.format,
        PixelFormat::Rgba,
        "alpha is kept (ExtraSamples = 2)"
    );
    assert_eq!(img.planes[0].data, rgba);
    assert!(info(&bytes).unwrap().has_alpha);
    // The decoded page reports the ExtraSamples tag the writer emitted.
    assert_eq!(decode_page(&bytes).unwrap().layout.samples_per_pixel, 4);
}

#[test]
fn encode_refuses_what_tiff_cannot_carry() {
    // Palette alpha has no TIFF mechanism.
    let mut pal = image(PixelFormat::Pal8, 2, 2);
    pal.palette = Some(Palette::new(vec![[1, 2, 3, 0]; 256]));
    assert!(matches!(
        encode(&pal, &EncodeOptions::default()),
        Err(Error::Unsupported(_))
    ));
    // Pal8 without a palette is an invalid image.
    pal.palette = None;
    assert!(matches!(
        encode(&pal, &EncodeOptions::default()),
        Err(Error::InvalidData(_))
    ));
    // WebP carries 8-bit RGB / RGBA only.
    let g = image(PixelFormat::Gray8, 2, 2);
    assert!(
        encode(
            &g,
            &EncodeOptions::default().with_compression(TiffCompression::Webp)
        )
        .is_err()
    );
    // Metadata that is not an Exif TIFF payload is InvalidData.
    let bad = g
        .clone()
        .with_metadata(Metadata::new().with_exif(b"Exif\0\0junk".to_vec()));
    assert!(matches!(
        encode(&bad, &EncodeOptions::default()),
        Err(Error::InvalidData(_))
    ));
    // …and is skipped entirely when embedding is off.
    assert!(encode(&bad, &EncodeOptions::default().with_embed_exif(false)).is_ok());
}

#[test]
fn encode_options_metadata_switches_and_software() {
    let img = image(PixelFormat::Rgb24, 3, 3).with_metadata(
        Metadata::new()
            .with_icc(icc_blob())
            .with_xmp(b"<x/>".to_vec())
            .with_exif(exif_blob()),
    );
    let opts = EncodeOptions::default()
        .with_embed_icc(false)
        .with_embed_xmp(false)
        .with_embed_exif(false)
        .with_software(Some("oxideav-tiff contract test".to_string()));
    let bytes = encode(&img, &opts).unwrap();
    let i = info(&bytes).unwrap();
    assert!(!i.has_icc && !i.has_xmp && !i.has_exif);
    let page = decode_page(&bytes).unwrap();
    assert!(page.image.metadata.is_empty());
    assert_eq!(
        page.metadata.software.as_deref(),
        Some("oxideav-tiff contract test")
    );
}

// ---- colour -------------------------------------------------------------------

#[test]
fn color_defaults_and_colorimetry_detection() {
    let bytes = encode(&image(PixelFormat::Rgb24, 2, 2), &EncodeOptions::default()).unwrap();
    let img = decode(&bytes).unwrap();
    assert_eq!(img.color, ColorInfo::tiff_default());
    assert_eq!(img.color.range, ColorRange::Full);
    assert_eq!(img.color.matrix, ColorInfo::MATRIX_IDENTITY);
    assert_eq!(img.color.primaries, ColorInfo::UNSPECIFIED);
    assert!(img.metadata.gamma.is_none());

    // A hand-built page with BT.709 WhitePoint + PrimaryChromaticities
    // (the TIFF 6.0 §20 example values) resolves to primaries 1.
    // IFD: 11 entries → tail starts at 8 + 2 + 132 + 4 = 146.
    let mut tail = Vec::new();
    for (num, den) in [(3127u32, 10000u32), (3290, 10000)] {
        tail.extend_from_slice(&num.to_le_bytes());
        tail.extend_from_slice(&den.to_le_bytes());
    }
    for (num, den) in [
        (640u32, 1000u32),
        (330, 1000),
        (300, 1000),
        (600, 1000),
        (150, 1000),
        (60, 1000),
    ] {
        tail.extend_from_slice(&num.to_le_bytes());
        tail.extend_from_slice(&den.to_le_bytes());
    }
    tail.push(42); // the one Gray8 pixel at 146 + 64 = 210
    let v = classic(
        &[
            (256, 4, 1, 1),
            (257, 4, 1, 1),
            (258, 3, 1, 8),
            (259, 3, 1, 1),
            (262, 3, 1, 1),
            (273, 4, 1, 210),
            (277, 3, 1, 1),
            (278, 4, 1, 1),
            (279, 4, 1, 1),
            (318, 5, 2, 146), // WhitePoint → 2 RATIONALs
            (319, 5, 6, 162), // PrimaryChromaticities → 6 RATIONALs
        ],
        &tail,
    );
    let img = decode(&v).unwrap();
    assert_eq!(img.color.primaries, ColorInfo::PRIMARIES_BT709);
    assert_eq!(img.color.transfer, ColorInfo::UNSPECIFIED);
    assert_eq!(info(&v).unwrap().color, img.color);
    assert_eq!(img.planes[0].data, vec![42]);
}

// ---- limits / strictness --------------------------------------------------------

#[test]
fn decode_options_limits_fire_before_allocation() {
    let img = image(PixelFormat::Rgb24, 8, 4);
    let bytes = encode(&img, &EncodeOptions::default()).unwrap();
    for (label, opts) in [
        ("width", DecodeOptions::default().with_max_width(7)),
        ("height", DecodeOptions::default().with_max_height(3)),
        ("pixels", DecodeOptions::default().with_max_pixels(31)),
        ("bytes", DecodeOptions::default().with_max_bytes(95)),
    ] {
        assert!(
            matches!(decode_with(&bytes, &opts), Err(Error::LimitExceeded(_))),
            "{label}"
        );
    }
    assert!(decode_with(&bytes, &DecodeOptions::default().with_max_pixels(32)).is_ok());
    assert!(decode_with(&bytes, &DecodeOptions::default().with_max_bytes(96)).is_ok());
    assert!(decode_with(&bytes, &DecodeOptions::default().unlimited()).is_ok());
    assert_eq!(
        DecodeOptions::default().max_pixels,
        Some(DecodeOptions::DEFAULT_MAX_PIXELS)
    );
    assert_eq!(
        DecodeOptions::default().max_bytes,
        Some(DecodeOptions::DEFAULT_MAX_BYTES)
    );
    // The limits are the IFD's claims, so a tiny file is rejected on
    // its declared geometry alone (nothing allocated).
    let hostile = classic(
        &[
            (256, 4, 1, 40000),
            (257, 4, 1, 40000),
            (258, 3, 1, 8),
            (259, 3, 1, 1),
            (262, 3, 1, 1),
            (273, 4, 1, 200),
            (277, 3, 1, 1),
            (278, 4, 1, 40000),
            (279, 4, 1, 1),
        ],
        &[0; 100],
    );
    assert!(matches!(decode(&hostile), Err(Error::LimitExceeded(_))));
    assert!(
        info(&hostile).is_ok(),
        "info does not apply the decode limits"
    );
}

#[test]
fn strict_rejects_the_sample_format_shorthand() {
    // SampleFormat with a single entry on a 3-sample RGB page.
    let img = image(PixelFormat::Rgb24, 2, 2);
    let bytes = encode(&img, &EncodeOptions::default()).unwrap();
    // Hand-build the page: 10 entries → tail at 8 + 2 + 120 + 4 = 134.
    let mut tail = Vec::new();
    for _ in 0..3 {
        tail.extend_from_slice(&8u16.to_le_bytes());
    }
    tail.extend_from_slice(&ramp(12, 1));
    let v = classic(
        &[
            (256, 4, 1, 2),
            (257, 4, 1, 2),
            (258, 3, 3, 134), // BitsPerSample [8,8,8]
            (259, 3, 1, 1),
            (262, 3, 1, 2),
            (273, 4, 1, 140),
            (277, 3, 1, 3),
            (278, 4, 1, 2),
            (279, 4, 1, 12),
            (339, 3, 1, 1), // SampleFormat shorthand: one entry for three samples
        ],
        &tail,
    );
    assert!(decode(&v).is_ok(), "lenient accepts the shorthand");
    assert!(matches!(
        decode_with(&v, &DecodeOptions::default().with_strict(true)),
        Err(Error::InvalidData(_))
    ));
    // Strict mode changes nothing for a conforming file.
    assert_eq!(
        decode_with(&bytes, &DecodeOptions::default().with_strict(true)).unwrap(),
        img
    );
}

// ---- errors ---------------------------------------------------------------------

#[test]
fn error_shape() {
    let e: Error = std::io::Error::other("boom").into();
    assert!(matches!(e, Error::Io(_)));
    assert!(e.to_string().contains("boom"));
    assert!(std::error::Error::source(&e).is_some());
    struct Failing;
    impl std::io::Read for Failing {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("reader broke"))
        }
    }
    assert!(matches!(decode_from(Failing), Err(Error::Io(_))));
    assert!(matches!(decode(b"not a tiff"), Err(Error::InvalidData(_))));
    assert!(matches!(info(b""), Err(Error::InvalidData(_))));
}

// ---- deprecated pre-contract wrappers -------------------------------------------

#[test]
#[allow(deprecated)]
fn deprecated_wrappers_keep_the_historical_shapes() {
    use oxideav_tiff::{
        DecodedTiff, TiffPlane, decode_tiff, decode_tiff_all, decode_tiff_all_pages,
        decode_tiff_at, encode_tiff, encode_tiff_multi,
    };
    let _plane: TiffPlane = Plane::new(1, vec![0]);
    // Palette pages come back flattened to Rgb24 exactly as before.
    let pal = image(PixelFormat::Pal8, 3, 2);
    let bytes = encode(&pal, &EncodeOptions::default()).unwrap();
    let d: DecodedTiff = decode_tiff(&bytes).unwrap();
    assert_eq!((d.width, d.height), (3, 2));
    assert_eq!(d.pixel_format, PixelFormat::Rgb24);
    assert_eq!(d.frame.planes[0].data, pal.to_rgb8());
    assert_eq!(d.format.photometric, Some(3));
    let all = decode_tiff_all(&bytes).unwrap();
    assert_eq!(all[0].format, PixelFormat::Rgb24);
    assert_eq!(decode_tiff_all_pages(&bytes).unwrap().len(), 1);
    assert_eq!(
        decode_tiff_at(&bytes, first_ifd_offset(&bytes))
            .unwrap()
            .frame
            .planes[0]
            .data,
        pal.to_rgb8()
    );
    // Rgba / Cmyk flatten too.
    let rgba = image(PixelFormat::Rgba, 2, 2);
    let d = decode_tiff(&encode(&rgba, &EncodeOptions::default()).unwrap()).unwrap();
    assert_eq!(d.pixel_format, PixelFormat::Rgb24);
    assert_eq!(d.frame.planes[0].data, rgba.to_rgb8());
    let cmyk = image(PixelFormat::Cmyk, 2, 2);
    let d = decode_tiff(&encode(&cmyk, &EncodeOptions::default()).unwrap()).unwrap();
    assert_eq!(d.pixel_format, PixelFormat::Rgb24);
    assert_eq!(d.frame.planes[0].data, cmyk.to_rgb8());
    // The encode wrappers are the depth functions under their old names.
    let px = ramp(4, 0);
    let page = EncodePage::new(
        2,
        2,
        EncodePixelFormat::Gray8 { pixels: &px },
        TiffCompression::None,
        false,
        false,
        None,
        false,
        PageExtras::default(),
    );
    assert_eq!(encode_tiff(&page).unwrap(), encode_page(&page).unwrap());
    assert_eq!(
        encode_tiff_multi(std::slice::from_ref(&page)).unwrap(),
        encode_page(&page).unwrap()
    );
    // An unspecified extra sample is dropped (`Rgb24`); associated
    // alpha is kept, divided back out of the colour (`Rgba`).
    let rgba_px = ramp(16, 2);
    for (kind, want) in [
        (ExtraSampleKind::Unspecified, PixelFormat::Rgb24),
        (ExtraSampleKind::AssociatedAlpha, PixelFormat::Rgba),
    ] {
        let p = EncodePage::new(
            2,
            2,
            EncodePixelFormat::Rgba32 {
                pixels: &rgba_px,
                kind,
            },
            TiffCompression::None,
            false,
            false,
            None,
            false,
            PageExtras::default(),
        );
        let img = decode(&encode_page(&p).unwrap()).unwrap();
        assert_eq!(img.format, want, "{kind:?}");
    }
}

#[test]
fn indexed_reader_decodes_mixed_pages_on_demand() {
    use oxideav_tiff::TiffReader;
    let frames = [
        Frame::new(image(PixelFormat::Gray8, 5, 3), 0),
        Frame::new(image(PixelFormat::Rgb24, 11, 6), 1),
    ];
    for big in [false, true] {
        let data = encode_all(&frames, &EncodeOptions::default().with_bigtiff(big)).unwrap();
        let reader = TiffReader::open(&data).unwrap();
        assert_eq!(reader.page_count(), 2);
        for i in [1, 0, 1] {
            let expected = &frames[i].image;
            let header = reader.page_info(i).unwrap();
            assert_eq!(
                (header.width, header.height, header.format),
                (expected.width, expected.height, expected.format)
            );
            assert_eq!(header.frames, 2);
            assert_eq!(header.big_tiff, big);
            assert_eq!(
                reader.page_metadata(i).unwrap().page_number,
                Some((i as u16, 2))
            );
            assert!(reader.sub_ifd_offsets(i).unwrap().is_empty());
            assert_eq!(reader.decode_page(i).unwrap().image, *expected);
            let pos = reader.page_offset(i).unwrap();
            assert_eq!(
                oxideav_tiff::decode_page_at(&data, pos).unwrap().image,
                *expected
            );
        }
        assert!(reader.page_info(usize::MAX).is_err());
        assert!(reader.decode_page(2).is_err());
        let limits = oxideav_tiff::DecodeOptions::default().with_max_width(5);
        assert!(reader.decode_page_with(1, &limits).is_err());
        assert_eq!(
            reader.decode_page_with(0, &limits).unwrap().image,
            frames[0].image
        );
    }
}

#[test]
fn directory_index_checks_links_but_defers_unrelated_tag_values() {
    use oxideav_tiff::TiffReader;
    let frames = [
        Frame::new(image(PixelFormat::Rgb24, 4, 3), 0),
        Frame::new(image(PixelFormat::Rgb24, 8, 5), 1),
    ];
    let mut bytes = encode_all(&frames, &EncodeOptions::default()).unwrap();
    let reader = TiffReader::open(&bytes).unwrap();
    let second = reader.page_offset(1).unwrap() as usize;
    let first = reader.page_offset(0).unwrap() as u32;
    let count = u16::from_le_bytes(bytes[second..second + 2].try_into().unwrap()) as usize;
    let link = second + 2 + 12 * count;
    // Out-of-line field on the second page points past the file.
    bytes[second + 4..second + 6].copy_from_slice(&4u16.to_le_bytes());
    bytes[second + 6..second + 10].copy_from_slice(&3u32.to_le_bytes());
    bytes[second + 10..second + 14].copy_from_slice(&u32::MAX.to_le_bytes());
    let r = TiffReader::open(&bytes).unwrap();
    assert_eq!(info(&bytes).unwrap().frames, 2);
    assert_eq!(r.decode_page(0).unwrap().image, frames[0].image);
    assert!(r.page_info(1).is_err());
    assert!(decode_all(&bytes).is_err());
    assert!(TiffReader::open(&bytes[..link + 3]).is_err());
    bytes[link..link + 4].copy_from_slice(&first.to_le_bytes());
    assert!(TiffReader::open(&bytes).is_err());
    bytes[4..8].fill(0);
    assert!(TiffReader::open(&bytes).is_err());
}

#[test]
fn directory_index_reads_big_endian_links_and_counts() {
    use oxideav_tiff::TiffReader;
    let bytes = b"MM\x00\x2a\x00\x00\x00\x08\x00\x00\x00\x00\x00\x0e\x00\x00\x00\x00\x00\x00";
    let r = TiffReader::open(bytes).unwrap();
    assert_eq!((r.page_count(), r.page_offset(1).unwrap()), (2, 14));
    let mut big = b"MM\x00\x2b\x00\x08\x00\x00".to_vec();
    for word in [16u64, 0, 32, 0, 0] {
        big.extend(word.to_be_bytes());
    }
    let r = TiffReader::open(&big).unwrap();
    assert_eq!((r.page_count(), r.page_offset(1).unwrap()), (2, 32));
    for bad in [u64::MAX, 1 << 32, 1 << 63] {
        big[32..40].copy_from_slice(&bad.to_be_bytes());
        assert!(TiffReader::open(&big).is_err());
    }
}

#[test]
fn raw_strip_ignores_padding_and_requires_the_complete_plane() {
    let original = image(PixelFormat::Rgb24, 7, 3);
    let mut buf = encode(&original, &EncodeOptions::default()).unwrap();
    let start = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as usize;
    let count = u16::from_le_bytes(buf[start..start + 2].try_into().unwrap()) as usize;
    let entry = (0..count)
        .map(|i| start + 2 + 12 * i)
        .find(|&at| buf[at..at + 2] == 279u16.to_le_bytes())
        .unwrap();
    let want = 7u32 * 3 * 3;
    buf.extend([9; 8]);
    buf[entry + 2..entry + 4].copy_from_slice(&4u16.to_le_bytes());
    buf[entry + 8..entry + 12].copy_from_slice(&(want + 8).to_le_bytes());
    let decoded = decode(&buf).unwrap();
    assert_eq!(decoded, original);
    buf[entry + 8..entry + 12].copy_from_slice(&(want - 1).to_le_bytes());
    assert!(decode(&buf).is_err());
}
