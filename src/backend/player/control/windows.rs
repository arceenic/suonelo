use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent};

pub(super) struct WakeHandle {
    event: HANDLE,
}

impl WakeHandle {
    pub(super) fn new() -> Self {
        // SAFETY: Creating an unnamed manual-reset Win32 event requires no external pointers.
        let event = unsafe { CreateEventW(None, true, false, None) }.expect("audio control event");
        Self { event }
    }

    pub(super) fn signal(&self) {
        // SAFETY: `self.event` is a valid manual-reset event handle owned by `Self` until drop.
        unsafe {
            let _ = SetEvent(self.event);
        }
    }

    pub(super) fn reset(&self) {
        // SAFETY: `self.event` is a valid manual-reset event handle owned by `Self` until drop.
        unsafe {
            let _ = ResetEvent(self.event);
        }
    }

    pub(super) fn event(&self) -> HANDLE {
        self.event
    }
}

// SAFETY: Win32 event `HANDLE`s are kernel-synchronized and safe to transfer across threads.
unsafe impl Send for WakeHandle {}
// SAFETY: Win32 `SetEvent`, `ResetEvent`, and wait APIs on `HANDLE` are thread-safe.
unsafe impl Sync for WakeHandle {}

impl Drop for WakeHandle {
    fn drop(&mut self) {
        // SAFETY: `self.event` was created by `CreateEventW` and is closed exactly once on drop.
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}
