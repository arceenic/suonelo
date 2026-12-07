use std::path::{Path, PathBuf};
use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;

use super::super::{
    AudioFormat, DeliveredQuality, LyricsMode, Media, MediaError, ReleaseLayout, blocking,
    cancellable, codec, copy_stage, metadata,
    output_store::{CheckCancelled, Stage},
};
#[cfg(target_os = "macos")]
use super::inspect::verify_full_duration;
use super::{
    AudioOutput, AudioProperties, AudioRequest, Enrichment, StagedAudio,
    inspect::{bad_audio, delivered_quality, inspect},
    receipt::audio_receipt,
};
use crate::qobuz::Lyrics;

use super::pipeline::lookup_lyrics;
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

        let mut enrichment = self
            .prepare_enrichment(request, &path, &layout, quality.format, cancel)
            .await?;
        let directory = path.parent().ok_or_else(bad_audio)?;
        self.wait_for_drive(&path, request.transfer, cancel)?;
        let processing = cancellable(cancel, async {
            self.processing
                .acquire()
                .await
                .map_err(|_| MediaError::cancelled())
        })
        .await?;
        let encoded = self.encode_flac(source, directory, cancel).await?;
        let base = encoded.as_ref().map_or(source.file.path(), Stage::path);
        let result = self
            .tag_and_publish(
                request,
                &path,
                base,
                quality.clone(),
                encoded.is_some(),
                &mut enrichment,
                cancel,
            )
            .await;
        if let Some(encoded) = encoded {
            self.store.discard(encoded).await;
        }
        drop(processing);
        drop(guard);
        let reused = result?;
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

    pub(super) async fn encode_flac(
        &self,
        source: &StagedAudio,
        directory: &Path,
        cancel: &CancellationToken,
    ) -> Result<Option<Stage>, MediaError> {
        let AudioProperties::Flac(original) = source.properties else {
            return Ok(None);
        };
        let encoded = self.store.stage(directory, ".flac").await?;
        let prepared = async {
            codec::encode(source.file.path(), encoded.path(), cancel).await?;
            let AudioProperties::Flac(new) = inspect(encoded.path(), AudioFormat::Flac).await?
            else {
                return Err(bad_audio());
            };
            if !original.matches_pcm(new) {
                return Err(MediaError::new(
                    "flac_verification",
                    "FLAC encoding changed the PCM properties or did not provide a checksum.",
                    true,
                ));
            }
            Ok(())
        }
        .await;
        match prepared {
            Ok(()) => Ok(Some(encoded)),
            Err(error) => {
                self.store.discard(encoded).await;
                Err(error)
            }
        }
    }

    pub(super) async fn tag_and_publish(
        &self,
        request: AudioRequest<'_>,
        path: &Path,
        base: &Path,
        quality: DeliveredQuality,
        verify_flac: bool,
        enrichment: &mut Enrichment,
        cancel: &CancellationToken,
    ) -> Result<bool, MediaError> {
        cancel.check()?;
        if !request.transfer.wait_for_media(cancel).await {
            return Err(MediaError::cancelled());
        }
        let suffix = format!(".{}", quality.format.extension());
        let edited = self
            .store
            .stage(path.parent().ok_or_else(bad_audio)?, &suffix)
            .await?;
        let prepared = async {
            let expected = inspect(base, quality.format).await?;
            let mut variants = vec![(enrichment.lyrics.is_some(), enrichment.cover_embedded)];
            if enrichment.cover_embedded { variants.push((enrichment.lyrics.is_some(), false)); }
            if enrichment.lyrics.is_some() && enrichment.cover_embedded { variants.push((false, true)); }
            if enrichment.lyrics.is_some() { variants.push((false, false)); }
            let mut variants = variants.into_iter().peekable();
            while let Some((with_lyrics, with_cover)) = variants.next() {
                let lyrics = with_lyrics.then(|| enrichment.lyrics.clone()).flatten();
                let cover = with_cover.then(|| enrichment.cover_path.clone()).flatten();
                match tag_copy(request, base, &edited, quality.format, lyrics, cover, cancel).await {
                    Ok(()) => {
                        if !with_lyrics && enrichment.lyrics.take().is_some() {
                            enrichment.lyrics_warning = Some(MediaError::new("lyrics_failed", "Lyrics failed. Embedded lyrics could not be saved.", true));
                        }
                        if !with_cover && enrichment.cover_embedded {
                            enrichment.cover_embedded = false;
                            enrichment.cover_warning = Some(MediaError::new("artwork_embed", "The cover could not be embedded.", true).at_path(path));
                        }
                        break;
                    }
                    Err(error) if variants.peek().is_none() || cancel.is_cancelled() || error.code == "disk_full" => return Err(error),
                    Err(_) => {}
                }
            }
            if let AudioProperties::Flac(expected) = expected {
                let AudioProperties::Flac(final_info) = inspect(edited.path(), AudioFormat::Flac).await? else { return Err(bad_audio()); };
                if !expected.matches_pcm(final_info) {
                    return Err(MediaError::new("flac_verification", "The finalized FLAC did not retain its PCM checksum and properties after tagging.", true));
                }
                if verify_flac {
                    codec::verify(edited.path(), cancel).await?;
                }
            }
            self.wait_for_drive(path, request.transfer, cancel)
        }.await;
        if let Err(error) = prepared {
            self.store.discard(edited).await;
            return Err(error);
        }
        let receipt = audio_receipt(
            request,
            &quality,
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
async fn tag_copy(
    request: AudioRequest<'_>,
    base: &Path,
    edited: &Stage,
    format: AudioFormat,
    lyrics: Option<Lyrics>,
    cover: Option<PathBuf>,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    copy_stage(base, edited.path(), cancel).await?;
    let path = edited.path().to_owned();
    let track = request.track.clone();
    let options = request.options.clone();
    blocking(move || {
        metadata::write_tags(
            &path,
            format,
            &track,
            &options,
            lyrics.as_ref(),
            cover.as_deref(),
        )
    })
    .await
}
