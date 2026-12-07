mod cmyk;
mod decode;
mod orient;

use std::time::Instant;

use fast_image_resize::{
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
    images::{Image, ImageRef},
};
use jpegli::encoder::{ChromaSubsampling, Quality};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::{MediaError, jpeg_rows, output_store::CheckCancelled};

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
pub(crate) struct TransformWorker {
    resizer: Resizer,
    scratch: Vec<u8>,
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
        let rgb = decode::decode(bytes, class, cancel, &mut timings)?;
        let source = ImageRef::new(rgb.width(), rgb.height(), rgb.as_raw(), PixelType::U8x3)
            .map_err(|_| invalid())?;
        let mut variants = Vec::with_capacity(4);
        for (width, height) in target_dimensions(rgb.width(), rgb.height(), ladder) {
            cancel.check()?;
            let resize_start = Instant::now();
            let pixels = if (width, height) == rgb.dimensions() {
                rgb.as_raw().as_slice()
            } else {
                self.scratch.resize(width as usize * height as usize * 3, 0);
                let mut destination =
                    Image::from_slice_u8(width, height, &mut self.scratch, PixelType::U8x3)
                        .map_err(|_| invalid())?;
                self.resizer
                    .resize(
                        &source,
                        &mut destination,
                        &ResizeOptions::new()
                            .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear)),
                    )
                    .map_err(|_| invalid())?;
                &self.scratch
            };
            timings.resize_ms += elapsed_ms(resize_start);
            cancel.check()?;
            let encode_start = Instant::now();
            let jpeg = jpeg_rows::encode(
                pixels,
                (width, height),
                jpeg_rows::explore_preset(quality, subsampling),
                cancel,
            )?;
            timings.encode_ms += elapsed_ms(encode_start);
            variants.push(Variant {
                width,
                height,
                jpeg,
            });
        }
        cancel.check()?;
        let revision = hex::encode(Sha256::digest(bytes));
        timings.total_ms = elapsed_ms(start);
        Ok(VariantSet {
            revision,
            variants,
            timings,
        })
    }
}

pub(crate) fn target_dimensions(width: u32, height: u32, ladder: Ladder) -> Vec<(u32, u32)> {
    let mut result = Vec::with_capacity(4);
    for target in ladder.widths() {
        let w = (*target).min(width);
        let h = ((u64::from(height) * u64::from(w) + u64::from(width) / 2) / u64::from(width))
            .max(1) as u32;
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
