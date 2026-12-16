mod booklets;
mod cover;
mod validate;
mod vorbis_cover;

pub use booklets::{BookletSource, resolve_booklets};
pub use cover::{ArtworkOutput, ArtworkResolution};
pub use validate::validate_cover_filename;
pub(in crate::media) use validate::{ImageInfo, image_data_info};
pub(in crate::media) use vorbis_cover::{MAX_VORBIS_PICTURE_BLOCK, vorbis_picture_block_len};

use std::path::{Path, PathBuf};

use serde_json::Value;
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::{Media, MediaError, TransferProgress, cancellable, output_store::Stage};
use crate::recovery::{RetryBudget, TransferContext};

pub(super) const ART_LIMIT: u64 = 40 * 1024 * 1024;

/// Staged provider bytes shared by the tracks and sidecar of one release attempt.
#[derive(Default)]
pub struct ArtworkCache {
    pub(super) staged: OnceCell<Result<StagedArtwork, MediaError>>,
    pub(super) vorbis_embed: OnceCell<Result<Stage, MediaError>>,
    #[cfg(test)]
    pub(super) vorbis_encode_count: std::sync::atomic::AtomicUsize,
}

impl ArtworkCache {
    pub(super) async fn prepare(
        &self,
        load: impl AsyncFnOnce() -> Result<StagedArtwork, MediaError>,
    ) -> Result<&StagedArtwork, MediaError> {
        self.staged
            .get_or_try_init(|| async {
                match load().await {
                    Err(error) if matches!(error.code, "disk_full" | "cancelled") => Err(error),
                    settled => Ok(settled),
                }
            })
            .await?
            .as_ref()
            .map_err(Clone::clone)
    }

    pub(super) async fn prepare_vorbis_embed(
        &self,
        encode: impl AsyncFnOnce() -> Result<Stage, MediaError>,
    ) -> Result<&Stage, MediaError> {
        self.vorbis_embed
            .get_or_try_init(|| async {
                #[cfg(test)]
                self.vorbis_encode_count
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                match encode().await {
                    Err(error) if matches!(error.code, "disk_full" | "cancelled") => Err(error),
                    settled => Ok(settled),
                }
            })
            .await?
            .as_ref()
            .map_err(Clone::clone)
    }
}

pub(super) struct StagedArtwork {
    pub(super) file: Stage,
    pub(super) info: ImageInfo,
    pub(super) resolution: ArtworkResolution,
}

#[derive(Eq, Hash, PartialEq)]
pub(in crate::media) struct CoverKey {
    pub(super) attempt: (u64, u64),
    pub(super) album: String,
    pub(super) path: PathBuf,
    pub(super) resolution: ArtworkResolution,
}

pub(super) fn artwork_error() -> MediaError {
    MediaError::new(
        "artwork_unavailable",
        "No usable cover was available up to the selected resolution. Retry cover artwork.",
        true,
    )
}

fn secure_url(value: &Value) -> Option<Url> {
    value.as_str().and_then(crate::net_url::parse_https_url)
}

fn map_disk_full(error: MediaError, transfer: &TransferContext, staging_dir: &Path) -> MediaError {
    if error.code == "disk_full" {
        transfer.disk_full(error.path.as_deref().unwrap_or(staging_dir));
    }
    error
}

impl Media {
    #[allow(clippy::too_many_arguments)]
    async fn stream_asset(
        &self,
        url: &Url,
        stage: &Stage,
        limit: u64,
        transfer: &TransferContext,
        budget: &RetryBudget,
        cancel: &CancellationToken,
        progress: &(impl Fn(TransferProgress) + Send + Sync),
    ) -> Result<(), MediaError> {
        loop {
            match self
                .stream(url, stage, limit, transfer, cancel, progress)
                .await
            {
                Err(error) if matches!(error.code, "media_network" | "media_response") => {
                    if !cancellable(cancel, async { Ok(budget.wait(&error.message).await) }).await?
                    {
                        return Err(error);
                    }
                }
                result => return result,
            }
        }
    }
}

#[cfg(test)]
pub(in crate::media) async fn bench_vorbis_cover(
    media: &Media,
    source: &Path,
    staging_dir: &Path,
) -> Result<usize, MediaError> {
    let cancel = CancellationToken::new();
    let stage =
        vorbis_cover::compress_for_vorbis_embed(media, source, staging_dir, &cancel).await?;
    let len = std::fs::metadata(stage.path())
        .map_err(MediaError::disk)?
        .len() as usize;
    media.store.discard(stage).await;
    Ok(len)
}

#[cfg(test)]
mod tests;
