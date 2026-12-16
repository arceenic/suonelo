use crate::player::control::ControlSignal;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::WaitForMultipleObjects;

pub(super) fn wait(
    control: &ControlSignal,
    device: HANDLE,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    if cancel.load(Ordering::Acquire) {
        return Ok(false);
    }
    let handles = [control.event(), device];
    // SAFETY: Both `control.event()` and `device` are valid Win32 event handles for the call duration.
    let result = unsafe { WaitForMultipleObjects(&handles, false, 1000) };
    if cancel.load(Ordering::Acquire) || result == WAIT_OBJECT_0 {
        return Ok(false);
    }
    if result.0 == WAIT_OBJECT_0.0 + 1 {
        return Ok(true);
    }
    Err(format!(
        "WASAPI readiness wait failed or device stalled: wait result {:#x}",
        result.0
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{CreateEventW, SetEvent};

    #[test]
    fn control_interrupts_native_wait_without_device_signal_and_wins_ties() {
        // SAFETY: Test-local unnamed auto-reset Win32 event closed at the end of the test.
        let device = unsafe { CreateEventW(None, false, false, None) }.expect("create test event");
        let control = Arc::new(ControlSignal::new());
        let other = control.clone();
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            other.interrupt();
        });
        let start = Instant::now();
        assert!(!wait(&control, device, &control.cancelled).expect("wait interrupted"));
        assert!(start.elapsed() < Duration::from_millis(250));
        worker.join().expect("interrupt worker");
        // SAFETY: `device` is a valid event handle owned by this test.
        unsafe { SetEvent(device) }.expect("signal test event");
        assert!(!wait(&control, device, &control.cancelled).expect("wait stale event"));
        control.arm();
        assert!(wait(&control, device, &control.cancelled).expect("wait armed event"));
        // SAFETY: `device` is closed once after all waits finish.
        unsafe { CloseHandle(device) }.expect("close test event");
    }
}
