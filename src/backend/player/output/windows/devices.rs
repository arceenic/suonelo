use super::ComGuard;
use super::formats::{channel_mask, make_extensible};
use crate::player::dto::AudioDeviceDto;
use std::ffi::c_void;
use std::ptr::null_mut;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio as wa;
use windows::Win32::Media::KernelStreaming::KSDATAFORMAT_SUBTYPE_PCM;
use windows::Win32::System::Com as com;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

pub(super) fn enumerator() -> Result<wa::IMMDeviceEnumerator, String> {
    // SAFETY: COM is initialized via `ComGuard`; `MMDeviceEnumerator` is a standard in-proc CLSID.
    unsafe { com::CoCreateInstance(&wa::MMDeviceEnumerator, None, com::CLSCTX_ALL) }
        .map_err(|e| format!("Audio enumerator unavailable: {e}"))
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

fn friendly_name(device: &wa::IMMDevice) -> Option<String> {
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
        let hr = ((*store_vtbl).get_value)(store_ptr, &PKEY_DEVICE_FRIENDLY_NAME, &mut pv);
        let name = (hr.is_ok() && pv.Anonymous.Anonymous.vt == VT_LPWSTR)
            .then(|| pv.Anonymous.Anonymous.Anonymous.pwszVal.to_string().ok())
            .flatten();
        let _ = PropVariantClear(&mut pv);
        name
    }
}

fn probe_exclusive(device: &wa::IMMDevice) -> bool {
    // SAFETY: `device` is a valid `IMMDevice` and COM is initialized.
    let Ok(client) = (unsafe { device.Activate::<wa::IAudioClient>(com::CLSCTX_ALL, None) }) else {
        return false;
    };
    // SAFETY: `GetMixFormat` returns a CoTaskMem-allocated `WAVEFORMATEX` pointer.
    let Ok(mix) = (unsafe { client.GetMixFormat() }) else {
        return false;
    };
    // SAFETY: `mix` is a non-null `WAVEFORMATEX` returned by `GetMixFormat` and freed immediately after.
    let (rate, ch) = unsafe { ((*mix).nSamplesPerSec, (*mix).nChannels.max(1)) };
    // SAFETY: `mix` was allocated by `GetMixFormat` via `CoTaskMemAlloc`.
    unsafe { com::CoTaskMemFree(Some(mix.cast())) };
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
    let count = unsafe { list.GetCount() }.unwrap_or(0);
    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
        // SAFETY: `idx < count` on a valid `IMMDeviceCollection`.
        let Ok(dev) = (unsafe { list.Item(idx) }) else {
            continue;
        };
        let Ok(id) = device_id(&dev) else { continue };
        let name = friendly_name(&dev).unwrap_or_else(|| id.clone());
        out.push(AudioDeviceDto {
            is_default: default_id.as_deref() == Some(id.as_str()),
            supports_exclusive: probe_exclusive(&dev),
            id,
            name,
        });
    }
    Ok(out)
}
