use super::audio::download_audio;
use super::extras::download_extra_item;
use super::{file_error, release_extras, run_file_stage, update_file, update_job};
use crate::queue::{
    Extra, FileKind, FilePhase, Status, mark_file_unavailable,
    planning::plan_assets_for,
    scheduler::RunTask,
    telemetry::{progress, transfer_context},
};
use crate::{
    app::App,
    media::ArtworkCache,
    qobuz::Credentials,
    recovery::{CONCURRENT_MEDIA_LIMIT, RetryBudget, SEQUENTIAL_MEDIA_LIMIT},
    storage::DownloadMode,
};
use futures_util::{Stream, StreamExt, stream};
use std::{future::Future, sync::Arc};
use tokio_util::sync::CancellationToken;

pub(in crate::queue) async fn run_release(
    app: &Arc<App>,
    task: &RunTask,
    account: &Credentials,
    album: &str,
    tracks: Vec<usize>,
) {
    let artwork = ArtworkCache::default();
    stage_release_artwork(app, task, account, album, &artwork).await;

    let mut audio = tracks
        .into_iter()
        .filter(|index| task.audio.binary_search(index).is_ok());
    let limit = if task.mode == DownloadMode::Sequential {
        SEQUENTIAL_MEDIA_LIMIT
    } else {
        CONCURRENT_MEDIA_LIMIT
    };
    let deferred = pin_release_layout(app, task, account, album, &mut audio, &artwork).await;
    let pinned = is_album_pinned(app, task, album);
    if pinned {
        plan_release_assets(app, task, album);
        tokio::join!(
            download_planned_cover(app, task, account, album, &artwork),
            download_release_extras(app, task, account, album, FileKind::Booklet, limit),
            async {
                run_remaining_audio(app, task, account, audio, deferred, &artwork, limit).await;
                download_release_extras(app, task, account, album, FileKind::Lyrics, limit).await;
            }
        );
        app.media.discard_artwork(artwork).await;
        return;
    }

    run_remaining_audio(app, task, account, audio, deferred, &artwork, limit).await;
    settle_release_cover(app, task, account, album, &artwork).await;
    app.media.discard_artwork(artwork).await;
    for kind in [FileKind::Lyrics, FileKind::Booklet] {
        download_release_extras(app, task, account, album, kind, limit).await;
    }
}

async fn pin_release_layout(
    app: &Arc<App>,
    task: &RunTask,
    account: &Credentials,
    album: &str,
    audio: &mut impl Iterator<Item = usize>,
    artwork: &ArtworkCache,
) -> Vec<usize> {
    let mut deferred = Vec::new();
    // The first successful audio pins the layout before other tracks, cover, or booklets write to it.
    while !task.cancel.is_cancelled() && !is_album_pinned(app, task, album) {
        let Some(index) = audio.next() else {
            break;
        };
        if download_audio(app, task, account, index, artwork, true).await {
            deferred.push(index);
        }
    }
    deferred
}

fn is_album_pinned(app: &App, task: &RunTask, album: &str) -> bool {
    app.state()
        .queue
        .jobs
        .get(&task.id)
        .is_some_and(|job| job.pinned.contains_key(album))
}

async fn run_remaining_audio(
    app: &Arc<App>,
    task: &RunTask,
    account: &Credentials,
    audio: impl Iterator<Item = usize>,
    deferred: Vec<usize>,
    artwork: &ArtworkCache,
    limit: usize,
) {
    let pending = stream::iter(audio.map(|index| async move {
        download_audio(app, task, account, index, artwork, true)
            .await
            .then_some(index)
    }))
    .buffer_unordered(limit);
    settle_audio_pass(pending, deferred, &task.cancel, |index| async move {
        let budget = RetryBudget::default();
        tokio::select! {
            biased;
            _ = task.cancel.cancelled() => return,
            _ = budget.wait("") => {}
        }
        download_audio(app, task, account, index, artwork, false).await;
    })
    .await;
}

async fn download_release_extras(
    app: &Arc<App>,
    task: &RunTask,
    account: &Credentials,
    album: &str,
    kind: FileKind,
    limit: usize,
) {
    if task.cancel.is_cancelled() {
        return;
    }
    stream::iter(release_extras(app, task, album, kind))
        .for_each_concurrent(limit, |(id, extra)| {
            download_extra_item(app, task, account, id, extra, None)
        })
        .await;
}

pub(in crate::queue) async fn settle_audio_pass<F: Future<Output = ()>>(
    pending: impl Stream<Item = Option<usize>>,
    mut deferred: Vec<usize>,
    cancel: &CancellationToken,
    mut replay: impl FnMut(usize) -> F,
) {
    let mut pending = std::pin::pin!(pending);
    while let Some(index) = pending.next().await {
        deferred.extend(index);
    }
    deferred.sort_unstable();
    for index in deferred {
        if cancel.is_cancelled() {
            break;
        }
        replay(index).await;
    }
}

fn plan_release_assets(app: &App, task: &RunTask, album: &str) {
    if task.cancel.is_cancelled() {
        return;
    }
    update_job(app, task, |job| {
        if task.only_file.is_none() || !task.audio.is_empty() {
            plan_assets_for(job, task, Some(album));
        }
    });
}

async fn download_planned_cover(
    app: &Arc<App>,
    task: &RunTask,
    account: &Credentials,
    album: &str,
    artwork: &ArtworkCache,
) {
    if task.cancel.is_cancelled() {
        return;
    }
    for (id, extra) in release_extras(app, task, album, FileKind::Artwork) {
        if matches!(
            extra,
            Extra::Artwork {
                final_target: false,
                ..
            }
        ) {
            update_job(app, task, |job| {
                update_file(job, id, |file| {
                    mark_file_unavailable(file, "The cover has no verified output folder.")
                })
            });
        } else {
            download_extra_item(app, task, account, id, extra, Some(artwork)).await;
        }
    }
}

pub(in crate::queue) async fn settle_release_cover(
    app: &Arc<App>,
    task: &RunTask,
    account: &Credentials,
    album: &str,
    artwork: &ArtworkCache,
) {
    if task.cancel.is_cancelled() {
        return;
    }
    plan_release_assets(app, task, album);
    download_planned_cover(app, task, account, album, artwork).await;
}

async fn stage_release_artwork(
    app: &Arc<App>,
    task: &RunTask,
    account: &Credentials,
    album: &str,
    artwork: &ArtworkCache,
) {
    for (id, extra) in release_extras(app, task, album, FileKind::Artwork) {
        let Extra::Artwork {
            track,
            ref directory,
            ref basename,
            final_target: false,
        } = extra
        else {
            download_extra_item(app, task, account, id, extra, Some(artwork)).await;
            continue;
        };
        let Some(track_info) = task.plan.tracks.get(track) else {
            continue;
        };
        if task.cancel.is_cancelled() {
            break;
        }
        let transfer = transfer_context(app, task, id);
        if !transfer.wait_for_media(&task.cancel).await {
            break;
        }
        update_job(app, task, |job| {
            update_file(job, id, |file| {
                file.status = Status::Downloading;
                file.phase = FilePhase::Connecting;
            })
        });
        let result = run_file_stage(app, task, id, &transfer, || {
            app.media.prestage_artwork(
                track_info,
                directory,
                &task.root,
                task.settings.output.artwork,
                basename,
                &transfer,
                &task.cancel,
                artwork,
                progress(app, task, id),
            )
        })
        .await;
        update_job(app, task, |job| {
            update_file(job, id, |file| match result {
                Ok(()) => file.status = Status::Queued,
                Err(error) if !task.cancel.is_cancelled() => file_error(file, error),
                Err(_) => (),
            });
        });
    }
}
