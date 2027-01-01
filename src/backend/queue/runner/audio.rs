use super::audio_finish::{finish_audio, record_audio_activity};
use super::{file_error, final_size, run_file_stage, update_file, update_job, update_result};
use crate::queue::{
    Extra, FileDto, FilePhase, Job, Status, TrackLyricsState, mark_file_unavailable,
    planning::{fallback_sequence, lyric_file},
    scheduler::RunTask,
    telemetry::{progress, transfer_context},
};
use crate::{
    app::App,
    media::{ArtworkCache, AudioOutput, AudioReplacement, AudioRequest, MediaError},
    qobuz::Credentials,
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
    let Some(track) = task.plan.tracks.get(index) else {
        return false;
    };
    if task.cancel.is_cancelled() {
        return false;
    }
    let id = task.file_id(index);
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

pub(super) fn append_reason(file: &mut FileDto, extra: &str) {
    let previous = file
        .reason
        .take()
        .map(|reason| format!("{reason} "))
        .unwrap_or_default();
    file.reason = Some(format!("{previous}{extra}"));
}

fn prepare_audio_row(
    app: &App,
    task: &RunTask,
    index: usize,
) -> (Option<crate::media::ReleaseLayout>, Option<String>) {
    let id = task.file_id(index);
    let Some(track) = task.plan.tracks.get(index) else {
        return (None, None);
    };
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
                } if task
                    .plan
                    .tracks
                    .get(*cover_track)
                    .is_some_and(|t| t.album_id == track.album_id)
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
    result: Result<AudioOutput, MediaError>,
) -> bool {
    let id = task.file_id(index);
    let Some(track) = task.plan.tracks.get(index) else {
        return false;
    };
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
            });
        });
        return true;
    }
    record_audio_activity(app, task, track, &result);
    log_audio_outcome(&app.debug_log, track, &result);
    let replacement = offer_replacement_if_needed(app, task, account, &track.id, &result).await;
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
            Err(error) if !task.cancel.is_cancelled() => apply_audio_failure(job, index, id, error),
            Err(_) => (),
        }
    });
    false
}

async fn offer_replacement_if_needed(
    app: &App,
    task: &RunTask,
    account: &Credentials,
    track_id: &str,
    result: &Result<AudioOutput, MediaError>,
) -> Option<AudioReplacement> {
    let Err(error) = result else {
        return None;
    };
    if error.code != "output_conflict" || !task.search_origin || account.access_mode.is_preview() {
        return None;
    }
    let path = error.path.as_ref()?;
    app.media
        .offer_audio_replacement(path, track_id, &task.cancel)
        .await
        .ok()
}

fn apply_audio_failure(job: &mut Job, index: usize, id: u64, error: MediaError) {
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
        job.retain_files(|file| file.id != lyrics_id);
        job.extras.remove(&lyrics_id);
        job.lyrics_by_track.remove(&index);
    }
}

fn log_audio_outcome(
    log: &crate::debug_log::DebugLog,
    track: &crate::qobuz::ResolvedTrack,
    result: &Result<AudioOutput, MediaError>,
) {
    use crate::debug_log::{DebugLogVerbosity, LogCategory, LogStatus};
    match result {
        Ok(output) => {
            if let Some(warning) = &output.warning {
                log.record(
                    LogStatus::Warning,
                    LogCategory::Download,
                    DebugLogVerbosity::Minimal,
                    "Track download warning",
                    Some(warning.message.clone()),
                    None,
                );
            }
            if let Some(cover_warning) = &output.cover_warning {
                log.record(
                    LogStatus::Warning,
                    LogCategory::Download,
                    DebugLogVerbosity::Minimal,
                    "Track cover art warning",
                    Some(cover_warning.message.clone()),
                    None,
                );
            }
            if log.allows(DebugLogVerbosity::Verbose) {
                let mut fields = serde_json::Map::new();
                fields.insert(
                    "trackId".to_owned(),
                    serde_json::Value::String(track.id.clone()),
                );
                fields.insert("reused".to_owned(), serde_json::Value::Bool(output.reused));
                log.record(
                    LogStatus::Info,
                    LogCategory::Download,
                    DebugLogVerbosity::Verbose,
                    "Track download completed",
                    None,
                    Some(fields),
                );
            }
        }
        Err(error) => {
            let status = if error.code == "preview_unavailable" {
                LogStatus::Warning
            } else {
                LogStatus::Error
            };
            let mut fields = serde_json::Map::new();
            fields.insert(
                "trackId".to_owned(),
                serde_json::Value::String(track.id.clone()),
            );
            fields.insert(
                "errorCode".to_owned(),
                serde_json::Value::String(error.code.to_owned()),
            );
            log.record(
                status,
                LogCategory::Download,
                DebugLogVerbosity::Minimal,
                "Track download failed",
                Some(error.message.clone()),
                Some(fields),
            );
        }
    }
}
