use std::{io::Cursor, time::Instant};

use image::{
    ColorType, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbImage,
    metadata::Orientation,
};
use moxcms::DataColorSpace;
use tokio_util::sync::CancellationToken;
use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
use zune_jpeg::JpegDecoder;

use super::{MAX_PEAK_BYTES, SourceClass, Timings, color, elapsed_ms, invalid};
use crate::media::{MediaError, output_store::CheckCancelled};

#[derive(Default)]
pub(super) struct DecodeScratch {
    pub decode_buf: Vec<u8>,
    pub color_buf: Vec<u8>,
}

#[derive(Clone, Copy)]
pub(super) struct DecodeBounds {
    pub max_bytes: usize,
    pub max_dim: u32,
    pub max_pixels: u64,
    pub max_peak_bytes: u64,
    pub max_alloc: u64,
}

impl SourceClass {
    #[cfg_attr(not(test), allow(dead_code))]
    fn decode_bounds(self) -> DecodeBounds {
        let (max_bytes, max_dim) = self.limits();
        DecodeBounds {
            max_bytes,
            max_dim,
            max_pixels: u64::from(max_dim) * u64::from(max_dim),
            max_peak_bytes: MAX_PEAK_BYTES,
            max_alloc: 256 * 1024 * 1024,
        }
    }
}

#[cfg(test)]
pub(super) fn decode(
    bytes: &[u8],
    class: SourceClass,
    cancel: &CancellationToken,
    timings: &mut Timings,
) -> Result<RgbImage, MediaError> {
    let mut scratch = DecodeScratch::default();
    let (width, height) = decode_into(bytes, class.decode_bounds(), &mut scratch, cancel, timings)?;
    let total = width as usize * height as usize * 3;
    scratch.decode_buf.truncate(total);
    RgbImage::from_raw(width, height, scratch.decode_buf).ok_or_else(invalid)
}

pub(in crate::media) fn decode_for_embed(
    bytes: &[u8],
    max_bytes: usize,
    max_pixels: u64,
    max_alloc: u64,
    cancel: &CancellationToken,
) -> Result<RgbImage, MediaError> {
    let bounds = DecodeBounds {
        max_bytes,
        max_dim: 32_768,
        max_pixels,
        max_peak_bytes: super::MAX_PEAK_BYTES.max(max_alloc.saturating_mul(4)),
        max_alloc,
    };
    let mut scratch = DecodeScratch::default();
    let mut timings = Timings::default();
    let (width, height) = decode_into(bytes, bounds, &mut scratch, cancel, &mut timings)?;
    let total = width as usize * height as usize * 3;
    scratch.decode_buf.truncate(total);
    RgbImage::from_raw(width, height, scratch.decode_buf).ok_or_else(invalid)
}

pub(super) fn decode_into(
    bytes: &[u8],
    bounds: DecodeBounds,
    scratch: &mut DecodeScratch,
    cancel: &CancellationToken,
    timings: &mut Timings,
) -> Result<(u32, u32), MediaError> {
    cancel.check()?;
    let start = Instant::now();
    if bytes.is_empty() || bytes.len() > bounds.max_bytes {
        return Err(invalid());
    }
    let format = image::guess_format(bytes).map_err(|_| invalid())?;
    if !matches!(
        format,
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::Gif | ImageFormat::WebP
    ) {
        return Err(invalid());
    }
    if format == ImageFormat::Jpeg {
        decode_jpeg_fast(bytes, bounds, scratch, cancel, timings, start)
    } else {
        decode_image_crate(bytes, format, bounds, scratch, cancel, timings, start)
    }
}

fn check_dimensions(width: u32, height: u32, bounds: DecodeBounds) -> Result<u64, MediaError> {
    if width == 0 || height == 0 || width.max(height) > bounds.max_dim {
        return Err(invalid());
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(invalid)?;
    if pixels > bounds.max_pixels {
        return Err(invalid());
    }
    let peak = pixels
        .checked_mul(28)
        .and_then(|v| v.checked_add(64 * 1024 * 1024))
        .ok_or_else(invalid)?;
    if peak > bounds.max_peak_bytes {
        return Err(invalid());
    }
    Ok(peak)
}

fn decode_jpeg_fast(
    bytes: &[u8],
    bounds: DecodeBounds,
    scratch: &mut DecodeScratch,
    cancel: &CancellationToken,
    timings: &mut Timings,
    validate_start: Instant,
) -> Result<(u32, u32), MediaError> {
    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(bounds.max_dim as usize)
        .set_max_height(bounds.max_dim as usize);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().map_err(|_| invalid())?;
    let (w_usize, h_usize) = decoder.dimensions().ok_or_else(invalid)?;
    let width = u32::try_from(w_usize).map_err(|_| invalid())?;
    let height = u32::try_from(h_usize).map_err(|_| invalid())?;
    timings.estimated_peak_bytes = check_dimensions(width, height, bounds)?;

    let input_cs = decoder.input_colorspace().ok_or_else(invalid)?;
    let icc = decoder.icc_profile();
    let profile_meta = color::inspect_profile(icc.as_deref())?;
    let orientation = decoder
        .exif()
        .and_then(|chunk| Orientation::from_exif_chunk(chunk))
        .unwrap_or(Orientation::NoTransforms);

    let is_cmyk_icc = profile_meta.is_some_and(|m| m.color_space == DataColorSpace::Cmyk);
    if is_cmyk_icc {
        if !matches!(input_cs, ColorSpace::CMYK | ColorSpace::YCCK) {
            return Err(invalid());
        }
        decoder.set_options(decoder.options().jpeg_set_out_colorspace(input_cs));
    } else {
        let is_gray = matches!(input_cs, ColorSpace::Luma | ColorSpace::LumaA);
        color::validate_profile_for_image(profile_meta, is_gray)?;
        let out_cs = match input_cs {
            ColorSpace::Luma | ColorSpace::LumaA => input_cs,
            _ => ColorSpace::RGB,
        };
        decoder.set_options(decoder.options().jpeg_set_out_colorspace(out_cs));
    }
    timings.validate_ms = elapsed_ms(validate_start);
    cancel.check()?;

    let decode_start = Instant::now();
    let needed = decoder.output_buffer_size().ok_or_else(invalid)?;
    if scratch.decode_buf.len() < needed {
        scratch.decode_buf.resize(needed, 0);
    }
    decoder
        .decode_into(&mut scratch.decode_buf[..needed])
        .map_err(|_| invalid())?;
    if is_cmyk_icc {
        super::cmyk::convert_raw_in_place(
            &mut scratch.decode_buf[..needed],
            width,
            input_cs,
            cancel,
        )?;
    }
    timings.decode_ms = elapsed_ms(decode_start);
    cancel.check()?;

    let color_start = Instant::now();
    normalize_jpeg_decoded(
        decoder.output_colorspace().ok_or_else(invalid)?,
        is_cmyk_icc,
        icc.as_deref(),
        profile_meta,
        width,
        height,
        needed,
        scratch,
        cancel,
    )?;
    timings.profile_flatten_ms = elapsed_ms(color_start);
    cancel.check()?;

    let orient_start = Instant::now();
    let (out_w, out_h) = super::orient::apply_rgb8_buf(
        &mut scratch.decode_buf,
        &mut scratch.color_buf,
        width,
        height,
        orientation,
        cancel,
    )?;
    timings.orient_ms = elapsed_ms(orient_start);
    Ok((out_w, out_h))
}

#[allow(clippy::too_many_arguments)]
fn normalize_jpeg_decoded(
    out_cs: ColorSpace,
    is_cmyk_icc: bool,
    icc: Option<&[u8]>,
    profile_meta: Option<color::ProfileMeta>,
    width: u32,
    height: u32,
    needed: usize,
    scratch: &mut DecodeScratch,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    if is_cmyk_icc {
        let icc_bytes = icc.ok_or_else(invalid)?;
        return color::transform_cmyk_to_rgb8(
            &mut scratch.decode_buf[..needed],
            icc_bytes,
            width,
            height,
            cancel,
        );
    }
    match out_cs {
        ColorSpace::RGB => {
            if let Some(icc_bytes) = icc {
                color::transform_rgb8_in_place_or_buf(
                    &scratch.decode_buf[..needed],
                    &mut scratch.color_buf,
                    icc_bytes,
                    width,
                    height,
                    cancel,
                )?;
                std::mem::swap(&mut scratch.decode_buf, &mut scratch.color_buf);
            }
        }
        ColorSpace::Luma => {
            color::normalize_luma8(
                &scratch.decode_buf[..needed],
                None,
                icc,
                profile_meta,
                width as usize,
                height as usize,
                &mut scratch.color_buf,
                &mut Vec::new(),
                cancel,
            )?;
            std::mem::swap(&mut scratch.decode_buf, &mut scratch.color_buf);
        }
        ColorSpace::LumaA => {
            let total = width as usize * height as usize;
            let mut luma = Vec::with_capacity(total);
            let mut alpha = Vec::with_capacity(total);
            for &[l, a] in scratch.decode_buf[..needed].as_chunks::<2>().0 {
                luma.push(l);
                alpha.push(a);
            }
            color::normalize_luma8(
                &luma,
                Some(&alpha),
                icc,
                profile_meta,
                width as usize,
                height as usize,
                &mut scratch.color_buf,
                &mut Vec::new(),
                cancel,
            )?;
            std::mem::swap(&mut scratch.decode_buf, &mut scratch.color_buf);
        }
        _ => return Err(invalid()),
    }
    Ok(())
}

fn decode_image_crate(
    bytes: &[u8],
    format: ImageFormat,
    bounds: DecodeBounds,
    scratch: &mut DecodeScratch,
    cancel: &CancellationToken,
    timings: &mut Timings,
    validate_start: Instant,
) -> Result<(u32, u32), MediaError> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(bounds.max_dim);
    limits.max_image_height = Some(bounds.max_dim);
    limits.max_alloc = Some(bounds.max_alloc);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|_| invalid())?;
    let (width, height) = decoder.dimensions();
    timings.estimated_peak_bytes = check_dimensions(width, height, bounds)?;
    let orientation = decoder.orientation().map_err(|_| invalid())?;
    let icc = decoder.icc_profile().map_err(|_| invalid())?;
    let profile_meta = color::inspect_profile(icc.as_deref())?;
    let is_gray = matches!(
        decoder.color_type(),
        ColorType::L8 | ColorType::La8 | ColorType::L16 | ColorType::La16
    );
    color::validate_profile_for_image(profile_meta, is_gray)?;
    timings.validate_ms = elapsed_ms(validate_start);
    cancel.check()?;

    let decode_start = Instant::now();
    let image = DynamicImage::from_decoder(decoder).map_err(|_| invalid())?;
    timings.decode_ms = elapsed_ms(decode_start);
    cancel.check()?;

    let color_start = Instant::now();
    let (w, h) = color::normalize_dynamic_image(
        image,
        icc.as_deref(),
        &mut scratch.decode_buf,
        &mut scratch.color_buf,
        cancel,
    )?;
    timings.profile_flatten_ms = elapsed_ms(color_start);
    cancel.check()?;

    let orient_start = Instant::now();
    let (out_w, out_h) = super::orient::apply_rgb8_buf(
        &mut scratch.decode_buf,
        &mut scratch.color_buf,
        w,
        h,
        orientation,
        cancel,
    )?;
    timings.orient_ms = elapsed_ms(orient_start);
    Ok((out_w, out_h))
}
