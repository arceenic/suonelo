//! Ephemeral in-memory `OutputBackend` simulating Bluetooth codecs and hotplug events.
//! Nothing is written to the OS or disk; all virtual devices vanish when dropped or on panic.

use super::blocks::BlockHeader;
use super::dto::{
    AudioDeviceDto, AudioTransportKind, BluetoothCodec, OutputAccess, PcmFormatDto, SessionOutcome,
    SignalPathMode,
};
use super::output::backend::{NativeOutputBackend, OutputBackend};
use super::output::classify::{
    BLUETOOTH_CEILING_FALLBACK_REASON, DeviceCapability, EXCLUSIVE_UNSUPPORTED_REASON,
};
use super::output::watcher::DeviceChangeCallback;
use super::output::watcher::DeviceChangeKind;
use super::output::{
    AudioFrames, AudioSink, EXCLUSIVE_FALLBACK_REASON, OpenedOutput, OutputRequest,
    SinkMeasurement, load_volume, negotiation, signal_path, source_format,
};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// Hard safety cap for the opt-in audible smoke test (inside the agreed 10–25% ceiling).
pub(crate) const MAX_AUDIBLE_TEST_GAIN: f32 = 0.15;

/// Bounds per-session captured PCM storage to ~1 s of stereo 44.1 kHz samples to cap test memory.
const MAX_CAPTURED_I32_SAMPLES: usize = 44_100 * 2;

#[derive(Clone, Debug)]
pub(crate) enum VirtualSinkMode {
    SilentCapture,
    AudiblePassthrough { max_gain: f32 },
}

#[derive(Clone, Debug)]
pub(crate) struct ExclusiveCeiling {
    pub max_bits: u8,
    pub supported_rates: Vec<u32>,
}

impl ExclusiveCeiling {
    fn allows(&self, req: &OutputRequest) -> bool {
        req.bits_per_sample <= self.max_bits && self.supported_rates.contains(&req.sample_rate)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct VirtualDeviceSpec {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub transport_kind: AudioTransportKind,
    pub bluetooth_codec: Option<BluetoothCodec>,
    pub exclusive_ceiling: Option<ExclusiveCeiling>,
    pub exclusive_blocked_reason: Option<String>,
}

impl VirtualDeviceSpec {
    pub(crate) fn lossy_bt_aac(is_default: bool) -> Self {
        Self {
            id: "vbt-lossy-aac".into(),
            name: "Virtual BT Headphones (SBC/AAC)".into(),
            is_default,
            transport_kind: AudioTransportKind::Bluetooth,
            bluetooth_codec: Some(BluetoothCodec::Aac),
            exclusive_ceiling: None,
            exclusive_blocked_reason: None,
        }
    }

    pub(crate) fn lossy_bt_sbc(is_default: bool) -> Self {
        Self {
            id: "vbt-lossy-sbc".into(),
            name: "Virtual BT Headphones (SBC)".into(),
            is_default,
            transport_kind: AudioTransportKind::Bluetooth,
            bluetooth_codec: Some(BluetoothCodec::Sbc),
            exclusive_ceiling: None,
            exclusive_blocked_reason: None,
        }
    }

    pub(crate) fn lossless_bt_aptx(is_default: bool) -> Self {
        Self {
            id: "vbt-lossless-aptx".into(),
            name: "Virtual BT Lossless (aptX Lossless)".into(),
            is_default,
            transport_kind: AudioTransportKind::Bluetooth,
            bluetooth_codec: Some(BluetoothCodec::AptxLossless),
            exclusive_ceiling: Some(ExclusiveCeiling {
                max_bits: 16,
                supported_rates: vec![44_100],
            }),
            exclusive_blocked_reason: None,
        }
    }

    pub(crate) fn classic_bt_aptx(is_default: bool) -> Self {
        Self {
            id: "vbt-classic-aptx".into(),
            name: "Virtual BT Headphones (Classic aptX)".into(),
            is_default,
            transport_kind: AudioTransportKind::Bluetooth,
            bluetooth_codec: Some(BluetoothCodec::Aptx),
            exclusive_ceiling: None,
            exclusive_blocked_reason: None,
        }
    }

    pub(crate) fn wired_usb_dac(is_default: bool) -> Self {
        Self {
            id: "vusb-dac".into(),
            name: "FiiO K7 BT".into(),
            is_default,
            transport_kind: AudioTransportKind::Wired,
            bluetooth_codec: None,
            exclusive_ceiling: Some(ExclusiveCeiling {
                max_bits: 24,
                supported_rates: vec![44_100, 48_000, 88_200, 96_000, 176_400, 192_000],
            }),
            exclusive_blocked_reason: None,
        }
    }

    pub(crate) fn capability(&self) -> DeviceCapability {
        if self.transport_kind == AudioTransportKind::Bluetooth {
            let codec = self.bluetooth_codec.unwrap_or(BluetoothCodec::Unknown);
            if codec.supports_bit_perfect() && self.exclusive_ceiling.is_some() {
                DeviceCapability::bluetooth_exclusive_capable(codec)
            } else {
                DeviceCapability::bluetooth_shared(codec)
            }
        } else if self.exclusive_ceiling.is_some() {
            DeviceCapability::exclusive(self.transport_kind)
        } else {
            DeviceCapability::shared(self.transport_kind, EXCLUSIVE_UNSUPPORTED_REASON)
        }
    }

    pub(crate) fn to_dto(&self) -> AudioDeviceDto {
        let cap = self.capability();
        AudioDeviceDto {
            id: self.id.clone(),
            name: self.name.clone(),
            is_default: self.is_default,
            supports_exclusive: cap.supports_exclusive,
            transport_kind: cap.transport_kind,
            bluetooth_codec: cap.bluetooth_codec,
            exclusive_unavailable_reason: cap.exclusive_unavailable_reason,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CaptureRecord {
    pub device_id: String,
    pub access: OutputAccess,
    pub mode: SignalPathMode,
    pub sample_rate: u32,
    pub valid_bits: u8,
    pub unity_gain: bool,
    pub frames_rendered: u64,
    pub first_source_frame: Option<u64>,
    pub pcm_i32_samples: Vec<i32>,
}

struct ActiveSinkEntry {
    sink_id: u64,
    device_id: String,
    fault: Arc<Mutex<Option<String>>>,
}

struct VirtualAudioState {
    devices: Vec<VirtualDeviceSpec>,
    watchers: Vec<DeviceChangeCallback>,
    next_sink_id: u64,
    active_sinks: Vec<ActiveSinkEntry>,
    captures: Vec<Arc<Mutex<CaptureRecord>>>,
    exclusive_attempts: u64,
    mode: VirtualSinkMode,
}

fn notify_watchers(watchers: Vec<DeviceChangeCallback>, kind: DeviceChangeKind) {
    for cb in watchers {
        cb(kind);
    }
}

pub(crate) struct VirtualAudioBus {
    state: Arc<Mutex<VirtualAudioState>>,
}

impl VirtualAudioBus {
    pub(crate) fn new(devices: Vec<VirtualDeviceSpec>) -> Arc<Self> {
        Self::with_mode(devices, VirtualSinkMode::SilentCapture)
    }

    pub(crate) fn with_audible_passthrough(
        devices: Vec<VirtualDeviceSpec>,
        max_gain: f32,
    ) -> Arc<Self> {
        let clamped = max_gain.clamp(0.0, MAX_AUDIBLE_TEST_GAIN);
        Self::with_mode(
            devices,
            VirtualSinkMode::AudiblePassthrough { max_gain: clamped },
        )
    }

    fn with_mode(devices: Vec<VirtualDeviceSpec>, mode: VirtualSinkMode) -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(Mutex::new(VirtualAudioState {
                devices,
                watchers: Vec::new(),
                next_sink_id: 1,
                active_sinks: Vec::new(),
                captures: Vec::new(),
                exclusive_attempts: 0,
                mode,
            })),
        })
    }

    pub(crate) fn add_device(&self, spec: VirtualDeviceSpec) {
        let watchers = {
            let mut st = self.state.lock().expect("virtual audio state poisoned");
            if spec.is_default {
                for dev in &mut st.devices {
                    dev.is_default = false;
                }
            }
            if let Some(existing) = st.devices.iter_mut().find(|d| d.id == spec.id) {
                *existing = spec;
            } else {
                st.devices.push(spec);
            }
            st.watchers.clone()
        };
        notify_watchers(watchers, DeviceChangeKind::TopologyChanged);
    }

    pub(crate) fn remove_device(&self, id: &str) {
        let watchers = {
            let mut st = self.state.lock().expect("virtual audio state poisoned");
            st.devices.retain(|d| d.id != id);
            for entry in &st.active_sinks {
                if entry.device_id == id {
                    *entry.fault.lock().expect("virtual sink fault poisoned") =
                        Some("Device disconnected".into());
                }
            }
            st.active_sinks.retain(|entry| entry.device_id != id);
            st.watchers.clone()
        };
        notify_watchers(watchers, DeviceChangeKind::TopologyChanged);
    }

    pub(crate) fn set_default(&self, id: &str) {
        let watchers = {
            let mut st = self.state.lock().expect("virtual audio state poisoned");
            for dev in &mut st.devices {
                dev.is_default = dev.id == id;
            }
            st.watchers.clone()
        };
        notify_watchers(watchers, DeviceChangeKind::DefaultChanged);
    }

    pub(crate) fn set_codec(&self, id: &str, codec: BluetoothCodec) {
        let watchers = {
            let mut st = self.state.lock().expect("virtual audio state poisoned");
            if let Some(dev) = st.devices.iter_mut().find(|d| d.id == id) {
                dev.bluetooth_codec = Some(codec);
                dev.exclusive_ceiling = codec.supports_bit_perfect().then(|| ExclusiveCeiling {
                    max_bits: 16,
                    supported_rates: vec![44_100],
                });
            }
            st.watchers.clone()
        };
        notify_watchers(watchers, DeviceChangeKind::TopologyChanged);
    }

    pub(crate) fn set_exclusive_blocked(&self, id: &str, reason: Option<String>) {
        let mut st = self.state.lock().expect("virtual audio state poisoned");
        if let Some(dev) = st.devices.iter_mut().find(|d| d.id == id) {
            dev.exclusive_blocked_reason = reason;
        }
    }

    pub(crate) fn fault_active_sinks(&self, reason: &str) {
        let st = self.state.lock().expect("virtual audio state poisoned");
        for entry in &st.active_sinks {
            *entry.fault.lock().expect("virtual sink fault poisoned") = Some(reason.into());
        }
    }

    pub(crate) fn active_sink_count(&self) -> usize {
        self.state
            .lock()
            .expect("virtual audio state poisoned")
            .active_sinks
            .len()
    }

    pub(crate) fn exclusive_attempts(&self) -> u64 {
        self.state
            .lock()
            .expect("virtual audio state poisoned")
            .exclusive_attempts
    }

    pub(crate) fn snapshot_captures(&self) -> Vec<CaptureRecord> {
        let list = self
            .state
            .lock()
            .expect("virtual audio state poisoned")
            .captures
            .clone();
        list.into_iter()
            .map(|c| c.lock().expect("capture record poisoned").clone())
            .collect()
    }
}

impl OutputBackend for VirtualAudioBus {
    fn list_devices(&self) -> Result<Vec<AudioDeviceDto>, String> {
        let st = self.state.lock().expect("virtual audio state poisoned");
        Ok(st.devices.iter().map(VirtualDeviceSpec::to_dto).collect())
    }

    fn open_output(&self, req: &OutputRequest) -> Result<OpenedOutput, String> {
        let (spec, mode) = {
            let st = self.state.lock().expect("virtual audio state poisoned");
            let spec = match req.device_id.as_deref() {
                Some(id) => st.devices.iter().find(|d| d.id == id).cloned(),
                None => st
                    .devices
                    .iter()
                    .find(|d| d.is_default)
                    .or_else(|| st.devices.first())
                    .cloned(),
            }
            .ok_or_else(|| format!("Virtual device {:?} not found.", req.device_id))?;
            (spec, st.mode.clone())
        };
        let dto = spec.to_dto();
        let (path_mode, fallback_reason, access) = resolve_open_mode(&self.state, &spec, &dto, req);
        let mut path = signal_path(req, path_mode, fallback_reason);
        let fmt = format_for_mode(req, access);
        let sink_sample_rate = fmt.sample_rate.max(1);
        negotiation::accepted(&mut path, req, spec.id.clone(), fmt);
        if access == OutputAccess::Exclusive
            && let Some(session) = path.session.as_mut()
        {
            session.outcome = SessionOutcome::Exact;
            session.unity_gain = true;
            session.physical_format = Some(source_format(req));
            path.mode = SignalPathMode::BitPerfect;
        }
        let unity_gain = access == OutputAccess::Exclusive;
        let record = Arc::new(Mutex::new(CaptureRecord {
            device_id: spec.id.clone(),
            access,
            mode: path.mode,
            sample_rate: req.sample_rate,
            valid_bits: req.bits_per_sample,
            unity_gain,
            frames_rendered: 0,
            first_source_frame: None,
            pcm_i32_samples: Vec::new(),
        }));
        let fault = Arc::new(Mutex::new(None));
        let sink_id = {
            let mut st = self.state.lock().expect("virtual audio state poisoned");
            let id = st.next_sink_id;
            st.next_sink_id = st.next_sink_id.wrapping_add(1);
            st.active_sinks.push(ActiveSinkEntry {
                sink_id: id,
                device_id: spec.id.clone(),
                fault: fault.clone(),
            });
            st.captures.push(record.clone());
            id
        };
        let passthrough = match mode {
            VirtualSinkMode::SilentCapture => None,
            VirtualSinkMode::AudiblePassthrough { max_gain } => {
                let host_req = OutputRequest {
                    device_id: None,
                    bit_perfect: false,
                    ..req.clone()
                };
                NativeOutputBackend
                    .open_output(&host_req)
                    .ok()
                    .map(|opened| (opened.sink, max_gain.min(MAX_AUDIBLE_TEST_GAIN)))
            }
        };
        Ok(OpenedOutput {
            sink: Box::new(CaptureSink {
                sink_id,
                bus_state: Arc::downgrade(&self.state),
                record,
                fault,
                frames: 0,
                channels: usize::from(req.channels.max(1)),
                sample_rate: sink_sample_rate,
                unity_gain,
                passthrough,
                scratch_f32: Vec::new(),
            }),
            signal_path: path,
            volume_control: None,
            initial_volume: None,
            external_volume: None,
        })
    }

    fn watch_devices(&self, on_change: DeviceChangeCallback) -> Result<Box<dyn Send>, String> {
        self.state
            .lock()
            .expect("virtual audio state poisoned")
            .watchers
            .push(on_change);
        Ok(Box::new(()))
    }
}

fn resolve_open_mode(
    state: &Arc<Mutex<VirtualAudioState>>,
    spec: &VirtualDeviceSpec,
    dto: &AudioDeviceDto,
    req: &OutputRequest,
) -> (SignalPathMode, Option<String>, OutputAccess) {
    if !req.bit_perfect {
        return (SignalPathMode::Shared, None, OutputAccess::Shared);
    }
    if !dto.supports_exclusive {
        return (
            SignalPathMode::FallbackShared,
            dto.exclusive_unavailable_reason.clone(),
            OutputAccess::Shared,
        );
    }
    state
        .lock()
        .expect("virtual audio state poisoned")
        .exclusive_attempts += 1;
    if let Some(reason) = spec.exclusive_blocked_reason.as_ref() {
        return (
            SignalPathMode::FallbackShared,
            Some(format!("{EXCLUSIVE_FALLBACK_REASON} {reason}")),
            OutputAccess::Shared,
        );
    }
    if spec
        .exclusive_ceiling
        .as_ref()
        .is_some_and(|c| !c.allows(req))
    {
        return (
            SignalPathMode::FallbackShared,
            Some(BLUETOOTH_CEILING_FALLBACK_REASON.into()),
            OutputAccess::Shared,
        );
    }
    (SignalPathMode::BitPerfect, None, OutputAccess::Exclusive)
}

fn format_for_mode(req: &OutputRequest, access: OutputAccess) -> PcmFormatDto {
    let mut fmt = source_format(req);
    if access == OutputAccess::Exclusive {
        fmt.sample_rate = req.sample_rate;
    }
    fmt
}

struct CaptureSink {
    sink_id: u64,
    bus_state: Weak<Mutex<VirtualAudioState>>,
    record: Arc<Mutex<CaptureRecord>>,
    fault: Arc<Mutex<Option<String>>>,
    frames: u64,
    channels: usize,
    sample_rate: u32,
    unity_gain: bool,
    passthrough: Option<(Box<dyn AudioSink>, f32)>,
    scratch_f32: Vec<f32>,
}

impl CaptureSink {
    fn detach_from_bus(&self) {
        if let Some(state) = self.bus_state.upgrade()
            && let Ok(mut st) = state.lock()
        {
            st.active_sinks
                .retain(|entry| entry.sink_id != self.sink_id);
        }
    }
}

impl Drop for CaptureSink {
    fn drop(&mut self) {
        self.detach_from_bus();
    }
}

impl AudioSink for CaptureSink {
    fn set_context(&mut self, header: BlockHeader) {
        let mut rec = self.record.lock().expect("capture record poisoned");
        rec.first_source_frame
            .get_or_insert(header.source_frame_origin);
    }

    fn measurement(&self) -> SinkMeasurement {
        SinkMeasurement {
            submitted_frames: self.frames,
            device_position_frames: Some(self.frames),
            downstream_queue_frames: Some(0),
            period_frames: 256,
            ..Default::default()
        }
    }

    fn write(
        &mut self,
        frames: AudioFrames<'_>,
        volume_bits: &AtomicU32,
        cancel: &AtomicBool,
    ) -> Result<usize, String> {
        if let Some(err) = self
            .fault
            .lock()
            .expect("virtual sink fault poisoned")
            .take()
        {
            return Err(err);
        }
        let count = frames.frame_count(self.channels);
        if let AudioFrames::I32 { samples, .. } = frames {
            let mut rec = self.record.lock().expect("capture record poisoned");
            if rec.pcm_i32_samples.len() < MAX_CAPTURED_I32_SAMPLES {
                rec.pcm_i32_samples.extend_from_slice(samples);
            }
            rec.frames_rendered += count as u64;
        } else {
            self.record
                .lock()
                .expect("capture record poisoned")
                .frames_rendered += count as u64;
        }
        if let Some((host, max_gain)) = self.passthrough.as_mut() {
            let requested = if self.unity_gain {
                1.0
            } else {
                load_volume(volume_bits)
            };
            let clamped = requested.min((*max_gain).min(MAX_AUDIBLE_TEST_GAIN));
            fill_clamped_f32(frames, clamped, &mut self.scratch_f32);
            let safe_gain = AtomicU32::new(1.0_f32.to_bits());
            let _ = host.write(
                AudioFrames::F32 {
                    samples: &self.scratch_f32,
                },
                &safe_gain,
                cancel,
            );
        } else if !cancel.load(Ordering::Relaxed) {
            let ms = (count as u64).saturating_mul(1000) / u64::from(self.sample_rate.max(1));
            std::thread::sleep(Duration::from_millis(ms.clamp(1, 25)));
        }
        self.frames += count as u64;
        Ok(count)
    }

    fn pause(&mut self) -> Result<(), String> {
        if let Some((host, _)) = self.passthrough.as_mut() {
            let _ = host.pause();
        }
        Ok(())
    }

    fn resume(&mut self) -> Result<(), String> {
        if let Some((host, _)) = self.passthrough.as_mut() {
            let _ = host.resume();
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        if let Some((host, _)) = self.passthrough.as_mut() {
            let _ = host.flush();
        }
        Ok(())
    }

    fn drain(&mut self, cancel: &AtomicBool) -> Result<(), String> {
        if let Some((host, _)) = self.passthrough.as_mut() {
            let _ = host.drain(cancel);
        }
        Ok(())
    }

    fn close(&mut self) -> Result<(), String> {
        self.detach_from_bus();
        if let Some((mut host, _)) = self.passthrough.take() {
            let _ = host.close();
        }
        Ok(())
    }
}

fn fill_clamped_f32(frames: AudioFrames<'_>, gain: f32, out: &mut Vec<f32>) {
    out.clear();
    match frames {
        AudioFrames::I32 {
            samples,
            bits_per_sample,
        } => {
            let scale = 1.0_f32 / (1_u64 << bits_per_sample.saturating_sub(1).min(31)) as f32;
            out.extend(
                samples
                    .iter()
                    .map(|&s| (s as f32 * scale * gain).clamp(-1.0, 1.0)),
            );
        }
        AudioFrames::F32 { samples } => {
            out.extend(samples.iter().map(|&s| (s * gain).clamp(-1.0, 1.0)));
        }
    }
}
