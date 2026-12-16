use image::metadata::Orientation;
use tokio_util::sync::CancellationToken;

use super::invalid;
use crate::media::{MediaError, output_store::CheckCancelled};

const TILE: usize = 32;

#[cfg(test)]
pub(super) fn apply(
    mut image: image::DynamicImage,
    orientation: Orientation,
    cancel: &CancellationToken,
) -> Result<image::DynamicImage, MediaError> {
    use image::{DynamicImage, ImageBuffer};

    if !is_transposing(orientation) {
        image.apply_orientation(orientation);
        return Ok(image);
    }
    let (clockwise, flip) = orientation_flags(orientation);
    let (width, height) = (image.width(), image.height());
    let color = image.color_space();
    if width == height {
        match &mut image {
            DynamicImage::ImageRgb8(buffer) => {
                square_rotate::<u8, 3>(buffer.as_mut(), width as usize, clockwise, flip, cancel)?;
                return Ok(image);
            }
            DynamicImage::ImageRgba8(buffer) => {
                square_rotate::<u8, 4>(buffer.as_mut(), width as usize, clockwise, flip, cancel)?;
                return Ok(image);
            }
            DynamicImage::ImageRgb16(buffer) => {
                square_rotate::<u16, 3>(buffer.as_mut(), width as usize, clockwise, flip, cancel)?;
                return Ok(image);
            }
            DynamicImage::ImageRgba16(buffer) => {
                square_rotate::<u16, 4>(buffer.as_mut(), width as usize, clockwise, flip, cancel)?;
                return Ok(image);
            }
            _ => {}
        }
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

pub(super) fn apply_rgb8_buf(
    buf: &mut Vec<u8>,
    scratch: &mut Vec<u8>,
    width: u32,
    height: u32,
    orientation: Orientation,
    cancel: &CancellationToken,
) -> Result<(u32, u32), MediaError> {
    let total = width as usize * height as usize * 3;
    if buf.len() < total {
        return Err(invalid());
    }
    if !is_transposing(orientation) {
        apply_non_transposing_rgb8(
            &mut buf[..total],
            width as usize,
            height as usize,
            orientation,
            cancel,
        )?;
        return Ok((width, height));
    }
    let (clockwise, flip) = orientation_flags(orientation);
    if width == height {
        square_rotate::<u8, 3>(&mut buf[..total], width as usize, clockwise, flip, cancel)?;
        return Ok((width, height));
    }
    if scratch.len() < total {
        scratch.resize(total, 0);
    }
    rotate_into::<u8, 3>(
        &buf[..total],
        &mut scratch[..total],
        width as usize,
        height as usize,
        clockwise,
        flip,
        cancel,
    )?;
    std::mem::swap(buf, scratch);
    Ok((height, width))
}

fn is_transposing(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270
            | Orientation::Rotate270FlipH
    )
}

fn orientation_flags(orientation: Orientation) -> (bool, bool) {
    let clockwise = matches!(
        orientation,
        Orientation::Rotate90 | Orientation::Rotate90FlipH
    );
    let flip = matches!(
        orientation,
        Orientation::Rotate90FlipH | Orientation::Rotate270FlipH
    );
    (clockwise, flip)
}

fn apply_non_transposing_rgb8(
    raw: &mut [u8],
    width: usize,
    height: usize,
    orientation: Orientation,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let pixels = raw.as_chunks_mut::<3>().0;
    match orientation {
        Orientation::NoTransforms => {}
        Orientation::FlipHorizontal => {
            for row in pixels.chunks_exact_mut(width) {
                cancel.check()?;
                row.reverse();
            }
        }
        Orientation::Rotate180 => {
            cancel.check()?;
            pixels.reverse();
        }
        Orientation::FlipVertical => {
            for y in 0..height / 2 {
                cancel.check()?;
                let (top, bottom) = pixels.split_at_mut((height - 1 - y) * width);
                top[y * width..(y + 1) * width].swap_with_slice(&mut bottom[..width]);
            }
        }
        _ => {}
    }
    Ok(())
}

fn load_tile<T: Copy, const N: usize>(
    pixels: &[[T; N]],
    stride: usize,
    row0: usize,
    col0: usize,
    rows: usize,
    cols: usize,
    tile: &mut [[T; N]; TILE * TILE],
) {
    for r in 0..rows {
        let src_start = (row0 + r) * stride + col0;
        tile[r * cols..(r + 1) * cols].copy_from_slice(&pixels[src_start..src_start + cols]);
    }
}

fn store_tile<T: Copy, const N: usize>(
    pixels: &mut [[T; N]],
    stride: usize,
    row0: usize,
    col0: usize,
    rows: usize,
    cols: usize,
    tile: &[[T; N]; TILE * TILE],
) {
    for r in 0..rows {
        let dst_start = (row0 + r) * stride + col0;
        pixels[dst_start..dst_start + cols].copy_from_slice(&tile[r * cols..(r + 1) * cols]);
    }
}

fn tile_rotate_cw<T: Copy, const N: usize>(
    src: &[[T; N]; TILE * TILE],
    dst: &mut [[T; N]; TILE * TILE],
    src_rows: usize,
    src_cols: usize,
) {
    for r_out in 0..src_cols {
        let out_base = r_out * src_rows;
        for c_out in 0..src_rows {
            dst[out_base + c_out] = src[(src_rows - 1 - c_out) * src_cols + r_out];
        }
    }
}

fn tile_rotate_ccw<T: Copy, const N: usize>(
    src: &[[T; N]; TILE * TILE],
    dst: &mut [[T; N]; TILE * TILE],
    src_rows: usize,
    src_cols: usize,
) {
    for r_out in 0..src_cols {
        let out_base = r_out * src_rows;
        for c_out in 0..src_rows {
            dst[out_base + c_out] = src[c_out * src_cols + (src_cols - 1 - r_out)];
        }
    }
}

fn tile_transpose<T: Copy, const N: usize>(
    src: &[[T; N]; TILE * TILE],
    dst: &mut [[T; N]; TILE * TILE],
    src_rows: usize,
    src_cols: usize,
) {
    for r_out in 0..src_cols {
        let out_base = r_out * src_rows;
        for c_out in 0..src_rows {
            dst[out_base + c_out] = src[c_out * src_cols + r_out];
        }
    }
}

fn tile_anti_transpose<T: Copy, const N: usize>(
    src: &[[T; N]; TILE * TILE],
    dst: &mut [[T; N]; TILE * TILE],
    src_rows: usize,
    src_cols: usize,
) {
    for r_out in 0..src_cols {
        let out_base = r_out * src_rows;
        for c_out in 0..src_rows {
            dst[out_base + c_out] = src[(src_rows - 1 - c_out) * src_cols + (src_cols - 1 - r_out)];
        }
    }
}

/// Square covers rotate in place via single-pass L1 cache-tiled 4-cycles / transposes.
fn square_rotate<T: Copy + Default, const N: usize>(
    raw: &mut [T],
    width: usize,
    clockwise: bool,
    flip: bool,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let pixels = raw.as_chunks_mut::<N>().0;
    match (clockwise, flip) {
        (true, false) | (false, false) => square_rotate_90_270(pixels, width, clockwise, cancel),
        (true, true) => square_transpose(pixels, width, cancel),
        (false, true) => square_anti_transpose(pixels, width, cancel),
    }
}

fn square_rotate_90_270<T: Copy + Default, const N: usize>(
    pixels: &mut [[T; N]],
    width: usize,
    clockwise: bool,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let half_h = width / 2;
    let half_w = width.div_ceil(2);
    let mut saved = [[T::default(); N]; TILE * TILE];
    let mut src = [[T::default(); N]; TILE * TILE];
    let mut dst = [[T::default(); N]; TILE * TILE];
    for top in (0..half_h).step_by(TILE) {
        cancel.check()?;
        let bh = (top + TILE).min(half_h) - top;
        for left in (0..half_w).step_by(TILE) {
            let bw = (left + TILE).min(half_w) - left;
            let (row0, col0) = (top, left);
            let (row1, col1) = (left, width - top - bh);
            let (row2, col2) = (width - top - bh, width - left - bw);
            let (row3, col3) = (width - left - bw, top);
            load_tile(pixels, width, row0, col0, bh, bw, &mut saved);
            if clockwise {
                load_tile(pixels, width, row3, col3, bw, bh, &mut src);
                tile_rotate_cw(&src, &mut dst, bw, bh);
                store_tile(pixels, width, row0, col0, bh, bw, &dst);

                load_tile(pixels, width, row2, col2, bh, bw, &mut src);
                tile_rotate_cw(&src, &mut dst, bh, bw);
                store_tile(pixels, width, row3, col3, bw, bh, &dst);

                load_tile(pixels, width, row1, col1, bw, bh, &mut src);
                tile_rotate_cw(&src, &mut dst, bw, bh);
                store_tile(pixels, width, row2, col2, bh, bw, &dst);

                tile_rotate_cw(&saved, &mut dst, bh, bw);
                store_tile(pixels, width, row1, col1, bw, bh, &dst);
            } else {
                load_tile(pixels, width, row1, col1, bw, bh, &mut src);
                tile_rotate_ccw(&src, &mut dst, bw, bh);
                store_tile(pixels, width, row0, col0, bh, bw, &dst);

                load_tile(pixels, width, row2, col2, bh, bw, &mut src);
                tile_rotate_ccw(&src, &mut dst, bh, bw);
                store_tile(pixels, width, row1, col1, bw, bh, &dst);

                load_tile(pixels, width, row3, col3, bw, bh, &mut src);
                tile_rotate_ccw(&src, &mut dst, bw, bh);
                store_tile(pixels, width, row2, col2, bh, bw, &dst);

                tile_rotate_ccw(&saved, &mut dst, bh, bw);
                store_tile(pixels, width, row3, col3, bw, bh, &dst);
            }
        }
    }
    Ok(())
}

fn square_transpose<T: Copy + Default, const N: usize>(
    pixels: &mut [[T; N]],
    width: usize,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let mut saved = [[T::default(); N]; TILE * TILE];
    let mut src = [[T::default(); N]; TILE * TILE];
    let mut dst = [[T::default(); N]; TILE * TILE];
    for top in (0..width).step_by(TILE) {
        cancel.check()?;
        let bh = (top + TILE).min(width) - top;
        for left in (top..width).step_by(TILE) {
            let bw = (left + TILE).min(width) - left;
            if top == left {
                load_tile(pixels, width, top, left, bh, bw, &mut src);
                tile_transpose(&src, &mut dst, bh, bw);
                store_tile(pixels, width, top, left, bw, bh, &dst);
            } else {
                load_tile(pixels, width, top, left, bh, bw, &mut saved);
                load_tile(pixels, width, left, top, bw, bh, &mut src);
                tile_transpose(&src, &mut dst, bw, bh);
                store_tile(pixels, width, top, left, bh, bw, &dst);
                tile_transpose(&saved, &mut dst, bh, bw);
                store_tile(pixels, width, left, top, bw, bh, &dst);
            }
        }
    }
    Ok(())
}

fn square_anti_transpose<T: Copy + Default, const N: usize>(
    pixels: &mut [[T; N]],
    width: usize,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let mut saved = [[T::default(); N]; TILE * TILE];
    let mut src = [[T::default(); N]; TILE * TILE];
    let mut dst = [[T::default(); N]; TILE * TILE];
    for top in (0..width).step_by(TILE) {
        cancel.check()?;
        let bh = (top + TILE).min(width) - top;
        for left in (0..width).step_by(TILE) {
            if top + left >= width {
                break;
            }
            let bw = (left + TILE).min(width) - left;
            let row_r = width - left - bw;
            let col_r = width - top - bh;
            if top + bh + left + bw <= width {
                load_tile(pixels, width, top, left, bh, bw, &mut saved);
                load_tile(pixels, width, row_r, col_r, bw, bh, &mut src);
                tile_anti_transpose(&src, &mut dst, bw, bh);
                store_tile(pixels, width, top, left, bh, bw, &dst);
                tile_anti_transpose(&saved, &mut dst, bh, bw);
                store_tile(pixels, width, row_r, col_r, bw, bh, &dst);
            } else if top == row_r && left == col_r {
                load_tile(pixels, width, top, left, bh, bw, &mut src);
                tile_anti_transpose(&src, &mut dst, bh, bw);
                store_tile(pixels, width, top, left, bw, bh, &dst);
            } else {
                for y in top..top + bh {
                    for x in left..left + bw {
                        if y + x < width - 1 {
                            pixels.swap(y * width + x, (width - 1 - x) * width + (width - 1 - y));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
fn rotate<T: Copy + Default, const N: usize>(
    source: &[T],
    width: u32,
    height: u32,
    clockwise: bool,
    flip: bool,
    cancel: &CancellationToken,
) -> Result<Vec<T>, MediaError> {
    let mut output = vec![T::default(); source.len()];
    rotate_into::<T, N>(
        source,
        &mut output,
        width as usize,
        height as usize,
        clockwise,
        flip,
        cancel,
    )?;
    Ok(output)
}

fn rotate_into<T: Copy + Default, const N: usize>(
    source: &[T],
    output: &mut [T],
    width: usize,
    height: usize,
    clockwise: bool,
    flip: bool,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let source = source.as_chunks::<N>().0;
    let target = output.as_chunks_mut::<N>().0;
    let mut src_tile = [[T::default(); N]; TILE * TILE];
    let mut dst_tile = [[T::default(); N]; TILE * TILE];
    for top in (0..height).step_by(TILE) {
        cancel.check()?;
        let bh = (top + TILE).min(height) - top;
        for left in (0..width).step_by(TILE) {
            let bw = (left + TILE).min(width) - left;
            load_tile(source, width, top, left, bh, bw, &mut src_tile);
            let (dst_row, dst_col) = match (clockwise, flip) {
                (true, false) => {
                    tile_rotate_cw(&src_tile, &mut dst_tile, bh, bw);
                    (left, height - top - bh)
                }
                (false, false) => {
                    tile_rotate_ccw(&src_tile, &mut dst_tile, bh, bw);
                    (width - left - bw, top)
                }
                (true, true) => {
                    tile_transpose(&src_tile, &mut dst_tile, bh, bw);
                    (left, top)
                }
                (false, true) => {
                    tile_anti_transpose(&src_tile, &mut dst_tile, bh, bw);
                    (width - left - bw, height - top - bh)
                }
            };
            store_tile(target, height, dst_row, dst_col, bw, bh, &dst_tile);
        }
    }
    Ok(())
}
