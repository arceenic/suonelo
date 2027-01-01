use super::volume::{VIRTUAL_MAIN_VOLUME_SELECTOR, VOLUME_LISTENER_ADDRS};
use super::{GLOBAL, addr, has_prop};
use objc2_core_audio as ca;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy)]
struct Subscription {
    object: ca::AudioObjectID,
    address: ca::AudioObjectPropertyAddress,
}

struct WatchFlags {
    device_dirty: Arc<AtomicBool>,
    volume_dirty: Arc<AtomicBool>,
}

/// Event-driven Core Audio HAL property-listener subscription set (zero polling during playback).
pub(super) struct PropertyWatch {
    // Heap-owned via `Box::into_raw` so moving `PropertyWatch` never asserts `Box` `noalias`
    // over memory aliased by registered Core Audio property-listener callbacks.
    flags: *mut WatchFlags,
    subscriptions: Vec<Subscription>,
    complete: bool,
}

// SAFETY: `PropertyWatch` exclusively owns `flags` (`Box::into_raw`), shares only atomics with
// Core Audio's listener thread, and unregisters all listeners before freeing `flags` in `Drop`.
unsafe impl Send for PropertyWatch {}

/// # Safety
/// `client_data` must either be null or point to a live `WatchFlags` kept alive until after
/// `AudioObjectRemovePropertyListener` unregisters this callback for every registered address.
unsafe extern "C-unwind" fn property_listener(
    _object: ca::AudioObjectID,
    num_addresses: u32,
    addresses: NonNull<ca::AudioObjectPropertyAddress>,
    client_data: *mut c_void,
) -> i32 {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if client_data.is_null() {
            return;
        }
        // SAFETY: `client_data` points to `WatchFlags` owned by `PropertyWatch`, kept alive until
        // after `unregister()` removes every listener.
        let flags = unsafe { &*client_data.cast::<WatchFlags>() };
        // SAFETY: CoreAudio passes a valid array of `num_addresses` property addresses.
        let addrs =
            unsafe { std::slice::from_raw_parts(addresses.as_ptr(), num_addresses as usize) };
        for a in addrs {
            if a.mSelector == ca::kAudioDevicePropertyVolumeScalar
                || a.mSelector == VIRTUAL_MAIN_VOLUME_SELECTOR
                || a.mSelector == ca::kAudioDevicePropertyMute
            {
                flags.volume_dirty.store(true, Ordering::Release);
            } else {
                flags.device_dirty.store(true, Ordering::Release);
            }
        }
    }));
    0
}

impl PropertyWatch {
    pub(super) fn new(volume_dirty: Arc<AtomicBool>) -> Self {
        let flags = Box::into_raw(Box::new(WatchFlags {
            device_dirty: Arc::new(AtomicBool::new(false)),
            volume_dirty,
        }));
        Self {
            flags,
            subscriptions: Vec::new(),
            complete: false,
        }
    }

    fn flags(&self) -> &WatchFlags {
        // SAFETY: `self.flags` is non-null and valid until `Drop` frees it after `unregister()`.
        unsafe { &*self.flags }
    }

    pub(super) fn install(
        &mut self,
        dev: ca::AudioObjectID,
        stream_id: ca::AudioObjectID,
        hog_scope: Option<ca::AudioObjectPropertyScope>,
        watch_volume: bool,
    ) {
        self.unregister();
        if self.flags.is_null() {
            return;
        }
        let flags = self.flags();
        flags.device_dirty.store(false, Ordering::Release);
        flags.volume_dirty.store(false, Ordering::Release);

        let mut required = vec![
            (dev, addr(ca::kAudioDevicePropertyDeviceIsAlive, GLOBAL)),
            (dev, addr(ca::kAudioDevicePropertyNominalSampleRate, GLOBAL)),
        ];
        if let Some(scope) = hog_scope {
            required.push((dev, addr(ca::kAudioDevicePropertyHogMode, scope)));
            required.push((
                stream_id,
                addr(ca::kAudioStreamPropertyPhysicalFormat, GLOBAL),
            ));
        }

        let client_data = self.flags.cast::<c_void>();
        let mut all_required_ok = true;
        for (object, address) in required {
            if Self::add_listener(object, address, client_data) {
                self.subscriptions.push(Subscription { object, address });
            } else {
                all_required_ok = false;
            }
        }
        if watch_volume {
            for address in VOLUME_LISTENER_ADDRS {
                if has_prop(dev, address) && Self::add_listener(dev, address, client_data) {
                    self.subscriptions.push(Subscription {
                        object: dev,
                        address,
                    });
                }
            }
        }
        self.complete = all_required_ok && !self.subscriptions.is_empty();
    }

    fn add_listener(
        object: ca::AudioObjectID,
        address: ca::AudioObjectPropertyAddress,
        client_data: *mut c_void,
    ) -> bool {
        // SAFETY: `address` points to stack storage for the synchronous registration call, and
        // `client_data` stays valid until `unregister()` runs before `self.flags` is freed.
        unsafe {
            ca::AudioObjectAddPropertyListener(
                object,
                NonNull::from(&address),
                Some(property_listener),
                client_data,
            ) == 0
        }
    }

    pub(super) fn take_device_dirty(&self) -> bool {
        if !self.complete || self.flags.is_null() {
            return true;
        }
        self.flags().device_dirty.swap(false, Ordering::AcqRel)
    }

    pub(super) fn unregister(&mut self) {
        if self.flags.is_null() {
            self.subscriptions.clear();
            self.complete = false;
            return;
        }
        let client_data = self.flags.cast::<c_void>();
        for sub in self.subscriptions.drain(..) {
            // SAFETY: Every `Subscription` was registered with `property_listener` and
            // `client_data`, and `self.flags` remains alive until `unregister()` completes.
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
        if !self.flags.is_null() {
            // SAFETY: `unregister()` removed every listener referencing `self.flags`.
            unsafe {
                drop(Box::from_raw(self.flags));
            }
            self.flags = std::ptr::null_mut();
        }
    }
}
