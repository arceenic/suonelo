use super::cooldown::cooldown_deadline;
use super::transfer::await_notice;
use super::{API_INTERVAL, API_LIMIT, ApiPhase, Recovery};
use std::sync::Arc;
use tokio::time::Instant;

#[derive(Clone, Copy)]
pub(crate) enum ApiOutcome<'a> {
    Success,
    TimedOut,
    Transient,
    Rejected,
    RateLimited(Option<&'a str>),
}

#[derive(Default)]
pub(super) struct WorkerStep {
    pub(super) cap: Option<usize>,
    pub(super) epoch: u64,
    pub(super) successes: u8,
}

impl WorkerStep {
    pub(super) fn finish(&mut self, epoch: u64, outcome: ApiOutcome<'_>) {
        if epoch != self.epoch {
            return;
        }
        match outcome {
            ApiOutcome::TimedOut => {
                self.successes = 0;
                let reduced = Some(if matches!(self.cap, Some(1 | 2)) {
                    1
                } else {
                    2
                });
                if reduced != self.cap {
                    self.cap = reduced;
                    self.epoch += 1;
                }
            }
            ApiOutcome::Success if self.cap.is_some() => {
                self.successes += 1;
                if self.successes == 3 {
                    self.cap = match self.cap {
                        Some(1) => Some(2),
                        Some(2) => Some(4),
                        _ => None,
                    };
                    self.successes = 0;
                    self.epoch += 1;
                }
            }
            ApiOutcome::Success => (),
            _ => self.successes = 0,
        }
    }
}

pub(crate) struct ApiRequest {
    pub(super) recovery: Arc<Recovery>,
    pub(super) account: u64,
    pub(super) id: u64,
}

impl ApiRequest {
    pub async fn acquire(&self) -> ApiPermit<'_> {
        loop {
            let notice = self.recovery.changed.notified();
            tokio::pin!(notice);
            notice.as_mut().enable();
            let deadline = {
                let mut state = self.recovery.lock_state();
                if state.suspended {
                    None
                } else {
                    let now = Instant::now();
                    let next_start = state.next_api_start.filter(|next| *next > now);
                    let within_limit = state.api_count < API_LIMIT && state.capacity();
                    let gate = state.accounts.entry(self.account).or_default();
                    if matches!(gate.phase, ApiPhase::Cooldown(until) if until <= now) {
                        gate.phase = ApiPhase::Probe(None);
                    }
                    let (eligible, probe, cooldown) = match gate.phase {
                        ApiPhase::Open => (true, false, None),
                        ApiPhase::Probe(owner) if owner.is_none_or(|id| id == self.id) => {
                            (true, true, None)
                        }
                        ApiPhase::Cooldown(until) => (false, false, Some(until)),
                        _ => (false, false, None),
                    };
                    if eligible && next_start.is_none() && within_limit {
                        if probe {
                            gate.phase = ApiPhase::Probe(Some(self.id));
                        }
                        state.api_count += 1;
                        state.next_api_start = Some(now + API_INTERVAL);
                        return ApiPermit {
                            request: self,
                            probe,
                            epoch: state.step.epoch,
                            active: true,
                        };
                    }
                    cooldown.or(next_start.filter(|_| eligible))
                }
            };
            let _ = await_notice(notice, None, deadline).await;
        }
    }

    pub fn block_probe(&self) {
        let changed = {
            let mut state = self.recovery.lock_state();
            let gate = state.accounts.entry(self.account).or_default();
            if matches!(gate.phase, ApiPhase::Probe(Some(id)) if id == self.id) {
                gate.phase = ApiPhase::Blocked;
                true
            } else {
                false
            }
        };
        if changed {
            self.recovery.changed.notify_waiters();
        }
    }
}

impl Drop for ApiRequest {
    fn drop(&mut self) {
        let changed = {
            let Ok(mut state) = self.recovery.state.lock() else {
                return;
            };
            let gate = state.accounts.entry(self.account).or_default();
            if matches!(gate.phase, ApiPhase::Probe(Some(id)) if id == self.id) {
                gate.phase = ApiPhase::Probe(None);
                true
            } else {
                false
            }
        };
        if changed {
            self.recovery.changed.notify_waiters();
        }
    }
}

pub(crate) struct ApiPermit<'a> {
    pub(super) request: &'a ApiRequest,
    pub(super) probe: bool,
    pub(super) epoch: u64,
    pub(super) active: bool,
}

impl ApiPermit<'_> {
    pub fn probing(&self) -> bool {
        self.probe
    }

    pub fn finish(mut self, outcome: ApiOutcome<'_>) {
        {
            let mut state = self.request.recovery.lock_state();
            state.step.finish(self.epoch, outcome);
            let gate = state.accounts.entry(self.request.account).or_default();
            let owns_probe =
                matches!(gate.phase, ApiPhase::Probe(Some(id)) if id == self.request.id);
            match outcome {
                ApiOutcome::Success => {
                    gate.fallback = 0;
                    if owns_probe {
                        gate.phase = ApiPhase::Open;
                    }
                }
                ApiOutcome::RateLimited(header) => {
                    let until = cooldown_deadline(header, &mut gate.fallback);
                    let until = match gate.phase {
                        ApiPhase::Cooldown(current) => current.max(until),
                        _ => until,
                    };
                    gate.phase = ApiPhase::Cooldown(until);
                }
                ApiOutcome::Rejected if owns_probe => gate.phase = ApiPhase::Probe(None),
                _ => (),
            }
            state.api_count = state.api_count.saturating_sub(1);
            self.active = false;
        }
        self.request.recovery.changed.notify_waiters();
    }
}

impl Drop for ApiPermit<'_> {
    fn drop(&mut self) {
        if self.active {
            {
                let Ok(mut state) = self.request.recovery.state.lock() else {
                    return;
                };
                state.api_count = state.api_count.saturating_sub(1);
            }
            self.request.recovery.changed.notify_waiters();
        }
    }
}
