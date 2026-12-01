use super::{
    AudioFrames, AudioSink, EXCLUSIVE_FALLBACK_REASON, LOSSY_SHARED_REASON, OpenedOutput,
    OutputRequest, PcmTarget, signal_path, write_pcm_bytes,
};
use crate::player::dto::{AudioDeviceDto, SignalPathDto, SignalPathMode};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, PROPERTYKEY, RPC_E_CHANGED_MODE, S_OK};
use windows::Win32::Media::Audio as wa;
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com as com;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR};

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
        open_property_store: unsafe extern "system" fn(*mut c_void, com::STGM, *mut *mut c_void) -> HRESULT,
    }
    #[repr(C)]
    struct StoreVtbl {
        _base: [usize; 5],
        get_value: unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *mut PROPVARIANT) -> HRESULT,
    }
    unsafe {
        let mut store_ptr: *mut c_void = null_mut();
        let vtbl = *(device.as_raw() as *const *const DevVtbl);
        if ((*vtbl).open_property_store)(device.as_raw(), com::STGM_READ, &mut store_ptr).is_err() || store_ptr.is_null() {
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
    let Ok(client) = (unsafe { device.Activate::<wa::IAudioClient>(com::CLSCTX_ALL, None) }) else { return false };
    let Ok(mix) = (unsafe { client.GetMixFormat() }) else { return false };
    let (rate, ch) = unsafe { ((*mix).nSamplesPerSec, (*mix).nChannels.max(1)) };
    unsafe { com::CoTaskMemFree(Some(mix.cast())) };
    let fmt = make_extensible(rate, ch, 16, 16, KSDATAFORMAT_SUBTYPE_PCM);
    let hr = unsafe { client.IsFormatSupported(wa::AUDCLNT_SHAREMODE_EXCLUSIVE, &raw const fmt as *const wa::WAVEFORMATEX, None) };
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
        let Ok(dev) = (unsafe { list.Item(idx) }) else { continue };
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

fn make_extensible(rate: u32, ch: u16, container: u16, valid: u16, subformat: GUID) -> wa::WAVEFORMATEXTENSIBLE {
    let align = ch * (container / 8);
    wa::WAVEFORMATEXTENSIBLE {
        Format: wa::WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: ch,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * u32::from(align),
            nBlockAlign: align,
            wBitsPerSample: container,
            cbSize: 22,
        },
        Samples: wa::WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: valid },
        dwChannelMask: match ch { 1 => 0x4, 2 => 0x3, _ => 0 },
        SubFormat: subformat,
    }
}

fn init_exclusive(device: &wa::IMMDevice, wfx: *const wa::WAVEFORMATEX, period: i64) -> Result<(wa::IAudioClient, u32), String> {
    let mut client: wa::IAudioClient = unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.to_string())?;
    let flags = wa::AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
    if let Err(err) = unsafe { client.Initialize(wa::AUDCLNT_SHAREMODE_EXCLUSIVE, flags, period, period, wfx, None) } {
        if err.code() != wa::AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED {
            return Err(err.to_string());
        }
        let frames = unsafe { client.GetBufferSize() }.map_err(|e| e.to_string())?;
        let rate = unsafe { (*wfx).nSamplesPerSec };
        let aligned = ((10_000_000.0 * f64::from(frames)) / f64::from(rate) + 0.5) as i64;
        drop(client);
        client = unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.to_string())?;
        unsafe { client.Initialize(wa::AUDCLNT_SHAREMODE_EXCLUSIVE, flags, aligned, aligned, wfx, None) }.map_err(|e| e.to_string())?;
    }
    let buffer_frames = unsafe { client.GetBufferSize() }.map_err(|e| e.to_string())?;
    Ok((client, buffer_frames))
}

fn open_exclusive(device: &wa::IMMDevice, req: &OutputRequest) -> Result<OpenedOutput, String> {
    let probe: wa::IAudioClient = unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.to_string())?;
    let (mut def_p, mut min_p) = (0_i64, 0_i64);
    unsafe { probe.GetDevicePeriod(Some(&mut def_p), Some(&mut min_p)) }.map_err(|e| e.to_string())?;
    let period = def_p.max(min_p).max(100_000);
    let candidates: &[(u16, u16, PcmTarget)] = if req.bits_per_sample <= 16 {
        &[(16, 16, PcmTarget::S16Le), (32, 24, PcmTarget::S24In32MsbLe)]
    } else {
        &[(32, 24, PcmTarget::S24In32MsbLe), (24, 24, PcmTarget::S24PackedLe), (32, 32, PcmTarget::S24In32MsbLe)]
    };
    for &(container, valid, target) in candidates {
        let ext = make_extensible(req.sample_rate, req.channels, container, valid, KSDATAFORMAT_SUBTYPE_PCM);
        let wfx = &raw const ext as *const wa::WAVEFORMATEX;
        if unsafe { probe.IsFormatSupported(wa::AUDCLNT_SHAREMODE_EXCLUSIVE, wfx, None) } == S_OK
            && let Ok((client, frames)) = init_exclusive(device, wfx, period)
        {
            return finish_sink(client, frames, target, signal_path(req, SignalPathMode::BitPerfect, None), req);
        }
    }
    if req.bits_per_sample <= 16 {
        let align = req.channels * 2;
        let pcm = wa::WAVEFORMATEX {
            wFormatTag: wa::WAVE_FORMAT_PCM as u16, nChannels: req.channels, nSamplesPerSec: req.sample_rate,
            nAvgBytesPerSec: req.sample_rate * u32::from(align), nBlockAlign: align, wBitsPerSample: 16, cbSize: 0,
        };
        if unsafe { probe.IsFormatSupported(wa::AUDCLNT_SHAREMODE_EXCLUSIVE, &raw const pcm, None) } == S_OK
            && let Ok((client, frames)) = init_exclusive(device, &raw const pcm, period)
        {
            return finish_sink(client, frames, PcmTarget::S16Le, signal_path(req, SignalPathMode::BitPerfect, None), req);
        }
    }
    Err("No matching WASAPI exclusive format.".into())
}

fn open_shared(device: &wa::IMMDevice, req: &OutputRequest, mode: SignalPathMode, reason: Option<String>) -> Result<OpenedOutput, String> {
    let client: wa::IAudioClient = unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.to_string())?;
    let ext = make_extensible(req.sample_rate, req.channels, 32, 32, KSDATAFORMAT_SUBTYPE_IEEE_FLOAT);
    let flags = wa::AUDCLNT_STREAMFLAGS_EVENTCALLBACK | wa::AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | wa::AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    unsafe { client.Initialize(wa::AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &raw const ext as *const wa::WAVEFORMATEX, None) }
        .map_err(|e| format!("Shared Initialize failed: {e}"))?;
    let frames = unsafe { client.GetBufferSize() }.map_err(|e| e.to_string())?;
    finish_sink(client, frames, PcmTarget::F32Le, signal_path(req, mode, reason), req)
}

fn finish_sink(client: wa::IAudioClient, buffer_frames: u32, target: PcmTarget, path: SignalPathDto, req: &OutputRequest) -> Result<OpenedOutput, String> {
    let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map_err(|e| e.to_string())?;
    if let Err(err) = unsafe { client.SetEventHandle(event) } {
        unsafe { let _ = CloseHandle(event); }
        return Err(err.to_string());
    }
    let render = match unsafe { client.GetService::<wa::IAudioRenderClient>() } {
        Ok(r) => r,
        Err(err) => { unsafe { let _ = CloseHandle(event); } return Err(err.to_string()); }
    };
    if let Err(err) = unsafe { client.Start() } {
        unsafe { let _ = CloseHandle(event); }
        return Err(err.to_string());
    }
    Ok(OpenedOutput {
        sink: Box::new(WasapiSink { client, render, event, buffer_frames, channels: req.channels, sample_rate: req.sample_rate, target, running: true }),
        signal_path: path,
    })
}

pub fn open_output(req: &OutputRequest) -> Result<OpenedOutput, String> {
    let _com = ComGuard::init()?;
    let enumerator = enumerator()?;
    let device = match req.device_id.as_deref() {
        Some(id) => unsafe { enumerator.GetDevice(&HSTRING::from(id)) }.map_err(|e| format!("Audio device not found: {e}"))?,
        None => unsafe { enumerator.GetDefaultAudioEndpoint(wa::eRender, wa::eConsole) }.map_err(|e| format!("No default audio device: {e}"))?,
    };
    if req.bit_perfect && req.is_lossless {
        if let Ok(opened) = open_exclusive(&device, req) { return Ok(opened); }
        return open_shared(&device, req, SignalPathMode::FallbackShared, Some(EXCLUSIVE_FALLBACK_REASON.into()));
    }
    let (mode, reason) = if req.bit_perfect && !req.is_lossless {
        (SignalPathMode::FallbackShared, Some(LOSSY_SHARED_REASON.into()))
    } else {
        (SignalPathMode::Shared, None)
    };
    open_shared(&device, req, mode, reason)
}

struct WasapiSink {
    client: wa::IAudioClient,
    render: wa::IAudioRenderClient,
    event: HANDLE,
    buffer_frames: u32,
    channels: u16,
    sample_rate: u32,
    target: PcmTarget,
    running: bool,
}

unsafe impl Send for WasapiSink {}

impl AudioSink for WasapiSink {
    fn write(&mut self, frames: AudioFrames<'_>, volume_bits: &AtomicU32, cancel: &AtomicBool) -> Result<usize, String> {
        let ch = usize::from(self.channels);
        let total = frames.frame_count(ch);
        let stride = self.target.bytes_per_sample() * ch;
        let mut written = 0_usize;
        while written < total && !cancel.load(Ordering::Relaxed) {
            let padding = unsafe { self.client.GetCurrentPadding() }.map_err(|e| e.to_string())?;
            let avail = self.buffer_frames.saturating_sub(padding) as usize;
            if avail == 0 { unsafe { WaitForSingleObject(self.event, 40) }; continue; }
            let take = avail.min(total - written);
            let ptr = unsafe { self.render.GetBuffer(take as u32) }.map_err(|e| e.to_string())?;
            let dst = unsafe { std::slice::from_raw_parts_mut(ptr, take * stride) };
            write_pcm_bytes(dst, frames, written, take, ch, self.target, volume_bits);
            unsafe { self.render.ReleaseBuffer(take as u32, 0) }.map_err(|e| e.to_string())?;
            written += take;
        }
        Ok(written)
    }

    fn pause(&mut self) -> Result<(), String> {
        if self.running { unsafe { self.client.Stop() }.map_err(|e| e.to_string())?; self.running = false; }
        Ok(())
    }

    fn resume(&mut self) -> Result<(), String> {
        if !self.running { unsafe { self.client.Start() }.map_err(|e| e.to_string())?; self.running = true; }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        let was_running = self.running;
        if was_running { unsafe { self.client.Stop() }.map_err(|e| e.to_string())?; }
        unsafe { self.client.Reset() }.map_err(|e| e.to_string())?;
        if was_running { unsafe { self.client.Start() }.map_err(|e| e.to_string())?; }
        Ok(())
    }

    fn drain(&mut self, cancel: &AtomicBool) -> Result<(), String> {
        let max_wait = Duration::from_millis(((u64::from(self.buffer_frames) * 1000) / u64::from(self.sample_rate.max(1))) + 150);
        let started = Instant::now();
        while !cancel.load(Ordering::Relaxed) && started.elapsed() < max_wait {
            if unsafe { self.client.GetCurrentPadding() }.unwrap_or(0) == 0 { break; }
            unsafe { WaitForSingleObject(self.event, 20) };
        }
        Ok(())
    }
}

impl Drop for WasapiSink {
    fn drop(&mut self) {
        unsafe { let _ = self.client.Stop(); let _ = CloseHandle(self.event); }
    }
}
