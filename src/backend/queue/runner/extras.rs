use super::{
    complete, file_error, final_size, lyric_failure, run_file_stage, update_file, update_job,
    update_result,
};
use crate::queue::{
    Extra, FilePhase, Job, Status, TrackLyricsDto, TrackLyricsState,
    planning::{fallback_sequence, refresh_cover_warnings},
    scheduler::RunTask,
    telemetry::{progress, transfer_context},
};
use crate::{
    app::App,
    media::{self, ArtworkCache, AudioRequest},
    qobuz::Credentials,
    recovery::TransferContext,
};
use std::{path::PathBuf, sync::Arc};

pub(in crate::queue) async fn download_extra_item(
    app: &Arc<App>,
    task: &RunTask,
    account: &Credentials,
    id: u64,
    extra: Extra,
    artwork_cache: Option<&ArtworkCache>,
) {
    match extra {
        Extra::Artwork {
            track,
            directory,
            basename,
            final_target: true,
        } => {
            download_artwork(app, task, id, track, directory, basename, artwork_cache).await;
        }
        Extra::Artwork {
            final_target: false,
            ..
        }
        | Extra::Playlist => (),
        Extra::Booklet {
            track,
            directory,
            source,
        } => download_booklet(app, task, id, track, directory, source).await,
        Extra::Lyrics { track, audio } => {
            download_lyrics(app, task, account, id, track, audio).await;
        }
    }
}

pub(in crate::queue) async fn download_artwork(
    app: &Arc<App>,
    task: &RunTask,
    id: u64,
    track: usize,
    directory: PathBuf,
    basename: String,
    artwork_cache: Option<&ArtworkCache>,
) {
    let Some(track_info) = task.plan.tracks.get(track) else {
        return;
    };
    let Some(transfer) = start_extra_stage(app, task, id).await else {
        return;
    };
    let transfer_ref = &transfer;
    let directory = &directory;
    let basename = &basename;
    let result = run_file_stage(app, task, id, transfer_ref, || async move {
        app.media
            .download_artwork(
                track_info,
                directory,
                task.settings.output.artwork,
                basename,
                transfer_ref,
                &task.cancel,
                artwork_cache,
                progress(app, task, id),
            )
            .await
            .map(|output| {
                let size = output
                    .width
                    .zip(output.height)
                    .map(|(width, height)| format!("{width} × {height} px"))
                    .unwrap_or_else(|| output.resolution.label().to_owned());
                (output.path, Some(size), output.reused)
            })
    })
    .await;
    finish_extra_stage(app, task, id, result, Some(track)).await;
}

pub(in crate::queue) async fn download_booklet(
    app: &Arc<App>,
    task: &RunTask,
    id: u64,
    track: usize,
    directory: PathBuf,
    source: media::BookletSource,
) {
    let Some(track_info) = task.plan.tracks.get(track) else {
        return;
    };
    let Some(transfer) = start_extra_stage(app, task, id).await else {
        return;
    };
    let transfer_ref = &transfer;
    let directory = &directory;
    let source = &source;
    let result = run_file_stage(app, task, id, transfer_ref, || async move {
        app.media
            .download_booklet(
                source,
                &track_info.album_id,
                directory,
                transfer_ref,
                &task.cancel,
                progress(app, task, id),
            )
            .await
            .map(|path| (path, None, false))
    })
    .await;
    finish_extra_stage(app, task, id, result, None).await;
}

pub(in crate::queue) async fn download_lyrics(
    app: &Arc<App>,
    task: &RunTask,
    account: &Credentials,
    id: u64,
    track: usize,
    audio: PathBuf,
) {
    let Some(track_info) = task.plan.tracks.get(track) else {
        return;
    };
    let Some(transfer) = start_extra_stage(app, task, id).await else {
        return;
    };
    let transfer_ref = &transfer;
    let audio = &audio;
    let result = run_file_stage(app, task, id, transfer_ref, || async move {
        let artwork_cache = ArtworkCache::default();
        let request = AudioRequest {
            #[cfg(target_os = "macos")]
            require_full_duration: false,
            replacement: None,
            artwork_cache: &artwork_cache,
            cover_basename: &task.settings.output.cover_filename,
            client: &app.qobuz,
            credentials: account,
            track: track_info,
            options: &task.settings.output,
            root: &task.root,
            pinned: None,
            transfer: transfer_ref,
            sequence: fallback_sequence(&task.plan, track),
        };
        app.media
            .download_external_lyrics(request, audio, &task.cancel)
            .await
    })
    .await;
    finish_lyrics_stage(app, task, id, track, result).await;
}

pub(in crate::queue) async fn finish_lyrics_stage(
    app: &Arc<App>,
    task: &RunTask,
    id: u64,
    track: usize,
    result: Result<media::LyricsOutput, media::MediaError>,
) {
    let size = match &result {
        Ok(output) => final_size(&output.path).await,
        Err(_) => None,
    };
    let audio_id = task.file_id(track);
    update_result(app, task, Some(id), result.is_ok(), |job| match result {
        Ok(output) => {
            update_file(job, id, |file| {
                complete(file, output.path.clone(), None, size);
            });
            update_file(job, audio_id, |file| {
                file.lyrics = Some(TrackLyricsDto {
                    state: TrackLyricsState::Ready,
                    file_id: Some(id),
                    path: Some(output.path.to_string_lossy().into_owned()),
                    source: Some(output.source),
                    timed: Some(output.timed),
                    reason: None,
                });
            });
        }
        Err(error) if !task.cancel.is_cancelled() => apply_lyrics_failure(job, id, audio_id, error),
        Err(_) => (),
    });
}

fn apply_lyrics_failure(job: &mut Job, id: u64, audio_id: u64, error: media::MediaError) {
    let lyrics_dto = if error.code == "lyrics_unavailable" {
        TrackLyricsDto {
            state: TrackLyricsState::Unavailable,
            file_id: Some(id),
            path: None,
            source: None,
            timed: None,
            reason: Some("Lyrics unavailable".into()),
        }
    } else {
        TrackLyricsDto {
            state: TrackLyricsState::Failed,
            file_id: Some(id),
            path: None,
            source: None,
            timed: None,
            reason: Some(error.message.clone()),
        }
    };
    update_file(job, id, |file| lyric_failure(file, Some(error)));
    update_file(job, audio_id, |file| {
        file.lyrics = Some(lyrics_dto);
    });
}

pub(in crate::queue) async fn start_extra_stage(
    app: &Arc<App>,
    task: &RunTask,
    id: u64,
) -> Option<TransferContext> {
    if task.cancel.is_cancelled() {
        return None;
    }
    let transfer = transfer_context(app, task, id);
    if !transfer.wait_for_media(&task.cancel).await {
        return None;
    }
    update_job(app, task, |job| {
        update_file(job, id, |file| {
            file.status = Status::Downloading;
            file.phase = FilePhase::Connecting;
            file.reason = None;
        })
    });
    Some(transfer)
}

pub(in crate::queue) async fn finish_extra_stage(
    app: &Arc<App>,
    task: &RunTask,
    id: u64,
    result: Result<(PathBuf, Option<String>, bool), media::MediaError>,
    artwork: Option<usize>,
) {
    let size = match &result {
        Ok((path, _, _)) => final_size(path).await,
        Err(_) => None,
    };
    update_result(app, task, Some(id), result.is_ok(), |job| {
        update_file(job, id, |file| match result {
            Ok((path, quality, reused)) => {
                complete(file, path, quality, size);
                file.reused = reused;
            }
            Err(error) if !task.cancel.is_cancelled() => file_error(file, error),
            Err(_) => (),
        });
        if let Some(index) = artwork
            && let Some(track_info) = task.plan.tracks.get(index)
        {
            refresh_cover_warnings(job, &task.plan, &track_info.album_id);
        }
    });
}
