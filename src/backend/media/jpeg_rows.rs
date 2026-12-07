use jpegli::encoder::{ChromaSubsampling, EncoderConfig, PixelLayout, Quality, Unstoppable};
use tokio_util::sync::CancellationToken;

use super::{MediaError, output_store::CheckCancelled};

/// Both cache and embedded covers share stride/cancellation, but keep independent presets.
pub(crate) fn encode(
    rgb: &[u8],
    dimensions: (u32, u32),
    config: EncoderConfig,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, MediaError> {
    cancel.check()?;
    let (width, height) = dimensions;
    let stride = width as usize * 3;
    if rgb.len() != stride * height as usize {
        return Err(codec_error());
    }
    let mut encoder = config
        .encode_from_bytes(width, height, PixelLayout::Rgb8Srgb)
        .map_err(|_| codec_error())?;
    for row in (0..height as usize).step_by(16) {
        cancel.check()?;
        let rows = (height as usize - row).min(16);
        encoder
            .push(
                &rgb[row * stride..(row + rows) * stride],
                rows,
                stride,
                Unstoppable,
            )
            .map_err(|_| codec_error())?;
    }
    cancel.check()?;
    let jpeg = encoder.finish().map_err(|_| codec_error())?;
    cancel.check()?;
    Ok(jpeg)
}

pub(crate) const EXPLORE_BUTTERAUGLI_DISTANCE: f32 = 1.50;

/// Explore cache preset: Butteraugli `-d 1.50`, progressive level `0` (baseline sequential),
/// and balanced effort (optimized Huffman tables without ~3x slower SharpYUV).
pub(crate) fn explore_preset(
    quality: impl Into<Quality>,
    subsampling: ChromaSubsampling,
) -> EncoderConfig {
    EncoderConfig::new(quality, subsampling)
        .progressive(false)
        .optimize_huffman(true)
        .sharp_yuv(false)
}

fn codec_error() -> MediaError {
    MediaError::new("artwork_encode", "The artwork could not be encoded.", false)
}
