use super::ca;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy)]
struct Subscription {
    object: ca::AudioObjectID,
    address: ca::AudioObjectPropertyAddress,
}

/// CoreAudio property-listener subscription set used to replace per-period Mach IPC polling.
pub(super) struct PropertyWatch {
    dirty: Arc<AtomicBool>,
    subscriptions: Vec<Subscription>,
    complete: bool,
}

/// # Safety
/// `client_data` must either be null or point to a live `AtomicBool` owned by an `Arc<AtomicBool>`
/// kept alive until after `AudioObjectRemovePropertyListener` unregisters this callback.
unsafe extern "C-unwind" fn property_listener(
    _object: ca::AudioObjectID,
    _num_addresses: u32,
    _addresses: NonNull<ca::AudioObjectPropertyAddress>,
    client_data: *mut c_void,
) -> i32 {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if !client_data.is_null() {
            // SAFETY: `client_data` is `Arc::as_ptr(&self.dirty)` and remains valid until
            // `PropertyWatch::unregister` finishes removing every registered CoreAudio listener.
            let dirty = unsafe { &*client_data.cast::<AtomicBool>() };
            dirty.store(true, Ordering::Release);
        }
    }));
    0
}

impl PropertyWatch {
    pub(super) fn new() -> Self {
        Self {
            dirty: Arc::new(AtomicBool::new(false)),
            subscriptions: Vec::new(),
            complete: false,
        }
    }

    pub(super) fn install(
        &mut self,
        targets: &[(ca::AudioObjectID, ca::AudioObjectPropertyAddress)],
    ) {
        self.unregister();
        self.dirty.store(false, Ordering::Release);
        let client_data = Arc::as_ptr(&self.dirty).cast_mut().cast::<c_void>();
        let mut all_ok = true;
        for &(object, address) in targets {
            // SAFETY: `address` points to stack storage for the synchronous registration call, and
            // `client_data` stays valid until `unregister()` runs before `self.dirty` is dropped.
            let status = unsafe {
                ca::AudioObjectAddPropertyListener(
                    object,
                    NonNull::from(&address),
                    Some(property_listener),
                    client_data,
                )
            };
            if status == 0 {
                self.subscriptions.push(Subscription { object, address });
            } else {
                all_ok = false;
            }
        }
        self.complete = all_ok && !self.subscriptions.is_empty();
    }

    pub(super) fn take_dirty(&self) -> bool {
        if !self.complete {
            return true;
        }
        if !self.dirty.load(Ordering::Acquire) {
            return false;
        }
        self.dirty.swap(false, Ordering::AcqRel);
        true
    }

    pub(super) fn unregister(&mut self) {
        let client_data = Arc::as_ptr(&self.dirty).cast_mut().cast::<c_void>();
        for sub in self.subscriptions.drain(..) {
            // SAFETY: Every `Subscription` in `self.subscriptions` was registered with `property_listener`
            // and `client_data`, and `self.dirty` is still alive while unregistering.
            unsafe {
                ca::AudioObjectRemovePropertyListener(
                    sub.object,
                    NonNull::from(&sub.address),
                    Some(property_listener),
                    client_data,
                );
            }
        }
        self.complete = false;
    }
}

impl Drop for PropertyWatch {
    fn drop(&mut self) {
        self.unregister();
    }
}
