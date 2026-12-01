use std::{fs::{self, File}, io::{BufReader, Read, Write}, path::Path};

use image::{DynamicImage, ImageReader, Limits, RgbImage, imageops::FilterType};
use jpegli::encoder::{ChromaSubsampling, EncoderConfig, PixelLayout, Unstoppable};
use tokio_util::sync::CancellationToken;

use super::super::{Media, MediaError, blocking, cancellable, output_store::{CheckCancelled, Stage}};

pub(in crate::media) const MAX_VORBIS_PICTURE_BLOCK: usize = (1 << 24) - 1;
const EMBED_TARGET_MAX_BYTES: usize = 16_773_120;
const MAX_IMAGE_PIXELS: u64 = 100_000_000;
const MAX_DECODE_ALLOC_BYTES: u64 = 300 * 1024 * 1024;
const MAX_DOWNSCALE_STEPS: i32 = 12;
const QUALITY_LADDER: [(f32, ChromaSubsampling); 5] = [
    (95.0, ChromaSubsampling::None),
    (90.0, ChromaSubsampling::Quarter),
    (85.0, ChromaSubsampling::Quarter),
    (80.0, ChromaSubsampling::Quarter),
    (75.0, ChromaSubsampling::Quarter),
];

pub(in crate::media) fn vorbis_picture_block_len(mime_type: &str, description: &str, image_bytes_len: usize) -> usize {
    32_usize.saturating_add(mime_type.len()).saturating_add(description.len()).saturating_add(image_bytes_len)
}

pub(super) fn needs_vorbis_compression(path: &Path) -> Result<bool, MediaError> {
    let mut file = File::open(path).map_err(MediaError::disk)?;
    let Ok(image_len) = usize::try_from(file.metadata().map_err(MediaError::disk)?.len()) else {
        return Ok(true);
    };
    let mut head = [0_u8; 16];
    let n = file.read(&mut head).map_err(MediaError::disk)?;
    Ok(vorbis_picture_block_len(sniff_mime(&head[..n]), "", image_len) > MAX_VORBIS_PICTURE_BLOCK)
}

fn sniff_mime(head: &[u8]) -> &'static str {
    if head.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        "image/png"
    } else if head.starts_with(&[0xff, 0xd8]) {
        "image/jpeg"
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        "image/gif"
    } else if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        "image/jpeg"
    }
}

pub(super) async fn compress_for_vorbis_embed(
    media: &Media,
    source: &Path,
    staging_dir: &Path,
    cancel: &CancellationToken,
) -> Result<Stage, MediaError> {
    cancel.check()?;
    let _permit = cancellable(cancel, async {
        media.processing.acquire().await.map_err(|_| MediaError::cancelled())
    })
    .await?;
    let stage = media.store.stage(staging_dir, ".jpg").await?;
    let (source, target, cancel) = (source.to_owned(), stage.path().to_owned(), cancel.clone());
    match blocking(move || decode_and_compress(&source, &target, &cancel)).await {
        Ok(()) => Ok(stage),
        Err(error) => {
            media.store.discard(stage).await;
            Err(error)
        }
    }
}

fn decode_and_compress(
    source: &Path,
    target: &Path,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let rgb = decode_bounded_rgb(source, cancel)?;
    let jpeg = compress_to_budget(&rgb, cancel)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(target)
        .map_err(|error| MediaError::disk(error).at_path(target))?;
    file.write_all(&jpeg)
        .and_then(|()| file.flush())
        .map_err(|error| MediaError::disk(error).at_path(target))
}

fn open_limited_reader(source: &Path, limits: Limits) -> Result<ImageReader<BufReader<File>>, MediaError> {
    let mut reader = ImageReader::open(source).map_err(|_| embed_error())?.with_guessed_format().map_err(|_| embed_error())?;
    reader.limits(limits);
    Ok(reader)
}

fn decode_bounded_rgb(source: &Path, cancel: &CancellationToken) -> Result<RgbImage, MediaError> {
    cancel.check()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    let (width, height) = open_limited_reader(source, limits.clone())?.into_dimensions().map_err(|_| embed_error())?;
    if width == 0 || height == 0 || u64::from(width).saturating_mul(u64::from(height)) > MAX_IMAGE_PIXELS {
        return Err(embed_error());
    }
    cancel.check()?;
    let image = open_limited_reader(source, limits)?.decode().map_err(|_| embed_error())?;
    cancel.check()?;
    Ok(flatten_to_rgb(image))
}

fn flatten_to_rgb(image: DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.into_rgb8();
    }
    let (width, height) = (image.width(), image.height());
    let rgba = image.into_rgba8();
    let mut rgb = Vec::with_capacity((width as usize) * (height as usize) * 3);
    for [r, g, b, a] in rgba.pixels().map(|pixel| pixel.0) {
        if a == u8::MAX {
            rgb.extend_from_slice(&[r, g, b]);
        } else if a == 0 {
            rgb.extend_from_slice(&[0, 0, 0]);
        } else {
            let alpha = u16::from(a);
            rgb.push(((u16::from(r) * alpha + 127) / 255) as u8);
            rgb.push(((u16::from(g) * alpha + 127) / 255) as u8);
            rgb.push(((u16::from(b) * alpha + 127) / 255) as u8);
        }
    }
    RgbImage::from_raw(width, height, rgb).expect("RGB buffer matches RGBA dimensions")
}

fn compress_to_budget(rgb: &RgbImage, cancel: &CancellationToken) -> Result<Vec<u8>, MediaError> {
    let mut idx = 0;
    while idx < QUALITY_LADDER.len() {
        let (quality, subsampling) = QUALITY_LADDER[idx];
        let jpeg = encode_jpegli_progressive(rgb, quality, subsampling, cancel)?;
        if jpeg.len() <= EMBED_TARGET_MAX_BYTES
            && vorbis_picture_block_len("image/jpeg", "", jpeg.len()) <= MAX_VORBIS_PICTURE_BLOCK
        {
            return Ok(jpeg);
        }
        if idx + 1 >= QUALITY_LADDER.len() {
            break;
        }
        // Size-guided step selection: skip intermediate steps when far above budget.
        let step = if (idx == 0 && jpeg.len() > EMBED_TARGET_MAX_BYTES * 2)
            || (idx > 0 && jpeg.len() > EMBED_TARGET_MAX_BYTES * 5 / 4)
        {
            2
        } else {
            1
        };
        idx = (idx + step).min(QUALITY_LADDER.len() - 1);
    }
    let (orig_w, orig_h) = rgb.dimensions();
    for step in 1..=MAX_DOWNSCALE_STEPS {
        cancel.check()?;
        let scale = 0.85_f64.powi(step);
        let new_w = (f64::from(orig_w) * scale).round().max(1.0) as u32;
        let new_h = (f64::from(orig_h) * scale).round().max(1.0) as u32;
        let resized = image::imageops::resize(rgb, new_w, new_h, FilterType::Lanczos3);
        let jpeg = encode_jpegli_progressive(&resized, 85.0, ChromaSubsampling::Quarter, cancel)?;
        if vorbis_picture_block_len("image/jpeg", "", jpeg.len()) <= MAX_VORBIS_PICTURE_BLOCK {
            return Ok(jpeg);
        }
        if new_w == 1 && new_h == 1 {
            break;
        }
    }
    Err(embed_error())
}

fn encode_jpegli_progressive(
    rgb: &RgbImage,
    quality: f32,
    subsampling: ChromaSubsampling,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, MediaError> {
    cancel.check()?;
    let (width, height) = rgb.dimensions();
    let mut encoder = EncoderConfig::new(quality, subsampling)
        .progressive(true)
        .encode_from_bytes(width, height, PixelLayout::Rgb8Srgb)
        .map_err(|_| embed_error())?;
    let raw = rgb.as_raw();
    let row_bytes = width as usize * 3;
    // jpegli 0.8 re-exports Stop/Unstoppable without enough::StopReason, so check cancel per 16-row strip.
    const STRIP_ROWS: usize = 16;
    let total_rows = height as usize;
    for row in (0..total_rows).step_by(STRIP_ROWS) {
        cancel.check()?;
        let chunk_rows = (total_rows - row).min(STRIP_ROWS);
        let start = row * row_bytes;
        encoder
            .push(&raw[start..start + chunk_rows * row_bytes], chunk_rows, row_bytes, Unstoppable)
            .map_err(|_| embed_error())?;
    }
    cancel.check()?;
    let jpeg = encoder.finish().map_err(|_| embed_error())?;
    cancel.check()?;
    Ok(jpeg)
}

fn embed_error() -> MediaError {
    MediaError::new(
        "artwork_embed",
        "The cover was saved beside the audio but could not be compressed for FLAC embedding.",
        false,
    )
}
