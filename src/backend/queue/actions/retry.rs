use super::missing_job;
use crate::{
    error::{AppError, Result},
    media::LyricsMode,
    storage::Settings,
};
use tokio_util::sync::CancellationToken;

use crate::queue::{
    Batch, Extra, FileDto, FileKind, FilePhase, Job, JobMode, Phase, Queue, Status, TrackLyricsDto,
};

impl Queue {
    pub fn retry(
        &mut self,
        id: u64,
        settings: &Settings,
        reason: &str,
        selected_file: Option<u64>,
    ) -> Result<()> {
        let job = self.jobs.get_mut(&id).ok_or_else(missing_job)?;
        if selected_file.is_none() && job.can_retry_drive() {
            job.drive_retry
                .extend(job.blocked_destination.iter().cloned());
            job.drive_retry
                .extend(job.active_drive_blocks.iter().cloned());
            self.wake.notify_one();
            return Ok(());
        }
        validate_retry(job, selected_file)?;
        self.next_batch += 1;
        let batch = self.next_batch;
        reset_job_for_retry(job, batch, settings, reason, selected_file);
        self.batches.insert(
            batch,
            Batch {
                jobs: vec![id],
                confirmation: None,
                planning: false,
            },
        );
        self.changed();
        Ok(())
    }

    pub fn approve_replacement(
        &mut self,
        job_id: u64,
        file_id: u64,
        token: &str,
        settings: &Settings,
        reason: &str,
    ) -> Result<()> {
        let job = self.jobs.get(&job_id).ok_or_else(missing_job)?;
        let approval = job
            .replacements
            .get(&file_id)
            .filter(|approval| {
                approval.token == token
                    && job.search_origin
                    && job.settings.output == settings.output
                    && job.settings.output_location == settings.output_location
            })
            .ok_or_else(|| {
                AppError::invalid(
                    "queue",
                    "The replacement offer is stale. Retry the track to verify the current file.",
                )
            })?
            .clone();
        self.coalesce(|queue| -> Result<()> {
            queue.retry(job_id, settings, reason, Some(file_id))?;
            if let Some(job) = queue.jobs.get_mut(&job_id) {
                job.approved_replacement = Some((file_id, approval));
            }
            Ok(())
        })
    }
}

fn validate_retry(job: &Job, selected_file: Option<u64>) -> Result<()> {
    if job.running || job.phase != Phase::Finished {
        return Err(AppError::invalid(
            "queue",
            "Wait for the current attempt to finish before retrying.",
        ));
    }
    if let Some(file) = selected_file {
        if !job.dto.files.iter().any(|item| {
            item.id == file && item.independent_retry && item.status != Status::Completed
        }) {
            return Err(AppError::invalid(
                "queue",
                "This item has no independent retry action.",
            ));
        }
    } else if job.dto.status == Status::Completed && !job.has_unfinished_files() {
        return Err(AppError::invalid(
            "queue",
            "Use Download again to start a fresh attempt.",
        ));
    }
    Ok(())
}

fn reset_job_for_retry(
    job: &mut Job,
    batch: u64,
    settings: &Settings,
    reason: &str,
    selected_file: Option<u64>,
) {
    job.playlist_only_status = selected_file
        .filter(|id| matches!(job.extras.get(id), Some(Extra::Playlist)) && job.playlist.is_some())
        .map(|_| (job.dto.status, job.dto.reason.clone()));
    job.batch = batch;
    job.generation += 1;
    job.phase = Phase::Waiting;
    job.settings = compatible_settings(job, settings);
    job.cancel = CancellationToken::new();
    job.only_file = selected_file;
    job.retrying = true;
    job.replacements.clear();
    job.approved_replacement = None;
    job.drive_retry
        .extend(job.blocked_destination.iter().cloned());
    job.artwork_failures.clear();
    job.dto.status = Status::Queued;
    job.dto.reason = Some(reason.into());
    let lyrics_mode = job.settings.output.lyrics_mode;
    for file in &mut job.dto.files {
        file.replacement_token = None;
        let selected = selected_file.map_or_else(|| retryable_file(file), |id| id == file.id);
        if selected {
            file.status = Status::Queued;
            file.phase = FilePhase::Queued;
            file.progress = Some(0);
            file.generation = job.generation;
            file.attempt = 0;
            file.received_bytes = 0;
            file.total_bytes = None;
            file.final_size_bytes = None;
            file.reason = None;
            file.conflict_path = None;
            if file.kind == FileKind::Audio {
                file.lyrics =
                    (lyrics_mode != LyricsMode::Off).then(|| TrackLyricsDto::pending(None));
            }
        }
    }
    reset_retry_lyrics(job);
}

pub(in crate::queue) fn compatible_settings(job: &Job, current: &Settings) -> Settings {
    let mut next = current.clone();
    next.output.booklet_only = job.dto.mode == JobMode::Booklet;
    next.output.limited_to_album_releases = job.settings.output.limited_to_album_releases;
    next.output.smart_discography = job.settings.output.smart_discography;
    next.output.lyrics_mode = job.settings.output.lyrics_mode;
    next.output.download_cover_art = job.settings.output.download_cover_art;
    next.output.create_playlist = job.settings.output.create_playlist;
    if let Some(quality) = job.quality_override {
        next.output.quality = quality;
    }
    next
}

pub(in crate::queue) fn retryable_file(file: &FileDto) -> bool {
    !matches!(file.status, Status::Completed | Status::Unavailable)
}

fn reset_retry_lyrics(job: &mut Job) {
    let reset_lyrics: Vec<_> = job
        .dto
        .files
        .iter()
        .filter(|file| file.kind == FileKind::Lyrics && file.status == Status::Queued)
        .filter_map(|lrc| match job.extras.get(&lrc.id) {
            Some(Extra::Lyrics { track, .. }) => Some((job.audio_file_id(*track), lrc.id)),
            _ => None,
        })
        .collect();
    for (audio_id, lrc_id) in reset_lyrics {
        if let Some(audio) = job
            .file_mut(audio_id)
            .filter(|file| file.kind == FileKind::Audio)
        {
            audio.lyrics = Some(TrackLyricsDto::pending(Some(lrc_id)));
        }
    }
}
