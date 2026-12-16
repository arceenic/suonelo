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
    let w = usize::try_from(width).map_err(|_| codec_error())?;
    let h = usize::try_from(height).map_err(|_| codec_error())?;
    let stride = w.checked_mul(3).ok_or_else(codec_error)?;
    let expected = stride.checked_mul(h).ok_or_else(codec_error)?;
    if width == 0 || height == 0 || rgb.len() != expected {
        return Err(codec_error());
    }
    let mut encoder = config
        .encode_from_bytes(width, height, PixelLayout::Rgb8Srgb)
        .map_err(|_| codec_error())?;
    for row in (0..h).step_by(16) {
        cancel.check()?;
        let rows = (h - row).min(16);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_rejects_zero_or_overflow_dimensions_and_mismatched_buffers() {
        let cancel = CancellationToken::new();
        let cfg = explore_preset(
            Quality::ApproxButteraugli(EXPLORE_BUTTERAUGLI_DISTANCE),
            ChromaSubsampling::Quarter,
        );
        assert!(encode(&[], (0, 10), cfg.clone(), &cancel).is_err());
        assert!(encode(&[], (10, 0), cfg.clone(), &cancel).is_err());
        assert!(encode(&[0_u8; 3], (u32::MAX, u32::MAX), cfg.clone(), &cancel).is_err());
        assert!(encode(&[0_u8; 6], (2, 2), cfg.clone(), &cancel).is_err());

        let rgb = vec![128_u8; 4 * 4 * 3];
        let jpeg = encode(&rgb, (4, 4), cfg, &cancel).unwrap();
        assert!(jpeg.starts_with(&[0xff, 0xd8, 0xff]));
    }
}
