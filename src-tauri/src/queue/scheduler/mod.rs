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

mod admission;
mod resolve;
use admission::select_run_tasks;
#[cfg(test)]
pub(super) use admission::write_destinations;
use resolve::{resolve_active_additions, resolve_batch};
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

pub(super) fn schedule(app: &Arc<App>) -> Option<super::deadline::Deadline> {
    let (account, epoch, interval, check_paths) = {
        let mut state = app.state();
        let Some(account) = sync_recovery_and_rate(app, &mut state) else {
            return super::deadline::next(
                app,
                &state.queue,
                Duration::try_from_secs_f64(state.settings.interval_seconds)
                    .unwrap_or(Duration::MAX),
            );
        };
        let epoch = state.account_epoch;
        let interval =
            Duration::try_from_secs_f64(state.settings.interval_seconds).unwrap_or(Duration::MAX);
        let queue = &mut state.queue;
        if queue.apply_search_coverage() {
            queue.changed();
        }
        if let Some((batch_id, tasks)) = collect_plan_tasks(queue, app) {
            app.tasks.spawn(resolve_batch(
                app.clone(),
                account.clone(),
                epoch,
                batch_id,
                tasks,
            ));
        }
        for addition in collect_active_addition_tasks(queue, app) {
            app.tasks.spawn(resolve_active_additions(
                app.clone(),
                account.clone(),
                epoch,
                addition,
            ));
        }
        let paths = collect_candidate_paths(app, queue);
        (account, epoch, interval, paths)
    };
    let valid_dirs: HashSet<PathBuf> = check_paths
        .into_iter()
        .filter(|path| path.is_dir())
        .collect();
    let mut state = app.state();
    if state.closing || state.account_epoch != epoch || app.lifecycle.admission().is_none() {
        return super::deadline::next(
            app,
            &state.queue,
            Duration::try_from_secs_f64(state.settings.interval_seconds).unwrap_or(Duration::MAX),
        );
    }
    if let Some(task) = select_run_tasks(
        app,
        &mut state.queue,
        &account,
        epoch,
        interval,
        &valid_dirs,
    ) {
        app.tasks.spawn(run_job(app.clone(), account, task));
    }
    super::deadline::next(app, &state.queue, interval)
}

fn collect_candidate_paths(app: &App, queue: &Queue) -> HashSet<PathBuf> {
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

fn sync_recovery_and_rate(app: &Arc<App>, state: &mut crate::app::AppState) -> Option<Credentials> {
    if state.queue_restore_pending {
        return None;
    }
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
    if !app.lifecycle.queue_ready(state.account_epoch) {
        if let Some(admission) = app.lifecycle.begin_queue_probe(state.account_epoch) {
            app.tasks.spawn(crate::lifecycle::revalidate::queue(
                app.clone(),
                admission,
                state.account_epoch,
                state.fingerprint.clone(),
                state.vault.account_id().map(str::to_owned),
                account.clone(),
            ));
        }
        return None;
    }
    state.queue.resume();
    let api_wait = app.qobuz.api_waiting_reason(&account);
    let mut waiting_changed = false;
    for job in state
        .queue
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
        state.queue.changed();
    }
    Some(account)
}

fn collect_plan_tasks(queue: &mut Queue, app: &App) -> Option<(u64, Vec<PlanTask>)> {
    let admission = app.lifecycle.admission()?;
    let preparing = queue
        .batches
        .values()
        .filter(|batch| batch.planning)
        .count();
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
    let batch = queue.batches.get_mut(&next_batch).unwrap();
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
        let addition_scope = if job.plan.is_some() {
            job.pending_additions.take()
        } else {
            None
        };
        job.phase = Phase::Planning;
        job.running = true;
        job.dto.status = Status::Downloading;
        job.dto.reason = Some("Resolving Qobuz links and counting tracks…".into());
        tasks.push(PlanTask {
            lifecycle_cycle: admission.cycle,
            id: *job_id,
            generation: job.generation,
            key: job.link.key.clone(),
            existing: job.plan.clone(),
            release_id: job.release_id.clone(),
            release_scope: job.release_scope.clone(),
            addition_scope,
            limited_to_album_releases: job.settings.output.limited_to_album_releases,
            smart_discography: job.settings.output.smart_discography,
            cancel: app
                .lifecycle
                .bind(&job.cancel, &app.stop, &app.tasks)
                .map(|(_, cancel)| cancel)
                .unwrap_or_else(|| {
                    let cancel = CancellationToken::new();
                    cancel.cancel();
                    cancel
                }),
        });
    }
    queue.changed();
    Some((next_batch, tasks))
}

fn collect_active_addition_tasks(queue: &mut Queue, app: &App) -> Vec<ActiveAdditionTask> {
    let mut tasks = Vec::new();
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
            lifecycle_cycle: app.lifecycle.snapshot().cycle,
            id: job.dto.id,
            generation: job.generation,
            album_id,
            scope,
            limited_to_album_releases: job.settings.output.limited_to_album_releases,
            cancel: app
                .lifecycle
                .bind(&job.cancel, &app.stop, &app.tasks)
                .map(|(_, cancel)| cancel)
                .unwrap_or_else(|| {
                    let cancel = CancellationToken::new();
                    cancel.cancel();
                    cancel
                }),
        });
    }
    tasks
}
