use image::{DynamicImage, ImageBuffer, metadata::Orientation};
use tokio_util::sync::CancellationToken;

use super::invalid;
use crate::media::{MediaError, output_store::CheckCancelled};

/// Cache-sized transpose tiles preserve every supplied sample exactly.
/// This avoids the full-frame strided writes of the generic 90-degree rotation.
pub(super) fn apply(
    mut image: DynamicImage,
    orientation: Orientation,
    cancel: &CancellationToken,
) -> Result<DynamicImage, MediaError> {
    let clockwise = matches!(
        orientation,
        Orientation::Rotate90 | Orientation::Rotate90FlipH
    );
    let flip = matches!(
        orientation,
        Orientation::Rotate90FlipH | Orientation::Rotate270FlipH
    );
    if !matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270
            | Orientation::Rotate270FlipH
    ) {
        image.apply_orientation(orientation);
        return Ok(image);
    }
    let (width, height) = (image.width(), image.height());
    let color = image.color_space();
    if width == height
        && let DynamicImage::ImageRgb8(mut buffer) = image
    {
        square_rotate::<u8, 3>(buffer.as_mut(), width as usize, clockwise, flip, cancel)?;
        return Ok(DynamicImage::ImageRgb8(buffer));
    }
    let mut rotated = match image {
        DynamicImage::ImageRgba8(buffer) => DynamicImage::ImageRgba8(
            ImageBuffer::from_raw(
                height,
                width,
                rotate::<u8, 4>(buffer.as_raw(), width, height, clockwise, flip, cancel)?,
            )
            .ok_or_else(invalid)?,
        ),
        DynamicImage::ImageRgba16(buffer) => DynamicImage::ImageRgba16(
            ImageBuffer::from_raw(
                height,
                width,
                rotate::<u16, 4>(buffer.as_raw(), width, height, clockwise, flip, cancel)?,
            )
            .ok_or_else(invalid)?,
        ),
        DynamicImage::ImageRgb8(buffer) => DynamicImage::ImageRgb8(
            ImageBuffer::from_raw(
                height,
                width,
                rotate::<u8, 3>(buffer.as_raw(), width, height, clockwise, flip, cancel)?,
            )
            .ok_or_else(invalid)?,
        ),
        DynamicImage::ImageRgb16(buffer) => DynamicImage::ImageRgb16(
            ImageBuffer::from_raw(
                height,
                width,
                rotate::<u16, 3>(buffer.as_raw(), width, height, clockwise, flip, cancel)?,
            )
            .ok_or_else(invalid)?,
        ),
        mut other => {
            other.apply_orientation(orientation);
            other
        }
    };
    rotated.set_color_space(color).map_err(|_| invalid())?;
    Ok(rotated)
}

/// Square covers transpose in place, retaining the already-touched RGB allocation.
fn square_rotate<T: Copy, const N: usize>(
    raw: &mut [T],
    width: usize,
    clockwise: bool,
    flip: bool,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let pixels = raw.as_chunks_mut::<N>().0;
    for top in (0..width).step_by(32) {
        for left in (top..width).step_by(32) {
            cancel.check()?;
            for y in top..(top + 32).min(width) {
                for x in left..(left + 32).min(width) {
                    if x > y {
                        pixels.swap(y * width + x, x * width + y);
                    }
                }
            }
        }
    }
    match (clockwise, flip) {
        (true, false) => {
            for row in pixels.chunks_exact_mut(width) {
                cancel.check()?;
                row.reverse();
            }
        }
        (false, false) => {
            for y in 0..width / 2 {
                cancel.check()?;
                let (first, second) = pixels.split_at_mut((width - 1 - y) * width);
                first[y * width..(y + 1) * width].swap_with_slice(&mut second[..width]);
            }
        }
        (false, true) => pixels.reverse(),
        (true, true) => {}
    }
    Ok(())
}

fn rotate<T: Copy + Default, const N: usize>(
    source: &[T],
    width: u32,
    height: u32,
    clockwise: bool,
    flip: bool,
    cancel: &CancellationToken,
) -> Result<Vec<T>, MediaError> {
    let (width, height) = (width as usize, height as usize);
    let mut output = vec![T::default(); source.len()];
    let source = source.as_chunks::<N>().0;
    let target = output.as_chunks_mut::<N>().0;
    for top in (0..height).step_by(32) {
        for left in (0..width).step_by(32) {
            cancel.check()?;
            for y in top..(top + 32).min(height) {
                for x in left..(left + 32).min(width) {
                    let dx = if clockwise { height - 1 - y } else { y };
                    let dx = if flip { height - 1 - dx } else { dx };
                    let dy = if clockwise { x } else { width - 1 - x };
                    target[dy * height + dx] = source[y * width + x];
                }
            }
        }
    }
    Ok(output)
}
