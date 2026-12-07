use image::{DynamicImage, RgbaImage};
use tokio_util::sync::CancellationToken;
use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
use zune_jpeg::JpegDecoder;

use super::invalid;
use crate::media::{MediaError, output_store::CheckCancelled};

/// image's JPEG adapter converts CMYK to RGB before exposing pixels, losing the ICC
/// input channels. Use its same pinned decoder in raw four-channel mode for ICC CMYK.
pub(super) fn decode(
    bytes: &[u8],
    width: u32,
    height: u32,
    cancel: &CancellationToken,
) -> Result<DynamicImage, MediaError> {
    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(width as usize)
        .set_max_height(height as usize);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().map_err(|_| invalid())?;
    let color = decoder.input_colorspace().ok_or_else(invalid)?;
    if !matches!(color, ColorSpace::CMYK | ColorSpace::YCCK) {
        return Err(invalid());
    }
    decoder.set_options(decoder.options().jpeg_set_out_colorspace(color));
    cancel.check()?;
    let mut pixels = decoder.decode().map_err(|_| invalid())?;
    cancel.check()?;
    for row in pixels.chunks_exact_mut(width as usize * 4) {
        cancel.check()?;
        for pixel in row.as_chunks_mut::<4>().0 {
            if color == ColorSpace::YCCK {
                // JPEG YCCK stores YCbCr for the ink triplet; K is Adobe-inverted.
                let y = f32::from(pixel[0]);
                let cb = f32::from(pixel[1]) - 128.0;
                let cr = f32::from(pixel[2]) - 128.0;
                pixel[0] = (y + 1.402 * cr).round().clamp(0.0, 255.0) as u8;
                pixel[1] = (y - 0.344136 * cb - 0.714136 * cr)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                pixel[2] = (y + 1.772 * cb).round().clamp(0.0, 255.0) as u8;
                pixel[3] = 255 - pixel[3];
            } else {
                for channel in pixel {
                    *channel = 255 - *channel;
                }
            }
        }
    }
    Ok(DynamicImage::ImageRgba8(
        RgbaImage::from_raw(width, height, pixels).ok_or_else(invalid)?,
    ))
}
