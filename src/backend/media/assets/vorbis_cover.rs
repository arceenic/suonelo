use std::{
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};

use fast_image_resize::{
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
    images::{Image, ImageRef},
};
use image::RgbImage;
use jpegli::encoder::{ChromaSubsampling, EncoderConfig};
use tokio_util::sync::CancellationToken;

use super::super::{
    Media, MediaError, blocking, cancellable, explore_artwork, jpeg_rows,
    output_store::{CheckCancelled, Stage},
};

pub(in crate::media) const MAX_VORBIS_PICTURE_BLOCK: usize = (1 << 24) - 1;
const EMBED_TARGET_MAX_BYTES: usize = 16_773_120;
const MAX_SOURCE_BYTES: usize = 128 * 1024 * 1024;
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

pub(in crate::media) fn vorbis_picture_block_len(
    mime_type: &str,
    description: &str,
    image_bytes_len: usize,
) -> usize {
    32_usize
        .saturating_add(mime_type.len())
        .saturating_add(description.len())
        .saturating_add(image_bytes_len)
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
        media
            .processing
            .acquire()
            .await
            .map_err(|_| MediaError::cancelled())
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

fn decode_bounded_rgb(source: &Path, cancel: &CancellationToken) -> Result<RgbImage, MediaError> {
    cancel.check()?;
    let file = File::open(source).map_err(|error| {
        if error.kind() == std::io::ErrorKind::StorageFull {
            MediaError::disk(error).at_path(source)
        } else {
            embed_error()
        }
    })?;
    let len = file.metadata().map_err(|_| embed_error())?.len();
    if len == 0 || len > MAX_SOURCE_BYTES as u64 {
        return Err(embed_error());
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(MAX_SOURCE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| embed_error())?;
    explore_artwork::decode_for_embed(
        &bytes,
        MAX_SOURCE_BYTES,
        MAX_IMAGE_PIXELS,
        MAX_DECODE_ALLOC_BYTES,
        cancel,
    )
    .map_err(|error| {
        if error.code == "cancelled" {
            error
        } else {
            embed_error()
        }
    })
}

fn fits_vorbis_budget(jpeg: &[u8]) -> bool {
    jpeg.len() <= EMBED_TARGET_MAX_BYTES
        && vorbis_picture_block_len("image/jpeg", "", jpeg.len()) <= MAX_VORBIS_PICTURE_BLOCK
}

fn encode_rung(
    rgb: &[u8],
    dimensions: (u32, u32),
    quality: f32,
    subsampling: ChromaSubsampling,
    cancel: &CancellationToken,
) -> Result<Option<Vec<u8>>, MediaError> {
    let fast = encode_jpegli(rgb, dimensions, quality, subsampling, false, cancel)?;
    if fits_vorbis_budget(&fast) {
        return Ok(Some(fast));
    }
    if fast.len() <= EMBED_TARGET_MAX_BYTES * 105 / 100 {
        let progressive = encode_jpegli(rgb, dimensions, quality, subsampling, true, cancel)?;
        if fits_vorbis_budget(&progressive) {
            return Ok(Some(progressive));
        }
    }
    Ok(None)
}

fn compress_to_budget(rgb: &RgbImage, cancel: &CancellationToken) -> Result<Vec<u8>, MediaError> {
    let dims = rgb.dimensions();
    let mut idx = 0;
    while idx < QUALITY_LADDER.len() {
        let (quality, subsampling) = QUALITY_LADDER[idx];
        let fast = encode_jpegli(rgb.as_raw(), dims, quality, subsampling, false, cancel)?;
        if fits_vorbis_budget(&fast) {
            return Ok(fast);
        }
        if fast.len() <= EMBED_TARGET_MAX_BYTES * 105 / 100 {
            let prog = encode_jpegli(rgb.as_raw(), dims, quality, subsampling, true, cancel)?;
            if fits_vorbis_budget(&prog) {
                return Ok(prog);
            }
        }
        if idx + 1 >= QUALITY_LADDER.len() {
            break;
        }
        // Size-guided step selection: skip intermediate steps when far above budget.
        let step = if (idx == 0 && fast.len() > EMBED_TARGET_MAX_BYTES * 2)
            || (idx > 0 && fast.len() > EMBED_TARGET_MAX_BYTES * 5 / 4)
        {
            2
        } else {
            1
        };
        idx = (idx + step).min(QUALITY_LADDER.len() - 1);
    }

    let (orig_w, orig_h) = dims;
    let source =
        ImageRef::new(orig_w, orig_h, rgb.as_raw(), PixelType::U8x3).map_err(|_| embed_error())?;
    let mut resizer = Resizer::new();
    let mut scratch = Vec::new();
    let resize_options =
        ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    for step in 1..=MAX_DOWNSCALE_STEPS {
        cancel.check()?;
        let scale = 0.85_f64.powi(step);
        let new_w = (f64::from(orig_w) * scale).round().max(1.0) as u32;
        let new_h = (f64::from(orig_h) * scale).round().max(1.0) as u32;
        let needed = new_w as usize * new_h as usize * 3;
        if scratch.len() < needed {
            scratch.resize(needed, 0);
        }
        let mut destination =
            Image::from_slice_u8(new_w, new_h, &mut scratch[..needed], PixelType::U8x3)
                .map_err(|_| embed_error())?;
        resizer
            .resize(&source, &mut destination, &resize_options)
            .map_err(|_| embed_error())?;
        if let Some(jpeg) = encode_rung(
            &scratch[..needed],
            (new_w, new_h),
            85.0,
            ChromaSubsampling::Quarter,
            cancel,
        )? {
            return Ok(jpeg);
        }
        if new_w == 1 && new_h == 1 {
            break;
        }
    }
    Err(embed_error())
}

fn encode_jpegli(
    rgb: &[u8],
    dimensions: (u32, u32),
    quality: f32,
    subsampling: ChromaSubsampling,
    progressive: bool,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, MediaError> {
    let config = EncoderConfig::new(quality, subsampling)
        .progressive(progressive)
        .optimize_huffman(!progressive)
        .sharp_yuv(false);
    jpeg_rows::encode(rgb, dimensions, config, cancel).map_err(|error| {
        if error.code == "cancelled" {
            error
        } else {
            embed_error()
        }
    })
}

fn embed_error() -> MediaError {
    MediaError::new(
        "artwork_embed",
        "The cover was saved beside the audio but could not be compressed for FLAC embedding.",
        false,
    )
}
