use crate::{
    app::App,
    error::{AppError, Result},
    media::{self, LyricsMode},
    qobuz::{Credentials, Lyrics, LyricsSource, QobuzError, ResolvedTrack},
    storage::MaxConnections,
};
use std::{path::PathBuf, sync::Arc};

use crate::queue::{
    Extra, FileKind, FilePhase, JobMode, Queue, Status, TrackLyricsDto, TrackLyricsSource,
    TrackLyricsState,
    planning::lyric_file,
    runner::{complete, final_size, lyric_failure, update_file},
};

use super::missing_job;
impl Queue {
    pub fn track_lyrics_source(&self, job_id: u64, file_id: u64) -> Result<TrackLyricsSource> {
        let job = self.jobs.get(&job_id).ok_or_else(missing_job)?;
        let file = job
            .dto
            .files
            .iter()
            .find(|file| file.id == file_id && file.kind == FileKind::Audio)
            .ok_or_else(|| {
                AppError::invalid("lyrics", "This audio track is no longer in the queue.")
            })?;
        if file.status != Status::Completed {
            return Err(AppError::invalid(
                "lyrics",
                "Download this track before previewing lyrics.",
            ));
        }
        let audio_path = file
            .path
            .clone()
            .ok_or_else(|| AppError::invalid("lyrics", "The downloaded audio path is missing."))?;
        let sidecar_path = file
            .lyrics
            .as_ref()
            .and_then(|lyrics| lyrics.path.as_deref())
            .map(PathBuf::from)
            .or_else(|| {
                let index = job.audio_track_index(file_id)?;
                let lrc_id = lyric_file(job, index)?;
                job.dto
                    .files
                    .iter()
                    .find(|lrc| lrc.id == lrc_id && lrc.status == Status::Completed)
                    .and_then(|lrc| lrc.path.clone())
            });
        let track = job
            .audio_track_index(file_id)
            .and_then(|index| job.plan.as_ref()?.tracks.get(index));
        let track_id = track
            .map(|track| track.id.clone())
            .unwrap_or_else(|| file_id.to_string());
        let title = track
            .map(|track| track.title.clone())
            .unwrap_or_else(|| file.title.clone());
        let artist = track
            .and_then(|track| {
                track.track["performer"]["name"]
                    .as_str()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .or_else(|| track.album_artist())
            })
            .or_else(|| job.release_artist.clone())
            .unwrap_or_default();
        Ok(TrackLyricsSource {
            track_id,
            title,
            artist,
            audio_path,
            sidecar_path,
        })
    }
}

struct LyricsRetryPlan {
    job_id: u64,
    file_id: u64,
    generation: u64,
    mode: LyricsMode,
    track_index: usize,
    lyrics_file_id: Option<u64>,
    audio_path: PathBuf,
    track: ResolvedTrack,
    max_connections: MaxConnections,
    account: Credentials,
}

struct LyricsRetrySuccess {
    sidecar_path: Option<String>,
    size: Option<u64>,
    source: LyricsSource,
    timed: bool,
}

fn prepare_lyrics_retry(app: &Arc<App>, job_id: u64, file_id: u64) -> Result<LyricsRetryPlan> {
    let mut state = app.state();
    state.ensure_open()?;
    let account = state.account.clone().ok_or_else(|| {
        AppError::invalid(
            "account",
            "Validate the current account before retrying lyrics.",
        )
    })?;
    let job = state.queue.jobs.get_mut(&job_id).ok_or_else(missing_job)?;
    if job.dto.mode != JobMode::Audio {
        return Err(AppError::invalid(
            "lyrics",
            "Booklet downloads do not have track lyrics.",
        ));
    }
    let mode = job.settings.output.lyrics_mode;
    if mode == LyricsMode::Off {
        return Err(AppError::invalid(
            "lyrics",
            "Lyrics saving is turned off for this release.",
        ));
    }
    let audio_path = {
        let file = job
            .dto
            .files
            .iter()
            .find(|file| file.id == file_id && file.kind == FileKind::Audio)
            .ok_or_else(|| AppError::invalid("lyrics", "This track is no longer in the queue."))?;
        if file.status != Status::Completed {
            return Err(AppError::invalid(
                "lyrics",
                "Download the audio track before retrying lyrics.",
            ));
        }
        match file.lyrics.as_ref().map(|lyrics| lyrics.state) {
            Some(TrackLyricsState::Failed) => {}
            Some(TrackLyricsState::Pending) => {
                return Err(AppError::invalid(
                    "lyrics",
                    "Lyrics download is already in progress.",
                ));
            }
            _ => {
                return Err(AppError::invalid(
                    "lyrics",
                    "Lyrics for this track do not need retrying.",
                ));
            }
        }
        file.path
            .clone()
            .ok_or_else(|| AppError::invalid("lyrics", "The downloaded audio path is missing."))?
    };
    let track_index = job
        .audio_track_index(file_id)
        .ok_or_else(|| AppError::invalid("lyrics", "The track index could not be resolved."))?;
    let track = job
        .plan
        .as_ref()
        .and_then(|plan| plan.tracks.get(track_index))
        .cloned()
        .ok_or_else(|| AppError::invalid("lyrics", "The track metadata plan is unavailable."))?;
    let lyrics_file_id = (mode == LyricsMode::External)
        .then(|| lyric_file(job, track_index))
        .flatten();
    let generation = job.generation;
    let max_connections = job.settings.max_connections;
    update_file(job, file_id, |file| {
        file.lyrics = Some(TrackLyricsDto::pending(lyrics_file_id));
    });
    if let Some(lrc_id) = lyrics_file_id {
        update_file(job, lrc_id, |file| {
            file.status = Status::Downloading;
            file.phase = FilePhase::Connecting;
            file.reason = None;
        });
    }
    state.queue.changed();
    Ok(LyricsRetryPlan {
        job_id,
        file_id,
        generation,
        mode,
        track_index,
        lyrics_file_id,
        audio_path,
        track,
        max_connections,
        account,
    })
}

fn finish_lyrics_retry(
    app: &Arc<App>,
    plan: &LyricsRetryPlan,
    outcome: std::result::Result<Option<LyricsRetrySuccess>, media::MediaError>,
) -> Result<()> {
    let mut state = app.state();
    let Some(job) = state
        .queue
        .jobs
        .get_mut(&plan.job_id)
        .filter(|job| job.generation == plan.generation)
    else {
        return Ok(());
    };
    let still_pending = job
        .dto
        .files
        .iter()
        .find(|file| file.id == plan.file_id && file.kind == FileKind::Audio)
        .is_some_and(|file| {
            file.status == Status::Completed
                && file
                    .lyrics
                    .as_ref()
                    .is_some_and(|lyrics| lyrics.state == TrackLyricsState::Pending)
        });
    if !still_pending {
        return Ok(());
    }
    let result = match outcome {
        Ok(Some(success)) => {
            if let Some(lrc_id) = plan.lyrics_file_id
                && let Some(path) = &success.sidecar_path
            {
                let path = PathBuf::from(path);
                update_file(job, lrc_id, |file| {
                    complete(file, path.clone(), None, success.size)
                });
                job.extras.insert(
                    lrc_id,
                    Extra::Lyrics {
                        track: plan.track_index,
                        audio: plan.audio_path.clone(),
                    },
                );
            }
            update_file(job, plan.file_id, |file| {
                file.lyrics = Some(TrackLyricsDto {
                    state: TrackLyricsState::Ready,
                    file_id: plan.lyrics_file_id,
                    path: success.sidecar_path,
                    source: Some(success.source),
                    timed: Some(success.timed),
                    reason: None,
                });
            });
            Ok(())
        }
        Ok(None) => {
            if let Some(lrc_id) = plan.lyrics_file_id {
                update_file(job, lrc_id, |file| lyric_failure(file, None));
            }
            update_file(job, plan.file_id, |file| {
                file.lyrics = Some(TrackLyricsDto {
                    state: TrackLyricsState::Unavailable,
                    file_id: plan.lyrics_file_id,
                    path: None,
                    source: None,
                    timed: None,
                    reason: Some("Lyrics unavailable".into()),
                });
            });
            Ok(())
        }
        Err(error) => {
            if let Some(lrc_id) = plan.lyrics_file_id {
                update_file(job, lrc_id, |file| lyric_failure(file, Some(error.clone())));
            }
            update_file(job, plan.file_id, |file| {
                file.lyrics = Some(TrackLyricsDto {
                    state: TrackLyricsState::Failed,
                    file_id: plan.lyrics_file_id,
                    path: None,
                    source: None,
                    timed: None,
                    reason: Some(error.message.clone()),
                });
            });
            Err(AppError::media(error, "lyrics"))
        }
    };
    state.queue.changed();
    result
}

pub async fn retry_track_lyrics(app: &Arc<App>, job_id: u64, file_id: u64) -> Result<()> {
    retry_track_lyrics_with(app, job_id, file_id, None).await
}

pub(in crate::queue) async fn retry_track_lyrics_with(
    app: &Arc<App>,
    job_id: u64,
    file_id: u64,
    mock_lookup: Option<std::result::Result<Option<Lyrics>, QobuzError>>,
) -> Result<()> {
    let plan = prepare_lyrics_retry(app, job_id, file_id)?;
    let cancel = app.stop.child_token();
    let lookup = match mock_lookup {
        Some(result) => result,
        None => app.qobuz.resolve_lyrics(&plan.track, &plan.account).await,
    };
    let outcome = match lookup {
        Ok(None) => Ok(None),
        Err(error) => Err(media::MediaError::from(QobuzError {
            code: "lyrics_failed",
            message: format!("Lyrics failed. {}", error.message),
            retryable: error.retryable,
        })),
        Ok(Some(lyrics)) => match plan.mode {
            LyricsMode::External => {
                let transfer = app.qobuz.recovery().transfer(
                    plan.job_id,
                    plan.generation,
                    plan.max_connections.limit(),
                    |_| {},
                );
                match app
                    .media
                    .save_external_lyrics(
                        &plan.track.id,
                        &plan.audio_path,
                        lyrics,
                        &transfer,
                        &cancel,
                    )
                    .await
                {
                    Ok(output) => {
                        let size = final_size(&output.path).await;
                        Ok(Some(LyricsRetrySuccess {
                            sidecar_path: Some(output.path.to_string_lossy().into_owned()),
                            size,
                            source: output.source,
                            timed: output.timed,
                        }))
                    }
                    Err(error) => Err(error),
                }
            }
            LyricsMode::Embed => {
                let audio_path = plan.audio_path.clone();
                let text = lyrics.text.clone();
                match tokio::task::spawn_blocking(move || {
                    media::embed_lyrics_in_place(&audio_path, &text)
                })
                .await
                {
                    Ok(Ok(())) => Ok(Some(LyricsRetrySuccess {
                        sidecar_path: None,
                        size: None,
                        source: lyrics.source,
                        timed: lyrics.timed,
                    })),
                    Ok(Err(error)) => Err(error),
                    Err(_) => Err(media::MediaError::new(
                        "lyrics_failed",
                        "The lyrics embedding step could not finish.",
                        true,
                    )),
                }
            }
            LyricsMode::Off => unreachable!("off mode rejected in prepare_lyrics_retry"),
        },
    };
    finish_lyrics_retry(app, &plan, outcome)
}
