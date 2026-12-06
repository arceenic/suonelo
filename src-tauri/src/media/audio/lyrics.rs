use std::path::Path;
use tokio_util::sync::CancellationToken;

use super::super::{Media, MediaError, output_store::Receipt};
#[cfg(target_os = "macos")]
use super::inspect::verify_full_duration;
use super::{AudioRequest, LyricsOutput, inspect::bad_audio};
use crate::qobuz::Lyrics;

use super::pipeline::lookup_lyrics;
impl Media {
    pub async fn download_external_lyrics(
        &self,
        request: AudioRequest<'_>,
        audio_path: &Path,
        cancel: &CancellationToken,
    ) -> Result<LyricsOutput, MediaError> {
        let lyrics = lookup_lyrics(request, cancel).await?;
        self.save_external_lyrics(
            &request.track.id,
            audio_path,
            lyrics,
            request.transfer,
            cancel,
        )
        .await
    }

    pub(crate) async fn save_external_lyrics(
        &self,
        track_id: &str,
        audio_path: &Path,
        lyrics: Lyrics,
        transfer: &crate::recovery::TransferContext,
        cancel: &CancellationToken,
    ) -> Result<LyricsOutput, MediaError> {
        let suffix = if lyrics.timed { ".lrc" } else { ".txt" };
        let directory = audio_path.parent().ok_or_else(bad_audio)?;
        let target = audio_path.with_extension(&suffix[1..]);
        let _path_lock = self.lock_path(&target, cancel).await?;
        let receipt = Receipt {
            kind: "lyrics",
            identity: track_id.to_owned(),
            variant: format!("{:?}:{suffix}", lyrics.source),
        };
        let result = async {
            if self.store.verify(&target, &receipt, cancel).await? {
                return Ok(());
            }
            self.wait_for_drive(&target, transfer, cancel)?;
            let stage = self.store.stage(directory, suffix).await?;
            if let Err(error) = tokio::fs::write(stage.path(), &lyrics.text).await {
                self.store.discard(stage).await;
                return Err(MediaError::disk(error));
            }
            self.store.publish(stage, &target, &receipt, cancel).await?;
            Ok(())
        }
        .await;
        if let Err(error) = result {
            if error.code == "disk_full" {
                transfer.disk_full(&target);
            }
            let code = if error.code == "output_conflict" {
                error.code
            } else {
                "lyrics_failed"
            };
            return Err(MediaError::new(
                code,
                format!("Lyrics failed. {}", error.message),
                error.retryable,
            )
            .at_path(&target));
        }
        Ok(LyricsOutput {
            path: target,
            timed: lyrics.timed,
            source: lyrics.source,
        })
    }
}
