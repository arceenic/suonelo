#[cfg(unix)]
#[path = "unix.rs"]
mod sys;
#[cfg(windows)]
#[path = "windows.rs"]
mod sys;

#[cfg(not(any(windows, unix)))]
mod sys {
    pub(super) struct WakeHandle;
    impl WakeHandle {
        pub(super) fn new() -> Self {
            Self
        }
        pub(super) fn signal(&self) {}
        pub(super) fn reset(&self) {}
    }
}

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
#[cfg(any(windows, test))]
use std::time::Duration;

/// Level-triggered cancellation plus monotonic epoch. Arming is serialized with admission.
pub(crate) struct ControlSignal {
    pub cancelled: AtomicBool,
    epoch: AtomicU64,
    gate: Mutex<()>,
    wake: Condvar,
    sys: sys::WakeHandle,
}

impl ControlSignal {
    pub fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            gate: Mutex::new(()),
            wake: Condvar::new(),
            sys: sys::WakeHandle::new(),
        }
    }

    pub fn interrupt(&self) {
        let _guard = self.gate.lock().expect("control signal mutex poisoned");
        self.epoch.fetch_add(1, Ordering::Release);
        self.cancelled.store(true, Ordering::Release);
        self.sys.signal();
        self.wake.notify_all();
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Caller holds the command admission mutex and has established that it is empty.
    pub fn arm(&self) {
        let _guard = self.gate.lock().expect("control signal mutex poisoned");
        self.cancelled.store(false, Ordering::Release);
        self.sys.reset();
    }

    #[cfg(any(windows, test))]
    pub fn wait(&self, duration: Duration) {
        let guard = self.gate.lock().expect("control signal mutex poisoned");
        if !self.cancelled.load(Ordering::Acquire) {
            let _ = self.wake.wait_timeout(guard, duration);
        }
    }

    #[cfg(windows)]
    pub fn event(&self) -> windows::Win32::Foundation::HANDLE {
        self.sys.event()
    }

    /// Include this descriptor in the backend's preallocated readiness poll set.
    #[cfg(unix)]
    pub fn readiness_fd(&self) -> libc::c_int {
        self.sys.readiness_fd()
    }

    /// Nonblocking pipe write: suitable for realtime audio callbacks.
    #[cfg(target_os = "macos")]
    pub fn signal_render(&self) {
        self.sys.signal();
    }

    #[cfg(unix)]
    pub fn consume_readiness(&self) {
        self.sys.consume_readiness();
    }
}
