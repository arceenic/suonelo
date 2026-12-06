use super::{FileWaiter, Observer, Recovery, RecoveryNotice, RetryBudget, seconds_left, volume};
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
            let state = self.recovery.state.lock().unwrap();
            !state.suspended && !state.media_pause.is_cancelled()
        })
        .await
    }

    pub(crate) fn is_sequential(&self) -> bool {
        let state = self.recovery.state.lock().unwrap();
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
        let host = host.to_ascii_lowercase();
        let id = self.recovery.next_id.fetch_add(1, Ordering::Relaxed);
        let mut waiter = TransferWaiter {
            recovery: &self.recovery,
            id,
            active: true,
        };
        self.recovery
            .state
            .lock()
            .unwrap()
            .file_waiters
            .push_back(FileWaiter {
                id,
                job: self.job,
                limit: self.limit,
                host: host.clone(),
            });
        let mut last_report = None;
        loop {
            let notice = self.recovery.changed.notified();
            tokio::pin!(notice);
            notice.as_mut().enable();
            if cancel.is_cancelled() {
                return None;
            }
            let (permit, cooldown) = {
                let mut state = self.recovery.state.lock().unwrap();
                let cooldown = state
                    .hosts
                    .get(&host)
                    .and_then(|gate| gate.until)
                    .filter(|until| *until > Instant::now());
                if state.next_file() == Some(id) {
                    state.file_waiters.retain(|waiter| waiter.id != id);
                    state.file_count += 1;
                    *state.files_by_job.entry(self.job).or_default() += 1;
                    state.grant_number += 1;
                    let grant = state.grant_number;
                    state.last_grant.insert(self.job, grant);
                    (
                        Some(TransferPermit {
                            recovery: self.recovery.clone(),
                            job: self.job,
                            pause: state.media_pause.clone(),
                        }),
                        None,
                    )
                } else {
                    (None, cooldown)
                }
            };
            if let Some(permit) = permit {
                waiter.active = false;
                drop(waiter);
                (self.observer)(RecoveryNotice::Transferring);
                return Some(permit);
            }
            let deadline = cooldown.inspect(|until| {
                if let Some(seconds) =
                    seconds_left(*until).filter(|seconds| Some(*seconds) != last_report)
                {
                    last_report = Some(seconds);
                    (self.observer)(RecoveryNotice::RateLimited { seconds });
                }
            });
            let deadline = if self.recovery.state.lock().unwrap().suspended {
                None
            } else {
                deadline
            };
            if !await_notice(notice, Some(cancel), deadline).await {
                return None;
            }
        }
    }

    pub fn disk_full(&self, path: &Path) {
        if let Some(key) = volume(path) {
            self.recovery.state.lock().unwrap().drives.insert(key);
        }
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
    pub(super) recovery: &'a Recovery,
    pub(super) id: u64,
    pub(super) active: bool,
}

impl Drop for TransferWaiter<'_> {
    fn drop(&mut self) {
        if self.active {
            self.recovery
                .state
                .lock()
                .unwrap()
                .file_waiters
                .retain(|waiter| waiter.id != self.id);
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
    #[cfg(test)]
    pub fn rate_limited_host(&self, host: &str, retry_after: Option<&str>) {
        self.recovery.rate_limited_host(host, retry_after);
    }

    pub fn rate_limited_from_headers(&self, host: &str, headers: &reqwest::header::HeaderMap) {
        self.recovery.rate_limited_from_headers(host, headers);
    }

    pub fn success_host(&self, host: &str) {
        if let Some(gate) = self
            .recovery
            .state
            .lock()
            .unwrap()
            .hosts
            .get_mut(&host.to_ascii_lowercase())
        {
            gate.fallback = 0;
        }
    }
}

impl Drop for TransferPermit {
    fn drop(&mut self) {
        let mut state = self.recovery.state.lock().unwrap();
        state.file_count -= 1;
        if let Some(count) = state.files_by_job.get_mut(&self.job) {
            *count -= 1;
            if *count == 0 {
                state.files_by_job.remove(&self.job);
            }
        }
        self.recovery.changed.notify_waiters();
    }
}
