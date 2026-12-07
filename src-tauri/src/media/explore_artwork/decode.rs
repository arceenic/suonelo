use std::{io::Cursor, time::Instant};

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbImage};
use moxcms::{ColorProfile, DataColorSpace, Layout, ParsingOptions, TransformOptions};
use tokio_util::sync::CancellationToken;

use super::{MAX_PEAK_BYTES, SourceClass, Timings, elapsed_ms, invalid};
use crate::media::{MediaError, output_store::CheckCancelled};

pub(super) fn decode(
    bytes: &[u8],
    class: SourceClass,
    cancel: &CancellationToken,
    timings: &mut Timings,
) -> Result<RgbImage, MediaError> {
    cancel.check()?;
    let start = Instant::now();
    let (max_bytes, max_dim) = class.limits();
    if bytes.is_empty() || bytes.len() > max_bytes {
        return Err(invalid());
    }
    let format = image::guess_format(bytes).map_err(|_| invalid())?;
    if !matches!(
        format,
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::Gif | ImageFormat::WebP
    ) {
        return Err(invalid());
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_dim);
    limits.max_image_height = Some(max_dim);
    limits.max_alloc = Some(256 * 1024 * 1024);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|_| invalid())?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || width.max(height) > max_dim {
        return Err(invalid());
    }
    // Includes 16-bit RGBA, rotated allocation, RGB output, decoder/profile/scratch allowance.
    let peak = u64::from(width) * u64::from(height) * 28 + 64 * 1024 * 1024;
    if peak > MAX_PEAK_BYTES {
        return Err(invalid());
    }
    timings.estimated_peak_bytes = peak;
    let orientation = decoder.orientation().map_err(|_| invalid())?;
    let profile = decoder.icc_profile().map_err(|_| invalid())?;
    let profile = profile_transform(profile.as_deref())?;
    timings.validate_ms = elapsed_ms(start);
    cancel.check()?;
    let start = Instant::now();
    // image's GIF/WebP read_image selects the first displayed frame and composes its canvas.
    let image = if profile
        .as_ref()
        .is_some_and(|(p, _)| p.color_space == DataColorSpace::Cmyk)
    {
        if format != ImageFormat::Jpeg {
            return Err(invalid());
        }
        drop(decoder);
        super::cmyk::decode(bytes, width, height, cancel)?
    } else {
        DynamicImage::from_decoder(decoder).map_err(|_| invalid())?
    };
    timings.decode_ms = elapsed_ms(start);
    cancel.check()?;
    let start = Instant::now();
    let rgb = normalize(image, profile, cancel)?;
    timings.profile_flatten_ms = elapsed_ms(start);
    cancel.check()?;
    let start = Instant::now();
    // ICC/quantization/black-matte is pixelwise and commutes exactly with EXIF's
    // sample permutation. Process contiguous source rows, then permute RGB8; the
    // eight-orientation 8/16-bit ICC+alpha reference tests guard byte equality.
    // No resizing occurs until the complete oriented sRGB source is available.
    let oriented = super::orient::apply(DynamicImage::ImageRgb8(rgb), orientation, cancel)?;
    timings.orient_ms = elapsed_ms(start);
    Ok(oriented.into_rgb8())
}

fn profile_transform(profile: Option<&[u8]>) -> Result<Option<(ColorProfile, Layout)>, MediaError> {
    let Some(profile) = profile else {
        return Ok(None);
    };
    let profile = ColorProfile::new_from_slice_with_options(
        profile,
        ParsingOptions {
            max_profile_size: 8 * 1024 * 1024,
            max_allowed_clut_size: 10_000_000,
            max_allowed_trc_size: 40_000,
        },
    )
    .map_err(|_| invalid())?;
    let layout = match profile.color_space {
        DataColorSpace::Rgb => Layout::Rgb,
        DataColorSpace::Gray => Layout::Gray,
        DataColorSpace::Cmyk => Layout::Rgba,
        _ => return Err(invalid()),
    };
    Ok(Some((profile, layout)))
}

fn normalize(
    image: DynamicImage,
    profile: Option<(ColorProfile, Layout)>,
    cancel: &CancellationToken,
) -> Result<RgbImage, MediaError> {
    if profile.is_none() && !image.color().has_alpha() {
        return Ok(image.into_rgb8());
    }
    let (width, height) = (image.width(), image.height());
    // Compact into the already-touched RGBA allocation after extracting each row.
    // This avoids allocating/faulting another full-resolution RGB plane.
    let mut raw = image.into_rgba8().into_raw();
    let transform = profile
        .as_ref()
        .map(|(profile, layout)| {
            profile
                .create_transform_8bit(
                    *layout,
                    &ColorProfile::new_srgb(),
                    Layout::Rgb,
                    TransformOptions::default(),
                )
                .map_err(|_| invalid())
        })
        .transpose()?;
    let gray = profile
        .as_ref()
        .is_some_and(|(_, layout)| *layout == Layout::Gray);
    let cmyk = profile
        .as_ref()
        .is_some_and(|(p, _)| p.color_space == DataColorSpace::Cmyk);
    let mut input = vec![
        0;
        width as usize
            * if gray {
                1
            } else if cmyk {
                4
            } else {
                3
            }
    ];
    let mut converted = vec![0; width as usize * 3];
    let mut alphas = vec![0_u16; width as usize];
    for row in 0..height as usize {
        cancel.check()?;
        let source = &raw[row * width as usize * 4..(row + 1) * width as usize * 4];
        for (index, pixel) in source.as_chunks::<4>().0.iter().enumerate() {
            alphas[index] = if cmyk { 255 } else { u16::from(pixel[3]) };
            if cmyk {
                input[index * 4..index * 4 + 4].copy_from_slice(pixel);
            } else if gray {
                input[index] = pixel[0];
            } else {
                input[index * 3..index * 3 + 3].copy_from_slice(&pixel[..3]);
            }
        }
        if let Some(transform) = &transform {
            transform
                .transform(&input, &mut converted)
                .map_err(|_| invalid())?;
        } else {
            converted.copy_from_slice(&input);
        }
        let output = &mut raw[row * width as usize * 3..(row + 1) * width as usize * 3];
        for ((converted, alpha), output) in converted
            .as_chunks::<3>()
            .0
            .iter()
            .zip(&alphas)
            .zip(output.as_chunks_mut::<3>().0.iter_mut())
        {
            for channel in 0..3 {
                output[channel] = ((u16::from(converted[channel]) * *alpha + 127) / 255) as u8;
            }
        }
    }
    raw.truncate(width as usize * height as usize * 3);
    RgbImage::from_raw(width, height, raw).ok_or_else(invalid)
}
