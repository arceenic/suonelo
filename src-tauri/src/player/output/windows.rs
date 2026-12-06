use super::{
    EXCLUSIVE_FALLBACK_REASON, LOSSY_SHARED_REASON, OpenedOutput, OutputRequest, PcmTarget,
    signal_path,
};
use crate::player::dto::{AudioDeviceDto, SignalPathDto, SignalPathMode};
use std::ffi::c_void;
use std::ptr::null_mut;

use windows::Win32::Foundation::{CloseHandle, PROPERTYKEY, RPC_E_CHANGED_MODE, S_OK};
use windows::Win32::Media::Audio as wa;

use windows::Win32::Media::KernelStreaming::KSDATAFORMAT_SUBTYPE_PCM;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com as com;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Threading::CreateEventW;
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR};
mod formats;
mod render;
use formats::{channel_mask, describe, exclusive_candidates, init_exclusive, make_extensible};
use render::{SinkMode, WasapiSink};

const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Result<Self, String> {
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
            unsafe { com::CoUninitialize() };
        }
    }
}

#[derive(Clone, Copy)]
enum WaveFormatSpec {
    Extensible(wa::WAVEFORMATEXTENSIBLE),
    Pcm(wa::WAVEFORMATEX),
}

impl WaveFormatSpec {
    fn as_ptr(&self) -> *const wa::WAVEFORMATEX {
        match self {
            Self::Extensible(ext) => std::ptr::from_ref(ext).cast(),
            Self::Pcm(pcm) => std::ptr::from_ref(pcm),
        }
    }
}

fn enumerator() -> Result<wa::IMMDeviceEnumerator, String> {
    unsafe { com::CoCreateInstance(&wa::MMDeviceEnumerator, None, com::CLSCTX_ALL) }
        .map_err(|e| format!("Audio enumerator unavailable: {e}"))
}

fn device_id(device: &wa::IMMDevice) -> Result<String, String> {
    let raw = unsafe { device.GetId() }.map_err(|e| format!("IMMDevice::GetId failed: {e}"))?;
    let id = unsafe { raw.to_string() }.unwrap_or_default();
    unsafe { com::CoTaskMemFree(Some(raw.0.cast())) };
    Ok(id)
}

fn friendly_name(device: &wa::IMMDevice) -> Option<String> {
    #[repr(C)]
    struct DevVtbl {
        _base: [usize; 4],
        open_property_store:
            unsafe extern "system" fn(*mut c_void, com::STGM, *mut *mut c_void) -> HRESULT,
    }
    #[repr(C)]
    struct StoreVtbl {
        _base: [usize; 5],
        get_value:
            unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *mut PROPVARIANT) -> HRESULT,
    }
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
    let Ok(client) = (unsafe { device.Activate::<wa::IAudioClient>(com::CLSCTX_ALL, None) }) else {
        return false;
    };
    let Ok(mix) = (unsafe { client.GetMixFormat() }) else {
        return false;
    };
    let (rate, ch) = unsafe { ((*mix).nSamplesPerSec, (*mix).nChannels.max(1)) };
    unsafe { com::CoTaskMemFree(Some(mix.cast())) };
    let fmt = make_extensible(rate, ch, 16, 16, KSDATAFORMAT_SUBTYPE_PCM, channel_mask(ch));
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
    let default_id = unsafe { enumerator.GetDefaultAudioEndpoint(wa::eRender, wa::eConsole) }
        .ok()
        .and_then(|d| device_id(&d).ok());
    let list = unsafe { enumerator.EnumAudioEndpoints(wa::eRender, wa::DEVICE_STATE_ACTIVE) }
        .map_err(|e| format!("EnumAudioEndpoints failed: {e}"))?;
    let count = unsafe { list.GetCount() }.unwrap_or(0);
    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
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

fn open_exclusive(device: &wa::IMMDevice, req: &OutputRequest) -> Result<OpenedOutput, String> {
    let (def_p, min_p, supported, all) = {
        let probe: wa::IAudioClient =
            unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.to_string())?;
        let (mut def_p, mut min_p) = (0_i64, 0_i64);
        unsafe { probe.GetDevicePeriod(Some(&mut def_p), Some(&mut min_p)) }
            .map_err(|e| e.to_string())?;
        let all = exclusive_candidates(req);
        let supported: Vec<_> = all.iter().copied()
            .filter(|(spec, _)| unsafe { probe.IsFormatSupported(wa::AUDCLNT_SHAREMODE_EXCLUSIVE, spec.as_ptr(), None) } == S_OK)
            .collect();
        (def_p, min_p, supported, all)
    };
    let to_try: &[(WaveFormatSpec, PcmTarget)] = if !supported.is_empty() {
        &supported
    } else {
        &all
    };
    let mut first_error = None;
    for &(spec, target) in to_try {
        match init_exclusive(device, spec.as_ptr(), def_p, min_p) {
            Ok((client, frames, event_driven)) => {
                let format = describe(spec);
                let mut path = signal_path(req, SignalPathMode::BitPerfect, None);
                super::negotiation::accepted(&mut path, req, device_id(device)?, format.clone());
                let native = OutputRequest {
                    sample_rate: format.sample_rate,
                    ..req.clone()
                };
                let mut opened =
                    finish_exclusive_sink(client, frames, event_driven, target, path, &native)?;
                if format.sample_rate != req.sample_rate {
                    opened.sink = super::conversion::ConvertedSink::wrap(
                        opened.sink,
                        req.sample_rate,
                        format.sample_rate,
                        req.channels,
                    )?;
                }
                return Ok(opened);
            }
            Err(error) => {
                let unavailable = error.contains("8889000a") || error.contains("8889000e");
                first_error.get_or_insert(error);
                if unavailable {
                    break;
                }
            }
        }
    }
    Err(first_error.unwrap_or_else(|| "No matching WASAPI exclusive format.".into()))
}

fn finish_exclusive_sink(
    client: wa::IAudioClient,
    buffer_frames: u32,
    event_driven: bool,
    target: PcmTarget,
    path: SignalPathDto,
    req: &OutputRequest,
) -> Result<OpenedOutput, String> {
    let mode = if event_driven {
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|e| e.to_string())?;
        if let Err(error) = unsafe { client.SetEventHandle(event) } {
            unsafe {
                let _ = CloseHandle(event);
            }
            return Err(format!("SetEventHandle failed: {error}"));
        }
        SinkMode::ExclusiveEvent { event }
    } else {
        SinkMode::ExclusivePull
    };
    let preserve = path.session.as_ref().is_some_and(|s| s.unity_gain);
    let (sink, volume_control) =
        WasapiSink::new(client, mode, buffer_frames, req, target, preserve)?;
    Ok(OpenedOutput {
        sink: Box::new(sink),
        signal_path: path,
        volume_control,
    })
}

fn open_shared(
    device: &wa::IMMDevice,
    req: &OutputRequest,
    mode: SignalPathMode,
    reason: Option<String>,
) -> Result<OpenedOutput, String> {
    let client: wa::IAudioClient =
        unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.to_string())?;
    let shared_engine = formats::shared_engine_format(&client);
    let (mut def_p, mut min_p) = (0_i64, 0_i64);
    let _ = unsafe { client.GetDevicePeriod(Some(&mut def_p), Some(&mut min_p)) };
    let buf_duration = def_p.max(100_000).saturating_mul(3).clamp(200_000, 400_000);
    let ext = make_extensible(
        req.sample_rate,
        req.channels,
        32,
        32,
        KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
        channel_mask(req.channels),
    );
    let flags = wa::AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | wa::AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | wa::AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    unsafe {
        client.Initialize(
            wa::AUDCLNT_SHAREMODE_SHARED,
            flags,
            buf_duration,
            0,
            &raw const ext as *const wa::WAVEFORMATEX,
            None,
        )
    }
    .map_err(|e| format!("Shared Initialize failed: {e}"))?;
    let buffer_frames = unsafe { client.GetBufferSize() }.map_err(|e| e.to_string())?;
    let event =
        unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map_err(|e| e.to_string())?;
    if let Err(err) = unsafe { client.SetEventHandle(event) } {
        unsafe {
            let _ = CloseHandle(event);
        }
        return Err(err.to_string());
    }
    let (sink, volume_control) = WasapiSink::new(
        client,
        SinkMode::Shared { event },
        buffer_frames,
        req,
        PcmTarget::F32Le,
        false,
    )?;
    let mut path = signal_path(req, mode, reason);
    let format = describe(WaveFormatSpec::Extensible(ext));
    super::negotiation::accepted(&mut path, req, device_id(device)?, format);
    if let Some(session) = path.session.as_mut() {
        session.shared_engine_format = shared_engine;
    }
    Ok(OpenedOutput {
        sink: Box::new(sink),
        signal_path: path,
        volume_control,
    })
}

pub fn open_output(req: &OutputRequest) -> Result<OpenedOutput, String> {
    let _com = ComGuard::init()?;
    let enumerator = enumerator()?;
    let device = match req.device_id.as_deref() {
        Some(id) => unsafe { enumerator.GetDevice(&HSTRING::from(id)) }
            .map_err(|e| format!("Audio device not found: {e}"))?,
        None => unsafe { enumerator.GetDefaultAudioEndpoint(wa::eRender, wa::eConsole) }
            .map_err(|e| format!("No default audio device: {e}"))?,
    };
    if req.bit_perfect && req.is_lossless {
        let reason = match open_exclusive(&device, req) {
            Ok(opened) => return Ok(opened),
            Err(error) => error,
        };
        return open_shared(
            &device,
            req,
            SignalPathMode::FallbackShared,
            Some(format!("{EXCLUSIVE_FALLBACK_REASON} {reason}")),
        )
        .map_err(|shared| format!("Exclusive: {reason}; shared: {shared}"));
    }
    let (mode, reason) = if req.bit_perfect && !req.is_lossless {
        (
            SignalPathMode::FallbackShared,
            Some(LOSSY_SHARED_REASON.into()),
        )
    } else {
        (SignalPathMode::Shared, None)
    };
    open_shared(&device, req, mode, reason)
}
