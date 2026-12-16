use super::Admission;
use crate::{
    app::{App, AppState},
    qobuz::{Credentials, QobuzError},
};
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;

const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_ATTEMPTS: usize = 3;

struct Validation<'a> {
    app: &'a App,
    admission: &'a Admission,
    epoch: u64,
    fingerprint: &'a Option<String>,
    credentials: &'a Credentials,
}

impl Validation<'_> {
    fn apply<R>(&self, approve: bool, apply: impl FnOnce(&mut AppState) -> R) -> Option<R> {
        if self.admission.cancel.is_cancelled() || self.app.stop.is_cancelled() {
            return None;
        }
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
        if let Some((status, dispatch)) = self.apply(false, |state| {
            state.queue.begin_dispatch();
            let status = state.reject_runtime_account(self.epoch);
            let dispatch = state.queue.finish_dispatch();
            (status, dispatch)
        }) {
            dispatch.flush(self.app);
            if let Some(status) = status {
                self.app.emit_account(status);
            }
        }
    }

    fn exhausted(&self) {
        if let Some(dispatch) = self.apply(false, |state| {
            state
                .queue
                .with_dispatch(|queue| queue.wake_connection_failed())
                .1
        }) {
            dispatch.flush(self.app);
            self.app.qobuz.require_connection_retry(self.credentials);
        }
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
    Fut: std::future::Future<Output = Result<String, QobuzError>>,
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
    for attempt in 0..MAX_ATTEMPTS {
        if !validation.current() {
            return;
        }
        if !wait_account_cooldown(&app, &admission, &credentials).await {
            return;
        }
        let Some(outcome) = run_probe_attempt(&app, &admission, &validate).await else {
            return;
        };
        if !validation.current() {
            return;
        }
        match outcome {
            Ok(id) => {
                if expected_id.as_ref().is_none_or(|expected| expected == &id) {
                    validation.approve();
                } else {
                    eprintln!("Wake account identity changed; queue admission remains closed.");
                }
                return;
            }
            Err(error) if error.code == "invalid_token" => {
                validation.reject();
                return;
            }
            Err(error) if !error.retryable => {
                validation.exhausted();
                return;
            }
            Err(_) if attempt + 1 < MAX_ATTEMPTS => {
                if !wait_retry_backoff(&app, &admission, &credentials, attempt).await {
                    return;
                }
            }
            Err(_) => {}
        }
    }
    validation.exhausted();
}

async fn wait_account_cooldown(
    app: &App,
    admission: &Admission,
    credentials: &Credentials,
) -> bool {
    let Some(until) = app.qobuz.account_cooldown_deadline(credentials) else {
        return true;
    };
    sleep_cancellable(app, admission, until.into()).await
}

async fn run_probe_attempt<F, Fut>(
    app: &App,
    admission: &Admission,
    validate: &F,
) -> Option<Result<String, QobuzError>>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<String, QobuzError>>,
{
    let outcome = tokio::select! {
        biased;
        _ = app.stop.cancelled() => return None,
        _ = admission.cancel.cancelled() => return None,
        result = tokio::time::timeout(PROBE_TIMEOUT, validate()) => result,
    };
    Some(outcome.unwrap_or_else(|_| {
        Err(QobuzError {
            code: "api_timeout",
            message: "The Qobuz validation request timed out.".into(),
            retryable: true,
        })
    }))
}

async fn wait_retry_backoff(
    app: &App,
    admission: &Admission,
    credentials: &Credentials,
    attempt: usize,
) -> bool {
    let delay = app
        .qobuz
        .account_cooldown_deadline(credentials)
        .map(Instant::from_std)
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(if attempt == 0 { 2 } else { 5 }));
    sleep_cancellable(app, admission, delay).await
}

async fn sleep_cancellable(app: &App, admission: &Admission, deadline: Instant) -> bool {
    tokio::select! {
        biased;
        _ = app.stop.cancelled() => false,
        _ = admission.cancel.cancelled() => false,
        _ = tokio::time::sleep_until(deadline) => true,
    }
}

#[cfg(test)]
#[path = "revalidate_tests.rs"]
mod tests;
