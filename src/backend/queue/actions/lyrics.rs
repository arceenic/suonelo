use super::missing_job;
use crate::{
    app::App,
    error::{AppError, Result},
    media::{self, LyricsMode},
    qobuz::{Credentials, Lyrics, LyricsSource, QobuzError, ResolvedTrack},
    storage::MaxConnections,
};
use std::{path::PathBuf, sync::Arc};
use tokio_util::sync::CancellationToken;

use crate::queue::{
    Extra, FileKind, FilePhase, Job, JobMode, Status, TrackLyricsDto, TrackLyricsState,
    planning::lyric_file,
    runner::{complete, final_size, lyric_failure, update_file},
};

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
    let (plan, dispatch) = {
        let mut state = app.state();
        state.ensure_open()?;
        let account = state.account.clone().ok_or_else(|| {
            AppError::invalid(
                "account",
                "Validate the current account before retrying lyrics.",
            )
        })?;
        let (result, dispatch) = state
            .queue
            .with_dispatch(|queue| -> Result<LyricsRetryPlan> {
                let job = queue.jobs.get_mut(&job_id).ok_or_else(missing_job)?;
                let plan = validate_lyrics_target(job, job_id, file_id, account)?;
                update_file(job, file_id, |file| {
                    file.lyrics = Some(TrackLyricsDto::pending(plan.lyrics_file_id));
                });
                if let Some(lrc_id) = plan.lyrics_file_id {
                    update_file(job, lrc_id, |file| {
                        file.status = Status::Downloading;
                        file.phase = FilePhase::Connecting;
                        file.reason = None;
                    });
                }
                queue.changed();
                Ok(plan)
            });
        (result, dispatch)
    };
    dispatch.flush(app);
    plan
}

fn validate_lyrics_target(
    job: &Job,
    job_id: u64,
    file_id: u64,
    account: Credentials,
) -> Result<LyricsRetryPlan> {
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
    let file = job
        .file(file_id)
        .filter(|file| file.kind == FileKind::Audio)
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
    let audio_path = file
        .path
        .clone()
        .ok_or_else(|| AppError::invalid("lyrics", "The downloaded audio path is missing."))?;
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
    Ok(LyricsRetryPlan {
        job_id,
        file_id,
        generation: job.generation,
        mode,
        track_index,
        lyrics_file_id,
        audio_path,
        track,
        max_connections: job.settings.max_connections,
        account,
    })
}

fn finish_lyrics_retry(
    app: &Arc<App>,
    plan: &LyricsRetryPlan,
    outcome: std::result::Result<Option<LyricsRetrySuccess>, media::MediaError>,
) -> Result<()> {
    let (result, dispatch) = {
        let mut state = app.state();
        state.queue.with_dispatch(|queue| -> Result<()> {
            let Some(job) = queue
                .jobs
                .get_mut(&plan.job_id)
                .filter(|job| job.generation == plan.generation)
            else {
                return Ok(());
            };
            let still_pending = job
                .file(plan.file_id)
                .filter(|file| file.kind == FileKind::Audio)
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
            let result = apply_lyrics_outcome(job, plan, outcome);
            queue.changed();
            result
        })
    };
    dispatch.flush(app);
    result
}

fn apply_lyrics_outcome(
    job: &mut Job,
    plan: &LyricsRetryPlan,
    outcome: std::result::Result<Option<LyricsRetrySuccess>, media::MediaError>,
) -> Result<()> {
    match outcome {
        Ok(Some(success)) => {
            if let Some(lrc_id) = plan.lyrics_file_id
                && let Some(path) = &success.sidecar_path
            {
                let path = PathBuf::from(path);
                update_file(job, lrc_id, |file| {
                    complete(file, path.clone(), None, success.size)
                });
                job.insert_extra(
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
    }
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
    let outcome = execute_lyrics_retry(app, &plan, lookup, &cancel).await;
    finish_lyrics_retry(app, &plan, outcome)
}

async fn execute_lyrics_retry(
    app: &Arc<App>,
    plan: &LyricsRetryPlan,
    lookup: std::result::Result<Option<Lyrics>, QobuzError>,
    cancel: &CancellationToken,
) -> std::result::Result<Option<LyricsRetrySuccess>, media::MediaError> {
    let lyrics = match lookup {
        Ok(Some(lyrics)) => lyrics,
        Ok(None) => return Ok(None),
        Err(error) => {
            return Err(media::MediaError::from(QobuzError {
                code: "lyrics_failed",
                message: format!("Lyrics failed. {}", error.message),
                retryable: error.retryable,
            }));
        }
    };
    match plan.mode {
        LyricsMode::External => {
            let transfer = app.qobuz.recovery().transfer(
                plan.job_id,
                plan.generation,
                plan.max_connections.limit(),
                |_| {},
            );
            let output = app
                .media
                .save_external_lyrics(&plan.track.id, &plan.audio_path, lyrics, &transfer, cancel)
                .await?;
            let size = final_size(&output.path).await;
            Ok(Some(LyricsRetrySuccess {
                sidecar_path: Some(output.path.to_string_lossy().into_owned()),
                size,
                source: output.source,
                timed: output.timed,
            }))
        }
        LyricsMode::Embed => {
            let audio_path = plan.audio_path.clone();
            let text = lyrics.text.clone();
            tokio::task::spawn_blocking(move || media::embed_lyrics_in_place(&audio_path, &text))
                .await
                .map_err(|_| {
                    media::MediaError::new(
                        "lyrics_failed",
                        "The lyrics embedding step could not finish.",
                        true,
                    )
                })??;
            Ok(Some(LyricsRetrySuccess {
                sidecar_path: None,
                size: None,
                source: lyrics.source,
                timed: lyrics.timed,
            }))
        }
        LyricsMode::Off => unreachable!("off mode rejected in prepare_lyrics_retry"),
    }
}
