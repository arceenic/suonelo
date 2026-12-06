use crate::{
    app::App,
    media::{self},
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
    Extra, FileDto, FileKind, FilePhase, Job, JobMode, Phase, Status, actions::cancel,
    drive_full_reason, dto::aggregate, mark_file_unavailable, planning::release_groups,
    playlists::write_playlist, scheduler::RunTask,
};

mod audio;
mod extras;
mod release;
use release::run_release;
#[cfg(test)]
pub(super) use release::settle_audio_pass;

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
    let mut state = app.state();
    if state.account_epoch != task.account_epoch {
        return None;
    }
    let queue = &mut state.queue;
    let job = queue
        .jobs
        .get_mut(&task.id)
        .filter(|job| job.generation == task.generation)?;
    if published
        && file_id.is_some_and(|id| {
            job.dto
                .files
                .iter()
                .any(|file| file.id == id && file.status == Status::Completed)
        })
    {
        return None;
    }
    let live = app.lifecycle.current(task.lifecycle_cycle)
        && !job.suspended
        && !task.cancel.is_cancelled();
    let settling = published && job.running && job.suspended && job.phase != Phase::Finished;
    if !live && !settling {
        return None;
    }
    let value = operation(job);
    queue.changed();
    Some(value)
}

pub(super) fn update_file(job: &mut Job, id: u64, operation: impl FnOnce(&mut FileDto)) {
    if let Some(file) = job.dto.files.iter_mut().find(|file| file.id == id) {
        file.generation = job.generation;
        operation(file);
    }
}

pub(super) async fn run_file_stage<
    T,
    F: Future<Output = std::result::Result<T, media::MediaError>>,
>(
    app: &App,
    task: &RunTask,
    id: u64,
    transfer: &TransferContext,
    mut work: impl FnMut() -> F,
) -> std::result::Result<T, media::MediaError> {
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

fn finish_run(app: &App, task: &RunTask) {
    let mut state = app.state();
    let epoch_matches = state.account_epoch == task.account_epoch;
    let queue = &mut state.queue;
    if queue
        .jobs
        .get(&task.id)
        .is_some_and(|job| job.generation != task.generation)
    {
        return;
    }
    queue.finish_admission(task.id, app.qobuz.recovery());
    if !epoch_matches {
        if let Some(job) = queue
            .jobs
            .get_mut(&task.id)
            .filter(|job| job.phase == Phase::Finished)
        {
            job.running = false;
        }
        queue.changed();
        return;
    }
    if !app.lifecycle.current(task.lifecycle_cycle)
        || queue.jobs.get(&task.id).is_some_and(|job| job.suspended)
    {
        if let Some(job) = queue
            .jobs
            .get_mut(&task.id)
            .filter(|job| job.phase != Phase::Finished)
        {
            job.suspended = true;
        }
        queue.finish_suspended(task.id);
        return;
    }
    if let Some(job) = queue
        .jobs
        .get_mut(&task.id)
        .filter(|job| job.generation == task.generation)
    {
        job.running = false;
        job.active_drive_blocks.clear();
        job.dto.drive_blocked = false;
        if task.cancel.is_cancelled() {
            if job.phase != Phase::Finished {
                cancel(job);
            }
            queue.reset_idle_pause(app.qobuz.recovery());
            queue.changed();
            return;
        }
        if job.resolving_additions {
            job.phase = Phase::Planning;
            job.dto.status = Status::Downloading;
            job.dto.reason = Some("Resolving newly added tracks…".into());
            queue.reset_idle_pause(app.qobuz.recovery());
            queue.changed();
            return;
        }
        if queue.remaining_pending_additions(task.id).is_some() {
            queue.requeue_for_additions(task.id, "Waiting to resolve newly added tracks.");
            queue.reset_idle_pause(app.qobuz.recovery());
            queue.changed();
            return;
        }
        let job = queue.jobs.get_mut(&task.id).unwrap();
        if job.has_queued_primary_files() {
            job.phase = Phase::Eligible;
            job.generation += 1;
            job.only_file = None;
            job.dto.status = Status::Queued;
            job.dto.reason = Some("Waiting to start.".into());
            for file in &mut job.dto.files {
                if file.status == Status::Queued {
                    file.generation = job.generation;
                }
            }
            queue.reset_idle_pause(app.qobuz.recovery());
            queue.changed();
            return;
        }
        finalize_job(job);
    }
    queue.reset_idle_pause(app.qobuz.recovery());
    queue.changed();
}

pub(super) fn finalize_job(job: &mut Job) {
    job.phase = Phase::Finished;
    if let Some(result) = job.playlist_only_status.take() {
        (job.dto.status, job.dto.reason) = result;
        return;
    }
    let primary = job
        .dto
        .files
        .iter()
        .filter(|file| file.kind == job.dto.mode.primary_file());
    let total = primary.clone().count();
    let finished = primary
        .filter(|file| file.status == Status::Completed)
        .count();
    job.dto.status = aggregate(finished, total);
    job.dto.reason = if finished == 0 {
        Some(if job.dto.mode == JobMode::Booklet {
            if total == 0 {
                "Qobuz returned no downloadable booklets for this resource.".into()
            } else {
                "No booklets could be finalized. Expand this row for details.".into()
            }
        } else if total == 0 {
            "This resource has no downloadable audio tracks.".into()
        } else {
            "No audio tracks could be finalized. Expand this row for details.".into()
        })
    } else {
        None
    };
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
            let dependency = match kind {
                FileKind::Artwork => task
                    .audio
                    .iter()
                    .any(|index| task.plan.tracks[*index].album_id == album),
                FileKind::Lyrics => task.audio.binary_search(&track).is_ok(),
                _ => false,
            };
            (task.plan.tracks[track].album_id == album
                && task.only_file.is_none_or(|id| id == file.id || dependency))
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

fn explicitly_cancelled(app: &App, task: &RunTask) -> bool {
    app.state().queue.jobs.get(&task.id).is_none_or(|job| {
        job.generation == task.generation && job.phase == Phase::Finished && !job.suspended
    })
}
