use crate::app::App;
use std::{collections::HashSet, path::PathBuf};
use tokio_util::sync::CancellationToken;

use super::{ActiveAdditionTask, PlanTask};
use crate::queue::{Job, Phase, Queue, Status, is_pending_audio};

pub(super) fn collect_candidate_paths(app: &App, queue: &Queue) -> HashSet<PathBuf> {
    let mut paths = HashSet::new();
    for job in queue
        .jobs
        .values()
        .filter(|job| job.phase == Phase::Eligible)
    {
        if let Some(dest) = job.settings.destination(&app.root) {
            paths.insert(dest);
        }
        for layout in job.pinned.values() {
            paths.insert(layout.album_root.clone());
        }
    }
    paths
}

pub(super) fn active_releases(queue: &Queue, candidates: &[u64]) -> Option<HashSet<String>> {
    candidates
        .iter()
        .any(|id| {
            queue
                .jobs
                .get(id)
                .is_some_and(|job| job.search_coverage.is_some())
        })
        .then(|| {
            queue
                .jobs
                .values()
                .filter(|job| {
                    job.phase == Phase::Active || (job.running && job.phase == Phase::Finished)
                })
                .filter_map(|job| job.plan.as_ref())
                .flat_map(|plan| plan.tracks.iter().map(|track| track.album_id.clone()))
                .collect()
        })
}

pub(super) fn available_root(
    app: &App,
    job: &Job,
    valid_dirs: &HashSet<PathBuf>,
) -> Option<PathBuf> {
    job.settings
        .destination(&app.root)
        .filter(|root| valid_dirs.contains(root))
        .or_else(|| {
            let plan = job.plan.as_ref()?;
            let pinned = plan
                .tracks
                .iter()
                .enumerate()
                .filter(|(index, _)| {
                    let id = job.audio_file_id(*index);
                    job.file(id).is_some_and(|file| is_pending_audio(job, file))
                })
                .map(|(_, track)| job.pinned.get(&track.album_id))
                .collect::<Option<Vec<_>>>()?;
            pinned
                .iter()
                .all(|layout| valid_dirs.contains(&layout.album_root))
                .then(|| {
                    pinned
                        .first()
                        .copied()
                        .or_else(|| job.pinned.values().next())
                        .map(|layout| layout.album_root.clone())
                })
                .flatten()
        })
}

pub(super) fn collect_plan_tasks(queue: &mut Queue, app: &App) -> Option<(u64, Vec<PlanTask>)> {
    let admission = app.lifecycle.admission()?;
    let preparing = queue.batches.values().filter(|b| b.planning).count();
    let next_batch = (preparing < 2)
        .then(|| {
            queue
                .batches
                .iter()
                .find(|(id, batch)| {
                    !batch.planning
                        && batch.jobs.iter().any(|job_id| {
                            queue
                                .jobs
                                .get(job_id)
                                .is_some_and(|job| job.batch == **id && job.phase == Phase::Waiting)
                        })
                })
                .map(|(id, _)| *id)
        })
        .flatten()?;
    let batch = queue.batches.get_mut(&next_batch)?;
    batch.planning = true;
    let mut tasks = Vec::new();
    for job_id in &batch.jobs {
        let Some(job) = queue
            .jobs
            .get_mut(job_id)
            .filter(|job| job.batch == next_batch && job.phase == Phase::Waiting)
        else {
            continue;
        };
        tasks.push(build_plan_task(job, app, admission.cycle));
    }
    queue.changed();
    Some((next_batch, tasks))
}

fn build_plan_task(job: &mut Job, app: &App, cycle: u64) -> PlanTask {
    let addition_scope = if job.plan.is_some() {
        job.pending_additions.take()
    } else {
        None
    };
    job.phase = Phase::Planning;
    job.running = true;
    job.dto.status = Status::Downloading;
    job.dto.reason = Some("Resolving Qobuz links and counting tracks…".into());
    PlanTask {
        lifecycle_cycle: cycle,
        id: job.dto.id,
        generation: job.generation,
        key: job.link.key.clone(),
        existing: job.plan.clone(),
        release_id: job.release_id.clone(),
        release_scope: job.release_scope.clone(),
        addition_scope,
        limited_to_album_releases: job.settings.output.limited_to_album_releases,
        smart_discography: job.settings.output.smart_discography,
        cancel: bind_job_cancel(app, &job.cancel),
    }
}

fn bind_job_cancel(app: &App, cancel: &CancellationToken) -> CancellationToken {
    app.lifecycle
        .bind(cancel, &app.stop, &app.tasks)
        .map(|(_, bound)| bound)
        .unwrap_or_else(|| {
            let cancelled = CancellationToken::new();
            cancelled.cancel();
            cancelled
        })
}

pub(super) fn collect_active_addition_tasks(
    queue: &mut Queue,
    app: &App,
) -> Vec<ActiveAdditionTask> {
    let mut tasks = Vec::new();
    let cycle = app.lifecycle.snapshot().cycle;
    for job in queue.jobs.values_mut() {
        if job.phase != Phase::Active || job.resolving_additions || job.cancel.is_cancelled() {
            continue;
        }
        let Some(album_id) = job.release_id.clone() else {
            continue;
        };
        let Some(scope) = job.pending_additions.take() else {
            continue;
        };
        job.resolving_additions = true;
        tasks.push(ActiveAdditionTask {
            lifecycle_cycle: cycle,
            id: job.dto.id,
            generation: job.generation,
            album_id,
            scope,
            limited_to_album_releases: job.settings.output.limited_to_album_releases,
            cancel: bind_job_cancel(app, &job.cancel),
        });
    }
    tasks
}
