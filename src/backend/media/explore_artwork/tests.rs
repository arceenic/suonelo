use std::io::Cursor;

use image::{DynamicImage, ImageEncoder, ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};
use tokio_util::sync::CancellationToken;

use super::{Ladder, SourceClass, Timings, TransformWorker, decode, target_dimensions};

fn png(image: &DynamicImage) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, ImageFormat::Png).unwrap();
    bytes.into_inner()
}

#[test]
fn complete_ladders_clamp_preserve_aspect_and_deduplicate() {
    assert_eq!(
        target_dimensions(300, 200, Ladder::Album),
        vec![(192, 128), (300, 200)]
    );
    assert_eq!(
        target_dimensions(4096, 1944, Ladder::Playlist),
        vec![(384, 182), (512, 243), (768, 365), (960, 456)]
    );
    let bytes = png(&DynamicImage::ImageRgb8(RgbImage::from_pixel(
        1200,
        600,
        Rgb([90, 110, 140]),
    )));
    let mut worker = TransformWorker::default();
    for ladder in [Ladder::Album, Ladder::Playlist] {
        let set = worker
            .transform(
                &bytes,
                SourceClass::Standard,
                ladder,
                &CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(set.variants.len(), 4);
        for variant in set.variants {
            let decoded = image::load_from_memory(&variant.jpeg).unwrap();
            assert_eq!(
                (decoded.width(), decoded.height()),
                (variant.width, variant.height)
            );
            assert_eq!(variant.height, variant.width / 2);
            assert!(
                variant.jpeg.windows(2).any(|marker| marker == [255, 192]),
                "sequential JPEG frame"
            );
            assert!(
                !variant.jpeg.windows(2).any(|marker| marker == [255, 194]),
                "no progressive scan"
            );
        }
    }
}

#[test]
fn validation_precedes_pixel_allocation_and_retains_both_source_classes() {
    let mut worker = TransformWorker::default();
    let cancel = CancellationToken::new();
    let beyond_standard = png(&DynamicImage::ImageRgb8(RgbImage::new(1201, 1)));
    assert!(
        worker
            .transform(
                &beyond_standard,
                SourceClass::Standard,
                Ladder::Album,
                &cancel
            )
            .is_err()
    );
    assert!(
        worker
            .transform(&beyond_standard, SourceClass::Hires, Ladder::Album, &cancel)
            .is_ok()
    );
    let beyond_hires = png(&DynamicImage::ImageRgb8(RgbImage::new(4097, 1)));
    assert!(
        worker
            .transform(&beyond_hires, SourceClass::Hires, Ladder::Album, &cancel)
            .is_err()
    );
    assert!(
        worker
            .transform(
                &vec![0; 512 * 1024 + 1],
                SourceClass::Standard,
                Ladder::Album,
                &cancel
            )
            .is_err()
    );
    assert!(
        worker
            .transform(
                &vec![0; 8 * 1024 * 1024 + 1],
                SourceClass::Hires,
                Ladder::Album,
                &cancel
            )
            .is_err()
    );
    cancel.cancel();
    assert_eq!(
        worker
            .transform(&beyond_standard, SourceClass::Hires, Ladder::Album, &cancel)
            .unwrap_err()
            .code,
        "cancelled"
    );
}

#[test]
fn non_srgb_icc_is_converted_before_black_matte() {
    let image = RgbaImage::from_pixel(10, 10, Rgba([180, 60, 100, 128]));
    let profile = moxcms::ColorProfile::new_display_p3();
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::png::PngEncoder::new(&mut bytes);
    encoder.set_icc_profile(profile.encode().unwrap()).unwrap();
    encoder
        .write_image(image.as_raw(), 10, 10, image::ExtendedColorType::Rgba8)
        .unwrap();
    let rgb = decode::decode(
        &bytes,
        SourceClass::Standard,
        &CancellationToken::new(),
        &mut Timings::default(),
    )
    .unwrap();
    let mut expected = [0; 3];
    profile
        .create_transform_8bit(
            moxcms::Layout::Rgb,
            &moxcms::ColorProfile::new_srgb(),
            moxcms::Layout::Rgb,
            Default::default(),
        )
        .unwrap()
        .transform(&[180, 60, 100], &mut expected)
        .unwrap();
    assert_ne!(expected, [180, 60, 100]);
    for value in &mut expected {
        *value = ((u16::from(*value) * 128 + 127) / 255) as u8;
    }
    assert_eq!(rgb.get_pixel(0, 0).0, expected);
}

#[test]
fn orientation_is_applied_before_width_clamping() {
    let image = RgbImage::from_pixel(300, 100, Rgb([80, 150, 230]));
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::png::PngEncoder::new(&mut bytes);
    // TIFF orientation 6: rotate 90 degrees clockwise.
    encoder
        .set_exif_metadata(vec![
            73, 73, 42, 0, 8, 0, 0, 0, 1, 0, 18, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
        ])
        .unwrap();
    encoder
        .write_image(image.as_raw(), 300, 100, image::ExtendedColorType::Rgb8)
        .unwrap();
    let set = TransformWorker::default()
        .transform(
            &bytes,
            SourceClass::Standard,
            Ladder::Album,
            &CancellationToken::new(),
        )
        .unwrap();
    assert_eq!(
        set.variants
            .iter()
            .map(|variant| (variant.width, variant.height))
            .collect::<Vec<_>>(),
        vec![(100, 300)]
    );
}

#[test]
fn alpha_uses_the_existing_black_matte_and_animation_uses_first_displayed_frame() {
    let bytes = png(&DynamicImage::ImageRgba8(RgbaImage::from_pixel(
        2,
        2,
        Rgba([200, 100, 50, 128]),
    )));
    let rgb = decode::decode(
        &bytes,
        SourceClass::Standard,
        &CancellationToken::new(),
        &mut Timings::default(),
    )
    .unwrap();
    assert_eq!(rgb.get_pixel(0, 0).0, [100, 50, 25]);
    let mut gif = Vec::new();
    let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
    encoder
        .encode_frame(image::Frame::new(RgbaImage::from_pixel(
            3,
            2,
            Rgba([255, 0, 0, 255]),
        )))
        .unwrap();
    encoder
        .encode_frame(image::Frame::new(RgbaImage::from_pixel(
            3,
            2,
            Rgba([0, 255, 0, 255]),
        )))
        .unwrap();
    drop(encoder);
    let rgb = decode::decode(
        &gif,
        SourceClass::Standard,
        &CancellationToken::new(),
        &mut Timings::default(),
    )
    .unwrap();
    assert_eq!(rgb.dimensions(), (3, 2));
    assert_eq!(rgb.get_pixel(0, 0).0, [255, 0, 0]);
}

#[test]
fn animated_webp_uses_first_canvas_and_gif_offsets_are_composited() {
    use base64::Engine;
    let webp = base64::engine::general_purpose::STANDARD.decode("UklGRsAAAABXRUJQVlA4WAoAAAACAAAABQAAAwAAQU5JTQYAAAD/////AABBTk1GSAAAAAAAAAAAAAUAAAMAAGQAAAJWUDggMAAAANABAJ0BKgYABAACADQloAJ0ugH4AAOwAP7wxAv/ILlhdcjX/yA/5Af8gP/48gAAAEFOTUZEAAAAAAAAAAAABQAAAwAAZAAAAFZQOCAsAAAAlAEAnQEqBgAEAAAANCWgAnS6AAOYAP75k2//kB//kB//kB//ID/iF3sgMAA=").unwrap();
    let rgb = decode::decode(
        &webp,
        SourceClass::Standard,
        &CancellationToken::new(),
        &mut Timings::default(),
    )
    .unwrap();
    assert_eq!(rgb.dimensions(), (6, 4));
    assert!(rgb.get_pixel(0, 0)[0] > 240);
    assert!(rgb.get_pixel(0, 0)[2] < 10);
    // image-rs/image-webp a82237884975794e69cdeee16226ab0c7be20c6c reset_animation fixture.
    let offset=base64::engine::general_purpose::STANDARD.decode("UklGRrQAAABXRUJQVlA4WAoAAAACAAAABQAAAQAAQU5JTQYAAAAAAAAAAABBTk1GKAAAAAAAAAAAAAEAAAEAAGQAAAJWUDhMDwAAAC8BQAAABxD9j/4HIqL/AQBBTk1GKAAAAAEAAAAAAAEAAAEAAGQAAAJWUDhMDwAAAC8BQAAAB9D/iP4HIqL/AQBBTk1GKAAAAAIAAAAAAAEAAAEAAGQAAAJWUDhMDwAAAC8BQAAABxDR//4HIqL/AQA=").unwrap();
    let first = decode::decode(
        &offset,
        SourceClass::Standard,
        &CancellationToken::new(),
        &mut Timings::default(),
    )
    .unwrap();
    assert_eq!(first.dimensions(), (6, 2));
    assert!(first.get_pixel(0, 0)[0] > 240);
    assert_eq!(first.get_pixel(5, 0).0, [0, 0, 0]);
    let mut gif = Vec::new();
    let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
    encoder
        .encode_frame(image::Frame::new(RgbaImage::from_pixel(
            3,
            2,
            Rgba([255, 0, 0, 255]),
        )))
        .unwrap();
    drop(encoder);
    // Enlarge logical canvas and offset its first 3x2 frame; locate image separator after the color table.
    gif[6..10].copy_from_slice(&[5, 0, 4, 0]);
    let table_len = if gif[10] & 128 != 0 {
        3 * (1 << ((gif[10] & 7) + 1))
    } else {
        0
    };
    let separator = (13 + table_len..gif.len())
        .find(|index| gif[*index] == 0x2c)
        .unwrap();
    gif[separator + 1..separator + 5].copy_from_slice(&[1, 0, 1, 0]);
    let rgb = decode::decode(
        &gif,
        SourceClass::Standard,
        &CancellationToken::new(),
        &mut Timings::default(),
    )
    .unwrap();
    assert_eq!(rgb.dimensions(), (5, 4));
    assert_eq!(rgb.get_pixel(0, 0).0, [0, 0, 0]);
    assert_eq!(rgb.get_pixel(1, 1).0, [255, 0, 0]);
}

#[test]
fn tiled_orientation_matches_reference_for_all_eight_orientations_and_sample_precisions() {
    for (width, height) in [
        (5, 3),
        (67, 41),
        (3, 3),
        (64, 64),
        (65, 65),
        (67, 67),
        (96, 96),
    ] {
        let rgba8 = DynamicImage::ImageRgba8(RgbaImage::from_fn(width, height, |x, y| {
            Rgba([x as u8, y as u8, (x + y) as u8, (x * 17 + y * 3) as u8])
        }));
        let rgba16 =
            DynamicImage::ImageRgba16(image::ImageBuffer::from_fn(width, height, |x, y| {
                Rgba([
                    (x * 211) as u16,
                    (y * 701) as u16,
                    ((x + y) * 997) as u16,
                    ((x * 19 + y * 3) * 67) as u16,
                ])
            }));
        let rgb8 = DynamicImage::ImageRgb8(rgba8.to_rgb8());
        let rgb16 = DynamicImage::ImageRgb16(rgba16.to_rgb16());
        for original in [rgba8, rgba16, rgb8, rgb16] {
            for exif in 1..=8 {
                let orientation = image::metadata::Orientation::from_exif(exif).unwrap();
                let mut expected = original.clone();
                expected.apply_orientation(orientation);
                let actual =
                    super::orient::apply(original.clone(), orientation, &CancellationToken::new())
                        .unwrap();
                assert_eq!(actual, expected, "sample-exact {width}x{height} exif{exif}");
                if let DynamicImage::ImageRgb8(rgb_img) = &original {
                    let mut buf = rgb_img.as_raw().clone();
                    let mut scratch = Vec::new();
                    let (rw, rh) = super::orient::apply_rgb8_buf(
                        &mut buf,
                        &mut scratch,
                        width,
                        height,
                        orientation,
                        &CancellationToken::new(),
                    )
                    .unwrap();
                    assert_eq!((rw, rh), (expected.width(), expected.height()));
                    assert_eq!(&buf, expected.as_rgb8().unwrap().as_raw());
                }
            }
        }
    }
}

#[test]
fn every_oriented_alpha_icc_png_matches_pixelwise_reference_for_eight_and_sixteen_bit_input() {
    let profile = moxcms::ColorProfile::new_display_p3().encode().unwrap();
    for sixteen_bit in [false, true] {
        let mut raw = Vec::new();
        for index in 0..15_u16 {
            for value in [index * 13 + 10, index * 7 + 20, index * 3 + 70, index * 17] {
                if sixteen_bit {
                    raw.extend_from_slice(&(value * 257).to_ne_bytes());
                } else {
                    raw.push(value as u8);
                }
            }
        }
        let mut reference = None;
        for exif in 1..=8 {
            let mut encoded = Vec::new();
            let mut encoder = image::codecs::png::PngEncoder::new(&mut encoded);
            encoder.set_icc_profile(profile.clone()).unwrap();
            encoder
                .set_exif_metadata(vec![
                    73, 73, 42, 0, 8, 0, 0, 0, 1, 0, 18, 1, 3, 0, 1, 0, 0, 0, exif, 0, 0, 0, 0, 0,
                    0, 0,
                ])
                .unwrap();
            encoder
                .write_image(
                    &raw,
                    5,
                    3,
                    if sixteen_bit {
                        image::ExtendedColorType::Rgba16
                    } else {
                        image::ExtendedColorType::Rgba8
                    },
                )
                .unwrap();
            let actual = decode::decode(
                &encoded,
                SourceClass::Standard,
                &CancellationToken::new(),
                &mut Timings::default(),
            )
            .unwrap();
            if exif == 1 {
                reference = Some(actual.clone());
            }
            let mut expected = DynamicImage::ImageRgb8(reference.as_ref().unwrap().clone());
            expected.apply_orientation(image::metadata::Orientation::from_exif(exif).unwrap());
            assert_eq!(
                actual,
                expected.into_rgb8(),
                "ICC/alpha exact after exif{exif},16bit={sixteen_bit}"
            );
        }
    }
}

#[test]
fn explore_preset_uses_butteraugli_1_50_baseline_and_balanced_huffman_effort() {
    use crate::media::jpeg_rows::{EXPLORE_BUTTERAUGLI_DISTANCE, explore_preset};
    use jpegli::encoder::{ChromaSubsampling, ColorMode, Quality};

    let config = explore_preset(
        Quality::ApproxButteraugli(EXPLORE_BUTTERAUGLI_DISTANCE),
        ChromaSubsampling::Quarter,
    );
    assert_eq!(
        config.get_quality(),
        Quality::ApproxButteraugli(1.50),
        "Explore preset must target Butteraugli distance 1.50"
    );
    assert!((config.get_quality().to_distance() - 1.50).abs() < 1e-6);
    assert!(!config.is_progressive(), "progressive level must be 0");
    assert!(
        config.is_optimize_huffman(),
        "balanced effort enables optimal Huffman tables"
    );
    assert!(matches!(
        config.get_color_mode(),
        ColorMode::YCbCr {
            subsampling: ChromaSubsampling::Quarter
        }
    ));

    let mut gradient = RgbImage::new(800, 380);
    for (x, y, pixel) in gradient.enumerate_pixels_mut() {
        *pixel = Rgb([
            ((x * 255) / 800) as u8,
            ((y * 255) / 380) as u8,
            (((x ^ y) * 3) & 0xFF) as u8,
        ]);
    }
    let bytes = png(&DynamicImage::ImageRgb8(gradient));
    let set = TransformWorker::default()
        .transform(
            &bytes,
            SourceClass::Hires,
            Ladder::Playlist,
            &CancellationToken::new(),
        )
        .unwrap();
    let widths: Vec<(u32, u32)> = set.variants.iter().map(|v| (v.width, v.height)).collect();
    assert_eq!(widths, vec![(384, 182), (512, 243), (768, 365), (800, 380)]);
    let jpeg = &set.variants.last().unwrap().jpeg;
    let mut i = 2;
    let mut sof_marker = None;
    let mut sos_count = 0;
    let mut dht_total_bytes = 0usize;
    while i + 4 <= jpeg.len() && jpeg[i] == 0xFF {
        while i < jpeg.len() && jpeg[i] == 0xFF {
            i += 1;
        }
        if i >= jpeg.len() {
            break;
        }
        let marker = jpeg[i];
        i += 1;
        if marker == 0xD9 {
            break;
        }
        if marker == 0xDA {
            sos_count += 1;
            break;
        }
        let len = u16::from_be_bytes([jpeg[i], jpeg[i + 1]]) as usize;
        if matches!(marker, 0xC0..=0xC2) {
            sof_marker = Some(marker);
        } else if marker == 0xC4 {
            dht_total_bytes += len;
        }
        i += len;
    }
    assert_eq!(sof_marker, Some(0xC0), "baseline sequential SOF0 required");
    assert_eq!(sos_count, 1, "single scan required for progressive level 0");
    assert!(
        dht_total_bytes > 0 && dht_total_bytes < 420,
        "optimized Huffman tables should be compact, got {dht_total_bytes} bytes"
    );
}

#[test]
fn edge_cases_zero_dims_truncated_inputs_and_icc_mismatch_fail_without_panicking() {
    use crate::media::jpeg_rows;
    use jpegli::encoder::{ChromaSubsampling, EncoderConfig};

    assert!(target_dimensions(0, 100, Ladder::Album).is_empty());
    assert!(target_dimensions(100, 0, Ladder::Playlist).is_empty());
    assert!(target_dimensions(0, 0, Ladder::Album).is_empty());

    let cancel = CancellationToken::new();
    let cfg = EncoderConfig::new(85.0, ChromaSubsampling::Quarter);
    assert!(jpeg_rows::encode(&[], (0, 10), cfg.clone(), &cancel).is_err());
    assert!(jpeg_rows::encode(&[], (10, 0), cfg.clone(), &cancel).is_err());
    assert!(jpeg_rows::encode(&[0, 1, 2], (u32::MAX, u32::MAX), cfg, &cancel).is_err());

    for x in 0..=255_u8 {
        for a in 0..=255_u8 {
            let expected = ((u16::from(x) * u16::from(a) + 127) / 255) as u8;
            assert_eq!(super::color::mul_div_255(x, a), expected);
        }
    }

    let truncated_inputs: &[&[u8]] = &[
        b"",
        b"\xff\xd8\xff",
        b"\xff\xd8\xff\xe0\x00\x10JFIF",
        b"\xff\xd8\xff\xc0\x00\x07\x08\x00\x01",
        b"\x89PNG\r\n\x1a\n",
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00",
        b"GIF89a\x02\x00",
        b"RIFF\x10\x00\x00\x00WEBP",
        b"RIFF\x18\x00\x00\x00WEBPVP8L\x04\x00\x00\x00",
    ];
    let mut worker = TransformWorker::default();
    for &bad in truncated_inputs {
        assert!(
            decode::decode(bad, SourceClass::Standard, &cancel, &mut Timings::default()).is_err()
        );
        assert!(
            worker
                .transform(bad, SourceClass::Standard, Ladder::Album, &cancel)
                .is_err()
        );
    }

    // RGB PNG paired with a Grayscale ICC profile and with a malformed ICC profile.
    let gray_icc = moxcms::ColorProfile::new_gray_with_gamma(2.2)
        .encode()
        .unwrap();
    let rgb = RgbImage::from_pixel(8, 8, Rgb([100, 150, 200]));
    for bad_icc in [gray_icc, b"not-a-valid-icc-profile".to_vec()] {
        let mut encoded = Vec::new();
        let mut encoder = image::codecs::png::PngEncoder::new(&mut encoded);
        encoder.set_icc_profile(bad_icc).unwrap();
        encoder
            .write_image(rgb.as_raw(), 8, 8, image::ExtendedColorType::Rgb8)
            .unwrap();
        assert!(
            decode::decode(
                &encoded,
                SourceClass::Standard,
                &cancel,
                &mut Timings::default()
            )
            .is_err()
        );
        assert!(
            worker
                .transform(&encoded, SourceClass::Standard, Ladder::Album, &cancel)
                .is_err()
        );
    }
}
