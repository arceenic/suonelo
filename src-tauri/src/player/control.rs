use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// A level-triggered cancellation plus an epoch. Arming is serialized with admission.
pub(crate) struct ControlSignal {
    pub cancelled: AtomicBool,
    epoch: AtomicU64,
    gate: Mutex<()>,
    wake: Condvar,
    #[cfg(windows)]
    event: windows::Win32::Foundation::HANDLE,
    #[cfg(unix)]
    pipe: [libc::c_int; 2],
}

impl ControlSignal {
    pub fn new() -> Self {
        #[cfg(unix)]
        let pipe = {
            let mut descriptors = [-1; 2];
            assert_eq!(
                unsafe { libc::pipe(descriptors.as_mut_ptr()) },
                0,
                "audio control pipe"
            );
            for descriptor in descriptors {
                unsafe {
                    libc::fcntl(descriptor, libc::F_SETFL, libc::O_NONBLOCK);
                    libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC);
                }
            }
            descriptors
        };
        Self {
            cancelled: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            gate: Mutex::new(()),
            wake: Condvar::new(),
            #[cfg(windows)]
            event: unsafe {
                windows::Win32::System::Threading::CreateEventW(None, true, false, None)
            }
            .expect("audio control event"),
            #[cfg(unix)]
            pipe,
        }
    }

    pub fn interrupt(&self) {
        let _guard = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.epoch.fetch_add(1, Ordering::Release);
        self.cancelled.store(true, Ordering::Release);
        #[cfg(windows)]
        unsafe {
            let _ = windows::Win32::System::Threading::SetEvent(self.event);
        }
        #[cfg(unix)]
        self.signal_render();
        self.wake.notify_all();
    }
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Caller holds the command admission mutex and has established that it is empty.
    pub fn arm(&self) {
        let _guard = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.cancelled.store(false, Ordering::Release);
        #[cfg(windows)]
        unsafe {
            let _ = windows::Win32::System::Threading::ResetEvent(self.event);
        }
    }

    pub fn wait(&self, duration: Duration) {
        let guard = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        if !self.cancelled.load(Ordering::Acquire) {
            let _ = self.wake.wait_timeout(guard, duration);
        }
    }

    #[cfg(windows)]
    pub fn event(&self) -> windows::Win32::Foundation::HANDLE {
        self.event
    }

    /// Include this descriptor in the backend's preallocated readiness poll set.
    #[cfg(unix)]
    pub fn readiness_fd(&self) -> libc::c_int {
        self.pipe[0]
    }

    /// Nonblocking pipe write: suitable for the Core Audio callback. A full pipe
    /// already represents a pending wake, so EAGAIN needs no retry.
    #[cfg(unix)]
    pub fn signal_render(&self) {
        let byte = 1_u8;
        unsafe {
            libc::write(self.pipe[1], std::ptr::from_ref(&byte).cast(), 1);
        }
    }

    #[cfg(unix)]
    pub fn consume_readiness(&self) {
        let mut bytes = [0_u8; 64];
        while unsafe { libc::read(self.pipe[0], bytes.as_mut_ptr().cast(), bytes.len()) } > 0 {}
    }
}

#[cfg(windows)]
unsafe impl Send for ControlSignal {}
#[cfg(windows)]
unsafe impl Sync for ControlSignal {}
#[cfg(windows)]
impl Drop for ControlSignal {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.event);
        }
    }
}

#[cfg(unix)]
impl Drop for ControlSignal {
    fn drop(&mut self) {
        for descriptor in self.pipe {
            unsafe {
                libc::close(descriptor);
            }
        }
    }
}
