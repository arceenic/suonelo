use super::{EXCLUSIVE_FALLBACK_REASON, OpenedOutput, OutputRequest, signal_path};
use crate::player::dto::{
    AudioDeviceDto, FormatEvidence, OutputAccess, SessionOutcome, SignalPathMode,
};
use objc2_core_audio as ca;
use objc2_core_foundation::{CFRetained, CFString};
use std::ffi::c_void;
use std::mem::{MaybeUninit, size_of};
use std::ptr::{NonNull, null};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Once};

mod callback;
mod device;
mod format;
mod layout;
mod lease;
#[cfg(test)]
mod live_tests;
mod pack;
mod sink;
#[cfg(test)]
mod tests;
mod volume;
mod watch;

const SYS: ca::AudioObjectID = ca::kAudioObjectSystemObject as ca::AudioObjectID;
const GLOBAL: ca::AudioObjectPropertyScope = ca::kAudioObjectPropertyScopeGlobal;
const OUTPUT: ca::AudioObjectPropertyScope = ca::kAudioObjectPropertyScopeOutput;

fn addr(
    sel: ca::AudioObjectPropertySelector,
    scope: ca::AudioObjectPropertyScope,
) -> ca::AudioObjectPropertyAddress {
    addr_elem(sel, scope, ca::kAudioObjectPropertyElementMain)
}

fn addr_elem(
    sel: ca::AudioObjectPropertySelector,
    scope: ca::AudioObjectPropertyScope,
    elem: ca::AudioObjectPropertyElement,
) -> ca::AudioObjectPropertyAddress {
    ca::AudioObjectPropertyAddress {
        mSelector: sel,
        mScope: scope,
        mElement: elem,
    }
}

fn has_prop(obj: ca::AudioObjectID, a: ca::AudioObjectPropertyAddress) -> bool {
    // SAFETY: `a` is a valid stack-allocated Core Audio property address descriptor.
    unsafe { ca::AudioObjectHasProperty(obj, NonNull::from(&a)) }
}

fn is_prop_settable(obj: ca::AudioObjectID, a: ca::AudioObjectPropertyAddress) -> bool {
    if !has_prop(obj, a) {
        return false;
    }
    let mut settable = 0_u8;
    // SAFETY: `a` and `settable` are valid stack pointers for the synchronous Core Audio query.
    let status = unsafe {
        ca::AudioObjectIsPropertySettable(obj, NonNull::from(&a), NonNull::from(&mut settable))
    };
    status == 0 && settable != 0
}

fn get_prop<T: Copy>(
    obj: ca::AudioObjectID,
    a: ca::AudioObjectPropertyAddress,
) -> Result<T, String> {
    let mut size = size_of::<T>() as u32;
    let mut val = MaybeUninit::<T>::uninit();
    // SAFETY: `a` and `size` point to stack storage and `val` has `size_of::<T>()` writable bytes.
    let status = unsafe {
        ca::AudioObjectGetPropertyData(
            obj,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut val).cast(),
        )
    };
    if status == 0 && size as usize == size_of::<T>() {
        // SAFETY: `AudioObjectGetPropertyData` succeeded and wrote exactly `size_of::<T>()` bytes.
        Ok(unsafe { val.assume_init() })
    } else {
        Err(format!("Core Audio property error {status}"))
    }
}

fn set_prop<T: Copy>(obj: ca::AudioObjectID, a: ca::AudioObjectPropertyAddress, val: &T) -> i32 {
    // SAFETY: `a` and `val` are valid for `size_of::<T>()` readable bytes during the call.
    unsafe {
        ca::AudioObjectSetPropertyData(
            obj,
            NonNull::from(&a),
            0,
            null(),
            size_of::<T>() as u32,
            NonNull::from(val).cast(),
        )
    }
}

fn get_prop_vec<T: Copy>(
    obj: ca::AudioObjectID,
    a: ca::AudioObjectPropertyAddress,
) -> Result<Vec<T>, String> {
    if size_of::<T>() == 0 {
        return Ok(Vec::new());
    }
    let mut size = 0_u32;
    // SAFETY: `a` and `size` are valid stack pointers for querying Core Audio property byte size.
    let status = unsafe {
        ca::AudioObjectGetPropertyDataSize(
            obj,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
        )
    };
    if status != 0 {
        return Err(format!("Core Audio property size error {status}"));
    }
    let count = (size as usize) / size_of::<T>();
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut buf: Vec<MaybeUninit<T>> = vec![MaybeUninit::uninit(); count];
    let mut actual_bytes = (count * size_of::<T>()) as u32;
    let Some(ptr) = NonNull::new(buf.as_mut_ptr().cast::<c_void>()) else {
        return Ok(Vec::new());
    };
    // SAFETY: `actual_bytes == count * size_of::<T>()` matches `buf`'s exact writable capacity.
    let status = unsafe {
        ca::AudioObjectGetPropertyData(
            obj,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut actual_bytes),
            ptr,
        )
    };
    if status != 0 {
        return Err(format!("Core Audio property array error {status}"));
    }
    let written = ((actual_bytes as usize) / size_of::<T>()).min(count);
    // SAFETY: Core Audio initialized the first `written * size_of::<T>()` bytes (`written <= count`).
    Ok(buf
        .into_iter()
        .take(written)
        .map(|slot| unsafe { slot.assume_init() })
        .collect())
}

fn cf_str(obj: ca::AudioObjectID, sel: ca::AudioObjectPropertySelector) -> Option<String> {
    let raw: *const CFString = get_prop(obj, addr(sel, GLOBAL)).ok()?;
    let nn = NonNull::new(raw.cast_mut())?;
    // SAFETY: Core Foundation Create Rule — Core Audio returns a +1 retained CFStringRef.
    let retained = unsafe { CFRetained::from_raw(nn) };
    Some(retained.to_string())
}

/// Instruct Core Audio to dispatch HAL property notifications on its own internal thread
/// regardless of which worker thread touches Core Audio first.
pub(super) fn ensure_hal_detached_run_loop() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let run_loop_addr = addr(ca::kAudioHardwarePropertyRunLoop, GLOBAL);
        let null_run_loop: *const c_void = null();
        // SAFETY: Passing a NULL CFRunLoopRef detaches Core Audio HAL notifications from the
        // calling thread's run loop per Apple's Core Audio documentation.
        unsafe {
            let _ = ca::AudioObjectSetPropertyData(
                SYS,
                NonNull::from(&run_loop_addr),
                0,
                null(),
                size_of::<*const c_void>() as u32,
                NonNull::from(&null_run_loop).cast(),
            );
        }
    });
}

pub fn list_audio_devices() -> Result<Vec<AudioDeviceDto>, String> {
    ensure_hal_detached_run_loop();
    let live_ids: Vec<ca::AudioObjectID> = device::all_devices()?
        .into_iter()
        .filter(|&d| device::is_device_alive(d) && device::output_channel_count(d) > 0)
        .collect();
    let default_id = device::effective_default_output_device(&live_ids);
    Ok(live_ids
        .into_iter()
        .map(|dev| {
            let cap = device::device_capability(dev);
            AudioDeviceDto {
                id: device::device_uid(dev),
                name: device::device_name(dev),
                is_default: default_id == Some(dev),
                supports_exclusive: cap.supports_exclusive,
                transport_kind: cap.transport_kind,
                bluetooth_codec: cap.bluetooth_codec,
                exclusive_unavailable_reason: cap.exclusive_unavailable_reason,
            }
        })
        .collect())
}

pub fn open_output(req: &OutputRequest) -> Result<OpenedOutput, String> {
    ensure_hal_detached_run_loop();
    if !req.bit_perfect {
        return open_shared_with_mode(req, SignalPathMode::Shared, None);
    }
    let dev = device::resolve_device(req.device_id.as_deref(), false)?;
    let cap = device::device_capability(dev.id);
    if !cap.supports_exclusive {
        // Non-exclusive transports (Bluetooth, AirPlay, Virtual, non-hoggable) skip hog mode.
        return open_shared_with_mode(
            req,
            SignalPathMode::FallbackShared,
            cap.exclusive_unavailable_reason,
        );
    }
    let err = match open_exclusive(req) {
        Ok(opened) => return Ok(opened),
        Err(err) => err,
    };
    open_shared_with_mode(
        req,
        SignalPathMode::FallbackShared,
        Some(format!("{EXCLUSIVE_FALLBACK_REASON} {err}")),
    )
    .map_err(|shared| format!("Exclusive: {err}; shared: {shared}"))
}

fn open_exclusive(req: &OutputRequest) -> Result<OpenedOutput, String> {
    let dev = device::resolve_device(req.device_id.as_deref(), true)?;
    let callbacks_stopped = Arc::new(AtomicBool::new(true));
    let lease = lease::HalLease::acquire(&dev, req, callbacks_stopped.clone())?;
    let period = lease::buffer_frame_size(dev.id);
    let latency = lease::downstream_latency(dev.id, lease.stream_id);
    let virt_desc = lease.verified_virtual;
    let phys_desc = lease.verified_physical;

    let session_open = Arc::new(AtomicBool::new(true));
    let volume_dirty = Arc::new(AtomicBool::new(false));
    let hw_vol = volume::build_hardware_volume_binding(
        dev.id,
        dev.output_channels,
        volume_dirty.clone(),
        session_open.clone(),
    );

    let sink = sink::CoreAudioSink::new(sink::CoreAudioSinkConfig {
        device_id: dev.id,
        stream_id: lease.stream_id,
        io_format: virt_desc,
        src_channels: req.channels,
        gain_mode: pack::GainMode::UnityPreserve,
        period,
        latency,
        callbacks_stopped,
        session_open,
        volume_dirty,
        watch_volume: hw_vol.hardware_volume_control,
        lease: Some(lease),
    })?;

    let accepted_dto = format::pcm_desc_to_dto(dev.id, &virt_desc);
    let physical_dto = format::pcm_desc_to_dto(dev.id, &phys_desc);
    let mut path = signal_path(req, SignalPathMode::BitPerfect, None);
    super::negotiation::accepted(&mut path, req, dev.uid, accepted_dto);
    if let Some(session) = path.session.as_mut() {
        session.physical_format = Some(physical_dto);
        session.shared_engine_format = None;
        session.hardware_volume_control = hw_vol.hardware_volume_control;
        // Exclusive mode ALWAYS preserves 0 dBFS digital unity gain; volume is controlled at DAC.
        session.unity_gain = true;
        if !req.is_lossless {
            // Direct native-rate exclusive stream for lossy codecs (zero resampling, zero SW gain).
            session.outcome = SessionOutcome::Exact;
            session.processing.clear();
            path.mode = SignalPathMode::ExclusiveUnverified;
        }
    }

    Ok(OpenedOutput {
        sink: Box::new(sink),
        signal_path: path,
        volume_control: hw_vol.control,
        initial_volume: hw_vol.initial_volume,
        external_volume: hw_vol.poller,
    })
}

fn open_shared_with_mode(
    req: &OutputRequest,
    mode: SignalPathMode,
    fallback_reason: Option<String>,
) -> Result<OpenedOutput, String> {
    let source = format::SourceFormatSpec::from(req);
    source.validate_channels()?;
    let dev = device::resolve_device(req.device_id.as_deref(), false)?;
    let streams = lease::output_streams(dev.id)?;
    let stream_id = streams[0];
    let cur_rate = lease::nominal_sample_rate(dev.id)?;
    let cur_phys = lease::stream_asbd(stream_id, ca::kAudioStreamPropertyPhysicalFormat)?;
    let cur_virt = lease::stream_asbd(stream_id, ca::kAudioStreamPropertyVirtualFormat)?;

    let phys_desc = format::asbd_to_pcm_desc(&cur_phys)
        .ok_or_else(|| "Shared output physical format is not Linear PCM.".to_string())?;
    let mut virt_desc = format::asbd_to_pcm_desc(&cur_virt)
        .ok_or_else(|| "Shared output virtual format is not Linear PCM.".to_string())?;
    if virt_desc.sample_rate <= 0.0 {
        virt_desc.sample_rate = cur_rate;
    }
    sink::validate_hal_io_format(&virt_desc)?;

    let native_rate = virt_desc.sample_rate.round().max(1.0) as u32;
    let period = lease::buffer_frame_size(dev.id);
    let latency = lease::downstream_latency(dev.id, stream_id);
    let callbacks_stopped = Arc::new(AtomicBool::new(true));
    let session_open = Arc::new(AtomicBool::new(true));
    let volume_dirty = Arc::new(AtomicBool::new(false));

    let sink = sink::CoreAudioSink::new(sink::CoreAudioSinkConfig {
        device_id: dev.id,
        stream_id,
        io_format: virt_desc,
        src_channels: req.channels,
        gain_mode: pack::GainMode::SoftwareShared,
        period,
        latency,
        callbacks_stopped,
        session_open,
        volume_dirty,
        watch_volume: false,
        lease: None,
    })?;

    let accepted_dto = format::pcm_desc_to_dto(dev.id, &virt_desc);
    let physical_dto = format::pcm_desc_to_dto(dev.id, &phys_desc);
    let mut path = signal_path(req, mode, fallback_reason);
    super::negotiation::accepted(&mut path, req, dev.uid, accepted_dto.clone());
    if let Some(session) = path.session.as_mut() {
        session.access = OutputAccess::Shared;
        session.outcome = SessionOutcome::Shared;
        session.shared_engine_format = Some(accepted_dto);
        session.physical_format = Some(physical_dto);
        session.format_evidence = FormatEvidence::Observed;
        session.hardware_volume_control = false;
        if native_rate != req.sample_rate
            && !session
                .processing
                .iter()
                .any(|p| p == "sample_rate_conversion")
        {
            session.processing.push("sample_rate_conversion".into());
        }
    }

    let mut boxed: Box<dyn super::AudioSink> = Box::new(sink);
    if native_rate != req.sample_rate {
        boxed = super::conversion::ConvertedSink::wrap(
            boxed,
            req.sample_rate,
            native_rate,
            req.channels,
        )?;
    }

    Ok(OpenedOutput {
        sink: boxed,
        signal_path: path,
        volume_control: None,
        initial_volume: None,
        external_volume: None,
    })
}
