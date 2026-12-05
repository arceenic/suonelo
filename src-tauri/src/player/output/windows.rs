use super::{
    AudioFrames, AudioSink, GainPolicy, EXCLUSIVE_FALLBACK_REASON, LOSSY_SHARED_REASON, OpenedOutput,
    OutputRequest, PcmTarget, VolumeControl, signal_path, write_pcm_bytes,
};
use crate::player::dto::{AudioDeviceDto, SignalPathDto, SignalPathMode};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, PROPERTYKEY, RPC_E_CHANGED_MODE, S_OK, WAIT_OBJECT_0,
};
use windows::Win32::Media::Audio as wa;
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com as com;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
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

struct LiveAudioVolume(wa::ISimpleAudioVolume);
unsafe impl Send for LiveAudioVolume {}
unsafe impl Sync for LiveAudioVolume {}

impl LiveAudioVolume {
    fn apply(&self, volume: f32) {
        let _com = ComGuard::init();
        let clamped = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 0.7 };
        unsafe { let _ = self.0.SetMasterVolume(clamped, null()); }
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
    let fmt = make_extensible(rate, ch, 16, 16, KSDATAFORMAT_SUBTYPE_PCM, channel_mask(ch));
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

fn channel_mask(ch: u16) -> u32 {
    match ch { 1 => 0x4, 2 => 0x3, 4 => 0x33, 6 => 0x3f, 8 => 0x63f, _ => 0 }
}

fn make_extensible(rate: u32, ch: u16, container: u16, valid: u16, subformat: GUID, mask: u32) -> wa::WAVEFORMATEXTENSIBLE {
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
        dwChannelMask: mask,
        SubFormat: subformat,
    }
}

fn make_pcm(rate: u32, ch: u16, bits: u16) -> wa::WAVEFORMATEX {
    let align = ch * (bits / 8);
    wa::WAVEFORMATEX {
        wFormatTag: wa::WAVE_FORMAT_PCM as u16,
        nChannels: ch,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * u32::from(align),
        nBlockAlign: align,
        wBitsPerSample: bits,
        cbSize: 0,
    }
}

fn exclusive_candidates(req: &OutputRequest) -> Vec<(WaveFormatSpec, PcmTarget)> {
    let (r, ch, mask) = (req.sample_rate, req.channels, channel_mask(req.channels));
    let mut out = Vec::with_capacity(14);
    let ext = |c: u16, v: u16, m: u32, t: PcmTarget| {
        (WaveFormatSpec::Extensible(make_extensible(r, ch, c, v, KSDATAFORMAT_SUBTYPE_PCM, m)), t)
    };
    let pcm = |bits: u16, t: PcmTarget| (WaveFormatSpec::Pcm(make_pcm(r, ch, bits)), t);
    if req.bits_per_sample <= 16 {
        out.push(ext(16, 16, mask, PcmTarget::S16Le));
        out.push(pcm(16, PcmTarget::S16Le));
        out.push(ext(24, 24, mask, PcmTarget::S24PackedLe));
        out.push(ext(32, 24, mask, PcmTarget::S24In32MsbLe));
        out.push(ext(32, 32, mask, PcmTarget::S24In32MsbLe));
        out.push(ext(32, 16, mask, PcmTarget::S24In32MsbLe));
        out.push(pcm(24, PcmTarget::S24PackedLe));
        out.push(pcm(32, PcmTarget::S24In32MsbLe));
        if mask != 0 {
            for (c, v, t) in [(16, 16, PcmTarget::S16Le), (24, 24, PcmTarget::S24PackedLe), (32, 24, PcmTarget::S24In32MsbLe), (32, 32, PcmTarget::S24In32MsbLe)] {
                out.push(ext(c, v, 0, t));
            }
        }
    } else {
        out.push(ext(24, 24, mask, PcmTarget::S24PackedLe));
        out.push(ext(32, 24, mask, PcmTarget::S24In32MsbLe));
        out.push(ext(32, 32, mask, PcmTarget::S24In32MsbLe));
        out.push(pcm(24, PcmTarget::S24PackedLe));
        out.push(pcm(32, PcmTarget::S24In32MsbLe));
        if mask != 0 {
            for (c, v, t) in [(24, 24, PcmTarget::S24PackedLe), (32, 24, PcmTarget::S24In32MsbLe), (32, 32, PcmTarget::S24In32MsbLe)] {
                out.push(ext(c, v, 0, t));
            }
        }
    }
    out
}

fn init_exclusive_once(
    device: &wa::IMMDevice,
    wfx: *const wa::WAVEFORMATEX,
    event_driven: bool,
    duration: i64,
    periodicity: i64,
) -> Result<(wa::IAudioClient, u32), HRESULT> {
    let flags = if event_driven { wa::AUDCLNT_STREAMFLAGS_EVENTCALLBACK } else { 0 };
    for attempt in 0..3_u8 {
        let mut client: wa::IAudioClient = unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.code())?;
        match unsafe { client.Initialize(wa::AUDCLNT_SHAREMODE_EXCLUSIVE, flags, duration, periodicity, wfx, None) } {
            Ok(()) => {
                let frames = unsafe { client.GetBufferSize() }.map_err(|e| e.code())?;
                return Ok((client, frames));
            }
            Err(err) if err.code() == wa::AUDCLNT_E_DEVICE_IN_USE && attempt < 2 => {
                drop(client);
                std::thread::sleep(Duration::from_millis(35));
            }
            Err(err) if err.code() == wa::AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED => {
                let frames = unsafe { client.GetBufferSize() }.map_err(|e| e.code())?;
                let rate = unsafe { (*wfx).nSamplesPerSec.max(1) };
                let aligned = ((10_000_000.0 * f64::from(frames)) / f64::from(rate) + 0.5) as i64;
                drop(client);
                client = unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.code())?;
                let p = if event_driven { aligned } else { 0 };
                unsafe { client.Initialize(wa::AUDCLNT_SHAREMODE_EXCLUSIVE, flags, aligned, p, wfx, None) }.map_err(|e| e.code())?;
                let final_frames = unsafe { client.GetBufferSize() }.map_err(|e| e.code())?;
                return Ok((client, final_frames));
            }
            Err(err) => return Err(err.code()),
        }
    }
    Err(wa::AUDCLNT_E_DEVICE_IN_USE)
}

fn init_exclusive(
    device: &wa::IMMDevice,
    wfx: *const wa::WAVEFORMATEX,
    def_p: i64,
    min_p: i64,
) -> Result<(wa::IAudioClient, u32, bool), String> {
    let mut periods = Vec::with_capacity(3);
    if def_p > 0 { periods.push(def_p); }
    if min_p > 0 && min_p != def_p { periods.push(min_p); }
    if periods.is_empty() { periods.push(100_000); }
    for period in &periods {
        if let Ok((client, frames)) = init_exclusive_once(device, wfx, true, *period, *period) {
            return Ok((client, frames, true));
        }
    }
    let pull_dur = periods[0].max(100_000).saturating_mul(4);
    let (client, frames) = init_exclusive_once(device, wfx, false, pull_dur, 0)
        .map_err(|hr| format!("Exclusive Initialize failed: 0x{:08x}", hr.0 as u32))?;
    Ok((client, frames, false))
}

fn open_exclusive(device: &wa::IMMDevice, req: &OutputRequest) -> Result<OpenedOutput, String> {
    let (def_p, min_p, supported, all) = {
        let probe: wa::IAudioClient = unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.to_string())?;
        let (mut def_p, mut min_p) = (0_i64, 0_i64);
        unsafe { probe.GetDevicePeriod(Some(&mut def_p), Some(&mut min_p)) }.map_err(|e| e.to_string())?;
        let all = exclusive_candidates(req);
        let supported: Vec<_> = all.iter().copied()
            .filter(|(spec, _)| unsafe { probe.IsFormatSupported(wa::AUDCLNT_SHAREMODE_EXCLUSIVE, spec.as_ptr(), None) } == S_OK)
            .collect();
        (def_p, min_p, supported, all)
    };
    let to_try: &[(WaveFormatSpec, PcmTarget)] = if !supported.is_empty() { &supported } else { &all[..all.len().min(5)] };
    for &(spec, target) in to_try {
        if let Ok((client, frames, event_driven)) = init_exclusive(device, spec.as_ptr(), def_p, min_p) {
            return finish_exclusive_sink(client, frames, event_driven, target, signal_path(req, SignalPathMode::BitPerfect, None), req);
        }
    }
    Err("No matching WASAPI exclusive format.".into())
}

fn preload_silence(render: &wa::IAudioRenderClient, buffer_frames: u32) -> Result<(), String> {
    let _ptr = unsafe { render.GetBuffer(buffer_frames) }.map_err(|e| e.to_string())?;
    unsafe { render.ReleaseBuffer(buffer_frames, wa::AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) }.map_err(|e| e.to_string())
}

fn finish_exclusive_sink(
    client: wa::IAudioClient,
    buffer_frames: u32,
    event_driven: bool,
    target: PcmTarget,
    path: SignalPathDto,
    req: &OutputRequest,
) -> Result<OpenedOutput, String> {
    let render = unsafe { client.GetService::<wa::IAudioRenderClient>() }.map_err(|e| e.to_string())?;
    let mode = if event_driven {
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map_err(|e| e.to_string())?;
        if let Err(err) = unsafe { client.SetEventHandle(event) } {
            unsafe { let _ = CloseHandle(event); }
            return Err(err.to_string());
        }
        if let Err(err) = preload_silence(&render, buffer_frames) {
            unsafe { let _ = CloseHandle(event); }
            return Err(err);
        }
        if let Err(err) = unsafe { client.Start() } {
            unsafe { let _ = CloseHandle(event); }
            return Err(err.to_string());
        }
        SinkMode::ExclusiveEvent { event, staging: Vec::with_capacity(buffer_frames as usize * target.bytes_per_sample() * usize::from(req.channels) * 2), needs_preload: false }
    } else {
        unsafe { client.Start() }.map_err(|e| e.to_string())?;
        SinkMode::ExclusivePull
    };
    Ok(OpenedOutput {
        sink: Box::new(WasapiSink { client, render, mode, buffer_frames, channels: req.channels, sample_rate: req.sample_rate, target, running: true }),
        signal_path: path,
        volume_control: None,
    })
}

fn open_shared(device: &wa::IMMDevice, req: &OutputRequest, mode: SignalPathMode, reason: Option<String>) -> Result<OpenedOutput, String> {
    let client: wa::IAudioClient = unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.to_string())?;
    let (mut def_p, mut min_p) = (0_i64, 0_i64);
    let _ = unsafe { client.GetDevicePeriod(Some(&mut def_p), Some(&mut min_p)) };
    let buf_duration = def_p.max(100_000).saturating_mul(3).clamp(200_000, 400_000);
    let ext = make_extensible(req.sample_rate, req.channels, 32, 32, KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, channel_mask(req.channels));
    let flags = wa::AUDCLNT_STREAMFLAGS_EVENTCALLBACK | wa::AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | wa::AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    unsafe { client.Initialize(wa::AUDCLNT_SHAREMODE_SHARED, flags, buf_duration, 0, &raw const ext as *const wa::WAVEFORMATEX, None) }
        .map_err(|e| format!("Shared Initialize failed: {e}"))?;
    let buffer_frames = unsafe { client.GetBufferSize() }.map_err(|e| e.to_string())?;
    let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map_err(|e| e.to_string())?;
    if let Err(err) = unsafe { client.SetEventHandle(event) } {
        unsafe { let _ = CloseHandle(event); }
        return Err(err.to_string());
    }
    let render = match unsafe { client.GetService::<wa::IAudioRenderClient>() } {
        Ok(r) => r,
        Err(err) => { unsafe { let _ = CloseHandle(event); } return Err(err.to_string()); }
    };
    let volume_control: Option<VolumeControl> = unsafe { client.GetService::<wa::ISimpleAudioVolume>() }.ok().map(|iface| {
        let live = Arc::new(LiveAudioVolume(iface));
        Arc::new(move |vol: f32| live.apply(vol)) as VolumeControl
    });
    if let Err(err) = unsafe { client.Start() } {
        unsafe { let _ = CloseHandle(event); }
        return Err(err.to_string());
    }
    let use_hw_volume = volume_control.is_some();
    Ok(OpenedOutput {
        sink: Box::new(WasapiSink {
            client, render,
            mode: SinkMode::Shared { event, use_hw_volume, unity_vol: AtomicU32::new(1.0_f32.to_bits()) },
            buffer_frames, channels: req.channels, sample_rate: req.sample_rate,
            target: PcmTarget::F32Le, running: true,
        }),
        signal_path: signal_path(req, mode, reason),
        volume_control,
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

enum SinkMode {
    Shared { event: HANDLE, use_hw_volume: bool, unity_vol: AtomicU32 },
    ExclusiveEvent { event: HANDLE, staging: Vec<u8>, needs_preload: bool },
    ExclusivePull,
}

struct WasapiSink {
    client: wa::IAudioClient,
    render: wa::IAudioRenderClient,
    mode: SinkMode,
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
        match &mut self.mode {
            SinkMode::ExclusiveEvent { event, staging, .. } => {
                let start_len = staging.len();
                staging.resize(start_len + total * stride, 0);
                write_pcm_bytes(&mut staging[start_len..], frames, 0, total, ch, self.target, GainPolicy::Preserve.with_target(volume_bits));
                let buf_bytes = self.buffer_frames as usize * stride;
                while staging.len() >= buf_bytes && !cancel.load(Ordering::Relaxed) {
                    if unsafe { WaitForSingleObject(*event, 200) } != WAIT_OBJECT_0 {
                        continue;
                    }
                    let ptr = unsafe { self.render.GetBuffer(self.buffer_frames) }.map_err(|e| e.to_string())?;
                    let dst = unsafe { std::slice::from_raw_parts_mut(ptr, buf_bytes) };
                    dst.copy_from_slice(&staging[..buf_bytes]);
                    unsafe { self.render.ReleaseBuffer(self.buffer_frames, 0) }.map_err(|e| e.to_string())?;
                    staging.drain(..buf_bytes);
                }
                Ok(total)
            }
            SinkMode::Shared { event, use_hw_volume, unity_vol } => {
                let vol = if *use_hw_volume { unity_vol } else { volume_bits };
                let mut written = 0_usize;
                while written < total && !cancel.load(Ordering::Relaxed) {
                    let padding = unsafe { self.client.GetCurrentPadding() }.map_err(|e| e.to_string())?;
                    let avail = self.buffer_frames.saturating_sub(padding) as usize;
                    if avail == 0 { unsafe { WaitForSingleObject(*event, 20) }; continue; }
                    let take = avail.min(total - written);
                    let ptr = unsafe { self.render.GetBuffer(take as u32) }.map_err(|e| e.to_string())?;
                    let dst = unsafe { std::slice::from_raw_parts_mut(ptr, take * stride) };
                    write_pcm_bytes(dst, frames, written, take, ch, self.target, GainPolicy::Shared.with_target(vol));
                    unsafe { self.render.ReleaseBuffer(take as u32, 0) }.map_err(|e| e.to_string())?;
                    written += take;
                }
                Ok(written)
            }
            SinkMode::ExclusivePull => {
                let mut written = 0_usize;
                while written < total && !cancel.load(Ordering::Relaxed) {
                    let padding = unsafe { self.client.GetCurrentPadding() }.map_err(|e| e.to_string())?;
                    let avail = self.buffer_frames.saturating_sub(padding) as usize;
                    if avail == 0 { std::thread::sleep(Duration::from_millis(3)); continue; }
                    let take = avail.min(total - written);
                    let ptr = unsafe { self.render.GetBuffer(take as u32) }.map_err(|e| e.to_string())?;
                    let dst = unsafe { std::slice::from_raw_parts_mut(ptr, take * stride) };
                    write_pcm_bytes(dst, frames, written, take, ch, self.target, GainPolicy::Preserve.with_target(volume_bits));
                    unsafe { self.render.ReleaseBuffer(take as u32, 0) }.map_err(|e| e.to_string())?;
                    written += take;
                }
                Ok(written)
            }
        }
    }

    fn pause(&mut self) -> Result<(), String> {
        if self.running { unsafe { self.client.Stop() }.map_err(|e| e.to_string())?; self.running = false; }
        Ok(())
    }

    fn resume(&mut self) -> Result<(), String> {
        if !self.running {
            if let SinkMode::ExclusiveEvent { needs_preload, .. } = &mut self.mode && *needs_preload {
                preload_silence(&self.render, self.buffer_frames)?;
                *needs_preload = false;
            }
            unsafe { self.client.Start() }.map_err(|e| e.to_string())?;
            self.running = true;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        let was_running = self.running;
        if was_running { unsafe { self.client.Stop() }.map_err(|e| e.to_string())?; }
        unsafe { self.client.Reset() }.map_err(|e| e.to_string())?;
        if let SinkMode::ExclusiveEvent { staging, needs_preload, .. } = &mut self.mode {
            staging.clear();
            if was_running {
                preload_silence(&self.render, self.buffer_frames)?;
                *needs_preload = false;
            } else {
                *needs_preload = true;
            }
        }
        if was_running { unsafe { self.client.Start() }.map_err(|e| e.to_string())?; }
        Ok(())
    }

    fn drain(&mut self, cancel: &AtomicBool) -> Result<(), String> {
        let stride = self.target.bytes_per_sample() * usize::from(self.channels);
        match &mut self.mode {
            SinkMode::ExclusiveEvent { event, staging, .. } => {
                let buf_bytes = self.buffer_frames as usize * stride;
                if !staging.is_empty() && !cancel.load(Ordering::Relaxed) {
                    staging.resize(buf_bytes, 0);
                    if unsafe { WaitForSingleObject(*event, 200) } == WAIT_OBJECT_0 {
                        let ptr = unsafe { self.render.GetBuffer(self.buffer_frames) }.map_err(|e| e.to_string())?;
                        let dst = unsafe { std::slice::from_raw_parts_mut(ptr, buf_bytes) };
                        dst.copy_from_slice(&staging[..buf_bytes]);
                        unsafe { self.render.ReleaseBuffer(self.buffer_frames, 0) }.map_err(|e| e.to_string())?;
                    }
                    staging.clear();
                }
                if !cancel.load(Ordering::Relaxed) {
                    unsafe { WaitForSingleObject(*event, 200) };
                }
                Ok(())
            }
            SinkMode::Shared { event, .. } => {
                let max_wait = Duration::from_millis(((u64::from(self.buffer_frames) * 1000) / u64::from(self.sample_rate.max(1))) + 150);
                let started = Instant::now();
                while !cancel.load(Ordering::Relaxed) && started.elapsed() < max_wait {
                    if unsafe { self.client.GetCurrentPadding() }.unwrap_or(0) == 0 { break; }
                    unsafe { WaitForSingleObject(*event, 20) };
                }
                Ok(())
            }
            SinkMode::ExclusivePull => {
                let max_wait = Duration::from_millis(((u64::from(self.buffer_frames) * 1000) / u64::from(self.sample_rate.max(1))) + 150);
                let started = Instant::now();
                while !cancel.load(Ordering::Relaxed) && started.elapsed() < max_wait {
                    if unsafe { self.client.GetCurrentPadding() }.unwrap_or(0) == 0 { break; }
                    std::thread::sleep(Duration::from_millis(4));
                }
                Ok(())
            }
        }
    }
}

impl Drop for WasapiSink {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            match self.mode {
                SinkMode::Shared { event, .. } | SinkMode::ExclusiveEvent { event, .. } => {
                    let _ = CloseHandle(event);
                }
                SinkMode::ExclusivePull => {}
            }
        }
    }
}
