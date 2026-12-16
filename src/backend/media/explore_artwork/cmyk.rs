use tokio_util::sync::CancellationToken;
use zune_core::colorspace::ColorSpace;

use super::invalid;
use crate::media::{MediaError, output_store::CheckCancelled};

/// Adobe JPEG CMYK/YCCK values are stored inverted; YCCK encodes YCbCr for CMY + inverted K.
pub(super) fn convert_raw_in_place(
    pixels: &mut [u8],
    width: u32,
    color: ColorSpace,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let row_bytes = width as usize * 4;
    if row_bytes == 0 || !pixels.len().is_multiple_of(row_bytes) {
        return Err(invalid());
    }
    if color == ColorSpace::YCCK {
        for row in pixels.chunks_exact_mut(row_bytes) {
            cancel.check()?;
            for pixel in row.as_chunks_mut::<4>().0 {
                let y = i32::from(pixel[0]) << 16;
                let cb = i32::from(pixel[1]) - 128;
                let cr = i32::from(pixel[2]) - 128;
                pixel[0] = ((y + 91_881 * cr + 32_768) >> 16).clamp(0, 255) as u8;
                pixel[1] = ((y - 22_553 * cb - 46_802 * cr + 32_768) >> 16).clamp(0, 255) as u8;
                pixel[2] = ((y + 116_130 * cb + 32_768) >> 16).clamp(0, 255) as u8;
                pixel[3] ^= 0xff;
            }
        }
    } else if color == ColorSpace::CMYK {
        for row in pixels.chunks_exact_mut(row_bytes) {
            cancel.check()?;
            for byte in row.iter_mut() {
                *byte ^= 0xff;
            }
        }
    } else {
        return Err(invalid());
    }
    Ok(())
}
