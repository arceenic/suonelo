use super::Admission;
use crate::{
    app::{App, AppState},
    qobuz::Credentials,
};
use std::{sync::Arc, time::Duration};

struct Validation<'a> {
    app: &'a App,
    admission: &'a Admission,
    epoch: u64,
    fingerprint: &'a Option<String>,
    credentials: &'a Credentials,
}

impl Validation<'_> {
    fn apply<R>(&self, approve: bool, apply: impl FnOnce(&mut AppState) -> R) -> Option<R> {
        let mut state = self.app.state();
        if state.account_epoch != self.epoch
            || &state.fingerprint != self.fingerprint
            || state.closing
        {
            return None;
        }
        self.app
            .lifecycle
            .apply_queue_probe(self.admission.cycle, self.epoch, approve, || {
                apply(&mut state)
            })
    }

    fn current(&self) -> bool {
        self.apply(false, |_| ()).is_some()
    }

    fn approve(&self) {
        if self.apply(true, |_| ()).is_some() {
            self.app.wake_scheduler();
        }
    }

    fn reject(&self) {
        if let Some(Some(status)) =
            self.apply(false, |state| state.reject_runtime_account(self.epoch))
        {
            self.app.emit_account(status);
        }
    }

    fn exhausted(&self) {
        self.apply(false, |state| {
            state.queue.wake_connection_failed();
            self.app.qobuz.require_connection_retry(self.credentials);
        });
    }
}

/// Validate network and account with a real authenticated user/get response.
/// Credentials, cooldowns and account selections are never reset by wake.
pub(crate) async fn queue(
    app: Arc<App>,
    admission: Admission,
    epoch: u64,
    fingerprint: Option<String>,
    expected_id: Option<String>,
    credentials: Credentials,
) {
    let provider = app.clone();
    let account = credentials.clone();
    queue_with(
        app,
        admission,
        epoch,
        fingerprint,
        expected_id,
        credentials,
        move || {
            let provider = provider.clone();
            let account = account.clone();
            async move { provider.qobuz.live_account_identity(&account).await }
        },
    )
    .await;
}

pub(super) async fn queue_with<F, Fut>(
    app: Arc<App>,
    admission: Admission,
    epoch: u64,
    fingerprint: Option<String>,
    expected_id: Option<String>,
    credentials: Credentials,
    validate: F,
) where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<String, crate::qobuz::QobuzError>>,
{
    let Some(_probe) = app.lifecycle.claim_queue_probe(admission.cycle, epoch) else {
        return;
    };
    let validation = Validation {
        app: &app,
        admission: &admission,
        epoch,
        fingerprint: &fingerprint,
        credentials: &credentials,
    };
    for attempt in 0..3 {
        if !validation.current() {
            return;
        }
        if let Some(until) = app.qobuz.account_cooldown_deadline(&credentials) {
            tokio::select! {
                _ = app.stop.cancelled() => return,
                _ = admission.cancel.cancelled() => return,
                _ = tokio::time::sleep_until(until.into()) => {},
            }
        }
        let result = tokio::select! {
            biased;
            _ = app.stop.cancelled() => return,
            _ = admission.cancel.cancelled() => return,
            result = tokio::time::timeout(Duration::from_secs(30), validate()) => result,
        };
        if !validation.current() {
            return;
        }
        if let Ok(Ok(id)) = &result {
            if expected_id.as_ref().is_none_or(|expected| expected == id) {
                validation.approve();
            } else {
                eprintln!("Wake account identity changed; queue admission remains closed.");
            }
            return;
        }
        if result.as_ref().is_ok_and(|result| {
            result
                .as_ref()
                .is_err_and(|error| error.code == "invalid_token")
        }) {
            validation.reject();
            return;
        }
        if attempt < 2 {
            let delay = app
                .qobuz
                .recovery()
                .next_deadline()
                .map(tokio::time::Instant::from_std)
                .unwrap_or_else(|| {
                    tokio::time::Instant::now()
                        + Duration::from_secs(if attempt == 0 { 2 } else { 5 })
                });
            tokio::select! {
                _ = app.stop.cancelled() => return,
                _ = admission.cancel.cancelled() => return,
                _ = tokio::time::sleep_until(delay) => {},
            }
        }
    }
    validation.exhausted();
}

#[cfg(test)]
#[path = "revalidate_tests.rs"]
mod tests;
