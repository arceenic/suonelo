use super::{Phase, Queue};
use crate::{app::App, storage::DownloadMode};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct WakeCounters {
    pub notified: AtomicU64,
    pub active: AtomicU64,
    pub meter_decay: AtomicU64,
    pub admission: AtomicU64,
    pub cooldown: AtomicU64,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum WakeReason {
    Active,
    MeterDecay,
    Admission,
    Cooldown,
}

pub(super) struct Deadline {
    pub at: Instant,
    pub reason: WakeReason,
}

impl WakeCounters {
    pub(super) fn record(&self, reason: WakeReason) {
        match reason {
            WakeReason::Active => &self.active,
            WakeReason::MeterDecay => &self.meter_decay,
            WakeReason::Admission => &self.admission,
            WakeReason::Cooldown => &self.cooldown,
        }
        .fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
pub(super) fn next(app: &App, queue: &Queue, interval: Duration) -> Option<Deadline> {
    next_at(app, queue, interval, Instant::now())
}

pub(super) fn next_at(
    app: &App,
    queue: &Queue,
    interval: Duration,
    now: Instant,
) -> Option<Deadline> {
    app.lifecycle.admission()?;
    let mut deadlines = Vec::with_capacity(4);
    if !queue.user_paused
        && !queue.suspended
        && !queue.rate.is_empty()
        && queue.jobs.values().any(|job| {
            job.dto.files.iter().any(|file| {
                file.status == super::Status::Downloading
                    && file.phase == super::FilePhase::Transferring
            })
        })
    {
        deadlines.push(Deadline {
            at: now + Duration::from_millis(200),
            reason: WakeReason::Active,
        });
    } else if queue.bytes_per_second > 0 || !queue.rate.is_empty() {
        deadlines.push(Deadline {
            at: now + Duration::from_millis(200),
            reason: WakeReason::MeterDecay,
        });
    } else if app.meter.has_pending() || app.meter.park() {
        deadlines.push(Deadline {
            at: now,
            reason: WakeReason::MeterDecay,
        });
    }
    if let Some(deadline) = admission_deadline(queue, interval, now) {
        deadlines.push(deadline);
    }
    if let Some(at) = app.qobuz.recovery().next_deadline() {
        deadlines.push(Deadline {
            at,
            reason: WakeReason::Cooldown,
        });
    }
    deadlines.into_iter().min_by_key(|deadline| deadline.at)
}

fn admission_deadline(queue: &Queue, interval: Duration, now: Instant) -> Option<Deadline> {
    if queue.user_paused || queue.suspended {
        return None;
    }
    let sequential = queue.effective_mode == DownloadMode::Sequential;
    if sequential && !queue.admitted.is_empty() {
        return None;
    }
    let has_eligible = queue
        .jobs
        .values()
        .any(|job| job.phase == Phase::Eligible && !job.running && !job.suspended);
    if !has_eligible {
        return None;
    }
    let last = queue.last_start?;
    let at = last.checked_add(interval)?;
    (at > now).then_some(Deadline {
        at,
        reason: WakeReason::Admission,
    })
}
