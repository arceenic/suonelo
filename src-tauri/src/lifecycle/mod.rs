pub(crate) mod revalidate;
mod service;

use serde::Serialize;
use std::sync::{Arc, Mutex};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PowerEvent {
    Suspend,
    Resume,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Phase {
    Awake,
    Suspending,
    Suspended,
    Resuming,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    pub cycle: u64,
    pub phase: Phase,
}

struct State {
    snapshot: Snapshot,
    cancel: CancellationToken,
    visible: bool,
    speculative: CancellationToken,
    validated: Option<(u64, u64)>,
    probe: Option<QueueProbe>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ProbePhase {
    Queued,
    Running,
    Finished,
}

struct QueueProbe {
    key: (u64, u64),
    phase: ProbePhase,
}

pub(super) struct ProbeRun<'a> {
    lifecycle: &'a Lifecycle,
    key: (u64, u64),
}

impl Drop for ProbeRun<'_> {
    fn drop(&mut self) {
        let mut state = self
            .lifecycle
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(probe) = &mut state.probe
            && probe.key == self.key
            && probe.phase == ProbePhase::Running
        {
            probe.phase = ProbePhase::Finished;
        }
    }
}

/// A captured admission is invalid forever after sleep entry, even after wake.
#[derive(Clone)]
pub(crate) struct Admission {
    pub cycle: u64,
    pub cancel: CancellationToken,
}

pub(crate) struct Lifecycle {
    state: Mutex<State>,
    events: mpsc::UnboundedSender<(PowerEvent, u64)>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<(PowerEvent, u64)>>>,
    pub changed: Notify,
}

impl Default for Lifecycle {
    fn default() -> Self {
        let (events, receiver) = mpsc::unbounded_channel();
        Self {
            state: Mutex::new(State {
                snapshot: Snapshot {
                    cycle: 0,
                    phase: Phase::Awake,
                },
                cancel: CancellationToken::new(),
                visible: true,
                speculative: CancellationToken::new(),
                validated: None,
                probe: None,
            }),
            events,
            receiver: Mutex::new(Some(receiver)),
            changed: Notify::new(),
        }
    }
}

impl Lifecycle {
    pub fn snapshot(&self) -> Snapshot {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .snapshot
    }

    pub fn admission(&self) -> Option<Admission> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        (state.snapshot.phase == Phase::Awake).then(|| Admission {
            cycle: state.snapshot.cycle,
            cancel: state.cancel.clone(),
        })
    }

    pub fn current(&self, cycle: u64) -> bool {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.snapshot.cycle == cycle && state.snapshot.phase == Phase::Awake
    }

    pub fn queue_ready(&self, epoch: u64) -> bool {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.snapshot.phase == Phase::Awake
            && (state.snapshot.cycle == 0 || state.validated == Some((state.snapshot.cycle, epoch)))
    }

    pub fn begin_queue_probe(&self, epoch: u64) -> Option<Admission> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let key = (state.snapshot.cycle, epoch);
        if state.snapshot.phase != Phase::Awake
            || state.validated == Some(key)
            || state.probe.as_ref().is_some_and(|probe| probe.key == key)
        {
            return None;
        }
        state.probe = Some(QueueProbe {
            key,
            phase: ProbePhase::Queued,
        });
        Some(Admission {
            cycle: key.0,
            cancel: state.cancel.clone(),
        })
    }

    pub fn approve_queue(&self, cycle: u64, epoch: u64) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.snapshot.phase != Phase::Awake || state.snapshot.cycle != cycle {
            return false;
        }
        state.validated = Some((cycle, epoch));
        true
    }

    pub fn retry_queue_validation(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state
            .probe
            .as_ref()
            .is_some_and(|probe| probe.phase == ProbePhase::Finished)
        {
            state.probe = None;
        }
    }

    pub(super) fn claim_queue_probe(&self, cycle: u64, epoch: u64) -> Option<ProbeRun<'_>> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.snapshot.phase != Phase::Awake || state.snapshot.cycle != cycle {
            return None;
        }
        let probe = state.probe.as_mut()?;
        if probe.key != (cycle, epoch) || probe.phase != ProbePhase::Queued {
            return None;
        }
        probe.phase = ProbePhase::Running;
        Some(ProbeRun {
            lifecycle: self,
            key: (cycle, epoch),
        })
    }

    /// Caller holds AppState; commit a short state/recovery update atomically
    /// against sleep, external account approval and explicit retry. No I/O/await.
    pub(super) fn apply_queue_probe<R>(
        &self,
        cycle: u64,
        epoch: u64,
        approve: bool,
        apply: impl FnOnce() -> R,
    ) -> Option<R> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let key = (cycle, epoch);
        if state.snapshot.phase != Phase::Awake
            || state.snapshot.cycle != cycle
            || state.validated == Some(key)
            || !state
                .probe
                .as_ref()
                .is_some_and(|probe| probe.key == key && probe.phase == ProbePhase::Running)
        {
            return None;
        }
        if approve {
            state.validated = Some(key);
        }
        Some(apply())
    }

    /// Background visibility only defers speculative work; user audio and
    /// transfers use admission(), which remains open while the OS is awake.
    pub fn speculative_admission(&self) -> Option<Admission> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        (state.visible && state.snapshot.phase == Phase::Awake).then(|| Admission {
            cycle: state.snapshot.cycle,
            cancel: state.speculative.clone(),
        })
    }

    pub fn set_visible(&self, visible: bool) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.visible == visible {
            return false;
        }
        state.visible = visible;
        state.speculative.cancel();
        if visible && state.snapshot.phase == Phase::Awake {
            state.speculative = CancellationToken::new();
        }
        true
    }

    pub fn bind(
        &self,
        parent: &CancellationToken,
        stop: &CancellationToken,
        tasks: &tokio_util::task::TaskTracker,
    ) -> Option<(u64, CancellationToken)> {
        let admission = self.admission()?;
        let cancel = parent.child_token();
        let linked = cancel.clone();
        let stop = stop.clone();
        tasks.spawn(async move {
            tokio::select! { _ = admission.cancel.cancelled() => {}, _ = stop.cancelled() => {}, _ = linked.cancelled() => return }
            linked.cancel();
        });
        Some((admission.cycle, cancel))
    }

    /// OS callbacks only close admission/cancel tokens and enqueue a transition.
    pub fn notify(&self, event: PowerEvent) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        match event {
            PowerEvent::Suspend
                if matches!(state.snapshot.phase, Phase::Awake | Phase::Resuming) =>
            {
                state.snapshot.cycle += 1;
                state.snapshot.phase = Phase::Suspending;
                state.cancel.cancel();
                state.speculative.cancel();
            }
            PowerEvent::Resume
                if matches!(state.snapshot.phase, Phase::Suspending | Phase::Suspended) =>
            {
                state.snapshot.phase = Phase::Resuming;
            }
            _ => return,
        }
        let _ = self.events.send((event, state.snapshot.cycle));
        self.changed.notify_waiters();
    }

    fn suspended(&self, cycle: u64) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.snapshot.cycle == cycle && state.snapshot.phase == Phase::Suspending {
            state.snapshot.phase = Phase::Suspended;
        }
    }

    fn reopen(&self, cycle: u64) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.snapshot.cycle != cycle || state.snapshot.phase != Phase::Resuming {
            return false;
        }
        state.cancel = CancellationToken::new();
        if state.visible {
            state.speculative = CancellationToken::new();
        }
        state.snapshot.phase = Phase::Awake;
        self.changed.notify_waiters();
        true
    }

    pub async fn wait_awake(&self, stop: &CancellationToken) -> Option<Admission> {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Some(admission) = self.admission() {
                return Some(admission);
            }
            tokio::select! { _ = stop.cancelled() => return None, _ = changed => {} }
        }
    }

    pub fn start(self: &Arc<Self>, app: Arc<crate::app::App>) {
        if let Some(receiver) = self
            .receiver
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            app.tasks.clone().spawn(service::run(app, receiver));
        }
    }
}

#[cfg(test)]
mod tests;
