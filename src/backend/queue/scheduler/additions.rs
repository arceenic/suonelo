use crate::{
    app::App,
    qobuz::{Credentials, QobuzError, ResolvedResource},
};
use std::sync::Arc;

use crate::queue::{Phase, Queue, Status, actions::cancel, runner::finalize_job};

use super::{ActiveAdditionTask, resolve::resolve_album_subset};

pub(in crate::queue) async fn resolve_active_additions(
    app: Arc<App>,
    account: Credentials,
    epoch: u64,
    task: ActiveAdditionTask,
) {
    let _done = task.cancel.clone().drop_guard();
    let outcome = if task.cancel.is_cancelled() {
        None
    } else {
        resolve_album_subset(
            &app,
            &account,
            &task.cancel,
            &task.album_id,
            task.scope.track_ids(),
            task.limited_to_album_releases,
        )
        .await
    };
    if app.lifecycle.current(task.lifecycle_cycle)
        && outcome
            .as_ref()
            .is_some_and(|res| res.as_ref().is_err_and(|err| err.code == "invalid_token"))
    {
        app.reject_runtime_account(epoch);
    }
    let dispatch = {
        let mut state = app.state();
        let current_epoch = state.account_epoch;
        state
            .queue
            .with_dispatch(|queue| {
                apply_addition_update(&app, queue, current_epoch, epoch, task, outcome);
            })
            .1
    };
    dispatch.flush(&app);
}

fn apply_addition_update(
    app: &App,
    queue: &mut Queue,
    current_epoch: u64,
    epoch: u64,
    task: ActiveAdditionTask,
    outcome: Option<Result<Arc<ResolvedResource>, QobuzError>>,
) {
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
    apply_addition_outcome(queue, task.id, waiting_for_finish, outcome);
    queue.changed();
}

fn apply_addition_outcome(
    queue: &mut Queue,
    task_id: u64,
    waiting_for_finish: bool,
    outcome: Option<Result<Arc<ResolvedResource>, QobuzError>>,
) {
    match outcome {
        Some(Ok(plan)) => {
            queue.merge_resolved_into_job(task_id, &plan, false);
            if !waiting_for_finish {
                return;
            }
            if queue.remaining_pending_additions(task_id).is_some() {
                queue.requeue_for_additions(task_id, "Waiting to resolve newly added tracks.");
            } else if let Some(job) = queue.jobs.get_mut(&task_id) {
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
        Some(Err(error)) => {
            if waiting_for_finish && let Some(job) = queue.jobs.get_mut(&task_id) {
                finalize_job(job);
                if job.dto.status == Status::Failed {
                    job.dto.reason = Some(error.message);
                }
            }
        }
        None => {
            if waiting_for_finish && let Some(job) = queue.jobs.get_mut(&task_id) {
                cancel(job);
            }
        }
    }
}
