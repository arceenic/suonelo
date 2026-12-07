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
    recovery::{CONCURRENT_MEDIA_LIMIT, SEQUENTIAL_MEDIA_LIMIT},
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
    let mut deferred = Vec::new();
    // The first successful audio pins the layout before other tracks write to it.
    while !task.cancel.is_cancelled() {
        let pinned = app
            .state()
            .queue
            .jobs
            .get(&task.id)
            .is_some_and(|job| job.pinned.contains_key(album));
        if pinned {
            break;
        }
        let Some(index) = audio.next() else {
            break;
        };
        if download_audio(app, task, account, index, &artwork, true).await {
            deferred.push(index);
        }
    }
    let pinned = app
        .state()
        .queue
        .jobs
        .get(&task.id)
        .is_some_and(|job| job.pinned.contains_key(album));
    if pinned {
        settle_release_cover(app, task, account, album, &artwork).await;
    }
    {
        let artwork = &artwork;
        let pending = stream::iter(audio.map(|index| async move {
            download_audio(app, task, account, index, artwork, true)
                .await
                .then_some(index)
        }))
        .buffer_unordered(limit);
        settle_audio_pass(pending, deferred, &task.cancel, |index| async move {
            let budget = crate::recovery::RetryBudget::default();
            tokio::select! {
                biased;
                _ = task.cancel.cancelled() => return,
                _ = budget.wait("") => {}
            }
            download_audio(app, task, account, index, artwork, false).await;
        })
        .await;
    }
    if !pinned {
        settle_release_cover(app, task, account, album, &artwork).await;
    }
    app.media.discard_artwork(artwork).await;
    for kind in [FileKind::Lyrics, FileKind::Booklet] {
        stream::iter(release_extras(app, task, album, kind))
            .for_each_concurrent(limit, |(id, extra)| {
                download_extra_item(app, task, account, id, extra, None)
            })
            .await;
    }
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
    update_job(app, task, |job| {
        if task.only_file.is_none() || !task.audio.is_empty() {
            plan_assets_for(job, task, Some(album));
        }
    });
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

async fn stage_release_artwork(
    app: &Arc<App>,
    task: &RunTask,
    account: &Credentials,
    album: &str,
    artwork: &ArtworkCache,
) {
    for (id, extra) in release_extras(app, task, album, FileKind::Artwork) {
        if let Extra::Artwork {
            track,
            ref directory,
            ref basename,
            final_target: false,
        } = extra
        {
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
                    &task.plan.tracks[track],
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
        } else {
            download_extra_item(app, task, account, id, extra, Some(artwork)).await;
        }
    }
}
