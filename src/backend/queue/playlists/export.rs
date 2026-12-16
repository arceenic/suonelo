use super::PlaylistGroup;
use crate::{app::App, qobuz::ResourceKind};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::queue::{
    Extra, FileDto, FileKind, FilePhase, Job, Phase, Queue, Status,
    planning::{item, next_file},
    runner::{
        complete, file_error, final_size, run_file_stage, update_file, update_job, update_result,
    },
    scheduler::RunTask,
    telemetry::transfer_context,
};

impl Queue {
    pub(in crate::queue) fn ready_playlist_exports(&self) -> Vec<(u64, u64)> {
        self.playlists
            .iter()
            .filter_map(|(group_id, group)| {
                if !group.pending || group.saved.is_empty() || !self.playlist_ready(group, None) {
                    return None;
                }
                let owner = self.playlist_owner(group)?;
                let job = self.jobs.get(&owner)?;
                (job.settings.output.create_playlist
                    || job
                        .dto
                        .files
                        .iter()
                        .any(|file| file.kind == FileKind::Playlist))
                .then_some((*group_id, owner))
            })
            .collect()
    }

    pub(in crate::queue) fn queue_playlist_exports(&mut self) {
        self.coalesce(|queue| {
            for (group_id, id) in queue.ready_playlist_exports() {
                let Some(job) = queue.jobs.get_mut(&id) else {
                    continue;
                };
                if job.running || job.phase != Phase::Finished {
                    continue;
                }
                let file_id = playlist_file(job);
                let previous_status = job.file(file_id).map(|file| file.status);
                update_file(job, file_id, |file| {
                    file.status = Status::Queued;
                    file.independent_retry = true;
                });
                let settings = job.settings.clone();
                if queue
                    .retry(
                        id,
                        &settings,
                        "Waiting to export the playlist.",
                        Some(file_id),
                    )
                    .is_ok()
                {
                    if let Some(group) = queue.playlists.get_mut(&group_id) {
                        group.pending = false;
                    }
                } else if let (Some(job), Some(status)) = (queue.jobs.get_mut(&id), previous_status)
                {
                    update_file(job, file_id, |file| file.status = status);
                }
            }
        });
    }
}

pub(in crate::queue) fn should_write_playlist(job: &Job, task: &RunTask) -> bool {
    let pending_export = job.dto.files.iter().any(|file| {
        file.kind == FileKind::Playlist
            && file.status == Status::Queued
            && task.only_file.is_none_or(|id| id == file.id)
    });
    if job.playlist.is_some() {
        return pending_export;
    }
    job.link.key.kind == ResourceKind::Playlist
        && !job.paths.is_empty()
        && (pending_export
            || task.settings.output.create_playlist
                && task.audio.iter().any(|index| job.paths.contains_key(index)))
}

/// Ensures the job has a `FileKind::Playlist` row synced with `Extra::Playlist`
/// and `independent_retry = true` without assuming `job.plan` or tracks exist.
pub(in crate::queue) fn playlist_file(job: &mut Job) -> u64 {
    if let Some(id) = job
        .dto
        .files
        .iter()
        .find(|file| file.kind == FileKind::Playlist)
        .map(|file| file.id)
    {
        if let Some(file) = job.file_mut(id) {
            file.independent_retry = true;
        }
        job.insert_extra(id, Extra::Playlist);
        return id;
    }
    let id = next_file(job);
    let mut file = if let Some(track) = job.plan.as_ref().and_then(|plan| plan.tracks.first()) {
        item(
            id,
            FileKind::Playlist,
            "Playlist export".into(),
            track,
            None,
        )
    } else {
        FileDto {
            id,
            kind: FileKind::Playlist,
            title: "Playlist export".into(),
            album: (!job.dto.title.is_empty()).then(|| job.dto.title.clone()),
            edition: job.dto.edition.clone(),
            disc: None,
            status: Status::Queued,
            progress: Some(0),
            generation: job.generation,
            attempt: 0,
            phase: FilePhase::Queued,
            received_bytes: 0,
            total_bytes: None,
            final_size_bytes: None,
            quality: None,
            path: None,
            conflict_path: None,
            replacement_token: None,
            reason: None,
            reused: false,
            independent_retry: true,
            lyrics: None,
        }
    };
    file.independent_retry = true;
    job.push_file(file);
    job.insert_extra(id, Extra::Playlist);
    id
}

pub(in crate::queue) struct PlaylistInput {
    pub(in crate::queue) title: String,
    pub(in crate::queue) source_id: String,
    recorded: Option<PathBuf>,
    pub(in crate::queue) paths: Vec<PathBuf>,
    group: Option<u64>,
}

pub(in crate::queue) fn playlist_input(queue: &mut Queue, task: &RunTask) -> Option<PlaylistInput> {
    let job = queue
        .jobs
        .get(&task.id)
        .filter(|job| job.generation == task.generation)?;
    if task.cancel.is_cancelled() || !should_write_playlist(job, task) {
        return None;
    }
    let Some(member) = &job.playlist else {
        return Some(PlaylistInput {
            title: task.plan.title.clone(),
            source_id: job.link.key.id.clone(),
            recorded: job.playlist_path.clone(),
            paths: job.paths.values().cloned().collect(),
            group: None,
        });
    };
    let group_id = member.group;
    let group: &PlaylistGroup = queue.playlists.get(&group_id)?;
    let ready =
        queue.playlist_owner(group) == Some(task.id) && queue.playlist_ready(group, Some(task.id));
    let group = queue.playlists.get_mut(&group_id)?;
    if !ready {
        group.pending = true;
        return None;
    }
    group.pending = false;
    Some(PlaylistInput {
        title: group.title.clone(),
        source_id: group.source_id.clone(),
        recorded: group.output.clone(),
        paths: group.saved.values().cloned().collect(),
        group: Some(group_id),
    })
}

pub(in crate::queue) async fn write_playlist(app: &Arc<App>, task: &RunTask) {
    if task.cancel.is_cancelled() || task.settings.output.booklet_only {
        return;
    }
    let input = {
        let mut state = app.state();
        let (input, dispatch) =
            state
                .queue
                .with_dispatch(|queue| match playlist_input(queue, task) {
                    Some(input) => Some(input),
                    None => {
                        if let Some(job) = queue
                            .jobs
                            .get_mut(&task.id)
                            .filter(|job| job.generation == task.generation)
                        {
                            job.playlist_reserved = false;
                            queue.changed();
                        }
                        None
                    }
                });
        drop(state);
        dispatch.flush(app);
        let Some(input) = input else {
            return;
        };
        input
    };
    let gate = transfer_context(app, task, 0);
    if !gate.wait_for_media(&task.cancel).await {
        restore_pending_group(app, input.group);
        return;
    }
    let Some(file_id) = update_job(app, task, |job| {
        let file_id = playlist_file(job);
        job.playlist_reserved = false;
        update_file(job, file_id, |file| {
            file.status = Status::Downloading;
            file.phase = FilePhase::Processing;
            file.reason = None;
        });
        file_id
    }) else {
        restore_pending_group(app, input.group);
        return;
    };
    let transfer = transfer_context(app, task, file_id);
    let destination = input
        .recorded
        .as_deref()
        .and_then(Path::parent)
        .unwrap_or(&task.root);
    let result = run_file_stage(app, task, file_id, &transfer, || async {
        app.media
            .wait_for_drive(destination, &transfer, &task.cancel)?;
        app.media
            .write_playlist(
                &input.title,
                &input.source_id,
                &task.root,
                input.recorded.as_deref(),
                &input.paths,
                task.settings.output.safe_mode,
                &task.cancel,
            )
            .await
    })
    .await;
    let size = match &result {
        Ok(path) => final_size(path).await,
        Err(_) => None,
    };
    let recorded_path = result.as_ref().ok().cloned();
    let updated = update_result(
        app,
        task,
        Some(file_id),
        result.is_ok(),
        |job| match result {
            Ok(path) => {
                job.playlist_path = Some(path.clone());
                update_file(job, file_id, |file| complete(file, path, None, size));
            }
            Err(error) if !task.cancel.is_cancelled() => {
                update_file(job, file_id, |file| file_error(file, error));
            }
            Err(_) => (),
        },
    );
    if updated.is_some()
        && let (Some(group_id), Some(path)) = (input.group, recorded_path)
        && let Some(group) = app.state().queue.playlists.get_mut(&group_id)
    {
        group.output = Some(path);
    }
}

fn restore_pending_group(app: &App, group_id: Option<u64>) {
    let Some(group_id) = group_id else {
        return;
    };
    if let Some(group) = app.state().queue.playlists.get_mut(&group_id) {
        group.pending = true;
    }
}
