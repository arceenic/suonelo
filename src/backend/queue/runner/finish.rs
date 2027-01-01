use crate::app::App;

use super::super::{
    Job, JobMode, Phase, Queue, Status, actions::cancel, dto::aggregate, scheduler::RunTask,
};

pub(in crate::queue) fn finish_run(app: &App, task: &RunTask) {
    let dispatch = {
        let mut state = app.state();
        let epoch_matches = state.account_epoch == task.account_epoch;
        state
            .queue
            .with_dispatch(|queue| finish_run_in_queue(app, queue, task, epoch_matches))
            .1
    };
    dispatch.flush(app);
}

fn finish_run_in_queue(app: &App, queue: &mut Queue, task: &RunTask, epoch_matches: bool) {
    if let Some(job) = queue.jobs.get(&task.id)
        && job.generation != task.generation
    {
        if !(job.phase == Phase::Active && job.running) {
            queue.finish_admission(task.id, app.qobuz.recovery());
            queue.changed();
        }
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
    finish_live_run(queue, task);
    if let Some(job) = queue.jobs.get(&task.id)
        && job.phase == Phase::Finished
    {
        use crate::debug_log::{DebugLogVerbosity, LogCategory, LogStatus};
        match job.dto.status {
            Status::Failed => app.debug_log.record(
                LogStatus::Error,
                LogCategory::Download,
                DebugLogVerbosity::Minimal,
                "Download job failed",
                job.dto.reason.clone(),
                None,
            ),
            Status::Unavailable => app.debug_log.record(
                LogStatus::Warning,
                LogCategory::Download,
                DebugLogVerbosity::Minimal,
                "Download job unavailable",
                job.dto.reason.clone(),
                None,
            ),
            Status::Cancelled => app.debug_log.record(
                LogStatus::Warning,
                LogCategory::Download,
                DebugLogVerbosity::Standard,
                "Download job cancelled",
                job.dto.reason.clone(),
                None,
            ),
            Status::Completed => app.debug_log.record(
                LogStatus::Info,
                LogCategory::Download,
                DebugLogVerbosity::Standard,
                "Download job completed",
                None,
                None,
            ),
            _ => app.debug_log.record(
                LogStatus::Warning,
                LogCategory::Download,
                DebugLogVerbosity::Minimal,
                "Download job finished incomplete",
                job.dto.reason.clone(),
                None,
            ),
        }
    }
    queue.reset_idle_pause(app.qobuz.recovery());
    queue.changed();
}

fn finish_live_run(queue: &mut Queue, task: &RunTask) {
    let Some(job) = queue
        .jobs
        .get_mut(&task.id)
        .filter(|job| job.generation == task.generation)
    else {
        return;
    };
    job.running = false;
    job.active_drive_blocks.clear();
    job.dto.drive_blocked = false;
    if task.cancel.is_cancelled() {
        if job.phase != Phase::Finished {
            cancel(job);
        }
        return;
    }
    if job.resolving_additions {
        job.phase = Phase::Planning;
        job.dto.status = Status::Downloading;
        job.dto.reason = Some("Resolving newly added tracks…".into());
        return;
    }
    if queue.remaining_pending_additions(task.id).is_some() {
        queue.requeue_for_additions(task.id, "Waiting to resolve newly added tracks.");
        return;
    }
    let Some(job) = queue.jobs.get_mut(&task.id) else {
        return;
    };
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
        return;
    }
    finalize_job(job);
}

pub(in crate::queue) fn finalize_job(job: &mut Job) {
    job.phase = Phase::Finished;
    if let Some(result) = job.playlist_only_status.take() {
        (job.dto.status, job.dto.reason) = result;
        return;
    }
    let primary_kind = job.dto.mode.primary_file();
    let total = job
        .dto
        .files
        .iter()
        .filter(|file| file.kind == primary_kind)
        .count();
    let finished = job
        .dto
        .files
        .iter()
        .filter(|file| file.kind == primary_kind && file.status == Status::Completed)
        .count();
    job.dto.status = aggregate(finished, total);
    job.dto.reason = if finished == 0 {
        Some(match (job.dto.mode, total) {
            (JobMode::Booklet, 0) => {
                "Qobuz returned no downloadable booklets for this resource.".into()
            }
            (JobMode::Booklet, _) => {
                "No booklets could be finalized. Expand this row for details.".into()
            }
            (JobMode::Audio, 0) => "This resource has no downloadable audio tracks.".into(),
            (JobMode::Audio, _) => {
                "No audio tracks could be finalized. Expand this row for details.".into()
            }
        })
    } else {
        None
    };
}

pub(super) fn explicitly_cancelled(app: &App, task: &RunTask) -> bool {
    app.state().queue.jobs.get(&task.id).is_none_or(|job| {
        job.generation == task.generation && job.phase == Phase::Finished && !job.suspended
    })
}
