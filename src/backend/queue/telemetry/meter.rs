use std::{
    collections::VecDeque,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct TransferMeter {
    pending_bytes: AtomicU64,
    wake_latched: AtomicBool,
    wake: OnceLock<Arc<tokio::sync::Notify>>,
}

impl TransferMeter {
    pub(crate) fn set_wake(&self, wake: Arc<tokio::sync::Notify>) {
        let _ = self.wake.set(wake);
        if self.pending_bytes.load(Ordering::SeqCst) > 0
            && let Some(wake) = self.wake.get()
        {
            wake.notify_one();
        }
    }

    /// Unlatches the wakeup flag before checking pending bytes under `SeqCst`
    /// Dekker ordering so a concurrent `record()` cannot lose a scheduler wakeup.
    pub(in crate::queue) fn park(&self) -> bool {
        self.wake_latched.store(false, Ordering::SeqCst);
        self.pending_bytes.load(Ordering::SeqCst) > 0
    }

    pub(crate) fn record(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        self.pending_bytes.fetch_add(bytes, Ordering::SeqCst);
        if !self.wake_latched.swap(true, Ordering::SeqCst)
            && let Some(wake) = self.wake.get()
        {
            wake.notify_one();
        }
    }

    pub(crate) fn drain(&self) -> u64 {
        self.wake_latched.store(false, Ordering::SeqCst);
        self.pending_bytes.swap(0, Ordering::SeqCst)
    }

    pub(crate) fn has_pending(&self) -> bool {
        self.pending_bytes.load(Ordering::SeqCst) > 0
    }
}

#[derive(Default)]
pub(crate) struct RateWindow {
    samples: VecDeque<(Instant, u64)>,
}

impl RateWindow {
    pub(in crate::queue) fn record(&mut self, now: Instant, bytes: u64) {
        self.samples.push_back((now, bytes));
    }

    pub(in crate::queue) fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub(in crate::queue) fn bytes_per_second(&mut self, now: Instant) -> u64 {
        while self
            .samples
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= Duration::from_secs(1))
        {
            self.samples.pop_front();
        }
        self.samples
            .iter()
            .fold(0_u64, |sum, (_, bytes)| sum.saturating_add(*bytes))
    }
}
