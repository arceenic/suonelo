use std::path::{Path, PathBuf};
use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;

use super::super::{
    AudioFormat, DeliveredQuality, LyricsMode, Media, MediaError, ReleaseLayout, cancellable,
    codec,
    output_store::{CheckCancelled, Stage},
};
#[cfg(target_os = "macos")]
use super::inspect::verify_full_duration;
use super::{
    AudioOutput, AudioProperties, AudioRequest, Enrichment, StagedAudio,
    inspect::{FlacInfo, bad_audio, delivered_quality, inspect},
    pipeline::lookup_lyrics,
    receipt::audio_receipt,
    tag_stage::{TagPayload, tag_copy, tag_flac_stage},
};

const TAGS_ONLY_PADDING: usize = 8 * 1024;
const COVER_PADDING_LARGE: usize = 256 * 1024;
const LARGE_TRACK_SAMPLES: u64 = 1_000_000;

impl Media {
    pub(super) async fn process_audio(
        &self,
        request: AudioRequest<'_>,
        source: &StagedAudio,
        reservation: Option<(PathBuf, OwnedMutexGuard<()>)>,
        cancel: &CancellationToken,
    ) -> Result<AudioOutput, MediaError> {
        cancel.check()?;
        if !request.transfer.wait_for_media(cancel).await {
            return Err(MediaError::cancelled());
        }
        #[cfg(target_os = "macos")]
        if request.require_full_duration {
            verify_full_duration(request.track, source.properties)?;
        }
        let quality = delivered_quality(source.properties, source.tier)?;
        let (path, layout) = self.output_path(request, &quality, cancel).await?;
        let guard = match reservation {
            Some((expected, guard)) if expected == path => guard,
            reservation => {
                drop(reservation);
                self.lock_path(&path, cancel).await?
            }
        };
        if let Some(enrichment) = self.verify_audio(request, &path, &quality, cancel).await? {
            drop(guard);
            return Ok(Self::finish_audio(
                path,
                layout,
                quality,
                true,
                #[cfg(target_os = "macos")]
                request.credentials.access_mode.is_preview(),
                enrichment,
            ));
        }

        let directory = path.parent().ok_or_else(bad_audio)?;
        self.wait_for_drive(&path, request.transfer, cancel)?;
        let padding_bytes = planned_flac_padding(request, source.properties);
        let (mut enrichment, encoded) = self
            .prepare_and_encode(
                request,
                source,
                (&path, &layout, quality.format, directory),
                padding_bytes,
                cancel,
            )
            .await?;

        let (processing, encoded) = self.acquire_processing_or_discard(encoded, cancel).await?;
        let reused = self
            .publish_processed_audio(
                request,
                &path,
                &quality,
                source.file.path(),
                encoded,
                &mut enrichment,
                cancel,
            )
            .await?;
        drop(processing);
        drop(guard);
        Ok(Self::finish_audio(
            path,
            layout,
            quality,
            reused,
            #[cfg(target_os = "macos")]
            request.credentials.access_mode.is_preview(),
            enrichment,
        ))
    }

    async fn acquire_processing_or_discard(
        &self,
        encoded: Option<(Stage, FlacInfo, u64)>,
        cancel: &CancellationToken,
    ) -> Result<
        (
            tokio::sync::SemaphorePermit<'_>,
            Option<(Stage, FlacInfo, u64)>,
        ),
        MediaError,
    > {
        match cancellable(cancel, async {
            self.processing
                .acquire()
                .await
                .map_err(|_| MediaError::cancelled())
        })
        .await
        {
            Ok(permit) => Ok((permit, encoded)),
            Err(err) => {
                if let Some((stage, _, _)) = encoded {
                    self.store.discard(stage).await;
                }
                Err(err)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn publish_processed_audio(
        &self,
        request: AudioRequest<'_>,
        path: &Path,
        quality: &DeliveredQuality,
        source_path: &Path,
        encoded: Option<(Stage, FlacInfo, u64)>,
        enrichment: &mut Enrichment,
        cancel: &CancellationToken,
    ) -> Result<bool, MediaError> {
        match encoded {
            Some((stage, info, audio_offset)) => {
                self.run_tag_and_publish(
                    request,
                    PublishTarget {
                        path,
                        quality,
                        expected: AudioProperties::Flac(info),
                    },
                    PublishSource::OwnedFlac {
                        stage,
                        audio_offset,
                    },
                    enrichment,
                    cancel,
                )
                .await
            }
            None => {
                self.tag_and_publish(
                    request,
                    PublishJob {
                        path,
                        base: source_path,
                        quality: quality.clone(),
                        verify_flac: false,
                    },
                    enrichment,
                    cancel,
                )
                .await
            }
        }
    }

    async fn prepare_and_encode(
        &self,
        request: AudioRequest<'_>,
        source: &StagedAudio,
        target: (&Path, &ReleaseLayout, AudioFormat, &Path),
        padding_bytes: usize,
        cancel: &CancellationToken,
    ) -> Result<(Enrichment, Option<(Stage, FlacInfo, u64)>), MediaError> {
        let (path, layout, format, directory) = target;
        let work_cancel = cancel.child_token();
        let enrich_fut = async {
            let res = self
                .prepare_enrichment(request, path, layout, format, &work_cancel)
                .await;
            if res.is_err() {
                work_cancel.cancel();
            }
            res
        };
        let encode_fut = async {
            let permit = match cancellable(&work_cancel, async {
                self.processing
                    .acquire()
                    .await
                    .map_err(|_| MediaError::cancelled())
            })
            .await
            {
                Ok(p) => p,
                Err(err) => {
                    work_cancel.cancel();
                    return Err(err);
                }
            };
            let res = self
                .encode_flac_with_info(source, directory, padding_bytes, &work_cancel)
                .await;
            drop(permit);
            if res.is_err() {
                work_cancel.cancel();
            }
            res
        };
        let (enrich_res, encode_res) = tokio::join!(enrich_fut, encode_fut);
        match (enrich_res, encode_res) {
            (Ok(enrichment), Ok(encoded)) => Ok((enrichment, encoded)),
            (Err(err), Ok(Some((stage, _, _)))) => {
                self.store.discard(stage).await;
                Err(if cancel.is_cancelled() {
                    MediaError::cancelled()
                } else {
                    err
                })
            }
            (Err(err), Ok(None)) | (Ok(_), Err(err)) => Err(if cancel.is_cancelled() {
                MediaError::cancelled()
            } else {
                err
            }),
            (Err(e_enrich), Err(e_encode)) => {
                if cancel.is_cancelled() {
                    Err(MediaError::cancelled())
                } else if e_enrich.code != "cancelled" {
                    Err(e_enrich)
                } else {
                    Err(e_encode)
                }
            }
        }
    }

    async fn prepare_enrichment(
        &self,
        request: AudioRequest<'_>,
        path: &Path,
        layout: &ReleaseLayout,
        format: AudioFormat,
        cancel: &CancellationToken,
    ) -> Result<Enrichment, MediaError> {
        let mut enrichment = Enrichment::default();
        if request.options.lyrics_mode == LyricsMode::Embed {
            match lookup_lyrics(request, cancel).await {
                Ok(lyrics) => enrichment.lyrics = Some(lyrics),
                Err(error) if cancel.is_cancelled() => return Err(error),
                Err(error) => enrichment.lyrics_warning = Some(error),
            }
        }

        let directory = path.parent().ok_or_else(bad_audio)?;
        if request.options.download_cover_art && request.options.embed_cover_art {
            match self
                .artwork_for_embedding(
                    request.track,
                    layout.cover_dir.as_deref().unwrap_or(Path::new("")),
                    directory,
                    request.options.artwork,
                    request.cover_basename,
                    request.transfer,
                    cancel,
                    request.artwork_cache,
                    format,
                )
                .await
            {
                Ok(cover) => {
                    enrichment.cover_path = Some(cover);
                    enrichment.cover_embedded = true;
                }
                Err(error) if cancel.is_cancelled() || error.code == "disk_full" => {
                    return Err(error);
                }
                Err(error) => enrichment.cover_warning = Some(error),
            }
        }
        Ok(enrichment)
    }

    async fn encode_flac_with_info(
        &self,
        source: &StagedAudio,
        directory: &Path,
        padding_bytes: usize,
        cancel: &CancellationToken,
    ) -> Result<Option<(Stage, FlacInfo, u64)>, MediaError> {
        let AudioProperties::Flac(original) = source.properties else {
            return Ok(None);
        };
        let encoded = self.store.stage(directory, ".flac").await?;
        let prepared = async {
            let enc = codec::encode_with_padding(
                source.file.path(),
                encoded.path(),
                padding_bytes,
                cancel,
            )
            .await?;
            let new = FlacInfo {
                sample_rate: enc.sample_rate,
                channels: enc.channels,
                bit_depth: enc.bit_depth,
                samples: enc.samples,
                checksum: enc.checksum,
            };
            if !original.matches_pcm(new) {
                return Err(MediaError::new(
                    "flac_verification",
                    "FLAC encoding changed the PCM properties or did not provide a checksum.",
                    true,
                ));
            }
            Ok((new, enc.audio_offset))
        }
        .await;
        match prepared {
            Ok((info, audio_offset)) => Ok(Some((encoded, info, audio_offset))),
            Err(error) => {
                self.store.discard(encoded).await;
                Err(error)
            }
        }
    }

    pub(super) async fn tag_and_publish(
        &self,
        request: AudioRequest<'_>,
        job: PublishJob<'_>,
        enrichment: &mut Enrichment,
        cancel: &CancellationToken,
    ) -> Result<bool, MediaError> {
        let expected = inspect(job.base, job.quality.format).await?;
        self.run_tag_and_publish(
            request,
            PublishTarget {
                path: job.path,
                quality: &job.quality,
                expected,
            },
            PublishSource::CopyFrom {
                base: job.base,
                verify_flac: job.verify_flac,
            },
            enrichment,
            cancel,
        )
        .await
    }

    async fn run_tag_and_publish(
        &self,
        request: AudioRequest<'_>,
        target: PublishTarget<'_>,
        source: PublishSource<'_>,
        enrichment: &mut Enrichment,
        cancel: &CancellationToken,
    ) -> Result<bool, MediaError> {
        let PublishTarget {
            path,
            quality,
            expected,
        } = target;
        cancel.check()?;
        if !request.transfer.wait_for_media(cancel).await {
            if let PublishSource::OwnedFlac { stage, .. } = source {
                self.store.discard(stage).await;
            }
            return Err(MediaError::cancelled());
        }
        let (edited, audio_offset, base, verify_flac) = match source {
            PublishSource::OwnedFlac {
                stage,
                audio_offset,
            } => (stage, Some(audio_offset), None, true),
            PublishSource::CopyFrom { base, verify_flac } => {
                let suffix = format!(".{}", quality.format.extension());
                let dir = path.parent().ok_or_else(bad_audio)?;
                (
                    self.store.stage(dir, &suffix).await?,
                    None,
                    Some(base),
                    verify_flac,
                )
            }
        };
        let prepared = self
            .apply_tags_and_verify(
                request,
                path,
                expected,
                (quality.format, verify_flac, &edited, audio_offset, base),
                enrichment,
                cancel,
            )
            .await;
        if let Err(error) = prepared {
            self.store.discard(edited).await;
            return Err(error);
        }
        let receipt = audio_receipt(
            request,
            quality,
            enrichment.lyrics.is_some(),
            enrichment.cover_embedded,
            enrichment
                .lyrics
                .as_ref()
                .map(|lyrics| (lyrics.source, lyrics.timed)),
        )?;
        if let Some(approval) = request.replacement {
            self.store
                .publish_replacement(edited, path, &receipt, approval, cancel)
                .await
        } else {
            self.store.publish(edited, path, &receipt, cancel).await
        }
    }

    async fn apply_tags_and_verify(
        &self,
        request: AudioRequest<'_>,
        path: &Path,
        expected: AudioProperties,
        target: (AudioFormat, bool, &Stage, Option<u64>, Option<&Path>),
        enrichment: &mut Enrichment,
        cancel: &CancellationToken,
    ) -> Result<(), MediaError> {
        let (format, verify_flac, edited, audio_offset, base) = target;
        let mut variants = vec![(enrichment.lyrics.is_some(), enrichment.cover_embedded)];
        if enrichment.cover_embedded {
            variants.push((enrichment.lyrics.is_some(), false));
        }
        if enrichment.lyrics.is_some() && enrichment.cover_embedded {
            variants.push((false, true));
        }
        if enrichment.lyrics.is_some() {
            variants.push((false, false));
        }
        let mut variants = variants.into_iter().peekable();
        while let Some((with_lyrics, with_cover)) = variants.next() {
            let payload = TagPayload {
                track: request.track.clone(),
                options: request.options.clone(),
                lyrics: with_lyrics.then(|| enrichment.lyrics.clone()).flatten(),
                cover: with_cover.then(|| enrichment.cover_path.clone()).flatten(),
            };
            let res = match (audio_offset, base) {
                (Some(offset), _) => {
                    tag_flac_stage(payload, edited.path().to_owned(), offset, cancel).await
                }
                (None, Some(src)) => tag_copy(payload, src, edited, format, cancel).await,
                (None, None) => return Err(bad_audio()),
            };
            match res {
                Ok(()) => {
                    record_fallback_warnings(enrichment, path, with_lyrics, with_cover);
                    break;
                }
                Err(error)
                    if variants.peek().is_none()
                        || cancel.is_cancelled()
                        || error.code == "disk_full" =>
                {
                    return Err(error);
                }
                Err(_) => {}
            }
        }
        if let AudioProperties::Flac(expected) = expected {
            let AudioProperties::Flac(final_info) =
                inspect(edited.path(), AudioFormat::Flac).await?
            else {
                return Err(bad_audio());
            };
            if !expected.matches_pcm(final_info) {
                return Err(MediaError::new(
                    "flac_verification",
                    "The finalized FLAC did not retain its PCM checksum and properties after tagging.",
                    true,
                ));
            }
            if verify_flac {
                codec::verify(edited.path(), cancel).await?;
            }
        }
        self.wait_for_drive(path, request.transfer, cancel)
    }

    pub(super) fn finish_audio(
        path: PathBuf,
        layout: ReleaseLayout,
        quality: DeliveredQuality,
        reused: bool,
        #[cfg(target_os = "macos")] is_preview: bool,
        enrichment: Enrichment,
    ) -> AudioOutput {
        let finalized_at = (!reused).then(crate::search::activity::event_time);
        let lyrics_timed = enrichment.lyrics.as_ref().map(|lyrics| lyrics.timed);
        let lyrics_source = enrichment.lyrics.map(|lyrics| lyrics.source);
        AudioOutput {
            #[cfg(target_os = "macos")]
            is_preview,
            finalized_at,
            path,
            layout,
            quality,
            warning: enrichment.lyrics_warning,
            lyrics_timed,
            lyrics_source,
            reused,
            cover_path: enrichment.cover_path,
            cover_warning: enrichment.cover_warning,
            cover_embedded: enrichment.cover_embedded,
        }
    }
}

pub(super) struct PublishJob<'a> {
    pub(super) path: &'a Path,
    pub(super) base: &'a Path,
    pub(super) quality: DeliveredQuality,
    pub(super) verify_flac: bool,
}

struct PublishTarget<'a> {
    path: &'a Path,
    quality: &'a DeliveredQuality,
    expected: AudioProperties,
}

enum PublishSource<'a> {
    OwnedFlac { stage: Stage, audio_offset: u64 },
    CopyFrom { base: &'a Path, verify_flac: bool },
}

fn planned_flac_padding(request: AudioRequest<'_>, props: AudioProperties) -> usize {
    let AudioProperties::Flac(info) = props else {
        return 0;
    };
    if request.options.download_cover_art
        && request.options.embed_cover_art
        && info.samples > LARGE_TRACK_SAMPLES
    {
        COVER_PADDING_LARGE
    } else {
        TAGS_ONLY_PADDING
    }
}

fn record_fallback_warnings(
    enrichment: &mut Enrichment,
    path: &Path,
    with_lyrics: bool,
    with_cover: bool,
) {
    if !with_lyrics && enrichment.lyrics.take().is_some() {
        enrichment.lyrics_warning = Some(MediaError::new(
            "lyrics_failed",
            "Lyrics failed. Embedded lyrics could not be saved.",
            true,
        ));
    }
    if !with_cover && enrichment.cover_embedded {
        enrichment.cover_embedded = false;
        enrichment.cover_warning = Some(
            MediaError::new("artwork_embed", "The cover could not be embedded.", true)
                .at_path(path),
        );
    }
}

#[cfg(test)]
impl Media {
    pub(super) async fn encode_flac(
        &self,
        source: &StagedAudio,
        directory: &Path,
        cancel: &CancellationToken,
    ) -> Result<Option<Stage>, MediaError> {
        self.encode_flac_with_info(source, directory, 0, cancel)
            .await
            .map(|opt| opt.map(|(stage, _, _)| stage))
    }
}
