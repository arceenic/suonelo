use super::cooldown::seconds_left;
use super::{
    CONCURRENT_MEDIA_LIMIT, FileWaiter, Observer, Recovery, RecoveryNotice, RetryBudget,
    SEQUENTIAL_MEDIA_LIMIT, State, normalize_host,
};
use std::{path::Path, pin::Pin, sync::Arc, sync::atomic::Ordering};
use tokio::{
    sync::futures::Notified,
    time::{Instant, sleep_until},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct TransferContext {
    pub(super) recovery: Arc<Recovery>,
    pub(super) job: u64,
    pub(super) generation: u64,
    pub(super) limit: usize,
    pub(super) observer: Observer,
    pub(super) suspend: Option<CancellationToken>,
}

impl TransferContext {
    pub(crate) fn with_suspend(mut self, token: CancellationToken) -> Self {
        self.suspend = Some(token);
        self
    }

    pub(crate) fn is_suspended(&self) -> bool {
        self.suspend
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
    }

    async fn wait_condition(
        &self,
        cancel: &CancellationToken,
        mut ready: impl FnMut() -> bool,
    ) -> bool {
        loop {
            let notice = self.recovery.changed.notified();
            tokio::pin!(notice);
            notice.as_mut().enable();
            if cancel.is_cancelled() {
                return false;
            }
            if ready() {
                return true;
            }
            if !await_notice(notice, Some(cancel), None).await {
                return false;
            }
        }
    }

    pub(crate) async fn wait_for_media(&self, cancel: &CancellationToken) -> bool {
        self.wait_condition(cancel, || {
            let state = self.recovery.lock_state();
            !state.suspended && !state.media_pause.is_cancelled()
        })
        .await
    }

    pub(crate) fn is_sequential(&self) -> bool {
        let state = self.recovery.lock_state();
        state.sequential_media && state.media_limits.contains_key(&self.job)
    }

    pub fn received(&self, bytes: u64) {
        (self.observer)(RecoveryNotice::NetworkBytes { bytes });
    }

    pub fn attempt_key(&self) -> (u64, u64) {
        (self.job, self.generation)
    }

    pub fn budget(&self) -> RetryBudget {
        RetryBudget {
            observer: Some(self.observer.clone()),
            ..RetryBudget::default()
        }
    }

    pub async fn acquire(&self, host: &str, cancel: &CancellationToken) -> Option<TransferPermit> {
        let host = normalize_host(host).into_owned();
        let id = self.recovery.next_id.fetch_add(1, Ordering::Relaxed);
        let mut waiter = self.enqueue_waiter(id, &host);
        let mut last_report = None;
        loop {
            let notice = self.recovery.changed.notified();
            tokio::pin!(notice);
            notice.as_mut().enable();
            if cancel.is_cancelled() {
                return None;
            }
            let (permit, cooldown, suspended) = self.try_acquire_slot(id, &host);
            if let Some(permit) = permit {
                waiter.active = false;
                drop(waiter);
                (self.observer)(RecoveryNotice::Transferring);
                return Some(permit);
            }
            let deadline = report_cooldown(&self.observer, cooldown, suspended, &mut last_report);
            if !await_notice(notice, Some(cancel), deadline).await {
                return None;
            }
        }
    }

    fn enqueue_waiter(&self, id: u64, host: &str) -> TransferWaiter<'_> {
        self.recovery
            .lock_state()
            .file_waiters
            .push_back(FileWaiter {
                id,
                job: self.job,
                limit: self.limit,
                host: host.to_owned(),
            });
        TransferWaiter {
            recovery: &self.recovery,
            id,
            active: true,
        }
    }

    fn try_acquire_slot(
        &self,
        id: u64,
        host: &str,
    ) -> (Option<TransferPermit>, Option<Instant>, bool) {
        let mut state = self.recovery.lock_state();
        let cooldown = state
            .hosts
            .get(host)
            .and_then(|gate| gate.until)
            .filter(|until| *until > Instant::now());
        if state.next_file() == Some(id) {
            state.file_waiters.retain(|waiter| waiter.id != id);
            state.file_count += 1;
            *state.files_by_job.entry(self.job).or_default() += 1;
            state.grant_number += 1;
            let grant = state.grant_number;
            state.last_grant.insert(self.job, grant);
            return (
                Some(TransferPermit {
                    recovery: self.recovery.clone(),
                    job: self.job,
                    pause: state.media_pause.clone(),
                }),
                None,
                false,
            );
        }
        (None, cooldown, state.suspended)
    }

    pub fn disk_full(&self, path: &Path) {
        self.recovery.block_drive(path);
    }

    pub fn wait_for_drive(&self, path: &Path, cancel: &CancellationToken) -> bool {
        !self.is_suspended()
            && !cancel.is_cancelled()
            && self.recovery.drive_blocked(path).is_none()
    }

    pub(crate) async fn wait_for_drive_release(
        &self,
        path: &Path,
        cancel: &CancellationToken,
    ) -> bool {
        self.wait_condition(cancel, || self.recovery.drive_blocked(path).is_none())
            .await
    }
}

fn report_cooldown(
    observer: &Observer,
    cooldown: Option<Instant>,
    suspended: bool,
    last_report: &mut Option<u64>,
) -> Option<Instant> {
    let deadline = cooldown.inspect(|until| {
        if let Some(seconds) = seconds_left(*until).filter(|seconds| Some(*seconds) != *last_report)
        {
            *last_report = Some(seconds);
            observer(RecoveryNotice::RateLimited { seconds });
        }
    });
    if suspended { None } else { deadline }
}

impl State {
    pub(super) fn capacity(&self) -> bool {
        self.step
            .cap
            .is_none_or(|cap| self.api_count + self.file_count < cap)
    }

    pub(super) fn next_file(&self) -> Option<u64> {
        let ceiling = if self.sequential_media {
            SEQUENTIAL_MEDIA_LIMIT
        } else {
            CONCURRENT_MEDIA_LIMIT
        };
        if self.suspended
            || self.media_pause.is_cancelled()
            || self.file_count >= ceiling
            || !self.capacity()
        {
            return None;
        }
        let now = Instant::now();
        self.file_waiters
            .iter()
            .filter(|waiter| {
                let limit = self
                    .media_limits
                    .get(&waiter.job)
                    .copied()
                    .unwrap_or(waiter.limit);
                self.files_by_job.get(&waiter.job).copied().unwrap_or(0) < limit
                    && self
                        .hosts
                        .get(&waiter.host)
                        .and_then(|host| host.until)
                        .is_none_or(|until| until <= now)
            })
            .min_by_key(|waiter| self.last_grant.get(&waiter.job).copied().unwrap_or(0))
            .map(|waiter| waiter.id)
    }
}

pub(super) async fn await_notice(
    notice: Pin<&mut Notified<'_>>,
    cancel: Option<&CancellationToken>,
    deadline: Option<Instant>,
) -> bool {
    match (cancel, deadline) {
        (Some(cancel), Some(deadline)) => {
            tokio::select! { _ = cancel.cancelled() => return false, _ = notice => (), _ = sleep_until(deadline) => () }
        }
        (Some(cancel), None) => {
            tokio::select! { _ = cancel.cancelled() => return false, _ = notice => () }
        }
        (None, Some(deadline)) => {
            tokio::select! { _ = notice => (), _ = sleep_until(deadline) => () }
        }
        (None, None) => notice.await,
    }
    true
}

struct TransferWaiter<'a> {
    recovery: &'a Recovery,
    id: u64,
    active: bool,
}

impl Drop for TransferWaiter<'_> {
    fn drop(&mut self) {
        if self.active {
            {
                let Ok(mut state) = self.recovery.state.lock() else {
                    return;
                };
                state.file_waiters.retain(|waiter| waiter.id != self.id);
            }
            self.recovery.changed.notify_waiters();
        }
    }
}

pub struct TransferPermit {
    pub(super) recovery: Arc<Recovery>,
    pub(super) job: u64,
    pub(crate) pause: CancellationToken,
}

impl TransferPermit {
    pub fn rate_limited_from_headers(&self, host: &str, headers: &reqwest::header::HeaderMap) {
        self.recovery.rate_limited_from_headers(host, headers);
    }

    pub fn success_host(&self, host: &str) {
        let host = normalize_host(host);
        if host.is_empty() {
            return;
        }
        let mut state = self.recovery.lock_state();
        if let Some(gate) = state.hosts.get_mut(host.as_ref()) {
            gate.fallback = 0;
            if gate.until.is_none() {
                state.hosts.remove(host.as_ref());
            }
        }
    }
}

impl Drop for TransferPermit {
    fn drop(&mut self) {
        {
            let Ok(mut state) = self.recovery.state.lock() else {
                return;
            };
            state.file_count = state.file_count.saturating_sub(1);
            if let Some(count) = state.files_by_job.get_mut(&self.job) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    state.files_by_job.remove(&self.job);
                }
            }
        }
        self.recovery.changed.notify_waiters();
    }
}
