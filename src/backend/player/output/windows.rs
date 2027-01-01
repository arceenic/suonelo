use super::{
    EXCLUSIVE_FALLBACK_REASON, LOSSY_SHARED_REASON, OpenedOutput, OutputRequest, PcmTarget,
    signal_path,
};
use crate::player::dto::{SignalPathDto, SignalPathMode};
use windows::Win32::Foundation::{CloseHandle, RPC_E_CHANGED_MODE, S_OK};
use windows::Win32::Media::Audio as wa;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com as com;
use windows::Win32::System::Threading::CreateEventW;
use windows::core::{HSTRING, PCWSTR};

mod devices;
mod formats;
mod render;
pub use devices::list_audio_devices;
use devices::{classify_device, device_id, enumerator, is_device_active};
use formats::{channel_mask, describe, exclusive_candidates, init_exclusive, make_extensible};
use render::{SinkMode, WasapiSink};

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Result<Self, String> {
        // SAFETY: `CoInitializeEx` initializes COM on the current thread with multithreaded apartment.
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

    fn sample_rate(&self) -> u32 {
        match self {
            Self::Extensible(ext) => ext.Format.nSamplesPerSec,
            Self::Pcm(pcm) => pcm.nSamplesPerSec,
        }
    }
}

fn open_exclusive(device: &wa::IMMDevice, req: &OutputRequest) -> Result<OpenedOutput, String> {
    let (def_p, min_p, supported, all) = {
        // SAFETY: `device` is a valid `IMMDevice` and COM is active on this thread.
        let probe: wa::IAudioClient =
            unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.to_string())?;
        let (mut def_p, mut min_p) = (0_i64, 0_i64);
        // SAFETY: `def_p` and `min_p` are valid stack pointers for `GetDevicePeriod`.
        unsafe { probe.GetDevicePeriod(Some(&mut def_p), Some(&mut min_p)) }
            .map_err(|e| e.to_string())?;
        let all = exclusive_candidates(req);
        let supported: Vec<_> = all
            .iter()
            .copied()
            .filter(|(spec, _)| {
                // SAFETY: `spec.as_ptr()` points to a valid `WAVEFORMATEX`/`WAVEFORMATEXTENSIBLE`.
                let status = unsafe {
                    probe.IsFormatSupported(wa::AUDCLNT_SHAREMODE_EXCLUSIVE, spec.as_ptr(), None)
                };
                status == S_OK
            })
            .collect();
        (def_p, min_p, supported, all)
    };
    let to_try: &[(WaveFormatSpec, PcmTarget)] = if !supported.is_empty() {
        &supported
    } else {
        &all
    };
    try_exclusive_candidates(device, req, to_try, def_p, min_p)
}

fn try_exclusive_candidates(
    device: &wa::IMMDevice,
    req: &OutputRequest,
    to_try: &[(WaveFormatSpec, PcmTarget)],
    def_p: i64,
    min_p: i64,
) -> Result<OpenedOutput, String> {
    let mut first_error = None;
    for &(spec, target) in to_try {
        match init_exclusive(device, &spec, def_p, min_p) {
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
        // SAFETY: Creating an unnamed auto-reset Win32 event requires no external pointers.
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|e| e.to_string())?;
        // SAFETY: `event` is a valid event handle and `client` is initialized with `EVENTCALLBACK`.
        if let Err(error) = unsafe { client.SetEventHandle(event) } {
            // SAFETY: Close owned `event` handle on failure before returning.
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
        initial_volume: None,
        external_volume: None,
    })
}

fn open_shared(
    device: &wa::IMMDevice,
    req: &OutputRequest,
    mode: SignalPathMode,
    reason: Option<String>,
) -> Result<OpenedOutput, String> {
    let ext = make_extensible(
        req.sample_rate,
        req.channels,
        32,
        32,
        KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
        channel_mask(req.channels),
    );
    let (client, shared_engine, buffer_frames, event) = init_shared_client(device, &ext)?;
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
        initial_volume: None,
        external_volume: None,
    })
}

fn init_shared_client(
    device: &wa::IMMDevice,
    ext: &wa::WAVEFORMATEXTENSIBLE,
) -> Result<
    (
        wa::IAudioClient,
        Option<crate::player::dto::PcmFormatDto>,
        u32,
        windows::Win32::Foundation::HANDLE,
    ),
    String,
> {
    // SAFETY: `device` is a valid `IMMDevice` and COM is initialized.
    let client: wa::IAudioClient =
        unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.to_string())?;
    let shared_engine = formats::shared_engine_format(&client);
    let (mut def_p, mut min_p) = (0_i64, 0_i64);
    // SAFETY: `def_p` and `min_p` are valid stack destinations.
    let _ = unsafe { client.GetDevicePeriod(Some(&mut def_p), Some(&mut min_p)) };
    let buf_duration = def_p.max(100_000).saturating_mul(3).clamp(200_000, 400_000);
    let flags = wa::AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | wa::AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | wa::AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    // SAFETY: `ext` is a valid `WAVEFORMATEXTENSIBLE` pointer matching `AUDCLNT_SHAREMODE_SHARED`.
    unsafe {
        client.Initialize(
            wa::AUDCLNT_SHAREMODE_SHARED,
            flags,
            buf_duration,
            0,
            std::ptr::from_ref(ext).cast(),
            None,
        )
    }
    .map_err(|e| format!("Shared Initialize failed: {e}"))?;
    // SAFETY: `client` was just initialized by `Initialize`.
    let buffer_frames = unsafe { client.GetBufferSize() }.map_err(|e| e.to_string())?;
    // SAFETY: Creating an unnamed auto-reset Win32 event requires no external pointers.
    let event =
        unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map_err(|e| e.to_string())?;
    // SAFETY: `event` is a valid event handle and `client` uses `EVENTCALLBACK`.
    if let Err(err) = unsafe { client.SetEventHandle(event) } {
        // SAFETY: Close owned `event` handle on error before returning.
        unsafe {
            let _ = CloseHandle(event);
        }
        return Err(err.to_string());
    }
    Ok((client, shared_engine, buffer_frames, event))
}

pub fn open_output(req: &OutputRequest) -> Result<OpenedOutput, String> {
    let _com = ComGuard::init()?;
    let enumerator = enumerator()?;
    let device = match req.device_id.as_deref() {
        Some(id) => {
            // SAFETY: `HSTRING::from(id)` creates a valid null-terminated WinRT string for `GetDevice`.
            let dev = unsafe { enumerator.GetDevice(&HSTRING::from(id)) }
                .map_err(|e| format!("Audio device not found: {e}"))?;
            if !is_device_active(&dev) {
                return Err(format!("Selected audio device '{id}' is not active."));
            }
            dev
        }
        // SAFETY: `enumerator` is a valid `IMMDeviceEnumerator`.
        None => unsafe { enumerator.GetDefaultAudioEndpoint(wa::eRender, wa::eConsole) }
            .map_err(|e| format!("No default audio device: {e}"))?,
    };
    if req.bit_perfect && req.is_lossless {
        let cap = classify_device(&enumerator, &device);
        if !cap.supports_exclusive {
            return open_shared(
                &device,
                req,
                SignalPathMode::FallbackShared,
                cap.exclusive_unavailable_reason,
            );
        }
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
