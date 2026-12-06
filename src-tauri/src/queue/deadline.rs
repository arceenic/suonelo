use super::{Phase, Queue};
use crate::app::App;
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

pub(super) fn next(app: &App, queue: &Queue, interval: Duration) -> Option<Deadline> {
    app.lifecycle.admission()?;
    let now = Instant::now();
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
    } else if queue.bytes_per_second > 0 || app.meter.has_pending() || !queue.rate.is_empty() {
        deadlines.push(Deadline {
            at: now + Duration::from_millis(200),
            reason: WakeReason::MeterDecay,
        });
    } else if app.meter.park() {
        deadlines.push(Deadline {
            at: now,
            reason: WakeReason::MeterDecay,
        });
    }
    if !queue.user_paused
        && !queue.suspended
        && queue
            .jobs
            .values()
            .any(|job| job.phase == Phase::Eligible && !job.running)
        && let Some(last) = queue.last_start
        && let Some(at) = last.checked_add(interval)
        && at > now
    {
        deadlines.push(Deadline {
            at,
            reason: WakeReason::Admission,
        });
    }
    if let Some(at) = app.qobuz.recovery().next_deadline() {
        deadlines.push(Deadline {
            at,
            reason: WakeReason::Cooldown,
        });
    }
    deadlines.into_iter().min_by_key(|deadline| deadline.at)
}
