mod api;
mod cooldown;
pub(crate) mod transfer;
mod volume;

pub(crate) use api::{ApiOutcome, ApiRequest};
use cooldown::normalize_host;
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::Notify,
    time::{Instant, sleep},
};
use tokio_util::sync::CancellationToken;
pub use transfer::TransferContext;

pub(crate) const CONCURRENT_MEDIA_LIMIT: usize = 8;
pub(crate) const SEQUENTIAL_MEDIA_LIMIT: usize = 32;
const API_LIMIT: usize = 8;
const API_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Clone, Debug)]
pub enum RecoveryNotice {
    Transferring,
    Retrying { reason: String },
    RateLimited { seconds: u64 },
    NetworkBytes { bytes: u64 },
}

type Observer = Arc<dyn Fn(RecoveryNotice) + Send + Sync>;

#[derive(Clone, Default)]
pub struct RetryBudget {
    used: Arc<Mutex<usize>>,
    observer: Option<Observer>,
    pub(crate) defer_no_response: bool,
    pub(crate) single_attempt: bool,
}

impl RetryBudget {
    pub(crate) fn validation() -> Self {
        Self {
            single_attempt: true,
            ..Self::default()
        }
    }

    pub async fn wait(&self, reason: &str) -> bool {
        let delay = {
            let mut used = self.used.lock().expect("retry budget mutex poisoned");
            let Some(delay) = [2, 5].get(*used) else {
                return false;
            };
            *used += 1;
            Duration::from_secs(*delay) + Duration::from_millis(rand::random::<u64>() % 501)
        };
        if let Some(observer) = &self.observer {
            observer(RecoveryNotice::Retrying {
                reason: reason.to_owned(),
            });
        }
        sleep(delay).await;
        true
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryDto {
    pub cooldown_seconds: Option<u64>,
    pub retry_connection: bool,
    pub worker_cap: Option<usize>,
}

#[derive(Default)]
pub struct Recovery {
    state: Mutex<State>,
    changed: Notify,
    next_id: AtomicU64,
    has_blocked_drives: AtomicBool,
}

#[derive(Default)]
struct State {
    next_api_start: Option<Instant>,
    api_count: usize,
    file_count: usize,
    sequential_media: bool,
    media_limits: HashMap<u64, usize>,
    media_pause: CancellationToken,
    suspended: bool,
    accounts: HashMap<u64, ApiGate>,
    hosts: HashMap<String, Cooldown>,
    drives: HashSet<String>,
    files_by_job: HashMap<u64, usize>,
    file_waiters: VecDeque<FileWaiter>,
    last_grant: HashMap<u64, u64>,
    grant_number: u64,
    step: api::WorkerStep,
}

#[derive(Default)]
struct ApiGate {
    phase: ApiPhase,
    fallback: u64,
}

#[derive(Default)]
enum ApiPhase {
    #[default]
    Open,
    Cooldown(Instant),
    Probe(Option<u64>),
    Blocked,
}

#[derive(Default)]
struct Cooldown {
    until: Option<Instant>,
    fallback: u64,
}

struct FileWaiter {
    id: u64,
    job: u64,
    limit: usize,
    host: String,
}

pub(crate) fn retry_after_header(headers: &reqwest::header::HeaderMap) -> Option<&str> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
}

impl Recovery {
    fn lock_state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("recovery state mutex poisoned")
    }

    pub(crate) fn account_deadline(&self, account: u64) -> Option<std::time::Instant> {
        let state = self.lock_state();
        match state.accounts.get(&account)?.phase {
            ApiPhase::Cooldown(until) if until > Instant::now() => Some(until.into_std()),
            _ => None,
        }
    }

    pub(crate) fn require_connection_retry(&self, account: u64) {
        {
            let mut state = self.lock_state();
            state.accounts.entry(account).or_default().phase = ApiPhase::Blocked;
        }
        self.changed.notify_waiters();
    }

    pub(crate) fn set_suspended(&self, suspended: bool) {
        self.lock_state().suspended = suspended;
        self.changed.notify_waiters();
    }

    pub(crate) fn set_media_paused(&self, paused: bool) {
        {
            let mut state = self.lock_state();
            if paused {
                state.media_pause.cancel();
            } else if state.media_pause.is_cancelled() {
                state.media_pause = CancellationToken::new();
            }
        }
        self.changed.notify_waiters();
    }

    pub(crate) fn admit_media(&self, job: u64, sequential: bool, limit: usize) {
        let mut state = self.lock_state();
        debug_assert!(state.media_limits.is_empty() || state.sequential_media == sequential);
        state.sequential_media = sequential;
        state.media_limits.insert(job, limit);
    }

    pub(crate) fn finish_media(&self, job: u64) {
        {
            let mut state = self.lock_state();
            state.media_limits.remove(&job);
            state.last_grant.remove(&job);
        }
        self.changed.notify_waiters();
    }

    pub(crate) fn update_media_limits(&self, limit: usize) {
        {
            let mut state = self.lock_state();
            state
                .media_limits
                .values_mut()
                .for_each(|current| *current = limit);
        }
        self.changed.notify_waiters();
    }

    pub fn status(&self, account: Option<u64>) -> RecoveryDto {
        let state = self.lock_state();
        let api = state
            .accounts
            .iter()
            .filter(|(key, _)| account.is_none_or(|account| **key == account))
            .map(|(_, gate)| gate);
        let api_until = api.clone().filter_map(|gate| match gate.phase {
            ApiPhase::Cooldown(until) => Some(until),
            _ => None,
        });
        let cooldown_seconds = state
            .hosts
            .values()
            .filter_map(|host| host.until)
            .chain(api_until)
            .filter_map(cooldown::seconds_left)
            .max();
        RecoveryDto {
            cooldown_seconds,
            retry_connection: api
                .into_iter()
                .any(|gate| matches!(gate.phase, ApiPhase::Blocked)),
            worker_cap: state.step.cap,
        }
    }

    pub fn retry_connection(&self) {
        let changed = {
            let mut state = self.lock_state();
            let mut changed = false;
            for gate in state.accounts.values_mut() {
                if matches!(gate.phase, ApiPhase::Blocked) {
                    gate.phase = ApiPhase::Probe(None);
                    changed = true;
                }
            }
            changed
        };
        if changed {
            self.changed.notify_waiters();
        }
    }

    pub(crate) fn retry_account_connection(&self, account: u64) {
        let changed = {
            let mut state = self.lock_state();
            if let Some(gate) = state.accounts.get_mut(&account)
                && matches!(gate.phase, ApiPhase::Blocked)
            {
                gate.phase = ApiPhase::Probe(None);
                true
            } else {
                false
            }
        };
        if changed {
            self.changed.notify_waiters();
        }
    }

    pub(crate) fn api_waiting_reason(&self, account: u64) -> Option<String> {
        let state = self.lock_state();
        match state.accounts.get(&account)?.phase {
            ApiPhase::Cooldown(until) => cooldown::seconds_left(until)
                .map(|seconds| format!("Qobuz is limiting API requests. Retrying in {seconds}s.")),
            ApiPhase::Probe(_) => Some("Checking the Qobuz connection…".into()),
            ApiPhase::Blocked => {
                Some("The Qobuz connection needs attention. Choose Retry connection.".into())
            }
            ApiPhase::Open => None,
        }
    }

    pub(crate) fn next_deadline(&self) -> Option<std::time::Instant> {
        let state = self.lock_state();
        if state.suspended {
            return None;
        }
        let now = Instant::now();
        state
            .accounts
            .values()
            .filter_map(|gate| match gate.phase {
                ApiPhase::Cooldown(until) => Some(until),
                _ => None,
            })
            .chain(state.hosts.values().filter_map(|gate| gate.until))
            .filter(|until| *until > now)
            .min()
            .map(Instant::into_std)
    }

    pub(crate) fn request(self: &Arc<Self>, account: u64) -> ApiRequest {
        ApiRequest {
            recovery: self.clone(),
            account,
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
        }
    }

    pub(crate) fn transfer(
        self: &Arc<Self>,
        job: u64,
        generation: u64,
        limit: usize,
        observer: impl Fn(RecoveryNotice) + Send + Sync + 'static,
    ) -> TransferContext {
        let observer: Observer = Arc::new(observer);
        TransferContext {
            recovery: self.clone(),
            job,
            generation,
            limit,
            observer,
            suspend: None,
        }
    }
}

#[cfg(test)]
mod tests;
