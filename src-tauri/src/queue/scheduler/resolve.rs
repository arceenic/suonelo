use crate::{
    app::App,
    qobuz::{Credentials, ResolvedResource, ResourceKind},
    search::activity::Credit,
};
use std::{collections::HashSet, sync::Arc};

use crate::queue::{
    Phase, Status,
    actions::cancel,
    planning::{apply_album_plan, hold_planned_job},
    releases::ReleaseScope,
    runner::finalize_job,
};

use super::{ActiveAdditionTask, PlanTask};
pub(in crate::queue) async fn resolve_plan_task(
    app: &App,
    account: &Credentials,
    task: &PlanTask,
) -> Option<std::result::Result<Arc<ResolvedResource>, crate::qobuz::QobuzError>> {
    if task.cancel.is_cancelled() {
        return None;
    }
    if let Some(scope) = &task.addition_scope
        && let Some(album_id) = task.release_id.as_deref()
    {
        return tokio::select! {
            _ = task.cancel.cancelled() => None,
            result = async {
                let mut resource = app.qobuz.resolve_album_tracks(album_id, scope.track_ids(), account, task.limited_to_album_releases).await?;
                if let Some(url) = resource.thumbnail_url.as_deref() {
                    resource.thumbnail = app.media.thumbnail(url).await;
                }
                Ok::<_, crate::qobuz::QobuzError>(resource)
            } => Some(result.map(Arc::new)),
        };
    }
    if let Some(plan) = &task.existing {
        return Some(Ok(plan.clone()));
    }
    if let Some(album_id) = task.release_id.as_deref()
        && let Some(ReleaseScope::Tracks(ids)) = &task.release_scope
    {
        return tokio::select! {
            _ = task.cancel.cancelled() => None,
            result = async {
                let mut resource = app.qobuz.resolve_album_tracks(album_id, Some(ids), account, false).await?;
                if let Some(url) = resource.thumbnail_url.as_deref() {
                    resource.thumbnail = app.media.thumbnail(url).await;
                }
                Ok::<_, crate::qobuz::QobuzError>(resource)
            } => Some(result.map(Arc::new)),
        };
    }
    tokio::select! {
        _ = task.cancel.cancelled() => None,
        result = async {
            let mut resource = app.qobuz.resolve_resource_for_job(&task.key, account, task.limited_to_album_releases, task.smart_discography).await?;
            if matches!(task.key.kind, ResourceKind::Album | ResourceKind::Track)
                && let Some(url) = resource.thumbnail_url.as_deref()
            {
                resource.thumbnail = app.media.thumbnail(url).await;
            }
            Ok::<_, crate::qobuz::QobuzError>(resource)
        } => Some(result.map(Arc::new)),
    }
}

pub(in crate::queue) async fn resolve_batch(
    app: Arc<App>,
    account: Credentials,
    epoch: u64,
    batch_id: u64,
    tasks: Vec<PlanTask>,
) {
    for task in tasks {
        let _done = task.cancel.clone().drop_guard();
        let task_id = task.id;
        let task_generation = task.generation;
        let was_addition = task.addition_scope.is_some();
        let outcome = resolve_plan_task(&app, &account, &task).await;
        if app.lifecycle.current(task.lifecycle_cycle)
            && outcome.as_ref().is_some_and(|outcome| {
                outcome
                    .as_ref()
                    .is_err_and(|error| error.code == "invalid_token")
            })
        {
            app.reject_runtime_account(epoch);
        }
        if let Some((job_id, generation, credits, at)) = apply_resolve_outcome(
            &app,
            epoch,
            task.lifecycle_cycle,
            task_id,
            task_generation,
            was_addition,
            outcome,
        ) && app.storage.record_search_activity(&credits, 1, at).is_err()
        {
            let mut state = app.state();
            if let Some(job) = state
                .queue
                .jobs
                .get_mut(&job_id)
                .filter(|job| job.generation == generation)
            {
                job.activity_at = Some(at);
            }
        }
    }
    let mut state = app.state();
    let queue = &mut state.queue;
    if let Some(batch) = queue.batches.get_mut(&batch_id) {
        batch.planning = false;
    }
    queue.reconsider(batch_id);
    queue.apply_search_coverage();
    queue.changed();
}

async fn addition_resource(
    app: &App,
    account: &Credentials,
    task: &ActiveAdditionTask,
) -> Option<std::result::Result<Arc<ResolvedResource>, crate::qobuz::QobuzError>> {
    if task.cancel.is_cancelled() {
        None
    } else {
        tokio::select! {
            _ = task.cancel.cancelled() => None,
            result = async {
                let mut resource = app
                    .qobuz
                    .resolve_album_tracks(
                        &task.album_id,
                        task.scope.track_ids(),
                        account,
                        task.limited_to_album_releases,
                    )
                    .await?;
                if let Some(url) = resource.thumbnail_url.as_deref() {
                    resource.thumbnail = app.media.thumbnail(url).await;
                }
                Ok::<_, crate::qobuz::QobuzError>(resource)
            } => Some(result.map(Arc::new)),
        }
    }
}

pub(in crate::queue) async fn resolve_active_additions(
    app: Arc<App>,
    account: Credentials,
    epoch: u64,
    task: ActiveAdditionTask,
) {
    let _done = task.cancel.clone().drop_guard();
    let outcome = addition_resource(&app, &account, &task).await;
    if app.lifecycle.current(task.lifecycle_cycle)
        && outcome.as_ref().is_some_and(|outcome| {
            outcome
                .as_ref()
                .is_err_and(|error| error.code == "invalid_token")
        })
    {
        app.reject_runtime_account(epoch);
    }
    let mut state = app.state();
    let current_epoch = state.account_epoch;
    let queue = &mut state.queue;
    let Some(job) = queue
        .jobs
        .get_mut(&task.id)
        .filter(|job| job.generation == task.generation)
    else {
        return;
    };
    job.resolving_additions = false;
    if job.suspended || !app.lifecycle.current(task.lifecycle_cycle) {
        if job.phase == Phase::Finished {
            return;
        }
        job.suspended = true;
        job.pending_additions = Some(task.scope);
        if !job.running {
            queue.finish_suspended(task.id);
        }
        return;
    }
    if current_epoch != epoch || task.cancel.is_cancelled() {
        queue.changed();
        return;
    }
    let waiting_for_finish = job.phase == Phase::Planning;
    match outcome {
        Some(Ok(plan)) => {
            queue.merge_resolved_into_job(task.id, &plan, false);
            if waiting_for_finish {
                if queue.remaining_pending_additions(task.id).is_some() {
                    queue.requeue_for_additions(task.id, "Waiting to resolve newly added tracks.");
                } else if let Some(job) = queue.jobs.get_mut(&task.id) {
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
                    } else {
                        finalize_job(job);
                    }
                }
            }
        }
        Some(Err(error)) => {
            if waiting_for_finish && let Some(job) = queue.jobs.get_mut(&task.id) {
                finalize_job(job);
                if job.dto.status == Status::Failed {
                    job.dto.reason = Some(error.message);
                }
            }
        }
        None => {
            if waiting_for_finish && let Some(job) = queue.jobs.get_mut(&task.id) {
                cancel(job);
            }
        }
    }
    queue.changed();
}

pub(in crate::queue) fn apply_resolve_outcome(
    app: &App,
    epoch: u64,
    lifecycle_cycle: u64,
    task_id: u64,
    task_generation: u64,
    was_addition: bool,
    outcome: Option<std::result::Result<Arc<ResolvedResource>, crate::qobuz::QobuzError>>,
) -> Option<(u64, u64, HashSet<Credit>, i64)> {
    let mut state = app.state();
    let current_epoch = state.account_epoch;
    let queue = &mut state.queue;
    let job = queue
        .jobs
        .get_mut(&task_id)
        .filter(|job| job.generation == task_generation)?;
    job.running = false;
    if job.suspended || !app.lifecycle.current(lifecycle_cycle) {
        if job.phase != Phase::Finished {
            job.suspended = true;
        }
        queue.finish_suspended(task_id);
        return None;
    }
    if job.phase != Phase::Planning {
        return None;
    }
    if current_epoch != epoch {
        job.phase = Phase::Waiting;
        job.dto.status = Status::Queued;
        return None;
    }
    let mut pending_activity = None;
    match outcome {
        Some(Ok(plan)) => {
            observe_plan_metadata(app, &plan);
            pending_activity = plan_activity(job, &plan);
            if was_addition {
                queue.merge_resolved_into_job(task_id, &plan, false);
                if queue.remaining_pending_additions(task_id).is_some() {
                    queue.requeue_for_additions(task_id, "Waiting to resolve newly added tracks.");
                } else if let Some(job) = queue.jobs.get_mut(&task_id) {
                    if job.has_queued_primary_files() {
                        hold_planned_job(job);
                    } else {
                        finalize_job(job);
                    }
                }
                queue.changed();
                return pending_activity;
            }
            if job.plan.is_none() {
                match job.link.key.kind {
                    ResourceKind::Artist | ResourceKind::Label | ResourceKind::Playlist => {
                        queue.install_album_rows(task_id, &plan);
                        queue.changed();
                        return pending_activity;
                    }
                    ResourceKind::Track => {
                        if queue
                            .promote_track_to_release(task_id, plan.clone())
                            .is_some()
                        {
                            queue.changed();
                            return pending_activity;
                        }
                    }
                    ResourceKind::Album => {
                        job.release_id = Some(job.link.key.id.clone());
                        job.album_row = true;
                        apply_album_plan(job, "Album", plan.clone(), None, plan.thumbnail.clone());
                    }
                }
            }
            if queue.remaining_pending_additions(task_id).is_some() {
                queue.requeue_for_additions(task_id, "Waiting to resolve newly added tracks.");
            } else if let Some(job) = queue.jobs.get_mut(&task_id) {
                hold_planned_job(job);
            }
        }
        Some(Err(error)) => {
            if was_addition {
                finalize_job(job);
                if job.dto.status == Status::Failed {
                    job.dto.reason = Some(error.message);
                }
            } else {
                job.phase = Phase::Finished;
                job.dto.status = Status::Failed;
                job.dto.reason = Some(error.message);
            }
        }
        None => cancel(job),
    }
    queue.changed();
    pending_activity
}

fn observe_plan_metadata(app: &App, plan: &ResolvedResource) {
    for track in plan.tracks.iter().take(10) {
        app.media.observe_track_metadata(track);
    }
}

fn plan_activity(
    job: &mut crate::queue::Job,
    plan: &ResolvedResource,
) -> Option<(u64, u64, HashSet<Credit>, i64)> {
    let at = job.activity_at.take()?;
    let credits = plan
        .tracks
        .iter()
        .filter_map(|track| Credit::from_track(track, job.link.key.kind))
        .collect();
    Some((job.dto.id, job.generation, credits, at))
}
