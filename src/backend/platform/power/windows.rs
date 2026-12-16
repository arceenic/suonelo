use crate::lifecycle::{Lifecycle, PowerEvent};
use std::{ffi::c_void, sync::Arc};
use windows::Win32::{
    Foundation::HANDLE,
    System::Power::{
        DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, HPOWERNOTIFY, PowerRegisterSuspendResumeNotification,
        PowerUnregisterSuspendResumeNotification,
    },
    UI::WindowsAndMessaging::DEVICE_NOTIFY_CALLBACK,
};

pub(crate) struct Registration {
    handle: HPOWERNOTIFY,
    context: Arc<Lifecycle>,
}
// SAFETY: The registration is process-wide; Win32 serializes unregister against callbacks.
unsafe impl Send for Registration {}
// SAFETY: `Registration` contains only a Win32 handle and an `Arc<Lifecycle>` (which is `Send + Sync`).
unsafe impl Sync for Registration {}

/// # Safety
/// `context` must be the live `Arc<Lifecycle>` pointer passed to
/// `PowerRegisterSuspendResumeNotification` for an active [`Registration`].
unsafe extern "system" fn callback(context: *const c_void, event: u32, _: *const c_void) -> u32 {
    // SAFETY: `Registration` owns this stable `Arc` allocation until unregister has completed.
    let lifecycle = unsafe { &*context.cast::<Lifecycle>() };
    match event {
        4 => lifecycle.notify(PowerEvent::Suspend),
        7 | 18 => lifecycle.notify(PowerEvent::Resume),
        _ => {}
    }
    0
}

impl Registration {
    pub fn new(lifecycle: Arc<Lifecycle>) -> Result<Self, String> {
        let context = lifecycle;
        let params = DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
            Callback: Some(callback),
            Context: Arc::as_ptr(&context).cast_mut().cast(),
        };
        let mut handle = std::ptr::null_mut();
        // SAFETY: `params` points to valid stack `DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS` whose
        // `Context` remains owned by `Registration` for the entire lifetime of the callback.
        unsafe {
            PowerRegisterSuspendResumeNotification(
                DEVICE_NOTIFY_CALLBACK,
                HANDLE(std::ptr::from_ref(&params).cast_mut().cast()),
                &mut handle,
            )
        }
        .ok()
        .map_err(|error| format!("Could not register sleep notifications: {error}"))?;
        Ok(Self {
            handle: HPOWERNOTIFY(handle as isize),
            context,
        })
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: `self.handle` was returned by `PowerRegisterSuspendResumeNotification`
        // and has not been unregistered yet.
        if let Err(error) = unsafe { PowerUnregisterSuspendResumeNotification(self.handle) }.ok() {
            // Do not free callback context while Windows could still reference it.
            eprintln!("Could not unregister sleep notifications: {error}");
            std::mem::forget(std::mem::replace(
                &mut self.context,
                Arc::new(Lifecycle::default()),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Lifecycle, Registration};
    use std::sync::Arc;

    #[test]
    fn host_suspend_notification_registration_and_unregistration_succeed() {
        let lifecycle = Arc::new(Lifecycle::default());
        let registration =
            Registration::new(lifecycle.clone()).expect("Windows power notification registration");
        assert!(lifecycle.admission().is_some());
        drop(registration);
        assert_eq!(Arc::strong_count(&lifecycle), 1);
    }
}
