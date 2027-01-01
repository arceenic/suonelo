use super::ComGuard;
use super::formats::{channel_mask, make_extensible};
use crate::player::dto::{AudioDeviceDto, AudioTransportKind, BluetoothCodec};
use crate::player::output::classify::{
    DeviceCapability, EXCLUSIVE_UNSUPPORTED_REASON, classify_windows_pnp,
};
use std::ffi::c_void;
use std::ptr::null_mut;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio as wa;
use windows::Win32::Media::KernelStreaming::KSDATAFORMAT_SUBTYPE_PCM;
use windows::Win32::System::Com as com;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, Interface};

const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};
const DEVPKEY_DEVICE_ENUMERATOR_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 24,
};
const DEVPKEY_DEVICE_INSTANCE_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x78c34fc8_104a_4aca_9ea4_524d52996e57),
    pid: 256,
};

pub(super) fn enumerator() -> Result<wa::IMMDeviceEnumerator, String> {
    // SAFETY: COM is initialized via `ComGuard`; `MMDeviceEnumerator` is a standard in-proc CLSID.
    unsafe { com::CoCreateInstance(&wa::MMDeviceEnumerator, None, com::CLSCTX_ALL) }
        .map_err(|e| format!("Audio enumerator unavailable: {e}"))
}

pub(super) fn is_device_active(device: &wa::IMMDevice) -> bool {
    // SAFETY: `device` is a valid `IMMDevice` and COM is initialized on this thread.
    unsafe { device.GetState() }.is_ok_and(|state| state == wa::DEVICE_STATE_ACTIVE)
}

pub(super) fn device_id(device: &wa::IMMDevice) -> Result<String, String> {
    // SAFETY: `device` is a valid `IMMDevice`; `GetId` allocates a CoTaskMem wide string.
    let raw = unsafe { device.GetId() }.map_err(|e| format!("IMMDevice::GetId failed: {e}"))?;
    // SAFETY: `raw` is a null-terminated UTF-16 string returned by `IMMDevice::GetId`.
    let id = unsafe { raw.to_string() }.unwrap_or_default();
    // SAFETY: `raw` was allocated by `CoTaskMemAlloc` inside `GetId`.
    unsafe { com::CoTaskMemFree(Some(raw.0.cast())) };
    Ok(id)
}

fn read_string_property(device: &wa::IMMDevice, key: &PROPERTYKEY) -> Option<String> {
    #[repr(C)]
    struct DevVtbl {
        _base: [usize; 4],
        // SAFETY: `IMMDevice::OpenPropertyStore` COM vtable slot 4.
        open_property_store:
            unsafe extern "system" fn(*mut c_void, com::STGM, *mut *mut c_void) -> HRESULT,
    }
    #[repr(C)]
    struct StoreVtbl {
        _base: [usize; 5],
        // SAFETY: `IPropertyStore::GetValue` COM vtable slot 5.
        get_value:
            unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *mut PROPVARIANT) -> HRESULT,
    }
    // SAFETY: `device.as_raw()` is a live COM `IMMDevice` and `IPropertyStore` vtable slots are ABI-fixed.
    unsafe {
        let mut store_ptr: *mut c_void = null_mut();
        let vtbl = *(device.as_raw() as *const *const DevVtbl);
        if ((*vtbl).open_property_store)(device.as_raw(), com::STGM_READ, &mut store_ptr).is_err()
            || store_ptr.is_null()
        {
            return None;
        }
        let _guard = IUnknown::from_raw(store_ptr);
        let store_vtbl = *(store_ptr as *const *const StoreVtbl);
        let mut pv = PROPVARIANT::default();
        let hr = ((*store_vtbl).get_value)(store_ptr, key, &mut pv);
        let value = (hr.is_ok() && pv.Anonymous.Anonymous.vt == VT_LPWSTR)
            .then(|| pv.Anonymous.Anonymous.Anonymous.pwszVal.to_string().ok())
            .flatten();
        let _ = PropVariantClear(&mut pv);
        value
    }
}

fn friendly_name(device: &wa::IMMDevice) -> Option<String> {
    read_string_property(device, &PKEY_DEVICE_FRIENDLY_NAME)
}

fn connected_topology_device_id(device: &wa::IMMDevice) -> Option<String> {
    // SAFETY: `device` is a valid `IMMDevice` and COM is initialized on this thread.
    let topology: wa::IDeviceTopology = unsafe { device.Activate(com::CLSCTX_ALL, None) }.ok()?;
    // SAFETY: `topology` is valid; endpoint topologies expose connector 0 facing the adapter.
    let connector = unsafe { topology.GetConnector(0) }.ok()?;
    // SAFETY: `connector` is valid; `GetDeviceIdConnectedTo` allocates a CoTaskMem UTF-16 string.
    let raw = unsafe { connector.GetDeviceIdConnectedTo() }.ok()?;
    // SAFETY: `raw` is a null-terminated UTF-16 string returned by `GetDeviceIdConnectedTo`.
    let id = unsafe { raw.to_string() }.ok();
    // SAFETY: `raw` was allocated by `CoTaskMemAlloc` inside `GetDeviceIdConnectedTo`.
    unsafe { com::CoTaskMemFree(Some(raw.0.cast())) };
    id.filter(|s| !s.is_empty())
}

fn transport_kind(
    enumerator: &wa::IMMDeviceEnumerator,
    device: &wa::IMMDevice,
) -> AudioTransportKind {
    let endpoint_instance = read_string_property(device, &DEVPKEY_DEVICE_INSTANCE_ID);
    let connected_id = connected_topology_device_id(device);
    let (parent_enum, parent_instance) = connected_id
        .as_deref()
        .and_then(|id| {
            // SAFETY: `enumerator` is valid and `HSTRING::from(id)` is null-terminated.
            unsafe { enumerator.GetDevice(&HSTRING::from(id)) }.ok()
        })
        .map(|parent| {
            (
                read_string_property(&parent, &DEVPKEY_DEVICE_ENUMERATOR_NAME),
                read_string_property(&parent, &DEVPKEY_DEVICE_INSTANCE_ID),
            )
        })
        .unwrap_or((None, None));
    let mut ids = Vec::with_capacity(3);
    if let Some(id) = connected_id.as_deref() {
        ids.push(id);
    }
    if let Some(id) = parent_instance.as_deref() {
        ids.push(id);
    }
    if let Some(id) = endpoint_instance.as_deref() {
        ids.push(id);
    }
    classify_windows_pnp(parent_enum.as_deref(), &ids)
}

pub(super) fn classify_device(
    enumerator: &wa::IMMDeviceEnumerator,
    device: &wa::IMMDevice,
) -> DeviceCapability {
    let kind = transport_kind(enumerator, device);
    if kind == AudioTransportKind::Bluetooth {
        // Standard WASAPI does not expose the active A2DP codec; fail safe to Shared Mode.
        return DeviceCapability::bluetooth_shared(BluetoothCodec::Unknown);
    }
    if probe_exclusive(device) {
        DeviceCapability::exclusive(kind)
    } else {
        DeviceCapability::shared(kind, EXCLUSIVE_UNSUPPORTED_REASON)
    }
}

fn probe_exclusive(device: &wa::IMMDevice) -> bool {
    // SAFETY: `device` is a valid `IMMDevice` and COM is initialized.
    let Ok(client) = (unsafe { device.Activate::<wa::IAudioClient>(com::CLSCTX_ALL, None) }) else {
        return false;
    };
    // SAFETY: `GetMixFormat` returns a CoTaskMem-allocated `WAVEFORMATEX` pointer.
    let (rate, ch) = match unsafe { client.GetMixFormat() } {
        Ok(mix) => {
            // SAFETY: `mix` is a non-null `WAVEFORMATEX` returned by `GetMixFormat` and freed immediately after.
            let wave = unsafe { mix.read_unaligned() };
            let pair = (wave.nSamplesPerSec, wave.nChannels.max(1));
            // SAFETY: `mix` was allocated by `GetMixFormat` via `CoTaskMemAlloc`.
            unsafe { com::CoTaskMemFree(Some(mix.cast())) };
            pair
        }
        Err(err) if err.code() == wa::AUDCLNT_E_DEVICE_IN_USE => (48_000, 2),
        Err(_) => return false,
    };
    let fmt = make_extensible(rate, ch, 16, 16, KSDATAFORMAT_SUBTYPE_PCM, channel_mask(ch));
    // SAFETY: `fmt` is a stack-allocated `WAVEFORMATEXTENSIBLE` valid for `IsFormatSupported`.
    let hr = unsafe {
        client.IsFormatSupported(
            wa::AUDCLNT_SHAREMODE_EXCLUSIVE,
            &raw const fmt as *const wa::WAVEFORMATEX,
            None,
        )
    };
    hr != wa::AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED
}

pub fn list_audio_devices() -> Result<Vec<AudioDeviceDto>, String> {
    let _com = ComGuard::init()?;
    let enumerator = enumerator()?;
    // SAFETY: `enumerator` is a valid `IMMDeviceEnumerator`.
    let default_id = unsafe { enumerator.GetDefaultAudioEndpoint(wa::eRender, wa::eConsole) }
        .ok()
        .and_then(|d| device_id(&d).ok());
    // SAFETY: `enumerator` is valid and `DEVICE_STATE_ACTIVE` is a standard bitmask.
    let list = unsafe { enumerator.EnumAudioEndpoints(wa::eRender, wa::DEVICE_STATE_ACTIVE) }
        .map_err(|e| format!("EnumAudioEndpoints failed: {e}"))?;
    // SAFETY: `list` is a valid `IMMDeviceCollection`.
    let count = unsafe { list.GetCount() }
        .map_err(|e| format!("IMMDeviceCollection::GetCount failed: {e}"))?;
    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
        // SAFETY: `idx < count` on a valid `IMMDeviceCollection`.
        let Ok(dev) = (unsafe { list.Item(idx) }) else {
            continue;
        };
        let Ok(id) = device_id(&dev) else { continue };
        let name = friendly_name(&dev).unwrap_or_else(|| id.clone());
        let cap = classify_device(&enumerator, &dev);
        out.push(AudioDeviceDto {
            is_default: default_id.as_deref() == Some(id.as_str()),
            supports_exclusive: cap.supports_exclusive,
            transport_kind: cap.transport_kind,
            bluetooth_codec: cap.bluetooth_codec,
            exclusive_unavailable_reason: cap.exclusive_unavailable_reason,
            id,
            name,
        });
    }
    Ok(out)
}
