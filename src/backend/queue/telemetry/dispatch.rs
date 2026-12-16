use super::super::{Queue, QueueEvent};
use crate::app::App;
use std::sync::Arc;
use tauri::ipc::Channel;

/// Out-of-lock IPC dispatch batch extracted from `Queue` while holding `AppState`.
#[must_use]
#[derive(Default)]
pub(crate) struct PendingDispatch {
    channels: Vec<Channel<QueueEvent>>,
    events: Vec<QueueEvent>,
    wake: Option<Arc<tokio::sync::Notify>>,
}

impl PendingDispatch {
    pub(crate) fn flush(self, app: &App) {
        if !self.events.is_empty() && !self.channels.is_empty() {
            let dead = send_events(&self.channels, self.events);
            if !dead.is_empty() {
                app.state().queue.remove_channels(&dead);
            }
        }
        if let Some(wake) = self.wake {
            wake.notify_one();
        }
    }
}

fn send_events(channels: &[Channel<QueueEvent>], mut events: Vec<QueueEvent>) -> Vec<u32> {
    let mut dead = Vec::new();
    if channels.len() == 1 && events.len() == 1 {
        let Some(event) = events.pop() else {
            return dead;
        };
        if channels[0].send(event).is_err() {
            dead.push(channels[0].id());
        }
        return dead;
    }
    for event in events {
        for channel in channels {
            if !dead.contains(&channel.id()) && channel.send(event.clone()).is_err() {
                dead.push(channel.id());
            }
        }
    }
    dead
}

impl Queue {
    pub(super) fn emit(&mut self, event: QueueEvent) {
        if self.channels.len() == 1 {
            if self.channels[0].send(event).is_err() {
                self.channels.clear();
            }
            return;
        }
        if !self.channels.is_empty() {
            self.channels
                .retain(|channel| channel.send(event.clone()).is_ok());
        }
    }

    pub(crate) fn remove_channels(&mut self, dead: &[u32]) {
        self.channels
            .retain(|channel| !dead.contains(&channel.id()));
    }

    /// Runs a multi-step queue mutation under deferred IPC batching, coalescing
    /// redundant change snapshots and extracting events to flush outside `AppState`.
    pub(crate) fn with_dispatch<R>(
        &mut self,
        f: impl FnOnce(&mut Self) -> R,
    ) -> (R, PendingDispatch) {
        self.begin_dispatch();
        let result = f(self);
        let dispatch = self.finish_dispatch();
        (result, dispatch)
    }

    pub(crate) fn begin_dispatch(&mut self) {
        self.batch_depth += 1;
    }

    pub(crate) fn finish_dispatch(&mut self) -> PendingDispatch {
        self.batch_depth = self.batch_depth.saturating_sub(1);
        if self.batch_depth == 0 {
            self.take_dispatch()
        } else {
            PendingDispatch::default()
        }
    }

    /// Coalesces multi-step internal changes, flushing synchronously if called
    /// outside an outer `with_dispatch` batch (for external callers and tests).
    pub(in crate::queue) fn coalesce<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        if self.batch_depth > 0 {
            return f(self);
        }
        self.batch_depth += 1;
        let result = f(self);
        self.batch_depth -= 1;
        let dispatch = self.take_dispatch();
        if !dispatch.events.is_empty() {
            let dead = send_events(&self.channels, dispatch.events);
            if !dead.is_empty() {
                self.remove_channels(&dead);
            }
        }
        if let Some(wake) = dispatch.wake {
            wake.notify_one();
        }
        result
    }

    fn take_dispatch(&mut self) -> PendingDispatch {
        if self.pending_snapshot {
            self.pending_snapshot = false;
            self.journal_dirty = true;
            self.revision += 1;
            if !self.channels.is_empty() {
                // A full snapshot supersedes any queued delta events from this batch.
                self.pending_events.clear();
                let snapshot = QueueEvent::Snapshot(self.snapshot());
                self.pending_events.push(snapshot);
            }
        }
        let events = std::mem::take(&mut self.pending_events);
        let channels = if events.is_empty() {
            Vec::new()
        } else {
            self.channels.clone()
        };
        let wake = self.deferred_wake.then(|| self.wake.clone());
        self.deferred_wake = false;
        PendingDispatch {
            channels,
            events,
            wake,
        }
    }

    pub fn changed(&mut self) {
        if self.batch_depth > 0 {
            self.journal_dirty = true;
            self.pending_snapshot = true;
            self.deferred_wake = true;
            return;
        }
        self.journal_dirty = true;
        self.revision += 1;
        if !self.channels.is_empty() {
            let snapshot = QueueEvent::Snapshot(self.snapshot());
            self.emit(snapshot);
        }
        self.wake.notify_one();
    }
}
