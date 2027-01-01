//! Cross-platform, event-driven audio device topology and default-output watchers.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DeviceChangeKind {
    TopologyChanged,
    DefaultChanged,
}

pub(crate) type DeviceChangeCallback = Arc<dyn Fn(DeviceChangeKind) + Send + Sync>;

/// Trailing debounce window coalescing bursts of OS Bluetooth/USB hotplug notifications.
pub(crate) const WATCHER_DEBOUNCE: Duration = Duration::from_millis(200);

#[derive(Default)]
struct DebounceState {
    pending: Option<DeviceChangeKind>,
    deadline: Option<Instant>,
    stopped: bool,
}

impl DebounceState {
    fn merge(&mut self, kind: DeviceChangeKind) {
        self.pending = Some(match (self.pending, kind) {
            (Some(DeviceChangeKind::TopologyChanged), _)
            | (_, DeviceChangeKind::TopologyChanged) => DeviceChangeKind::TopologyChanged,
            _ => DeviceChangeKind::DefaultChanged,
        });
    }
}

pub(crate) struct EventDebouncer {
    window: Duration,
    state: Arc<(Mutex<DebounceState>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl EventDebouncer {
    pub(crate) fn new(window: Duration, on_emit: DeviceChangeCallback) -> Self {
        let state = Arc::new((Mutex::new(DebounceState::default()), Condvar::new()));
        let worker_state = state.clone();
        let thread = thread::Builder::new()
            .name("suonelo-audio-debounce".into())
            .spawn(move || debounce_loop(worker_state, on_emit))
            .ok();
        Self {
            window,
            state,
            thread,
        }
    }

    pub(crate) fn trigger(&self, kind: DeviceChangeKind) {
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock().expect("audio debounce mutex poisoned");
        if guard.stopped {
            return;
        }
        guard.merge(kind);
        guard.deadline = Some(Instant::now() + self.window);
        cvar.notify_one();
    }
}

impl Drop for EventDebouncer {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.state;
            let mut guard = lock.lock().expect("audio debounce mutex poisoned");
            guard.stopped = true;
            guard.pending = None;
            guard.deadline = None;
            cvar.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn debounce_loop(state: Arc<(Mutex<DebounceState>, Condvar)>, on_emit: DeviceChangeCallback) {
    let (lock, cvar) = &*state;
    loop {
        let emit_kind = {
            let mut guard = lock.lock().expect("audio debounce mutex poisoned");
            loop {
                if guard.stopped {
                    return;
                }
                let Some(deadline) = guard.deadline else {
                    guard = cvar.wait(guard).expect("audio debounce condvar poisoned");
                    continue;
                };
                let now = Instant::now();
                if now >= deadline {
                    guard.deadline = None;
                    break guard.pending.take();
                }
                let wait = deadline.saturating_duration_since(now);
                let (next, _) = cvar
                    .wait_timeout(guard, wait)
                    .expect("audio debounce condvar poisoned");
                guard = next;
            }
        };
        if let Some(kind) = emit_kind {
            on_emit(kind);
        }
    }
}

/// Event-driven OS audio device watcher that coalesces notifications on a background thread.
pub(crate) struct DeviceWatcher {
    // OS watcher MUST drop first so callbacks cannot fire after the debouncer stops.
    #[cfg(target_os = "macos")]
    _platform: macos::PlatformWatcher,
    #[cfg(windows)]
    _platform: windows::PlatformWatcher,
    #[cfg(target_os = "linux")]
    _platform: linux::PlatformWatcher,
    _debouncer: Arc<EventDebouncer>,
}

impl DeviceWatcher {
    pub(crate) fn start(on_change: DeviceChangeCallback) -> Result<Self, String> {
        let debouncer = Arc::new(EventDebouncer::new(WATCHER_DEBOUNCE, on_change));
        let trigger_debouncer = debouncer.clone();
        let cb: DeviceChangeCallback = Arc::new(move |kind| trigger_debouncer.trigger(kind));
        #[cfg(target_os = "macos")]
        let platform = macos::PlatformWatcher::start(cb)?;
        #[cfg(windows)]
        let platform = windows::PlatformWatcher::start(cb)?;
        #[cfg(target_os = "linux")]
        let platform = linux::PlatformWatcher::start(cb)?;
        #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
        let _ = cb;
        Ok(Self {
            #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
            _platform: platform,
            _debouncer: debouncer,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn burst_of_events_coalesces_into_single_topology_emission() {
        let (tx, rx) = mpsc::channel();
        let debouncer = EventDebouncer::new(
            Duration::from_millis(60),
            Arc::new(move |kind| {
                let _ = tx.send(kind);
            }),
        );
        for i in 0..6 {
            let kind = if i == 2 {
                DeviceChangeKind::TopologyChanged
            } else {
                DeviceChangeKind::DefaultChanged
            };
            debouncer.trigger(kind);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            rx.recv_timeout(Duration::from_millis(500)).unwrap(),
            DeviceChangeKind::TopologyChanged
        );
        assert!(
            rx.recv_timeout(Duration::from_millis(120)).is_err(),
            "burst must coalesce to exactly one emission"
        );
    }

    #[test]
    fn separated_events_emit_independently() {
        let (tx, rx) = mpsc::channel();
        let debouncer = EventDebouncer::new(
            Duration::from_millis(35),
            Arc::new(move |kind| {
                let _ = tx.send(kind);
            }),
        );
        debouncer.trigger(DeviceChangeKind::DefaultChanged);
        assert_eq!(
            rx.recv_timeout(Duration::from_millis(400)).unwrap(),
            DeviceChangeKind::DefaultChanged
        );
        debouncer.trigger(DeviceChangeKind::TopologyChanged);
        assert_eq!(
            rx.recv_timeout(Duration::from_millis(400)).unwrap(),
            DeviceChangeKind::TopologyChanged
        );
    }

    #[test]
    fn drop_immediately_after_trigger_exits_cleanly() {
        let debouncer = EventDebouncer::new(Duration::from_millis(200), Arc::new(|_| {}));
        debouncer.trigger(DeviceChangeKind::TopologyChanged);
        drop(debouncer);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn platform_watcher_start_and_move_drop_cleanly() {
        let watcher = DeviceWatcher::start(Arc::new(|_| {})).expect("start macOS DeviceWatcher");
        let boxed: Box<dyn Send> = Box::new(watcher);
        let handle = thread::spawn(move || {
            drop(boxed);
        });
        handle
            .join()
            .expect("DeviceWatcher move/drop thread panicked");
    }
}
