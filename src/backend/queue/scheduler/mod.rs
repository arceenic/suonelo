mod additions;
pub(super) mod admission;
mod collect;
mod resolve;

use crate::{
    app::App,
    media::AudioReplacement,
    qobuz::{Credentials, ResolvedResource, ResourceKind},
    storage::{DownloadMode, Settings},
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

use super::{Phase, Queue, Status, releases::ReleaseScope, runner::run_job};
use additions::resolve_active_additions;
use admission::select_run_tasks;
use collect::{collect_active_addition_tasks, collect_candidate_paths, collect_plan_tasks};
use resolve::resolve_batch;

pub(super) struct PlanTask {
    pub(super) lifecycle_cycle: u64,
    pub(super) id: u64,
    pub(super) generation: u64,
    pub(super) key: crate::qobuz::ResourceKey,
    pub(super) existing: Option<Arc<ResolvedResource>>,
    pub(super) release_id: Option<String>,
    pub(super) release_scope: Option<ReleaseScope>,
    pub(super) addition_scope: Option<ReleaseScope>,
    pub(super) limited_to_album_releases: bool,
    pub(super) smart_discography: bool,
    pub(super) cancel: CancellationToken,
}

pub(super) struct ActiveAdditionTask {
    lifecycle_cycle: u64,
    id: u64,
    generation: u64,
    album_id: String,
    scope: ReleaseScope,
    limited_to_album_releases: bool,
    cancel: CancellationToken,
}

pub(super) struct RunTask {
    pub(super) id: u64,
    pub(super) generation: u64,
    pub(super) settings: Settings,
    pub(super) root: PathBuf,
    pub(super) plan: Arc<ResolvedResource>,
    pub(super) cancel: CancellationToken,
    pub(super) audio: Vec<usize>,
    pub(super) audio_file_ids: HashMap<usize, u64>,
    pub(super) only_file: Option<u64>,
    pub(super) account_epoch: u64,
    pub(super) lifecycle_cycle: u64,
    pub(super) suspend: CancellationToken,
    pub(super) search_origin: bool,
    pub(super) kind: ResourceKind,
    pub(super) replacement: Option<(u64, AudioReplacement)>,
    pub(super) mode: DownloadMode,
}

impl RunTask {
    pub(super) fn file_id(&self, index: usize) -> u64 {
        self.audio_file_ids
            .get(&index)
            .copied()
            .unwrap_or(index as u64 + 1)
    }
}

pub async fn scheduler(app: Arc<App>) {
    loop {
        if app.stop.is_cancelled() {
            break;
        }
        let notice = app.schedule_wake.notified();
        tokio::pin!(notice);
        notice.as_mut().enable();
        let scheduled = app.clone();
        let deadline = tokio::task::spawn_blocking(move || schedule(&scheduled))
            .await
            .ok()
            .flatten();
        app.checkpoint_queue().await;
        if let Some(deadline) = deadline {
            tokio::select! {
                _ = app.stop.cancelled() => break,
                _ = notice => { app.scheduler_wakes.notified.fetch_add(1, std::sync::atomic::Ordering::Relaxed); },
                _ = tokio::time::sleep_until(deadline.at.into()) => app.scheduler_wakes.record(deadline.reason),
            }
        } else {
            tokio::select! {
                _ = app.stop.cancelled() => break,
                _ = notice => { app.scheduler_wakes.notified.fetch_add(1, std::sync::atomic::Ordering::Relaxed); },
            }
        }
    }
}

struct ScheduledPrep {
    account: Credentials,
    epoch: u64,
    interval: Duration,
    plan_batch: Option<(u64, Vec<PlanTask>)>,
    additions: Vec<ActiveAdditionTask>,
    check_paths: HashSet<PathBuf>,
}

fn schedule_interval(settings: &Settings) -> Duration {
    Duration::try_from_secs_f64(settings.interval_seconds).unwrap_or(Duration::MAX)
}

pub(super) fn schedule(app: &Arc<App>) -> Option<super::deadline::Deadline> {
    let (prep, dispatch1) = prepare_schedule_phase(app);
    dispatch1.flush(app);
    let prep = match prep {
        Ok(prep) => prep,
        Err(deadline) => return deadline,
    };
    if let Some((batch_id, tasks)) = prep.plan_batch {
        app.tasks.spawn(resolve_batch(
            app.clone(),
            prep.account.clone(),
            prep.epoch,
            batch_id,
            tasks,
        ));
    }
    for addition in prep.additions {
        app.tasks.spawn(resolve_active_additions(
            app.clone(),
            prep.account.clone(),
            prep.epoch,
            addition,
        ));
    }
    let valid_dirs: HashSet<PathBuf> = prep
        .check_paths
        .into_iter()
        .filter(|path| path.is_dir())
        .collect();
    let ((run_task, deadline), dispatch2) = {
        let mut state = app.state();
        let current_interval = schedule_interval(&state.settings);
        let ready = !state.closing
            && state.account_epoch == prep.epoch
            && app.lifecycle.admission().is_some();
        let now = Instant::now();
        state.queue.with_dispatch(|queue| {
            let task = ready
                .then(|| {
                    select_run_tasks(
                        app,
                        queue,
                        &prep.account,
                        prep.epoch,
                        prep.interval,
                        &valid_dirs,
                        now,
                    )
                })
                .flatten();
            let active_interval = if ready {
                prep.interval
            } else {
                current_interval
            };
            let deadline = super::deadline::next_at(app, queue, active_interval, now);
            (task, deadline)
        })
    };
    dispatch2.flush(app);
    if let Some(task) = run_task {
        app.tasks.spawn(run_job(app.clone(), prep.account, task));
    }
    deadline
}

fn prepare_schedule_phase(
    app: &Arc<App>,
) -> (
    Result<ScheduledPrep, Option<super::deadline::Deadline>>,
    super::PendingDispatch,
) {
    let mut state = app.state();
    let interval = schedule_interval(&state.settings);
    if state.queue_restore_pending {
        return (
            Err(super::deadline::next_at(
                app,
                &state.queue,
                interval,
                Instant::now(),
            )),
            super::PendingDispatch::default(),
        );
    }
    state.queue.begin_dispatch();
    sync_recovery_and_rate(app, &mut state);
    let account = prepare_scheduler_account(app, &mut state);
    let result = match account {
        None => Err(super::deadline::next_at(
            app,
            &state.queue,
            interval,
            Instant::now(),
        )),
        Some((account, epoch)) => {
            let queue = &mut state.queue;
            if queue.apply_search_coverage() {
                queue.changed();
            }
            Ok(ScheduledPrep {
                account,
                epoch,
                interval,
                plan_batch: collect_plan_tasks(queue, app),
                additions: collect_active_addition_tasks(queue, app),
                check_paths: collect_candidate_paths(app, queue),
            })
        }
    };
    let dispatch = state.queue.finish_dispatch();
    (result, dispatch)
}

fn sync_recovery_and_rate(app: &Arc<App>, state: &mut crate::app::AppState) {
    let now = Instant::now();
    let drained = app.meter.drain();
    if drained > 0 {
        state.queue.rate.record(now, drained);
    }
    state.queue.refresh_rate(now);
    state.queue.reset_idle_pause(app.qobuz.recovery());
    let recovery = app.qobuz.recovery_status(state.account.as_ref());
    if state.queue.recovery != recovery {
        state.queue.recovery = recovery;
        state.queue.changed();
    }
    for job in state.queue.jobs.values_mut() {
        for path in std::mem::take(&mut job.drive_retry) {
            app.qobuz.recovery().release_drive(&path);
        }
    }
}

fn prepare_scheduler_account(
    app: &Arc<App>,
    state: &mut crate::app::AppState,
) -> Option<(Credentials, u64)> {
    if state.closing || state.ensure_ready().is_err() || app.lifecycle.admission().is_none() {
        return None;
    }
    #[cfg(target_os = "linux")]
    if state
        .vault_write
        .as_ref()
        .is_some_and(|write| write.authorized)
    {
        return None;
    }
    let account = state.account.clone()?;
    let epoch = state.account_epoch;
    if !app.lifecycle.queue_ready(epoch) {
        if let Some(admission) = app.lifecycle.begin_queue_probe(epoch) {
            app.tasks.spawn(crate::lifecycle::revalidate::queue(
                app.clone(),
                admission,
                epoch,
                state.fingerprint.clone(),
                state.vault.account_id().map(str::to_owned),
                account,
            ));
        }
        return None;
    }
    state.queue.resume();
    update_planning_status(app, &mut state.queue, &account);
    Some((account, epoch))
}

fn update_planning_status(app: &App, queue: &mut Queue, account: &Credentials) {
    let api_wait = app.qobuz.api_waiting_reason(account);
    let mut waiting_changed = false;
    for job in queue
        .jobs
        .values_mut()
        .filter(|job| job.phase == Phase::Planning)
    {
        let reason = api_wait
            .as_deref()
            .unwrap_or("Resolving Qobuz links and counting tracks…");
        let status = if api_wait.is_some() {
            Status::Queued
        } else {
            Status::Downloading
        };
        if job.dto.status != status || job.dto.reason.as_deref() != Some(reason) {
            job.dto.status = status;
            job.dto.reason = Some(reason.into());
            waiting_changed = true;
        }
    }
    if waiting_changed {
        queue.changed();
    }
}
