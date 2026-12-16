use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::super::{
    AudioFormat, Media, MediaError, TransferProgress, blocking, copy_stage, existing_root,
    output_store::{CheckCancelled, Receipt},
};
use super::{
    ART_LIMIT, ArtworkCache, CoverKey, StagedArtwork, artwork_error, map_disk_full, secure_url,
    validate::{COVER_EXTENSIONS, extra_directory, image_info, validate_cover_filename},
    vorbis_cover,
};
use crate::qobuz::ResolvedTrack;
use crate::recovery::TransferContext;

#[derive(
    Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, Hash, Ord, PartialEq, PartialOrd,
)]
pub enum ArtworkResolution {
    #[serde(rename = "300")]
    Px300,
    #[serde(rename = "600")]
    Px600,
    #[serde(rename = "1200")]
    Px1200,
    #[default]
    #[serde(rename = "original")]
    Original,
}

impl ArtworkResolution {
    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Px1200 => "1200 px",
            Self::Px600 => "600 px",
            Self::Px300 => "300 px",
        }
    }

    fn px(self) -> Option<u32> {
        match self {
            Self::Original => None,
            Self::Px1200 => Some(1200),
            Self::Px600 => Some(600),
            Self::Px300 => Some(300),
        }
    }

    fn from_label(label: &str) -> Option<Self> {
        match label {
            "Original" => Some(Self::Original),
            "1200 px" => Some(Self::Px1200),
            "600 px" => Some(Self::Px600),
            "300 px" => Some(Self::Px300),
            _ => None,
        }
    }
}

pub struct ArtworkOutput {
    pub path: PathBuf,
    pub resolution: ArtworkResolution,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub reused: bool,
}

fn artwork_conflict() -> MediaError {
    MediaError::new(
        "artwork_conflict",
        "This folder contains a cover that could not be verified for this release and resolution.",
        false,
    )
}

fn cover_basename(input: &str) -> &str {
    let name = input.trim();
    if name.is_empty() { "cover" } else { name }
}

fn artwork_receipt(track: &ResolvedTrack, size: ArtworkResolution) -> Receipt {
    Receipt {
        kind: "artwork",
        identity: track.album_id.clone(),
        variant: size.label().into(),
    }
}

fn artwork_sources(album: &Value, ceiling: ArtworkResolution) -> Vec<(ArtworkResolution, Url)> {
    use ArtworkResolution::*;
    let image = &album["image"];
    let mut sources = BTreeMap::new();
    for (key, size) in [
        ("original", Original),
        ("org", Original),
        ("maximum", Original),
        ("extralarge", Px1200),
        ("1200", Px1200),
        ("large", Px600),
        ("600", Px600),
        ("medium", Px300),
        ("300", Px300),
        ("small", Px300),
        ("thumbnail", Px300),
    ] {
        let Some(url) = secure_url(&image[key]) else {
            continue;
        };
        let path = url.path().to_ascii_lowercase();
        let resolution = if path.contains("_org.") {
            Original
        } else if path.contains("_1200.") {
            Px1200
        } else if path.contains("_600.") {
            Px600
        } else if path.contains("_300.") || path.contains("_230.") {
            Px300
        } else {
            size
        };
        sources.entry(resolution).or_insert_with(Vec::new).push(url);
    }
    let base = sources
        .iter()
        .rev()
        .flat_map(|(_, urls)| urls)
        .find(|url| {
            crate::net_url::is_qobuz_host(url)
                && url
                    .path()
                    .rsplit_once('.')
                    .and_then(|(prefix, _)| prefix.rsplit_once('_'))
                    .is_some_and(|(_, size)| {
                        ["org", "1200", "600", "300", "230", "50"].contains(&size)
                    })
        })
        .cloned();
    if let Some(url) = base
        && let Some((path, extension)) = url.path().rsplit_once('.')
        && let Some((prefix, _)) = path.rsplit_once('_')
    {
        for (size, suffix) in [
            (Original, "org"),
            (Px1200, "1200"),
            (Px600, "600"),
            (Px300, "300"),
        ] {
            let mut derived = url.clone();
            derived.set_path(&format!("{prefix}_{suffix}.{extension}"));
            sources.entry(size).or_default().push(derived);
        }
    }
    let mut seen = BTreeSet::new();
    sources
        .into_iter()
        .rev()
        .filter(|(size, _)| *size <= ceiling)
        .flat_map(|(size, urls)| urls.into_iter().map(move |url| (size, url)))
        .filter(|(_, url)| seen.insert(url.as_str().to_owned()))
        .collect()
}

impl Media {
    #[allow(clippy::too_many_arguments)]
    pub async fn prestage_artwork(
        &self,
        track: &ResolvedTrack,
        candidate: &Path,
        root: &Path,
        resolution: ArtworkResolution,
        basename: &str,
        transfer: &TransferContext,
        cancel: &CancellationToken,
        cache: &ArtworkCache,
        progress: impl Fn(TransferProgress) + Send + Sync,
    ) -> Result<(), MediaError> {
        cache
            .prepare(async || {
                let root = existing_root(root).await?;
                if tokio::fs::symlink_metadata(candidate).await.is_ok()
                    && let Ok(directory) = extra_directory(candidate).await
                {
                    let basename = cover_basename(basename);
                    let _lock = self.lock_path(&directory.join(basename), cancel).await?;
                    if let Ok(Some(cover)) = self
                        .verified_artwork(track, &directory, resolution, basename, cancel)
                        .await
                    {
                        self.wait_for_drive(&root, transfer, cancel)?;
                        let file = self.store.stage(&root, ".image").await?;
                        let copied = async {
                            copy_stage(&cover.path, file.path(), cancel).await?;
                            let path = file.path().to_owned();
                            blocking(move || image_info(&path)).await
                        }
                        .await;
                        return match copied {
                            Ok(info) => Ok(StagedArtwork {
                                file,
                                info,
                                resolution: cover.resolution,
                            }),
                            Err(error) => {
                                self.store.discard(file).await;
                                Err(error)
                            }
                        };
                    }
                }
                self.stage_artwork(track, &root, resolution, transfer, cancel, &progress)
                    .await
            })
            .await
            .map(|_| ())
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::media) async fn artwork_for_embedding(
        &self,
        track: &ResolvedTrack,
        directory: &Path,
        staging_dir: &Path,
        resolution: ArtworkResolution,
        basename: &str,
        transfer: &TransferContext,
        cancel: &CancellationToken,
        cache: &ArtworkCache,
        target_format: AudioFormat,
    ) -> Result<PathBuf, MediaError> {
        cancel.check()?;
        validate_cover_filename(basename)?;
        let basename = cover_basename(basename);
        let existing = match tokio::fs::symlink_metadata(directory).await {
            Err(error)
                if directory.is_absolute() && error.kind() == std::io::ErrorKind::NotFound =>
            {
                None
            }
            _ => {
                let directory = extra_directory(directory).await?;
                let _guard = self.lock_path(&directory.join(basename), cancel).await?;
                self.verified_artwork(track, &directory, resolution, basename, cancel)
                    .await?
                    .map(|cover| cover.path)
            }
        };
        let source_path = if let Some(cover) = existing {
            cover
        } else {
            let quiet = |_| {};
            cache
                .prepare(async || {
                    self.stage_artwork(track, staging_dir, resolution, transfer, cancel, &quiet)
                        .await
                })
                .await
                .map_err(|error| map_disk_full(error, transfer, staging_dir))?
                .file
                .path()
                .to_owned()
        };
        if target_format != AudioFormat::Flac {
            return Ok(source_path);
        }
        let check_path = source_path.clone();
        if !blocking(move || vorbis_cover::needs_vorbis_compression(&check_path)).await? {
            return Ok(source_path);
        }
        let embedded = cache
            .prepare_vorbis_embed(async || {
                vorbis_cover::compress_for_vorbis_embed(self, &source_path, staging_dir, cancel)
                    .await
            })
            .await
            .map_err(|error| map_disk_full(error, transfer, staging_dir))?;
        Ok(embedded.path().to_owned())
    }

    pub async fn discard_artwork(&self, cache: ArtworkCache) {
        if let Some(Ok(staged)) = cache.staged.into_inner() {
            self.store.discard(staged.file).await;
        }
        if let Some(Ok(embedded)) = cache.vorbis_embed.into_inner() {
            self.store.discard(embedded).await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn download_artwork(
        &self,
        track: &ResolvedTrack,
        directory: &Path,
        resolution: ArtworkResolution,
        cover_filename: &str,
        transfer: &TransferContext,
        cancel: &CancellationToken,
        cache: Option<&ArtworkCache>,
        progress: impl Fn(TransferProgress) + Send + Sync,
    ) -> Result<ArtworkOutput, MediaError> {
        cancel.check()?;
        validate_cover_filename(cover_filename)?;
        let cover_filename = cover_basename(cover_filename);
        let directory = extra_directory(directory).await?;
        let path = directory.join(cover_filename);
        let _path_lock = self.lock_path(&path, cancel).await?;
        let key = CoverKey {
            attempt: transfer.attempt_key(),
            album: track.album_id.clone(),
            path,
            resolution,
        };
        let cached = self
            .cover_failures
            .lock()
            .expect("cover failures lock poisoned")
            .get(&key)
            .cloned();
        if let Some(error) = cached {
            return Err(error);
        }
        let result = self
            .download_artwork_inner(
                track,
                &directory,
                resolution,
                cover_filename,
                transfer,
                cancel,
                cache,
                &progress,
            )
            .await;
        if let Err(error) = &result {
            if error.code == "disk_full" {
                transfer.disk_full(error.path.as_deref().unwrap_or(&directory));
            }
            if error.code != "cancelled" && error.code != "disk_full" {
                let mut failures = self
                    .cover_failures
                    .lock()
                    .expect("cover failures lock poisoned");
                if failures.len() >= 1024 {
                    failures.clear();
                }
                failures.insert(key, error.clone());
            }
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_artwork_inner(
        &self,
        track: &ResolvedTrack,
        directory: &Path,
        resolution: ArtworkResolution,
        cover_filename: &str,
        transfer: &TransferContext,
        cancel: &CancellationToken,
        cache: Option<&ArtworkCache>,
        progress: &(impl Fn(TransferProgress) + Send + Sync),
    ) -> Result<ArtworkOutput, MediaError> {
        if let Some(cover) = self
            .verified_artwork(track, directory, resolution, cover_filename, cancel)
            .await?
        {
            return Ok(cover);
        }
        let prepared = if let Some(cache) = cache {
            let cached = cache
                .prepare(async || {
                    self.stage_artwork(track, directory, resolution, transfer, cancel, progress)
                        .await
                })
                .await?;
            self.wait_for_drive(directory, transfer, cancel)?;
            let copy = self.store.stage(directory, ".image").await?;
            if let Err(error) = copy_stage(cached.file.path(), copy.path(), cancel).await {
                self.store.discard(copy).await;
                return Err(error);
            }
            StagedArtwork {
                file: copy,
                info: cached.info,
                resolution: cached.resolution,
            }
        } else {
            self.stage_artwork(track, directory, resolution, transfer, cancel, progress)
                .await?
        };
        let path = directory.join(format!("{cover_filename}.{}", prepared.info.extension));
        if let Err(error) = self.wait_for_drive(&path, transfer, cancel) {
            self.store.discard(prepared.file).await;
            return Err(error);
        }
        let reused = self
            .store
            .publish(
                prepared.file,
                &path,
                &artwork_receipt(track, prepared.resolution),
                cancel,
            )
            .await?;
        Ok(prepared.info.output(path, prepared.resolution, reused))
    }

    async fn verified_artwork(
        &self,
        track: &ResolvedTrack,
        directory: &Path,
        resolution: ArtworkResolution,
        cover_filename: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<ArtworkOutput>, MediaError> {
        let accepted: Vec<&'static str> = [
            ArtworkResolution::Original,
            ArtworkResolution::Px1200,
            ArtworkResolution::Px600,
            ArtworkResolution::Px300,
        ]
        .into_iter()
        .filter(|size| *size <= resolution)
        .map(ArtworkResolution::label)
        .collect();
        for extension in COVER_EXTENSIONS {
            let path = directory.join(format!("{cover_filename}.{extension}"));
            match self
                .store
                .verify_any_variant(&path, "artwork", &track.album_id, &accepted, cancel)
                .await
            {
                Ok(Some(label)) => {
                    let size = ArtworkResolution::from_label(&label)
                        .ok_or_else(|| artwork_conflict().at_path(&path))?;
                    let info = blocking({
                        let path = path.clone();
                        move || image_info(&path)
                    })
                    .await?;
                    return Ok(Some(info.output(path, size, true)));
                }
                Ok(None) => continue,
                Err(error) if error.code == "output_conflict" => {
                    return Err(artwork_conflict().at_path(&path));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    async fn stage_artwork(
        &self,
        track: &ResolvedTrack,
        directory: &Path,
        resolution: ArtworkResolution,
        transfer: &TransferContext,
        cancel: &CancellationToken,
        progress: &(impl Fn(TransferProgress) + Send + Sync),
    ) -> Result<StagedArtwork, MediaError> {
        let budget = transfer.budget();
        let mut last_error = None;
        for (size, url) in artwork_sources(&track.album, resolution) {
            cancel.check()?;
            self.wait_for_drive(directory, transfer, cancel)?;
            let stage = self.store.stage(directory, ".image").await?;
            let prepared = async {
                self.stream_asset(&url, &stage, ART_LIMIT, transfer, &budget, cancel, progress)
                    .await?;
                let info = blocking({
                    let path = stage.path().to_owned();
                    move || image_info(&path)
                })
                .await?;
                if let Some(ceiling) = resolution.px()
                    && info
                        .dimensions
                        .is_some_and(|(width, height)| width.max(height) > ceiling)
                {
                    return Err(artwork_error());
                }
                Ok(info)
            }
            .await;
            match prepared {
                Ok(info) => {
                    return Ok(StagedArtwork {
                        file: stage,
                        info,
                        resolution: size,
                    });
                }
                Err(error) => {
                    self.store.discard(stage).await;
                    if error.code != "artwork_unavailable"
                        && !(error.code.starts_with("media_") && error.retryable)
                    {
                        return Err(error);
                    }
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or_else(artwork_error))
    }
}
