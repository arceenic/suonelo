//! Windows `IMMNotificationClient` watcher running on a dedicated MTA COM thread.

use super::{DeviceChangeCallback, DeviceChangeKind};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, Ordering, fence};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use windows::Win32::Foundation::{CloseHandle, E_NOINTERFACE, HANDLE, RPC_E_CHANGED_MODE, S_OK};
use windows::Win32::Media::Audio as wa;
use windows::Win32::System::Com as com;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject};
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PCWSTR};

struct SendEventHandle(HANDLE);

// SAFETY: Win32 manual-reset event kernel handles can be signaled from another thread safely.
unsafe impl Send for SendEventHandle {}

struct ComGuard(bool);

impl ComGuard {
    fn init_mta() -> Result<Self, String> {
        // SAFETY: Initializes COM multithreaded apartment on this watcher thread.
        let hr = unsafe { com::CoInitializeEx(None, com::COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self(true))
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self(false))
        } else {
            Err(format!("COM initialization failed: 0x{:08x}", hr.0 as u32))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Paired 1-to-1 with a successful `CoInitializeEx` on this thread.
            unsafe { com::CoUninitialize() };
        }
    }
}

#[repr(C)]
struct NotificationClient {
    vtbl: *const wa::IMMNotificationClient_Vtbl,
    refs: AtomicU32,
    on_change: DeviceChangeCallback,
}

static CLIENT_VTBL: wa::IMMNotificationClient_Vtbl = wa::IMMNotificationClient_Vtbl {
    base__: IUnknown_Vtbl {
        QueryInterface: query_interface,
        AddRef: add_ref,
        Release: release,
    },
    OnDeviceStateChanged: on_device_state_changed,
    OnDeviceAdded: on_device_added,
    OnDeviceRemoved: on_device_removed,
    OnDefaultDeviceChanged: on_default_device_changed,
    OnPropertyValueChanged: on_property_value_changed,
};

/// # Safety
/// `this` must point to a live `NotificationClient` allocation created by `create_client`.
unsafe extern "system" fn query_interface(
    this: *mut c_void,
    iid: *const GUID,
    interface: *mut *mut c_void,
) -> HRESULT {
    if this.is_null() || iid.is_null() || interface.is_null() {
        return E_NOINTERFACE;
    }
    // SAFETY: Caller passed non-null `iid` and writable `interface` out-pointer per COM contract.
    unsafe {
        *interface = null_mut();
        if *iid == IUnknown::IID || *iid == wa::IMMNotificationClient::IID {
            *interface = this;
            add_ref(this);
            S_OK
        } else {
            E_NOINTERFACE
        }
    }
}

/// # Safety
/// `this` must point to a live `NotificationClient` allocation created by `create_client`.
unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: `this` is a live `NotificationClient` held via COM reference counting.
    let client = unsafe { &*this.cast::<NotificationClient>() };
    client.refs.fetch_add(1, Ordering::Relaxed) + 1
}

/// # Safety
/// `this` must point to a live `NotificationClient` allocation with refcount >= 1.
unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: `this` is a live `NotificationClient` whose refcount drops by one.
    let prev = unsafe { &*this.cast::<NotificationClient>() }
        .refs
        .fetch_sub(1, Ordering::Release);
    if prev == 1 {
        fence(Ordering::Acquire);
        // SAFETY: Last COM reference released; reclaim the heap allocation created by `Box::into_raw`.
        unsafe {
            drop(Box::from_raw(this.cast::<NotificationClient>()));
        }
    }
    prev - 1
}

fn invoke_topology(this: *mut c_void) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if this.is_null() {
            return;
        }
        // SAFETY: `this` is a live `NotificationClient` during an active COM callback.
        let client = unsafe { &*this.cast::<NotificationClient>() };
        (client.on_change)(DeviceChangeKind::TopologyChanged);
    }));
}

/// # Safety
/// `this` must be a valid `NotificationClient` pointer passed by Windows MMDevice API.
unsafe extern "system" fn on_device_state_changed(
    this: *mut c_void,
    _device_id: PCWSTR,
    _new_state: wa::DEVICE_STATE,
) -> HRESULT {
    invoke_topology(this);
    S_OK
}

/// # Safety
/// `this` must be a valid `NotificationClient` pointer passed by Windows MMDevice API.
unsafe extern "system" fn on_device_added(this: *mut c_void, _device_id: PCWSTR) -> HRESULT {
    invoke_topology(this);
    S_OK
}

/// # Safety
/// `this` must be a valid `NotificationClient` pointer passed by Windows MMDevice API.
unsafe extern "system" fn on_device_removed(this: *mut c_void, _device_id: PCWSTR) -> HRESULT {
    invoke_topology(this);
    S_OK
}

/// # Safety
/// `this` must be a valid `NotificationClient` pointer passed by Windows MMDevice API.
unsafe extern "system" fn on_default_device_changed(
    this: *mut c_void,
    flow: wa::EDataFlow,
    role: wa::ERole,
    _default_device_id: PCWSTR,
) -> HRESULT {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // Strictly ignore capture devices and eCommunications-only headset mic churn.
        if this.is_null() || flow != wa::eRender || role != wa::eConsole {
            return;
        }
        // SAFETY: `this` is a live `NotificationClient` during an active COM callback.
        let client = unsafe { &*this.cast::<NotificationClient>() };
        (client.on_change)(DeviceChangeKind::DefaultChanged);
    }));
    S_OK
}

/// # Safety
/// `this` must be a valid `NotificationClient` pointer passed by Windows MMDevice API.
unsafe extern "system" fn on_property_value_changed(
    _this: *mut c_void,
    _device_id: PCWSTR,
    _key: windows::Win32::Foundation::PROPERTYKEY,
) -> HRESULT {
    S_OK
}

fn create_client(on_change: DeviceChangeCallback) -> wa::IMMNotificationClient {
    let raw = Box::into_raw(Box::new(NotificationClient {
        vtbl: &raw const CLIENT_VTBL,
        refs: AtomicU32::new(1),
        on_change,
    }));
    // SAFETY: `NotificationClient` is `#[repr(C)]` starting with a valid `IMMNotificationClient_Vtbl`
    // pointer and an initial refcount of 1 transferred to the returned COM wrapper.
    unsafe { wa::IMMNotificationClient::from_raw(raw.cast()) }
}

pub(super) struct PlatformWatcher {
    stop_event: SendEventHandle,
    thread: Option<JoinHandle<()>>,
}

impl PlatformWatcher {
    pub(super) fn start(on_change: DeviceChangeCallback) -> Result<Self, String> {
        // SAFETY: Creating an unnamed manual-reset Win32 event requires no external pointers.
        let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(|e| format!("Audio watcher event failed: {e}"))?;
        let wait_event = SendEventHandle(event);
        let stop_event = SendEventHandle(event);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);

        let thread = thread::Builder::new()
            .name("suonelo-audio-watch".into())
            .spawn(move || watcher_thread(wait_event, on_change, ready_tx))
            .map_err(|e| {
                // SAFETY: `event` was created above and no thread took ownership.
                unsafe {
                    let _ = CloseHandle(event);
                }
                format!("Audio watcher thread failed: {e}")
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop_event,
                thread: Some(thread),
            }),
            Ok(Err(err)) => {
                // SAFETY: `stop_event.0` is a valid event handle owned by this watcher.
                unsafe {
                    let _ = SetEvent(stop_event.0);
                }
                let _ = thread.join();
                // SAFETY: Thread exited; close owned event handle once.
                unsafe {
                    let _ = CloseHandle(stop_event.0);
                }
                Err(err)
            }
            Err(_) => {
                let _ = thread.join();
                // SAFETY: Thread exited; close owned event handle once.
                unsafe {
                    let _ = CloseHandle(stop_event.0);
                }
                Err("Audio watcher thread exited during startup.".into())
            }
        }
    }
}

fn watcher_thread(
    stop_event: SendEventHandle,
    on_change: DeviceChangeCallback,
    ready_tx: mpsc::SyncSender<Result<(), String>>,
) {
    let com = match ComGuard::init_mta() {
        Ok(guard) => guard,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };
    {
        // SAFETY: COM MTA is initialized on this thread.
        let enumerator: wa::IMMDeviceEnumerator = match unsafe {
            com::CoCreateInstance(&wa::MMDeviceEnumerator, None, com::CLSCTX_ALL)
        } {
            Ok(e) => e,
            Err(err) => {
                let _ = ready_tx.send(Err(format!("Audio enumerator unavailable: {err}")));
                return;
            }
        };
        let client = create_client(on_change);
        // SAFETY: `enumerator` and `client` are valid COM interfaces on the MTA thread.
        if let Err(err) = unsafe { enumerator.RegisterEndpointNotificationCallback(&client) } {
            let _ = ready_tx.send(Err(format!(
                "Endpoint notification registration failed: {err}"
            )));
            return;
        }
        let _ = ready_tx.send(Ok(()));
        // SAFETY: `stop_event.0` stays valid until `PlatformWatcher::drop` joins this thread.
        unsafe {
            let _ = WaitForSingleObject(stop_event.0, INFINITE);
            let _ = enumerator.UnregisterEndpointNotificationCallback(&client);
        }
    }
    drop(com);
}

impl Drop for PlatformWatcher {
    fn drop(&mut self) {
        // SAFETY: `stop_event.0` is valid for the lifetime of `PlatformWatcher`.
        unsafe {
            let _ = SetEvent(self.stop_event.0);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        // SAFETY: Watcher thread has joined, so closing the handle once is safe.
        unsafe {
            let _ = CloseHandle(self.stop_event.0);
        }
    }
}
