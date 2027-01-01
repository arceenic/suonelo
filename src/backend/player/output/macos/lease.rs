use super::device::{ResolvedDevice, hog_pid, hog_scope, set_hog_pid};
use super::format::{
    ChannelLayoutMode, Endianness, PcmFormatDesc, PhysicalFormatCandidate, SamplePacking,
    SampleType, SourceFormatSpec, StreamMixability, asbd_matches, asbd_to_pcm_desc,
    select_physical_format,
};
use super::{GLOBAL, OUTPUT, addr, get_prop, get_prop_vec, has_prop, is_prop_settable, set_prop};
use crate::player::output::OutputRequest;
use libc::pid_t;
use objc2_core_audio as ca;
use objc2_core_audio_types as cat;
use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const PREFERRED_BUFFER_FRAMES: u32 = 1024;
const PROPERTY_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) fn output_streams(dev: ca::AudioObjectID) -> Result<Vec<ca::AudioObjectID>, String> {
    let streams: Vec<ca::AudioObjectID> =
        get_prop_vec(dev, addr(ca::kAudioDevicePropertyStreams, OUTPUT))?;
    if streams.is_empty() {
        return Err(format!(
            "Device {dev} exposes no Core Audio output streams."
        ));
    }
    Ok(streams)
}

pub(super) fn stream_asbd(
    stream_id: ca::AudioObjectID,
    selector: ca::AudioObjectPropertySelector,
) -> Result<cat::AudioStreamBasicDescription, String> {
    get_prop(stream_id, addr(selector, GLOBAL))
}

pub(super) fn nominal_sample_rate(dev: ca::AudioObjectID) -> Result<f64, String> {
    get_prop(dev, addr(ca::kAudioDevicePropertyNominalSampleRate, GLOBAL))
}

pub(super) fn buffer_frame_size(dev: ca::AudioObjectID) -> u32 {
    get_prop::<u32>(dev, addr(ca::kAudioDevicePropertyBufferFrameSize, OUTPUT))
        .unwrap_or(512)
        .clamp(64, 4096)
}

pub(super) fn downstream_latency(dev: ca::AudioObjectID, stream_id: ca::AudioObjectID) -> u32 {
    let device_lat =
        get_prop::<u32>(dev, addr(ca::kAudioDevicePropertyLatency, OUTPUT)).unwrap_or(0);
    let safety =
        get_prop::<u32>(dev, addr(ca::kAudioDevicePropertySafetyOffset, OUTPUT)).unwrap_or(0);
    let stream_lat =
        get_prop::<u32>(stream_id, addr(ca::kAudioStreamPropertyLatency, GLOBAL)).unwrap_or(0);
    device_lat.saturating_add(safety).saturating_add(stream_lat)
}

fn available_physical_formats(
    stream_id: ca::AudioObjectID,
) -> Result<Vec<ca::AudioStreamRangedDescription>, String> {
    get_prop_vec(
        stream_id,
        addr(ca::kAudioStreamPropertyAvailablePhysicalFormats, GLOBAL),
    )
}

/// # Safety
/// `client_data` must either be null or point to a live `Mutex<mpsc::Sender<()>>` kept alive
/// until `AudioObjectRemovePropertyListener` unregisters this callback.
unsafe extern "C-unwind" fn notify_sender_listener(
    _obj_id: ca::AudioObjectID,
    _n_addresses: u32,
    _addresses: NonNull<ca::AudioObjectPropertyAddress>,
    client_data: *mut c_void,
) -> i32 {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if !client_data.is_null() {
            // SAFETY: `client_data` points to `PropertyListenerGuard::tx_ptr`, kept alive until
            // `Drop` unregisters the listener before reclaiming the allocation.
            let tx = unsafe { &*client_data.cast::<Mutex<mpsc::Sender<()>>>() };
            if let Ok(guard) = tx.lock() {
                let _ = guard.send(());
            }
        }
    }));
    0
}

struct PropertyListenerGuard<U: FnOnce(*mut c_void)> {
    tx_ptr: *mut Mutex<mpsc::Sender<()>>,
    unregister: Option<U>,
}

impl<U: FnOnce(*mut c_void)> PropertyListenerGuard<U> {
    fn register(
        tx: mpsc::Sender<()>,
        register: impl FnOnce(*mut c_void) -> bool,
        unregister: U,
    ) -> Self {
        let mut guard = Self {
            tx_ptr: Box::into_raw(Box::new(Mutex::new(tx))),
            unregister: None,
        };
        if register(guard.tx_ptr.cast::<c_void>()) {
            guard.unregister = Some(unregister);
        }
        guard
    }
}

impl<U: FnOnce(*mut c_void)> Drop for PropertyListenerGuard<U> {
    fn drop(&mut self) {
        if let Some(unregister) = self.unregister.take() {
            unregister(self.tx_ptr.cast::<c_void>());
        }
        // SAFETY: Any registered listener has been removed above before reclaiming `tx_ptr`.
        unsafe {
            drop(Box::from_raw(self.tx_ptr));
        }
    }
}

pub(super) fn wait_for_property_with_hooks<F>(
    register: impl FnOnce(*mut c_void) -> bool,
    unregister: impl FnOnce(*mut c_void),
    apply: impl FnOnce() -> i32,
    mut check: F,
    reject_msg: String,
    timeout_msg: String,
) -> Result<(), String>
where
    F: FnMut() -> bool,
{
    let (tx, rx) = mpsc::channel::<()>();
    let _guard = PropertyListenerGuard::register(tx, register, unregister);

    let status = apply();
    if status != 0 {
        return Err(format!("{reject_msg} (OSStatus {status})."));
    }
    let deadline = Instant::now() + PROPERTY_WAIT_TIMEOUT;
    loop {
        if check() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(timeout_msg);
        }
        let _ = rx.recv_timeout(Duration::from_millis(20));
    }
}

fn wait_for_property<F>(
    obj: ca::AudioObjectID,
    address: ca::AudioObjectPropertyAddress,
    apply: impl FnOnce() -> i32,
    check: F,
    reject_msg: String,
    timeout_msg: String,
) -> Result<(), String>
where
    F: FnMut() -> bool,
{
    wait_for_property_with_hooks(
        |tx_ptr| {
            // SAFETY: `address` is stack-allocated for the synchronous registration call and
            // `tx_ptr` remains alive until `PropertyListenerGuard::drop` unregisters first.
            unsafe {
                ca::AudioObjectAddPropertyListener(
                    obj,
                    NonNull::from(&address),
                    Some(notify_sender_listener),
                    tx_ptr,
                ) == 0
            }
        },
        |tx_ptr| {
            // SAFETY: Matches the exact registration performed above.
            unsafe {
                let _ = ca::AudioObjectRemovePropertyListener(
                    obj,
                    NonNull::from(&address),
                    Some(notify_sender_listener),
                    tx_ptr,
                );
            }
        },
        apply,
        check,
        reject_msg,
        timeout_msg,
    )
}

fn set_physical_format_and_wait(
    stream_id: ca::AudioObjectID,
    target: cat::AudioStreamBasicDescription,
) -> Result<(), String> {
    let cur = stream_asbd(stream_id, ca::kAudioStreamPropertyPhysicalFormat)?;
    if asbd_matches(&cur, &target) {
        return Ok(());
    }
    let address = addr(ca::kAudioStreamPropertyPhysicalFormat, GLOBAL);
    wait_for_property(
        stream_id,
        address,
        || set_prop(stream_id, address, &target),
        || {
            stream_asbd(stream_id, ca::kAudioStreamPropertyPhysicalFormat)
                .is_ok_and(|actual| asbd_matches(&actual, &target))
        },
        format!("Stream {stream_id} rejected physical format"),
        "Timed out waiting for DAC physical format change to take effect.".into(),
    )
}

fn set_nominal_rate_and_wait(dev: ca::AudioObjectID, target_rate: f64) -> Result<(), String> {
    let cur = nominal_sample_rate(dev)?;
    if (cur - target_rate).abs() < 0.5 {
        return Ok(());
    }
    let address = addr(ca::kAudioDevicePropertyNominalSampleRate, GLOBAL);
    wait_for_property(
        dev,
        address,
        || set_prop(dev, address, &target_rate),
        || nominal_sample_rate(dev).is_ok_and(|actual| (actual - target_rate).abs() < 0.5),
        format!("Device {dev} rejected sample rate {target_rate} Hz"),
        format!("Timed out waiting for device {dev} sample rate to switch to {target_rate} Hz."),
    )
}

fn tune_buffer_frame_size(dev: ca::AudioObjectID) -> Option<u32> {
    let a = addr(ca::kAudioDevicePropertyBufferFrameSize, OUTPUT);
    if !is_prop_settable(dev, a) {
        return None;
    }
    let orig = get_prop::<u32>(dev, a).ok()?;
    let mut target = PREFERRED_BUFFER_FRAMES;
    let range_addr = addr(ca::kAudioDevicePropertyBufferFrameSizeRange, OUTPUT);
    if has_prop(dev, range_addr)
        && let Ok(range) = get_prop::<cat::AudioValueRange>(dev, range_addr)
    {
        let min = (range.mMinimum.ceil() as u32).max(64);
        let max = (range.mMaximum.floor() as u32).max(min);
        target = target.clamp(min, max);
    }
    if target == orig {
        return None;
    }
    (set_prop(dev, a, &target) == 0).then_some(orig)
}

fn restore_buffer_frame_size(dev: ca::AudioObjectID, orig: u32) -> Result<(), String> {
    let a = addr(ca::kAudioDevicePropertyBufferFrameSize, OUTPUT);
    let status = set_prop(dev, a, &orig);
    if status != 0 {
        return Err(format!("Restore buffer size failed (OSStatus {status})."));
    }
    Ok(())
}

/// Exclusive Core Audio HAL hardware lease (hog mode + physical format + nominal rate + buffer size).
///
/// Restores all modified properties in strict reverse order when released, only after audio
/// callbacks are confirmed stopped and only if this process still holds hog ownership.
pub(super) struct HalLease {
    pub device_id: ca::AudioObjectID,
    pub stream_id: ca::AudioObjectID,
    pub hog_scope: ca::AudioObjectPropertyScope,
    pub hog_pid: pid_t,
    pub verified_physical: PcmFormatDesc,
    pub verified_virtual: PcmFormatDesc,
    pub verified_physical_asbd: cat::AudioStreamBasicDescription,
    orig_rate: f64,
    orig_physical_asbd: cat::AudioStreamBasicDescription,
    orig_buffer_frames: Option<u32>,
    format_changed: bool,
    released: bool,
    callbacks_stopped: Arc<AtomicBool>,
}

impl HalLease {
    pub(super) fn acquire(
        dev: &ResolvedDevice,
        req: &OutputRequest,
        callbacks_stopped: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let device_id = dev.id;
        let scope = hog_scope(device_id)
            .ok_or_else(|| format!("Device '{}' does not support exclusive hog mode.", dev.name))?;
        let my_pid = std::process::id() as pid_t;
        let streams = output_streams(device_id)?;
        let stream_id = streams[0];
        let orig_rate = nominal_sample_rate(device_id)?;
        let orig_physical_asbd = stream_asbd(stream_id, ca::kAudioStreamPropertyPhysicalFormat)?;

        let existing = hog_pid(device_id)?;
        if existing != -1 && existing != my_pid {
            return Err(format!(
                "Device '{}' is already in exclusive (hog) mode owned by pid {existing}.",
                dev.name
            ));
        }
        if existing != my_pid {
            set_hog_pid(device_id, scope, my_pid)?;
        }
        let confirmed = hog_pid(device_id)?;
        if confirmed != my_pid {
            return Err(format!(
                "Failed confirming hog mode ownership on '{}' (expected pid {my_pid}, got {confirmed}).",
                dev.name
            ));
        }

        // Construct guard immediately so any failure below restores state and releases hog mode.
        let placeholder_desc = asbd_to_pcm_desc(&orig_physical_asbd).unwrap_or(PcmFormatDesc {
            sample_rate: orig_rate,
            bits_per_channel: 0,
            bytes_per_frame: 0,
            channels: 0,
            sample_type: SampleType::Float,
            packing: SamplePacking::LowAligned,
            endianness: Endianness::Little,
            layout: ChannelLayoutMode::Interleaved,
            mixability: StreamMixability::Mixable,
            format_flags: 0,
        });
        // SAFETY: POD zeroed placeholder overwritten before `acquire` returns `Ok`.
        let zero_asbd =
            unsafe { MaybeUninit::<cat::AudioStreamBasicDescription>::zeroed().assume_init() };

        let mut lease = Self {
            device_id,
            stream_id,
            hog_scope: scope,
            hog_pid: my_pid,
            verified_physical: placeholder_desc,
            verified_virtual: placeholder_desc,
            verified_physical_asbd: zero_asbd,
            orig_rate,
            orig_physical_asbd,
            orig_buffer_frames: None,
            format_changed: false,
            released: false,
            callbacks_stopped,
        };

        lease.configure_and_verify(SourceFormatSpec::from(req))?;
        lease.orig_buffer_frames = tune_buffer_frame_size(device_id);
        Ok(lease)
    }

    fn configure_and_verify(&mut self, source: SourceFormatSpec) -> Result<(), String> {
        // Query physical formats AFTER acquiring hog mode so USB DACs expose non-mixable modes.
        let raw_formats = available_physical_formats(self.stream_id)?;
        let mut candidates = Vec::new();
        let mut raw_asbds = Vec::new();
        for desc in raw_formats {
            if let Some(pcm) = asbd_to_pcm_desc(&desc.mFormat) {
                let cand = PhysicalFormatCandidate {
                    format: pcm,
                    min_rate: desc.mSampleRateRange.mMinimum,
                    max_rate: desc.mSampleRateRange.mMaximum,
                };
                candidates.push(cand);
                raw_asbds.push((cand, desc.mFormat));
            }
        }

        let chosen = select_physical_format(&candidates, source)?;
        let mut target_asbd = raw_asbds
            .iter()
            .find(|(c, _)| {
                c.format.format_flags == chosen.format.format_flags
                    && c.format.bits_per_channel == chosen.format.bits_per_channel
                    && c.format.channels == chosen.format.channels
                    && c.format.bytes_per_frame == chosen.format.bytes_per_frame
                    && c.supports_rate(f64::from(source.sample_rate))
            })
            .map(|(_, asbd)| *asbd)
            .ok_or_else(|| "Selected physical ASBD disappeared.".to_string())?;
        target_asbd.mSampleRate = f64::from(source.sample_rate);

        // Apply physical format FIRST, then nominal sample rate.
        self.format_changed = true;
        set_physical_format_and_wait(self.stream_id, target_asbd)?;
        set_nominal_rate_and_wait(self.device_id, f64::from(source.sample_rate))?;

        // Read back and strictly verify hog, nominal rate, physical ASBD, and virtual ASBD.
        let readback_hog = hog_pid(self.device_id)?;
        if readback_hog != self.hog_pid {
            return Err(format!(
                "Lost hog mode during configuration (owner is now pid {readback_hog})."
            ));
        }
        let readback_rate = nominal_sample_rate(self.device_id)?;
        if (readback_rate - f64::from(source.sample_rate)).abs() >= 0.5 {
            return Err(format!(
                "Nominal sample rate mismatch: requested {} Hz, device reports {} Hz.",
                source.sample_rate, readback_rate
            ));
        }
        let readback_phys = stream_asbd(self.stream_id, ca::kAudioStreamPropertyPhysicalFormat)?;
        let dac_desc = asbd_to_pcm_desc(&readback_phys)
            .ok_or_else(|| "DAC physical stream format readback is not Linear PCM.".to_string())?;
        if (dac_desc.sample_rate - f64::from(source.sample_rate)).abs() >= 0.5 {
            return Err(format!(
                "DAC physical rate mismatch: requested {} Hz, got {} Hz.",
                source.sample_rate, dac_desc.sample_rate
            ));
        }
        if !dac_desc.can_carry_source(source) {
            return Err(format!(
                "DAC physical stream ({}) cannot carry source bit-perfectly.",
                dac_desc.display_dac_stream()
            ));
        }

        let readback_virt = stream_asbd(self.stream_id, ca::kAudioStreamPropertyVirtualFormat)?;
        let virt_desc = asbd_to_pcm_desc(&readback_virt)
            .ok_or_else(|| "HAL virtual format readback is not Linear PCM.".to_string())?;
        if (virt_desc.sample_rate - f64::from(source.sample_rate)).abs() >= 0.5 {
            return Err(format!(
                "HAL virtual rate mismatch: requested {} Hz, got {} Hz.",
                source.sample_rate, virt_desc.sample_rate
            ));
        }
        if !virt_desc.can_carry_source(source) {
            return Err(format!(
                "HAL virtual stream ({}) cannot carry source bit-perfectly.",
                virt_desc.display_dac_stream()
            ));
        }

        self.verified_physical = dac_desc;
        self.verified_virtual = virt_desc;
        self.verified_physical_asbd = readback_phys;
        Ok(())
    }

    pub(super) fn verify_active(&self) -> Result<(), String> {
        let alive = get_prop::<u32>(
            self.device_id,
            addr(ca::kAudioDevicePropertyDeviceIsAlive, GLOBAL),
        )
        .unwrap_or(0);
        if alive == 0 {
            return Err("Core Audio exclusive output device disconnected.".into());
        }
        let owner = hog_pid(self.device_id)?;
        if owner != self.hog_pid {
            return Err(format!(
                "Core Audio exclusive hog ownership lost (owner pid {owner})."
            ));
        }
        let rate = nominal_sample_rate(self.device_id)?;
        if (rate - self.verified_physical.sample_rate).abs() >= 0.5 {
            return Err("Core Audio exclusive device sample rate changed externally.".into());
        }
        let phys = stream_asbd(self.stream_id, ca::kAudioStreamPropertyPhysicalFormat)?;
        if !asbd_matches(&phys, &self.verified_physical_asbd) {
            return Err("Core Audio exclusive physical format changed externally.".into());
        }
        Ok(())
    }

    pub(super) fn release(&mut self) -> Result<(), String> {
        if self.released {
            return Ok(());
        }
        if !self.callbacks_stopped.load(Ordering::Acquire) {
            return Err(
                "Refusing to restore macOS exclusive device while Core Audio IOProc is active."
                    .into(),
            );
        }
        self.released = true;
        let mut first_err: Option<String> = None;
        if let Some(orig_buf) = self.orig_buffer_frames.take()
            && let Err(e) = restore_buffer_frame_size(self.device_id, orig_buf)
        {
            first_err.get_or_insert(e);
        }
        if self.format_changed {
            if let Err(e) = set_physical_format_and_wait(self.stream_id, self.orig_physical_asbd) {
                first_err.get_or_insert(e);
            }
            if let Err(e) = set_nominal_rate_and_wait(self.device_id, self.orig_rate) {
                first_err.get_or_insert(e);
            }
            self.format_changed = false;
        }
        if hog_pid(self.device_id).ok() == Some(self.hog_pid)
            && let Err(e) = set_hog_pid(self.device_id, self.hog_scope, -1)
        {
            first_err.get_or_insert(e);
        }
        first_err.map_or(Ok(()), Err)
    }
}

impl Drop for HalLease {
    fn drop(&mut self) {
        let _ = self.release();
    }
}
