mod audio;
mod audio_finish;
mod extras;
mod finish;
pub(super) mod release;

use crate::{
    app::App,
    media,
    qobuz::Credentials,
    recovery::{CONCURRENT_MEDIA_LIMIT, TransferContext},
    storage::DownloadMode,
};
use futures_util::{StreamExt, stream};
use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{
    Extra, FileDto, FileKind, FilePhase, Job, Phase, Status, drive_full_reason,
    mark_file_unavailable, planning::release_groups, playlists::write_playlist, scheduler::RunTask,
};
use finish::explicitly_cancelled;
pub(in crate::queue) use finish::{finalize_job, finish_run};
use release::run_release;

pub(super) fn update_job<R>(
    app: &App,
    task: &RunTask,
    operation: impl FnOnce(&mut Job) -> R,
) -> Option<R> {
    update_result(app, task, None, false, operation)
}

/// A successfully admitted atomic publish is the sole old-cycle writeback:
/// its verified receipt settles once before the interrupted attempt is retired.
pub(super) fn update_result<R>(
    app: &App,
    task: &RunTask,
    file_id: Option<u64>,
    published: bool,
    operation: impl FnOnce(&mut Job) -> R,
) -> Option<R> {
    let (value, dispatch) = {
        let mut state = app.state();
        if state.account_epoch != task.account_epoch {
            return None;
        }
        state.queue.with_dispatch(|queue| {
            let job = queue
                .jobs
                .get_mut(&task.id)
                .filter(|job| job.generation == task.generation)?;
            if published
                && file_id
                    .is_some_and(|id| job.file(id).is_some_and(|f| f.status == Status::Completed))
            {
                return None;
            }
            let live = app.lifecycle.current(task.lifecycle_cycle)
                && !job.suspended
                && !task.cancel.is_cancelled();
            let settling =
                published && job.running && job.suspended && job.phase != Phase::Finished;
            if !live && !settling {
                return None;
            }
            let value = operation(job);
            queue.changed();
            Some(value)
        })
    };
    dispatch.flush(app);
    value
}

pub(super) fn update_file(job: &mut Job, id: u64, operation: impl FnOnce(&mut FileDto)) {
    let generation = job.generation;
    if let Some(file) = job.file_mut(id) {
        file.generation = generation;
        operation(file);
    }
}

pub(super) async fn run_file_stage<T, F: Future<Output = Result<T, media::MediaError>>>(
    app: &App,
    task: &RunTask,
    id: u64,
    transfer: &TransferContext,
    mut work: impl FnMut() -> F,
) -> Result<T, media::MediaError> {
    loop {
        if !transfer.wait_for_media(&task.cancel).await {
            return Err(media::MediaError::cancelled());
        }
        let result = work().await;
        let Err(error) = &result else {
            return result;
        };
        if error.code != "disk_full" || task.cancel.is_cancelled() {
            return result;
        }
        let destination = error.path.as_deref().unwrap_or(&task.root);
        transfer.disk_full(destination);
        let Some(drive) = app.qobuz.recovery().drive_blocked(destination) else {
            return result;
        };
        let reason = drive_full_reason(&drive);
        update_job(app, task, |job| {
            job.active_drive_blocks.insert(destination.to_owned());
            job.blocked_destination = Some(destination.to_owned());
            job.dto.drive_blocked = true;
            job.dto.reason = Some(reason.clone());
            update_file(job, id, |file| {
                file.status = Status::Retrying;
                file.phase = FilePhase::Retrying;
                file.reason = Some(reason);
            });
        });
        if !transfer
            .wait_for_drive_release(destination, &task.cancel)
            .await
        {
            return Err(media::MediaError::cancelled());
        }
        update_job(app, task, |job| {
            job.active_drive_blocks.remove(destination);
            job.blocked_destination = job.active_drive_blocks.first().cloned();
            if job.active_drive_blocks.is_empty() {
                job.dto.drive_blocked = false;
                job.dto.reason = None;
            }
            update_file(job, id, |file| {
                file.status = Status::Downloading;
                file.phase = FilePhase::Connecting;
                file.reason = None;
            });
        });
    }
}

pub(super) async fn run_job(app: Arc<App>, account: Credentials, task: RunTask) {
    let _done = task.cancel.clone().drop_guard();
    let groups = release_groups(&task.plan);
    let group_limit = if task.mode == DownloadMode::Sequential {
        1
    } else {
        CONCURRENT_MEDIA_LIMIT
    };
    stream::iter(groups)
        .for_each_concurrent(group_limit, |(album, tracks)| {
            run_release(&app, &task, &account, album, tracks)
        })
        .await;
    app.state().queue.remember_playlist_paths(task.id);
    write_playlist(&app, &task).await;
    if task.cancel.is_cancelled() && explicitly_cancelled(&app, &task) {
        app.media.discard_retained_jobs(&[task.id]).await;
    }
    finish_run(&app, &task);
}

pub(super) fn release_extras(
    app: &App,
    task: &RunTask,
    album: &str,
    kind: FileKind,
) -> Vec<(u64, Extra)> {
    let state = app.state();
    let Some(job) = state
        .queue
        .jobs
        .get(&task.id)
        .filter(|job| job.generation == task.generation)
    else {
        return Vec::new();
    };
    job.dto
        .files
        .iter()
        .filter_map(|file| {
            if file.kind != kind || file.status != Status::Queued {
                return None;
            }
            let extra = job.extras.get(&file.id)?;
            let track = match extra {
                Extra::Artwork { track, .. } | Extra::Booklet { track, .. } => *track,
                Extra::Lyrics { track, audio } if !audio.as_os_str().is_empty() => *track,
                _ => return None,
            };
            let track_info = task.plan.tracks.get(track)?;
            if track_info.album_id != album {
                return None;
            }
            let dependency = match kind {
                FileKind::Artwork => task.audio.iter().any(|index| {
                    task.plan
                        .tracks
                        .get(*index)
                        .is_some_and(|t| t.album_id == album)
                }),
                FileKind::Lyrics => task.audio.binary_search(&track).is_ok(),
                _ => false,
            };
            task.only_file
                .is_none_or(|id| id == file.id || dependency)
                .then(|| (file.id, extra.clone()))
        })
        .collect()
}

pub(super) async fn final_size(path: &Path) -> Option<u64> {
    tokio::fs::metadata(path)
        .await
        .ok()
        .filter(|metadata| metadata.is_file())
        .map(|metadata| metadata.len())
}

pub(super) fn complete(
    file: &mut FileDto,
    path: PathBuf,
    quality: Option<String>,
    size: Option<u64>,
) {
    file.status = Status::Completed;
    file.progress = Some(100);
    file.phase = FilePhase::Completed;
    file.final_size_bytes = size;
    file.path = Some(path);
    file.conflict_path = None;
    file.quality = quality;
    file.reason = None;
}

pub(super) fn fail(file: &mut FileDto, reason: String) {
    file.status = Status::Failed;
    file.phase = FilePhase::Failed;
    file.reason = Some(reason);
}

pub(super) fn file_error(file: &mut FileDto, error: media::MediaError) {
    if error.code == "path_conflict"
        || error.code == "file_conflict"
        || error.code == "output_conflict"
        || error.code == "artwork_conflict"
    {
        file.conflict_path = error.path;
    }
    fail(file, error.message);
}

pub(super) fn lyric_failure(file: &mut FileDto, error: Option<media::MediaError>) {
    if error
        .as_ref()
        .is_none_or(|error| error.code == "lyrics_unavailable")
    {
        mark_file_unavailable(file, "Lyrics unavailable");
    } else if let Some(error) = error {
        file.independent_retry = error.retryable;
        file_error(file, error);
    }
}
