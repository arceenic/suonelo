use std::{
    hash::{BuildHasher, RandomState},
    sync::{Arc, LazyLock, Mutex},
};

use image::DynamicImage;
use moxcms::{
    ColorProfile, DataColorSpace, Layout, ParsingOptions, Transform8BitExecutor, TransformOptions,
};
use tokio_util::sync::CancellationToken;

use super::invalid;
use crate::media::{MediaError, output_store::CheckCancelled};

const MAX_CACHED_TRANSFORMS: usize = 16;
const CHUNK_ROWS: usize = 64;

static SRGB_PROFILE: LazyLock<ColorProfile> = LazyLock::new(ColorProfile::new_srgb);
static HASH_STATE: LazyLock<RandomState> = LazyLock::new(RandomState::new);
static TRANSFORM_CACHE: LazyLock<Mutex<Vec<CachedTransform>>> =
    LazyLock::new(|| Mutex::new(Vec::with_capacity(MAX_CACHED_TRANSFORMS)));

struct CachedTransform {
    hash: u64,
    icc: Box<[u8]>,
    src_layout: Layout,
    dst_layout: Layout,
    color_space: DataColorSpace,
    transform: Arc<Transform8BitExecutor>,
}

#[derive(Clone, Copy)]
pub(super) struct ProfileMeta {
    pub color_space: DataColorSpace,
}

fn icc_hash(bytes: &[u8]) -> u64 {
    HASH_STATE.hash_one(bytes)
}

fn parse_profile(icc: &[u8]) -> Result<ColorProfile, MediaError> {
    let profile = ColorProfile::new_from_slice_with_options(
        icc,
        ParsingOptions {
            max_profile_size: 8 * 1024 * 1024,
            max_allowed_clut_size: 10_000_000,
            max_allowed_trc_size: 40_000,
        },
    )
    .map_err(|_| invalid())?;
    if !matches!(
        profile.color_space,
        DataColorSpace::Rgb | DataColorSpace::Gray | DataColorSpace::Cmyk
    ) {
        return Err(invalid());
    }
    Ok(profile)
}

pub(super) fn inspect_profile(icc: Option<&[u8]>) -> Result<Option<ProfileMeta>, MediaError> {
    let Some(icc) = icc else {
        return Ok(None);
    };
    let hash = icc_hash(icc);
    {
        let cache = TRANSFORM_CACHE
            .lock()
            .expect("ICC transform cache lock poisoned");
        if let Some(entry) = cache
            .iter()
            .find(|entry| entry.hash == hash && entry.icc.as_ref() == icc)
        {
            return Ok(Some(ProfileMeta {
                color_space: entry.color_space,
            }));
        }
    }
    let profile = parse_profile(icc)?;
    Ok(Some(ProfileMeta {
        color_space: profile.color_space,
    }))
}

pub(super) fn get_transform(
    icc: &[u8],
    src_layout: Layout,
    dst_layout: Layout,
) -> Result<(DataColorSpace, Arc<Transform8BitExecutor>), MediaError> {
    let hash = icc_hash(icc);
    {
        let mut cache = TRANSFORM_CACHE
            .lock()
            .expect("ICC transform cache lock poisoned");
        if let Some(pos) = cache.iter().position(|entry| {
            entry.hash == hash
                && entry.src_layout == src_layout
                && entry.dst_layout == dst_layout
                && entry.icc.as_ref() == icc
        }) {
            let entry = cache.remove(pos);
            let result = (entry.color_space, Arc::clone(&entry.transform));
            cache.push(entry);
            return Ok(result);
        }
    }
    let profile = parse_profile(icc)?;
    let color_space = profile.color_space;
    let transform = profile
        .create_transform_8bit(
            src_layout,
            &SRGB_PROFILE,
            dst_layout,
            TransformOptions::default(),
        )
        .map_err(|_| invalid())?;
    let mut cache = TRANSFORM_CACHE
        .lock()
        .expect("ICC transform cache lock poisoned");
    if let Some(existing) = cache.iter().find(|entry| {
        entry.hash == hash
            && entry.src_layout == src_layout
            && entry.dst_layout == dst_layout
            && entry.icc.as_ref() == icc
    }) {
        return Ok((existing.color_space, Arc::clone(&existing.transform)));
    }
    if cache.len() >= MAX_CACHED_TRANSFORMS {
        cache.remove(0);
    }
    cache.push(CachedTransform {
        hash,
        icc: icc.into(),
        src_layout,
        dst_layout,
        color_space,
        transform: Arc::clone(&transform),
    });
    Ok((color_space, transform))
}

#[inline(always)]
pub(super) fn mul_div_255(channel: u8, alpha: u8) -> u8 {
    let t = u32::from(channel) * u32::from(alpha) + 128;
    ((t + (t >> 8)) >> 8) as u8
}

#[inline(always)]
pub(super) fn u16_to_u8(sample: u16) -> u8 {
    ((u32::from(sample) + 128) / 257) as u8
}

pub(super) fn validate_profile_for_image(
    meta: Option<ProfileMeta>,
    is_gray_image: bool,
) -> Result<(), MediaError> {
    let Some(meta) = meta else {
        return Ok(());
    };
    match meta.color_space {
        DataColorSpace::Rgb => Ok(()),
        DataColorSpace::Gray if is_gray_image => Ok(()),
        _ => Err(invalid()),
    }
}

pub(super) fn transform_rgb8_in_place_or_buf(
    src_rgb: &[u8],
    dst_rgb: &mut Vec<u8>,
    icc: &[u8],
    width: u32,
    height: u32,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let (color_space, transform) = get_transform(icc, Layout::Rgb, Layout::Rgb)?;
    if color_space != DataColorSpace::Rgb {
        return Err(invalid());
    }
    let row_bytes = width as usize * 3;
    let total = row_bytes * height as usize;
    if dst_rgb.len() < total {
        dst_rgb.resize(total, 0);
    }
    let chunk_bytes = row_bytes * CHUNK_ROWS;
    for (src_chunk, dst_chunk) in src_rgb[..total]
        .chunks(chunk_bytes)
        .zip(dst_rgb[..total].chunks_mut(chunk_bytes))
    {
        cancel.check()?;
        transform
            .transform(src_chunk, dst_chunk)
            .map_err(|_| invalid())?;
    }
    Ok(())
}

pub(super) fn transform_cmyk_to_rgb8(
    cmyk_raw: &mut [u8],
    icc: &[u8],
    width: u32,
    height: u32,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let (color_space, transform) = get_transform(icc, Layout::Rgba, Layout::Rgb)?;
    if color_space != DataColorSpace::Cmyk {
        return Err(invalid());
    }
    let w = width as usize;
    let h = height as usize;
    let mut converted = vec![0_u8; w * 3];
    for row in 0..h {
        cancel.check()?;
        let src_start = row * w * 4;
        let dst_start = row * w * 3;
        transform
            .transform(&cmyk_raw[src_start..src_start + w * 4], &mut converted)
            .map_err(|_| invalid())?;
        cmyk_raw[dst_start..dst_start + w * 3].copy_from_slice(&converted);
    }
    Ok(())
}

pub(super) fn normalize_dynamic_image(
    image: DynamicImage,
    icc: Option<&[u8]>,
    out: &mut Vec<u8>,
    scratch: &mut Vec<u8>,
    cancel: &CancellationToken,
) -> Result<(u32, u32), MediaError> {
    let (width, height) = (image.width(), image.height());
    let is_gray = matches!(
        image,
        DynamicImage::ImageLuma8(_)
            | DynamicImage::ImageLumaA8(_)
            | DynamicImage::ImageLuma16(_)
            | DynamicImage::ImageLumaA16(_)
    );
    let meta = inspect_profile(icc)?;
    validate_profile_for_image(meta, is_gray)?;
    let w = width as usize;
    let h = height as usize;
    let rgb_len = w * h * 3;

    match image {
        DynamicImage::ImageRgb8(img) => {
            let raw = img.into_raw();
            if let Some(icc) = icc {
                transform_rgb8_in_place_or_buf(&raw, out, icc, width, height, cancel)?;
            } else {
                copy_into_buf(&raw[..rgb_len], out);
            }
        }
        DynamicImage::ImageRgba8(img) => {
            let raw = img.into_raw();
            normalize_rgba8(&raw, icc, w, h, out, scratch, cancel)?;
        }
        DynamicImage::ImageRgb16(img) => {
            normalize_rgb16(img.as_raw(), icc, w, h, out, scratch, cancel)?;
        }
        DynamicImage::ImageRgba16(img) => {
            normalize_rgba16(img.as_raw(), icc, w, h, out, scratch, cancel)?;
        }
        DynamicImage::ImageLuma8(img) => {
            normalize_luma8(img.as_raw(), None, icc, meta, w, h, out, scratch, cancel)?;
        }
        DynamicImage::ImageLumaA8(img) => {
            normalize_luma_a8(img.as_raw(), icc, meta, w, h, out, scratch, cancel)?;
        }
        DynamicImage::ImageLuma16(img) => {
            normalize_luma16(img.as_raw(), icc, meta, w, h, out, scratch, cancel)?;
        }
        DynamicImage::ImageLumaA16(img) => {
            normalize_luma_a16(img.as_raw(), icc, meta, w, h, out, scratch, cancel)?;
        }
        other => {
            let raw = other.into_rgba8().into_raw();
            normalize_rgba8(&raw, icc, w, h, out, scratch, cancel)?;
        }
    }
    Ok((width, height))
}

fn copy_into_buf(src: &[u8], out: &mut Vec<u8>) {
    if out.len() < src.len() {
        out.resize(src.len(), 0);
    }
    out[..src.len()].copy_from_slice(src);
}

fn ensure_len(buf: &mut Vec<u8>, needed: usize) -> &mut [u8] {
    if buf.len() < needed {
        buf.resize(needed, 0);
    }
    &mut buf[..needed]
}

fn flatten_rgba_chunk_to_rgb(rgba: &[u8], rgb: &mut [u8]) {
    for (src, dst) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(rgb.as_chunks_mut::<3>().0)
    {
        let a = src[3];
        if a == 255 {
            dst[0] = src[0];
            dst[1] = src[1];
            dst[2] = src[2];
        } else if a == 0 {
            *dst = [0, 0, 0];
        } else {
            dst[0] = mul_div_255(src[0], a);
            dst[1] = mul_div_255(src[1], a);
            dst[2] = mul_div_255(src[2], a);
        }
    }
}

fn normalize_rgba8(
    raw: &[u8],
    icc: Option<&[u8]>,
    w: usize,
    h: usize,
    out: &mut Vec<u8>,
    scratch: &mut Vec<u8>,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let out_slice = ensure_len(out, w * h * 3);
    if let Some(icc) = icc {
        let (cs, transform) = get_transform(icc, Layout::Rgba, Layout::Rgba)?;
        if cs != DataColorSpace::Rgb {
            return Err(invalid());
        }
        let chunk_pixels = w * CHUNK_ROWS;
        let dst_buf = ensure_len(scratch, chunk_pixels * 4);
        for (src_chunk, rgb_chunk) in raw[..w * h * 4]
            .chunks(chunk_pixels * 4)
            .zip(out_slice.chunks_mut(chunk_pixels * 3))
        {
            cancel.check()?;
            let dst = &mut dst_buf[..src_chunk.len()];
            transform.transform(src_chunk, dst).map_err(|_| invalid())?;
            flatten_rgba_chunk_to_rgb(dst, rgb_chunk);
        }
    } else {
        for (src_chunk, rgb_chunk) in raw[..w * h * 4]
            .chunks(w * CHUNK_ROWS * 4)
            .zip(out_slice.chunks_mut(w * CHUNK_ROWS * 3))
        {
            cancel.check()?;
            flatten_rgba_chunk_to_rgb(src_chunk, rgb_chunk);
        }
    }
    Ok(())
}

fn normalize_rgb16(
    raw: &[u16],
    icc: Option<&[u8]>,
    w: usize,
    h: usize,
    out: &mut Vec<u8>,
    scratch: &mut Vec<u8>,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let out_slice = ensure_len(out, w * h * 3);
    let chunk_samples = w * CHUNK_ROWS * 3;
    let transform = if let Some(icc) = icc {
        let (cs, t) = get_transform(icc, Layout::Rgb, Layout::Rgb)?;
        if cs != DataColorSpace::Rgb {
            return Err(invalid());
        }
        Some(t)
    } else {
        None
    };
    let tmp = if transform.is_some() {
        ensure_len(scratch, chunk_samples)
    } else {
        &mut []
    };
    for (src_chunk, dst_chunk) in raw[..w * h * 3]
        .chunks(chunk_samples)
        .zip(out_slice.chunks_mut(chunk_samples))
    {
        cancel.check()?;
        if let Some(transform) = &transform {
            let chunk_tmp = &mut tmp[..src_chunk.len()];
            for (s, d) in src_chunk.iter().zip(chunk_tmp.iter_mut()) {
                *d = u16_to_u8(*s);
            }
            transform
                .transform(chunk_tmp, dst_chunk)
                .map_err(|_| invalid())?;
        } else {
            for (s, d) in src_chunk.iter().zip(dst_chunk.iter_mut()) {
                *d = u16_to_u8(*s);
            }
        }
    }
    Ok(())
}

fn normalize_rgba16(
    raw: &[u16],
    icc: Option<&[u8]>,
    w: usize,
    h: usize,
    out: &mut Vec<u8>,
    scratch: &mut Vec<u8>,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let out_slice = ensure_len(out, w * h * 3);
    let chunk_pixels = w * CHUNK_ROWS;
    if let Some(icc) = icc {
        let (cs, transform) = get_transform(icc, Layout::Rgba, Layout::Rgba)?;
        if cs != DataColorSpace::Rgb {
            return Err(invalid());
        }
        let both = ensure_len(scratch, chunk_pixels * 8);
        let (src_rgba, dst_rgba) = both.split_at_mut(chunk_pixels * 4);
        for (src_chunk, rgb_chunk) in raw[..w * h * 4]
            .chunks(chunk_pixels * 4)
            .zip(out_slice.chunks_mut(chunk_pixels * 3))
        {
            cancel.check()?;
            let s8 = &mut src_rgba[..src_chunk.len()];
            for (s, d) in src_chunk.iter().zip(s8.iter_mut()) {
                *d = u16_to_u8(*s);
            }
            let d8 = &mut dst_rgba[..src_chunk.len()];
            transform.transform(s8, d8).map_err(|_| invalid())?;
            flatten_rgba_chunk_to_rgb(d8, rgb_chunk);
        }
    } else {
        for (src_chunk, rgb_chunk) in raw[..w * h * 4]
            .chunks(chunk_pixels * 4)
            .zip(out_slice.chunks_mut(chunk_pixels * 3))
        {
            cancel.check()?;
            for (src, dst) in src_chunk
                .as_chunks::<4>()
                .0
                .iter()
                .zip(rgb_chunk.as_chunks_mut::<3>().0)
            {
                let a = u16_to_u8(src[3]);
                dst[0] = mul_div_255(u16_to_u8(src[0]), a);
                dst[1] = mul_div_255(u16_to_u8(src[1]), a);
                dst[2] = mul_div_255(u16_to_u8(src[2]), a);
            }
        }
    }
    Ok(())
}

#[inline]
fn matte_rgb_chunk(dst: &mut [u8], alphas: Option<&[u8]>, offset: usize, pixel_count: usize) {
    if let Some(alphas) = alphas {
        let a_chunk = &alphas[offset..offset + pixel_count];
        for (px, &a) in dst.as_chunks_mut::<3>().0.iter_mut().zip(a_chunk) {
            px[0] = mul_div_255(px[0], a);
            px[1] = mul_div_255(px[1], a);
            px[2] = mul_div_255(px[2], a);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn normalize_luma8(
    luma: &[u8],
    alphas: Option<&[u8]>,
    icc: Option<&[u8]>,
    meta: Option<ProfileMeta>,
    w: usize,
    h: usize,
    out: &mut Vec<u8>,
    scratch: &mut Vec<u8>,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let out_slice = ensure_len(out, w * h * 3);
    let chunk_pixels = w * CHUNK_ROWS;
    match (icc, meta.map(|m| m.color_space)) {
        (Some(icc), Some(DataColorSpace::Gray)) => {
            let (_, transform) = get_transform(icc, Layout::Gray, Layout::Rgb)?;
            for (idx, (src, dst)) in luma[..w * h]
                .chunks(chunk_pixels)
                .zip(out_slice.chunks_mut(chunk_pixels * 3))
                .enumerate()
            {
                cancel.check()?;
                transform.transform(src, dst).map_err(|_| invalid())?;
                matte_rgb_chunk(dst, alphas, idx * chunk_pixels, src.len());
            }
        }
        (Some(icc), Some(DataColorSpace::Rgb)) => {
            let (_, transform) = get_transform(icc, Layout::Rgb, Layout::Rgb)?;
            let tmp = ensure_len(scratch, chunk_pixels * 3);
            for (idx, (src, dst)) in luma[..w * h]
                .chunks(chunk_pixels)
                .zip(out_slice.chunks_mut(chunk_pixels * 3))
                .enumerate()
            {
                cancel.check()?;
                let rgb_in = &mut tmp[..src.len() * 3];
                for (&l, px) in src.iter().zip(rgb_in.as_chunks_mut::<3>().0) {
                    *px = [l, l, l];
                }
                transform.transform(rgb_in, dst).map_err(|_| invalid())?;
                matte_rgb_chunk(dst, alphas, idx * chunk_pixels, src.len());
            }
        }
        (None, None) => {
            for (idx, (src, dst)) in luma[..w * h]
                .chunks(chunk_pixels)
                .zip(out_slice.chunks_mut(chunk_pixels * 3))
                .enumerate()
            {
                cancel.check()?;
                if let Some(alphas) = alphas {
                    let a_chunk = &alphas[idx * chunk_pixels..idx * chunk_pixels + src.len()];
                    for ((&l, &a), px) in src.iter().zip(a_chunk).zip(dst.as_chunks_mut::<3>().0) {
                        let v = mul_div_255(l, a);
                        *px = [v, v, v];
                    }
                } else {
                    for (&l, px) in src.iter().zip(dst.as_chunks_mut::<3>().0) {
                        *px = [l, l, l];
                    }
                }
            }
        }
        _ => return Err(invalid()),
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn normalize_luma_a8(
    raw: &[u8],
    icc: Option<&[u8]>,
    meta: Option<ProfileMeta>,
    w: usize,
    h: usize,
    out: &mut Vec<u8>,
    scratch: &mut Vec<u8>,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let total = w * h;
    let mut luma = Vec::with_capacity(total);
    let mut alpha = Vec::with_capacity(total);
    for &[l, a] in raw[..total * 2].as_chunks::<2>().0 {
        luma.push(l);
        alpha.push(a);
    }
    normalize_luma8(&luma, Some(&alpha), icc, meta, w, h, out, scratch, cancel)
}

#[allow(clippy::too_many_arguments)]
fn normalize_luma16(
    raw: &[u16],
    icc: Option<&[u8]>,
    meta: Option<ProfileMeta>,
    w: usize,
    h: usize,
    out: &mut Vec<u8>,
    scratch: &mut Vec<u8>,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let luma: Vec<u8> = raw[..w * h].iter().map(|&s| u16_to_u8(s)).collect();
    normalize_luma8(&luma, None, icc, meta, w, h, out, scratch, cancel)
}

#[allow(clippy::too_many_arguments)]
fn normalize_luma_a16(
    raw: &[u16],
    icc: Option<&[u8]>,
    meta: Option<ProfileMeta>,
    w: usize,
    h: usize,
    out: &mut Vec<u8>,
    scratch: &mut Vec<u8>,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let total = w * h;
    let mut luma = Vec::with_capacity(total);
    let mut alpha = Vec::with_capacity(total);
    for &[l, a] in raw[..total * 2].as_chunks::<2>().0 {
        luma.push(u16_to_u8(l));
        alpha.push(u16_to_u8(a));
    }
    normalize_luma8(&luma, Some(&alpha), icc, meta, w, h, out, scratch, cancel)
}
