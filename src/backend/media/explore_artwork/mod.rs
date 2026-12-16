mod cmyk;
mod color;
mod decode;
mod orient;

use std::{sync::Mutex, time::Instant};

use fast_image_resize::{
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
    images::{Image, ImageRef},
};
use jpegli::encoder::{ChromaSubsampling, Quality};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::{MediaError, jpeg_rows, output_store::CheckCancelled};

pub(in crate::media) use decode::decode_for_embed;

pub(crate) const RECIPE: i64 = 2;
pub(crate) const MAX_PEAK_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub(crate) enum SourceClass {
    Standard,
    Hires,
}

impl SourceClass {
    pub fn limits(self) -> (usize, u32) {
        match self {
            Self::Standard => (512 * 1024, 1_200),
            Self::Hires => (8 * 1024 * 1024, 4_096),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Ladder {
    Album,
    Playlist,
}

impl Ladder {
    pub fn key(self) -> &'static str {
        match self {
            Self::Album => "album",
            Self::Playlist => "playlist",
        }
    }
    pub fn widths(self) -> &'static [u32] {
        match self {
            Self::Album => &[192, 320, 384, 640],
            Self::Playlist => &[384, 512, 768, 960],
        }
    }
}

#[derive(Debug)]
pub(crate) struct Variant {
    pub width: u32,
    pub height: u32,
    pub jpeg: Vec<u8>,
}

#[derive(Default, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Timings {
    pub validate_ms: f64,
    pub decode_ms: f64,
    pub orient_ms: f64,
    pub profile_flatten_ms: f64,
    pub resize_ms: f64,
    pub encode_ms: f64,
    pub total_ms: f64,
    pub estimated_peak_bytes: u64,
}

#[derive(Debug)]
pub(crate) struct VariantSet {
    pub revision: String,
    pub variants: Vec<Variant>,
    pub timings: Timings,
}

#[derive(Default)]
struct VariantScratch {
    resizer: Resizer,
    buf: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct TransformWorker {
    resizer: Resizer,
    decode_scratch: decode::DecodeScratch,
    variant_pool: Vec<VariantScratch>,
}

impl TransformWorker {
    pub fn cpu_extensions(&self) -> String {
        format!("{:?}", self.resizer.cpu_extensions())
    }

    pub fn transform(
        &mut self,
        bytes: &[u8],
        class: SourceClass,
        ladder: Ladder,
        cancel: &CancellationToken,
    ) -> Result<VariantSet, MediaError> {
        self.transform_preset(
            bytes,
            class,
            ladder,
            Quality::ApproxButteraugli(jpeg_rows::EXPLORE_BUTTERAUGLI_DISTANCE),
            ChromaSubsampling::Quarter,
            cancel,
        )
    }

    pub(super) fn transform_preset(
        &mut self,
        bytes: &[u8],
        class: SourceClass,
        ladder: Ladder,
        quality: impl Into<Quality>,
        subsampling: ChromaSubsampling,
        cancel: &CancellationToken,
    ) -> Result<VariantSet, MediaError> {
        let quality = quality.into();
        let start = Instant::now();
        let mut timings = Timings::default();
        let bounds = decode_bounds(class);
        let (src_w, src_h) = decode::decode_into(
            bytes,
            bounds,
            &mut self.decode_scratch,
            cancel,
            &mut timings,
        )?;
        let rgb_len = src_w as usize * src_h as usize * 3;
        let source = ImageRef::new(
            src_w,
            src_h,
            &self.decode_scratch.decode_buf[..rgb_len],
            PixelType::U8x3,
        )
        .map_err(|_| invalid())?;
        let dims = target_dimensions(src_w, src_h, ladder);
        let (variants, revision, resize_ms, encode_ms) = Self::encode_ladder(
            &mut self.variant_pool,
            bytes,
            &source,
            (src_w, src_h),
            &dims,
            quality,
            subsampling,
            cancel,
        )?;
        timings.resize_ms = resize_ms;
        timings.encode_ms = encode_ms;
        timings.total_ms = elapsed_ms(start);
        Ok(VariantSet {
            revision,
            variants,
            timings,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_ladder(
        variant_pool: &mut Vec<VariantScratch>,
        bytes: &[u8],
        source: &ImageRef<'_>,
        src_dims: (u32, u32),
        dims: &[(u32, u32)],
        quality: Quality,
        subsampling: ChromaSubsampling,
        cancel: &CancellationToken,
    ) -> Result<(Vec<Variant>, String, f64, f64), MediaError> {
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(4);
        if dims.len() <= 1 || threads <= 1 {
            encode_ladder_serial(
                variant_pool,
                bytes,
                source,
                src_dims,
                dims,
                quality,
                subsampling,
                cancel,
            )
        } else {
            encode_ladder_parallel(
                variant_pool,
                bytes,
                source,
                src_dims,
                dims,
                quality,
                subsampling,
                threads,
                cancel,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_ladder_serial(
    variant_pool: &mut Vec<VariantScratch>,
    bytes: &[u8],
    source: &ImageRef<'_>,
    src_dims: (u32, u32),
    dims: &[(u32, u32)],
    quality: Quality,
    subsampling: ChromaSubsampling,
    cancel: &CancellationToken,
) -> Result<(Vec<Variant>, String, f64, f64), MediaError> {
    if variant_pool.is_empty() {
        variant_pool.push(VariantScratch::default());
    }
    let worker = &mut variant_pool[0];
    let mut variants = Vec::with_capacity(dims.len());
    let (mut resize_ms, mut encode_ms) = (0.0, 0.0);
    for &(w, h) in dims {
        let (variant, r_ms, e_ms) = encode_one_variant(
            source,
            src_dims,
            (w, h),
            worker,
            quality,
            subsampling,
            cancel,
        )?;
        resize_ms += r_ms;
        encode_ms += e_ms;
        variants.push(variant);
    }
    cancel.check()?;
    Ok((
        variants,
        hex::encode(Sha256::digest(bytes)),
        resize_ms,
        encode_ms,
    ))
}

#[allow(clippy::too_many_arguments)]
fn encode_ladder_parallel(
    variant_pool: &mut Vec<VariantScratch>,
    bytes: &[u8],
    source: &ImageRef<'_>,
    src_dims: (u32, u32),
    dims: &[(u32, u32)],
    quality: Quality,
    subsampling: ChromaSubsampling,
    threads: usize,
    cancel: &CancellationToken,
) -> Result<(Vec<Variant>, String, f64, f64), MediaError> {
    let worker_count = dims.len().min(threads);
    if variant_pool.len() < worker_count {
        variant_pool.resize_with(worker_count, VariantScratch::default);
    }
    type VariantResultSlot = Mutex<Option<Result<(Variant, f64, f64), MediaError>>>;
    let pool = &mut variant_pool[..worker_count];
    let results: Vec<VariantResultSlot> = (0..dims.len()).map(|_| Mutex::new(None)).collect();
    let revision_slot: Mutex<Option<String>> = Mutex::new(None);
    let next_task = std::sync::atomic::AtomicUsize::new(0);

    std::thread::scope(|scope| {
        let run_worker = |worker: &mut VariantScratch, compute_hash: bool| {
            loop {
                let ticket = next_task.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if ticket >= dims.len() {
                    break;
                }
                let idx = dims.len() - 1 - ticket;
                let res = encode_one_variant(
                    source,
                    src_dims,
                    dims[idx],
                    worker,
                    quality,
                    subsampling,
                    cancel,
                );
                *results[idx].lock().expect("variant slot lock poisoned") = Some(res);
            }
            if compute_hash && !cancel.is_cancelled() {
                let digest = hex::encode(Sha256::digest(bytes));
                *revision_slot.lock().expect("revision lock poisoned") = Some(digest);
            }
        };

        let (first, rest) = pool.split_first_mut().expect("non-empty worker pool");
        let mut handles = Vec::with_capacity(rest.len());
        for (slot_idx, worker) in rest.iter_mut().enumerate() {
            let compute_hash = slot_idx == 0;
            handles.push(scope.spawn(move || run_worker(worker, compute_hash)));
        }
        run_worker(first, false);
        for handle in handles {
            let _ = handle.join();
        }
    });

    cancel.check()?;
    let mut variants = Vec::with_capacity(dims.len());
    let (mut resize_ms, mut encode_ms) = (0.0, 0.0);
    for slot in results {
        let (variant, r_ms, e_ms) = slot
            .into_inner()
            .expect("variant slot lock poisoned")
            .ok_or_else(invalid)??;
        resize_ms += r_ms;
        encode_ms += e_ms;
        variants.push(variant);
    }
    let revision = revision_slot
        .into_inner()
        .expect("revision lock poisoned")
        .unwrap_or_else(|| hex::encode(Sha256::digest(bytes)));
    Ok((variants, revision, resize_ms, encode_ms))
}

fn decode_bounds(class: SourceClass) -> decode::DecodeBounds {
    let (max_bytes, max_dim) = class.limits();
    decode::DecodeBounds {
        max_bytes,
        max_dim,
        max_pixels: u64::from(max_dim) * u64::from(max_dim),
        max_peak_bytes: MAX_PEAK_BYTES,
        max_alloc: 256 * 1024 * 1024,
    }
}

fn encode_one_variant(
    source: &ImageRef<'_>,
    src_dims: (u32, u32),
    target_dims: (u32, u32),
    worker: &mut VariantScratch,
    quality: Quality,
    subsampling: ChromaSubsampling,
    cancel: &CancellationToken,
) -> Result<(Variant, f64, f64), MediaError> {
    let (width, height) = target_dims;
    cancel.check()?;
    let resize_start = Instant::now();
    let pixels = if (width, height) == src_dims {
        source.buffer()
    } else {
        let needed = width as usize * height as usize * 3;
        if worker.buf.len() < needed {
            worker.buf.resize(needed, 0);
        }
        let mut destination =
            Image::from_slice_u8(width, height, &mut worker.buf[..needed], PixelType::U8x3)
                .map_err(|_| invalid())?;
        worker
            .resizer
            .resize(
                source,
                &mut destination,
                &ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear)),
            )
            .map_err(|_| invalid())?;
        &worker.buf[..needed]
    };
    let resize_ms = elapsed_ms(resize_start);
    cancel.check()?;
    let encode_start = Instant::now();
    let jpeg = jpeg_rows::encode(
        pixels,
        (width, height),
        jpeg_rows::explore_preset(quality, subsampling),
        cancel,
    )?;
    let encode_ms = elapsed_ms(encode_start);
    Ok((
        Variant {
            width,
            height,
            jpeg,
        },
        resize_ms,
        encode_ms,
    ))
}

pub(crate) fn target_dimensions(width: u32, height: u32, ladder: Ladder) -> Vec<(u32, u32)> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let mut result = Vec::with_capacity(4);
    for target in ladder.widths() {
        let w = (*target).min(width);
        let h = ((u64::from(height) * u64::from(w) + u64::from(width) / 2) / u64::from(width))
            .max(1)
            .min(u64::from(u32::MAX)) as u32;
        if result.last() != Some(&(w, h)) {
            result.push((w, h));
        }
    }
    result
}

pub(super) fn elapsed_ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1_000.0
}

pub(super) fn invalid() -> MediaError {
    MediaError::new(
        "artwork_source",
        "The artwork format, dimensions or color profile is invalid.",
        false,
    )
}

#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "artwork-qualification"))]
mod qualification;
