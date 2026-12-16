mod dispatch;
mod meter;

pub(crate) use dispatch::PendingDispatch;
pub(crate) use meter::{RateWindow, TransferMeter};

use super::{
    FilePhase, Job, Phase, Queue, QueueEvent, QueueSnapshot, Status, dto::release_progress,
    runner::update_file, scheduler::RunTask,
};
use crate::{
    app::App,
    media::{TransferPhase, TransferProgress},
    recovery::{RecoveryNotice, TransferContext},
};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tauri::ipc::Channel;

impl Queue {
    pub fn snapshot(&self) -> QueueSnapshot {
        QueueSnapshot {
            revision: self.revision,
            jobs: self.ordered_jobs().into_iter().map(Job::snapshot).collect(),
            confirmations: self
                .batches
                .values()
                .filter_map(|batch| batch.confirmation.clone())
                .collect(),
            recovery: self.recovery,
            bytes_per_second: self.bytes_per_second,
            can_clear: self.jobs.values().any(|job| job.phase != Phase::Active),
            protected_count: self
                .jobs
                .values()
                .filter(|job| job.phase == Phase::Active)
                .count(),
            effective_mode: self.effective_mode,
            requested_mode: self.requested_mode,
            live_limit: self.live_limit(),
            paused: self.user_paused,
            can_pause: self.admission_head().is_some(),
        }
    }

    pub fn subscribe(&mut self, channel: Channel<QueueEvent>) -> crate::error::Result<u32> {
        let id = channel.id();
        channel
            .send(QueueEvent::Snapshot(self.snapshot()))
            .map_err(|_| {
                crate::error::AppError::new(
                    "subscription_unavailable",
                    "queue",
                    "Live queue updates could not be connected.",
                    true,
                )
            })?;
        self.channels.push(channel);
        Ok(id)
    }

    pub fn unsubscribe(&mut self, id: u32) {
        self.channels.retain(|channel| channel.id() != id);
    }

    pub(super) fn progress(
        &mut self,
        job_id: u64,
        generation: u64,
        file_id: u64,
        progress: TransferProgress,
    ) {
        let Some(job) = self
            .jobs
            .get_mut(&job_id)
            .filter(|job| job.generation == generation && !job.cancel.is_cancelled())
        else {
            return;
        };
        let Some(file) = job.file_mut(file_id) else {
            return;
        };
        if !matches!(file.status, Status::Downloading | Status::Retrying)
            || progress.attempt < file.attempt
        {
            return;
        }
        let phase = transfer_file_phase(progress.phase);
        let amount = progress_percent(progress.received, progress.total);
        if file.attempt == progress.attempt
            && (progress.received < file.received_bytes
                || (file.phase == phase
                    && file.received_bytes == progress.received
                    && file.total_bytes == progress.total
                    && file.progress == amount))
        {
            return;
        }
        let checkpoint_boundary = file.attempt != progress.attempt || file.phase != phase;
        file.status = Status::Downloading;
        file.phase = phase;
        file.progress = amount;
        file.generation = generation;
        file.attempt = progress.attempt;
        file.received_bytes = progress.received;
        file.total_bytes = progress.total;
        file.final_size_bytes = None;
        let attempt = file.attempt;
        let received_bytes = file.received_bytes;
        let total_bytes = file.total_bytes;
        let final_size_bytes = file.final_size_bytes;
        let job_progress = release_progress(job);
        self.revision += 1;
        if !self.channels.is_empty() {
            let event = QueueEvent::Progress {
                revision: self.revision,
                job_id,
                file_id,
                generation,
                attempt,
                progress: amount,
                phase,
                received_bytes,
                total_bytes,
                final_size_bytes,
                job_progress,
            };
            if self.batch_depth > 0 {
                self.pending_events.push(event);
            } else {
                self.emit(event);
            }
        }
        if checkpoint_boundary {
            self.journal_dirty = true;
            if self.batch_depth > 0 {
                self.deferred_wake = true;
            } else {
                self.wake.notify_one();
            }
        }
    }

    pub(super) fn refresh_rate(&mut self, now: Instant) {
        let bytes_per_second = self.rate.bytes_per_second(now);
        if self.bytes_per_second == bytes_per_second {
            return;
        }
        self.bytes_per_second = bytes_per_second;
        self.revision += 1;
        if !self.channels.is_empty() {
            let event = QueueEvent::Speed {
                revision: self.revision,
                bytes_per_second,
            };
            if self.batch_depth > 0 {
                self.pending_events.push(event);
            } else {
                self.emit(event);
            }
        }
    }
}

fn transfer_file_phase(phase: TransferPhase) -> FilePhase {
    match phase {
        TransferPhase::Connecting => FilePhase::Connecting,
        TransferPhase::Transferring => FilePhase::Transferring,
        TransferPhase::Processing => FilePhase::Processing,
    }
}

fn progress_percent(received: u64, total: Option<u64>) -> Option<u8> {
    total.map(|total| {
        received
            .saturating_mul(100)
            .checked_div(total)
            .map_or(0, |pct| pct.min(99) as u8)
    })
}

pub(super) fn progress<'a>(
    app: &'a App,
    task: &'a RunTask,
    id: u64,
) -> impl Fn(TransferProgress) + Send + Sync + 'a {
    let last = Mutex::new(None::<(Instant, u64, TransferPhase)>);
    move |progress| {
        if task.cancel.is_cancelled() || !app.lifecycle.current(task.lifecycle_cycle) {
            return;
        }
        {
            let mut last = last.lock().expect("progress throttle mutex poisoned");
            if last.is_some_and(|(last, attempt, phase)| {
                last.elapsed() < Duration::from_millis(170)
                    && attempt == progress.attempt
                    && phase == progress.phase
            }) {
                return;
            }
            *last = Some((Instant::now(), progress.attempt, progress.phase));
        }
        let dispatch = {
            let mut state = app.state();
            state
                .queue
                .with_dispatch(|queue| queue.progress(task.id, task.generation, id, progress))
                .1
        };
        dispatch.flush(app);
    }
}

pub(super) fn transfer_context(app: &Arc<App>, task: &RunTask, id: u64) -> TransferContext {
    let owner = app.clone();
    let meter = app.meter.clone();
    let job_id = task.id;
    let generation = task.generation;
    let epoch = task.account_epoch;
    let cycle = task.lifecycle_cycle;
    app.qobuz
        .recovery()
        .transfer(
            job_id,
            generation,
            task.settings.max_connections.limit(),
            move |notice| {
                if let RecoveryNotice::NetworkBytes { bytes } = notice {
                    meter.record(bytes);
                    return;
                }
                let dispatch = {
                    let mut state = owner.state();
                    if state.account_epoch != epoch || !owner.lifecycle.current(cycle) {
                        return;
                    }
                    state
                        .queue
                        .with_dispatch(|queue| {
                            let Some(job) = queue.jobs.get_mut(&job_id).filter(|job| {
                                job.generation == generation && !job.cancel.is_cancelled()
                            }) else {
                                return;
                            };
                            apply_transfer_notice(job, id, notice);
                            queue.changed();
                        })
                        .1
                };
                dispatch.flush(&owner);
            },
        )
        .with_suspend(task.suspend.clone())
}

fn apply_transfer_notice(job: &mut Job, id: u64, notice: RecoveryNotice) {
    update_file(job, id, |file| match notice {
        RecoveryNotice::Transferring => {
            if file.status == Status::Retrying {
                file.progress = Some(0);
            }
            file.status = Status::Downloading;
            if matches!(file.phase, FilePhase::Queued | FilePhase::Retrying) {
                file.phase = FilePhase::Connecting;
            }
            file.reason = None;
        }
        RecoveryNotice::Retrying { reason } => {
            file.status = Status::Retrying;
            file.phase = FilePhase::Retrying;
            file.reason = Some(reason);
        }
        RecoveryNotice::RateLimited { seconds } => {
            file.status = Status::Retrying;
            file.phase = FilePhase::Retrying;
            file.reason = Some(format!(
                "This file host is limiting requests. Retrying in {seconds}s."
            ));
        }
        RecoveryNotice::NetworkBytes { .. } => {
            unreachable!("byte notices are handled before file state")
        }
    });
}
