//! macOS CoreAudio system property listener for live device and default-output changes.

use super::{DeviceChangeCallback, DeviceChangeKind};
use objc2_core_audio as ca;
use std::ffi::c_void;
use std::ptr::NonNull;

const SYS: ca::AudioObjectID = ca::kAudioObjectSystemObject as ca::AudioObjectID;
const GLOBAL: ca::AudioObjectPropertyScope = ca::kAudioObjectPropertyScopeGlobal;
const MAIN: ca::AudioObjectPropertyElement = ca::kAudioObjectPropertyElementMain;

struct ListenerState {
    on_change: DeviceChangeCallback,
}

pub(super) struct PlatformWatcher {
    registered: Vec<ca::AudioObjectPropertyAddress>,
    // Owned via `Box::into_raw` so returning/moving `PlatformWatcher` does not invalidate
    // `client_data` pointers held by Core Audio's system property-listener thread.
    state: *mut ListenerState,
}

// SAFETY: `PlatformWatcher` exclusively owns `state` (`Box::into_raw`), invokes a `Send + Sync`
// callback, and removes all CoreAudio listeners in `Drop` before reclaiming `state`.
unsafe impl Send for PlatformWatcher {}

/// # Safety
/// `client_data` must either be null or point to a live `ListenerState` kept alive until after
/// `AudioObjectRemovePropertyListener` unregisters this callback for every registered address.
unsafe extern "C-unwind" fn system_audio_listener(
    _object: ca::AudioObjectID,
    num_addresses: u32,
    addresses: NonNull<ca::AudioObjectPropertyAddress>,
    client_data: *mut c_void,
) -> i32 {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if client_data.is_null() || num_addresses == 0 {
            return;
        }
        // SAFETY: `client_data` points to `PlatformWatcher::state`, valid until `Drop`
        // completes `AudioObjectRemovePropertyListener` for all addresses.
        let state = unsafe { &*client_data.cast::<ListenerState>() };
        // SAFETY: CoreAudio passes a valid slice of `num_addresses` property descriptors.
        let addrs =
            unsafe { std::slice::from_raw_parts(addresses.as_ptr(), num_addresses as usize) };
        let kind = if addrs
            .iter()
            .any(|a| a.mSelector == ca::kAudioHardwarePropertyDevices)
        {
            DeviceChangeKind::TopologyChanged
        } else {
            DeviceChangeKind::DefaultChanged
        };
        (state.on_change)(kind);
    }));
    0
}

impl PlatformWatcher {
    pub(super) fn start(on_change: DeviceChangeCallback) -> Result<Self, String> {
        super::super::macos::ensure_hal_detached_run_loop();
        let mut watcher = Self {
            registered: Vec::with_capacity(2),
            state: Box::into_raw(Box::new(ListenerState { on_change })),
        };
        let selectors = [
            ca::kAudioHardwarePropertyDevices,
            ca::kAudioHardwarePropertyDefaultOutputDevice,
        ];
        let client_data = watcher.state.cast::<c_void>();
        for sel in selectors {
            let address = ca::AudioObjectPropertyAddress {
                mSelector: sel,
                mScope: GLOBAL,
                mElement: MAIN,
            };
            // SAFETY: `address` lives on the stack for the synchronous registration call, and
            // `client_data` stays valid until `unregister()` runs before `watcher.state` is freed.
            let status = unsafe {
                ca::AudioObjectAddPropertyListener(
                    SYS,
                    NonNull::from(&address),
                    Some(system_audio_listener),
                    client_data,
                )
            };
            if status != 0 {
                watcher.unregister();
                return Err(format!(
                    "CoreAudio device listener registration failed (OSStatus {status})."
                ));
            }
            watcher.registered.push(address);
        }
        Ok(watcher)
    }

    fn unregister(&mut self) {
        if self.state.is_null() {
            self.registered.clear();
            return;
        }
        let client_data = self.state.cast::<c_void>();
        for address in self.registered.drain(..) {
            // SAFETY: Every address was registered with `system_audio_listener` and `client_data`,
            // and `self.state` remains live until after this loop finishes.
            unsafe {
                ca::AudioObjectRemovePropertyListener(
                    SYS,
                    NonNull::from(&address),
                    Some(system_audio_listener),
                    client_data,
                );
            }
        }
    }
}

impl Drop for PlatformWatcher {
    fn drop(&mut self) {
        self.unregister();
        if !self.state.is_null() {
            // SAFETY: Every CoreAudio listener referencing `self.state` was removed above.
            unsafe {
                drop(Box::from_raw(self.state));
            }
            self.state = std::ptr::null_mut();
        }
    }
}
