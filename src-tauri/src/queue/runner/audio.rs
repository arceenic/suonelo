use super::{
    complete, file_error, final_size, run_file_stage, update_file, update_job, update_result,
};
use crate::queue::{
    Extra, FileDto, FilePhase, Status, TrackLyricsDto, TrackLyricsState,
    dto::quality_label,
    mark_file_unavailable,
    planning::{fallback_sequence, lyric_file, refresh_cover_warnings},
    scheduler::RunTask,
    telemetry::{progress, transfer_context},
};
use crate::{
    app::App,
    media::{ArtworkCache, AudioRequest, LyricsMode},
    qobuz::Credentials,
    search::activity::Credit,
};
use std::sync::Arc;
pub(in crate::queue) async fn download_audio(
    app: &Arc<App>,
    task: &RunTask,
    account: &Credentials,
    index: usize,
    artwork_cache: &ArtworkCache,
    first_pass: bool,
) -> bool {
    let id = task.file_id(index);
    let track = &task.plan.tracks[index];
    if task.cancel.is_cancelled() {
        return false;
    }
    let transfer = transfer_context(app, task, id);
    if !transfer.wait_for_media(&task.cancel).await {
        return false;
    }
    let (pinned, cover_basename) = prepare_audio_row(app, task, index);
    let request = AudioRequest {
        #[cfg(target_os = "macos")]
        require_full_duration: false,
        client: &app.qobuz,
        credentials: account,
        track,
        options: &task.settings.output,
        root: &task.root,
        pinned: pinned.as_ref(),
        transfer: &transfer,
        sequence: fallback_sequence(&task.plan, index),
        replacement: task
            .replacement
            .as_ref()
            .filter(|(file_id, _)| *file_id == id && !account.access_mode.is_preview())
            .map(|(_, approval)| approval),
        artwork_cache,
        cover_basename: cover_basename
            .as_deref()
            .unwrap_or(&task.settings.output.cover_filename),
    };
    let result = run_file_stage(app, task, id, &transfer, || {
        app.media
            .download_audio(request, &task.cancel, progress(app, task, id))
    })
    .await;
    settle_audio_result(app, task, account, index, first_pass, result).await
}

pub(in crate::queue) fn append_reason(file: &mut FileDto, extra: &str) {
    let previous = file
        .reason
        .take()
        .map(|reason| format!("{reason} "))
        .unwrap_or_default();
    file.reason = Some(format!("{previous}{extra}"));
}

fn finish_audio(
    job: &mut crate::queue::Job,
    task: &RunTask,
    account: &Credentials,
    index: usize,
    output: crate::media::AudioOutput,
    audio_size: Option<u64>,
) {
    let id = task.file_id(index);
    let track = &task.plan.tracks[index];

    #[cfg(not(target_os = "macos"))]
    let is_preview = account.access_mode.is_preview();
    #[cfg(target_os = "macos")]
    let is_preview = output.is_preview;
    let quality = if is_preview {
        "MP3 preview".into()
    } else {
        quality_label(&output.quality)
    };
    let lyrics_id = lyric_file(job, index);
    let warning = output.warning;
    let embedded_lyrics = embedded_lyrics(
        task.settings.output.lyrics_mode,
        output.lyrics_source,
        output.lyrics_timed,
        warning.as_ref(),
        lyrics_id,
    );
    update_file(job, id, |file| {
        complete(file, output.path.clone(), Some(quality), audio_size);
        file.reused = output.reused;
        file.lyrics = embedded_lyrics;
        if let Some(warning) = &output.cover_warning {
            append_reason(file, &warning.message);
        }
    });
    if task.settings.output.download_cover_art
        && task.settings.output.embed_cover_art
        && !output.cover_embedded
    {
        job.missing_embedded.insert(index);
        update_file(job, id, |file| {
            append_reason(file, "Embedded artwork is missing.");
        });
    } else if output.cover_embedded {
        job.missing_embedded.remove(&index);
    }
    let cover_dir = output.layout.cover_dir.clone().unwrap_or_default();
    let cover_key = (track.album_id.clone(), cover_dir);
    if output.cover_path.is_none()
        && let Some(warning) = output.cover_warning
    {
        job.artwork_failures.insert(cover_key, warning);
    } else {
        job.artwork_failures.remove(&cover_key);
    }
    job.paths.insert(index, output.path.clone());
    job.pinned.insert(track.album_id.clone(), output.layout);
    refresh_cover_warnings(job, &task.plan, &track.album_id);
    if let Some(lyrics_id) = lyrics_id {
        job.extras.insert(
            lyrics_id,
            Extra::Lyrics {
                track: index,
                audio: output.path,
            },
        );
    }
}

fn embedded_lyrics(
    mode: LyricsMode,
    source: Option<crate::qobuz::LyricsSource>,
    timed: Option<bool>,
    warning: Option<&crate::media::MediaError>,
    lyrics_id: Option<u64>,
) -> Option<TrackLyricsDto> {
    match mode {
        LyricsMode::Off => None,
        LyricsMode::External => Some(TrackLyricsDto::pending(lyrics_id)),
        LyricsMode::Embed => Some(match source {
            Some(source) => TrackLyricsDto {
                state: TrackLyricsState::Ready,
                file_id: None,
                path: None,
                source: Some(source),
                timed,
                reason: None,
            },
            None => match warning {
                Some(warn) if warn.code != "lyrics_unavailable" => TrackLyricsDto {
                    state: TrackLyricsState::Failed,
                    file_id: None,
                    path: None,
                    source: None,
                    timed: None,
                    reason: Some(warn.message.clone()),
                },
                _ => TrackLyricsDto {
                    state: TrackLyricsState::Unavailable,
                    file_id: None,
                    path: None,
                    source: None,
                    timed: None,
                    reason: Some("Lyrics unavailable".into()),
                },
            },
        }),
    }
}

fn prepare_audio_row(
    app: &App,
    task: &RunTask,
    index: usize,
) -> (Option<crate::media::ReleaseLayout>, Option<String>) {
    let id = task.file_id(index);
    let track = &task.plan.tracks[index];
    update_job(app, task, |job| {
        update_file(job, id, |file| {
            file.status = Status::Downloading;
            file.phase = FilePhase::Connecting;
            file.reason = None;
        });
        let pinned = job.pinned.get(&track.album_id).cloned();
        let basename = pinned.as_ref().and_then(|layout| {
            job.extras.values().find_map(|extra| match extra {
                Extra::Artwork {
                    track: cover_track,
                    directory,
                    basename,
                    final_target: true,
                } if task.plan.tracks[*cover_track].album_id == track.album_id
                    && layout.cover_dir.as_ref() == Some(directory) =>
                {
                    Some(basename.clone())
                }
                _ => None,
            })
        });
        (pinned, basename)
    })
    .unwrap_or_default()
}

async fn settle_audio_result(
    app: &Arc<App>,
    task: &RunTask,
    account: &Credentials,
    index: usize,
    first_pass: bool,
    result: Result<crate::media::AudioOutput, crate::media::MediaError>,
) -> bool {
    let id = task.file_id(index);
    let track = &task.plan.tracks[index];
    if first_pass
        && result
            .as_ref()
            .is_err_and(|error| error.code == "stream_no_response")
        && !task.cancel.is_cancelled()
    {
        update_job(app, task, |job| {
            update_file(job, id, |file| {
                file.status = Status::Retrying;
                file.phase = FilePhase::Retrying;
                file.reason =
                    Some("No response from Qobuz. Retrying after the other tracks.".into());
            })
        });
        return true;
    }
    record_audio_activity(app, task, track, &result);
    let replacement = if let Err(error) = &result
        && error.code == "output_conflict"
        && task.search_origin
        && !account.access_mode.is_preview()
        && let Some(path) = &error.path
    {
        app.media
            .offer_audio_replacement(path, &track.id, &task.cancel)
            .await
            .ok()
    } else {
        None
    };
    let audio_size = match &result {
        Ok(output) => final_size(&output.path).await,
        Err(_) => None,
    };
    if app.lifecycle.current(task.lifecycle_cycle)
        && result
            .as_ref()
            .is_err_and(|error| error.code == "invalid_token")
    {
        app.reject_runtime_account(task.account_epoch);
    }
    update_result(app, task, Some(id), result.is_ok(), |job| {
        let token = replacement.as_ref().map(|offer| offer.token.clone());
        if let Some(offer) = replacement {
            job.replacements.insert(id, offer);
        }
        update_file(job, id, |file| file.replacement_token = token);
        match result {
            Ok(output) => finish_audio(job, task, account, index, output, audio_size),
            Err(error) if !task.cancel.is_cancelled() => {
                update_file(job, id, |file| {
                    if error.code == "preview_unavailable" {
                        mark_file_unavailable(file, error.message);
                    } else {
                        file_error(file, error);
                    }
                    if file
                        .lyrics
                        .as_ref()
                        .is_some_and(|lyrics| lyrics.state == TrackLyricsState::Pending)
                    {
                        file.lyrics = None;
                    }
                });
                if let Some(lyrics_id) = lyric_file(job, index) {
                    job.dto.files.retain(|file| file.id != lyrics_id);
                    job.extras.remove(&lyrics_id);
                }
            }
            Err(_) => (),
        }
    });
    false
}

fn record_audio_activity(
    app: &App,
    task: &RunTask,
    track: &crate::qobuz::ResolvedTrack,
    result: &Result<crate::media::AudioOutput, crate::media::MediaError>,
) {
    let current = {
        let state = app.state();
        state.account_epoch == task.account_epoch
            && state.queue.jobs.get(&task.id).is_some_and(|job| {
                job.generation == task.generation
                    && (job.suspended || app.lifecycle.current(task.lifecycle_cycle))
            })
    };
    if !current {
        return;
    }
    if let Ok(output) = &result
        && let Some(at) = output.finalized_at
        && let Some(credit) = Credit::from_track(track, task.kind)
    {
        // Successful publication produced a verified file and receipt. The
        // profile cutoff still rejects finalization events older than a reset.
        let _ = app.storage.record_search_activity([&credit], 2, at);
    }
}
