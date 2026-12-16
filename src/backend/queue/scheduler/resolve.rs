use crate::{
    app::App,
    qobuz::{Credentials, QobuzError, ResolvedResource, ResourceKind},
    search::activity::Credit,
};
use std::{collections::HashSet, sync::Arc};

use crate::queue::{
    Job, Phase, Queue, Status,
    actions::cancel,
    planning::{apply_album_plan, hold_planned_job},
    releases::ReleaseScope,
    runner::finalize_job,
};

use super::PlanTask;

pub(in crate::queue) async fn resolve_plan_task(
    app: &App,
    account: &Credentials,
    task: &PlanTask,
) -> Option<Result<Arc<ResolvedResource>, QobuzError>> {
    if task.cancel.is_cancelled() {
        return None;
    }
    if let Some(scope) = &task.addition_scope
        && let Some(album_id) = task.release_id.as_deref()
    {
        return resolve_album_subset(
            app,
            account,
            &task.cancel,
            album_id,
            scope.track_ids(),
            task.limited_to_album_releases,
        )
        .await;
    }
    if let Some(plan) = &task.existing {
        return Some(Ok(plan.clone()));
    }
    if let Some(album_id) = task.release_id.as_deref()
        && let Some(ReleaseScope::Tracks(ids)) = &task.release_scope
    {
        return resolve_album_subset(app, account, &task.cancel, album_id, Some(ids), false).await;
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
            Ok::<_, QobuzError>(resource)
        } => Some(result.map(Arc::new)),
    }
}

pub(super) async fn resolve_album_subset(
    app: &App,
    account: &Credentials,
    cancel_token: &tokio_util::sync::CancellationToken,
    album_id: &str,
    track_ids: Option<&std::collections::BTreeSet<String>>,
    limited: bool,
) -> Option<Result<Arc<ResolvedResource>, QobuzError>> {
    tokio::select! {
        _ = cancel_token.cancelled() => None,
        result = async {
            let mut resource = app
                .qobuz
                .resolve_album_tracks(album_id, track_ids, account, limited)
                .await?;
            if let Some(url) = resource.thumbnail_url.as_deref() {
                resource.thumbnail = app.media.thumbnail(url).await;
            }
            Ok::<_, QobuzError>(resource)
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
            && outcome
                .as_ref()
                .is_some_and(|res| res.as_ref().is_err_and(|err| err.code == "invalid_token"))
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
    let dispatch = {
        let mut state = app.state();
        state
            .queue
            .with_dispatch(|queue| {
                if let Some(batch) = queue.batches.get_mut(&batch_id) {
                    batch.planning = false;
                }
                queue.reconsider(batch_id);
                queue.apply_search_coverage();
                queue.changed();
            })
            .1
    };
    dispatch.flush(&app);
}

pub(in crate::queue) fn apply_resolve_outcome(
    app: &App,
    epoch: u64,
    lifecycle_cycle: u64,
    task_id: u64,
    task_generation: u64,
    was_addition: bool,
    outcome: Option<Result<Arc<ResolvedResource>, QobuzError>>,
) -> Option<(u64, u64, HashSet<Credit>, i64)> {
    let (pending_activity, dispatch) = {
        let mut state = app.state();
        let current_epoch = state.account_epoch;
        state.queue.with_dispatch(|queue| {
            apply_resolve_inner(
                app,
                queue,
                current_epoch,
                epoch,
                lifecycle_cycle,
                task_id,
                task_generation,
                was_addition,
                outcome,
            )
        })
    };
    dispatch.flush(app);
    pending_activity
}

#[allow(clippy::too_many_arguments)]
fn apply_resolve_inner(
    app: &App,
    queue: &mut Queue,
    current_epoch: u64,
    epoch: u64,
    lifecycle_cycle: u64,
    task_id: u64,
    task_generation: u64,
    was_addition: bool,
    outcome: Option<Result<Arc<ResolvedResource>, QobuzError>>,
) -> Option<(u64, u64, HashSet<Credit>, i64)> {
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
    let activity = match outcome {
        Some(Ok(plan)) => {
            let act = plan_activity(job, &plan);
            observe_plan_metadata(app, &plan);
            apply_plan_success(queue, task_id, was_addition, plan);
            act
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
            None
        }
        None => {
            cancel(job);
            None
        }
    };
    queue.changed();
    activity
}

fn apply_plan_success(
    queue: &mut Queue,
    task_id: u64,
    was_addition: bool,
    plan: Arc<ResolvedResource>,
) {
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
        return;
    }
    let Some(job) = queue.jobs.get_mut(&task_id) else {
        return;
    };
    if job.plan.is_none() {
        match job.link.key.kind {
            ResourceKind::Artist | ResourceKind::Label | ResourceKind::Playlist => {
                queue.install_album_rows(task_id, &plan);
                return;
            }
            ResourceKind::Track => {
                if queue
                    .promote_track_to_release(task_id, plan.clone())
                    .is_some()
                {
                    return;
                }
            }
            ResourceKind::Album => {
                job.release_id = Some(job.link.key.id.clone());
                job.album_row = true;
                apply_album_plan(job, "Album", plan.clone(), None, plan.thumbnail.clone());
                queue.sync_job_indexes(task_id);
            }
        }
    }
    if queue.remaining_pending_additions(task_id).is_some() {
        queue.requeue_for_additions(task_id, "Waiting to resolve newly added tracks.");
    } else if let Some(job) = queue.jobs.get_mut(&task_id) {
        hold_planned_job(job);
    }
}

fn observe_plan_metadata(app: &App, plan: &ResolvedResource) {
    for track in plan.tracks.iter().take(10) {
        app.media.observe_track_metadata(track);
    }
}

fn plan_activity(
    job: &mut Job,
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
