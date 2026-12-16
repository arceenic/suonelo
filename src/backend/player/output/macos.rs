use super::{
    EXCLUSIVE_FALLBACK_REASON, LOSSY_SHARED_REASON, OpenedOutput, OutputRequest, PcmTarget,
    signal_path,
};
use crate::player::dto::{AudioDeviceDto, FormatEvidence, SignalPathMode};
use objc2::rc::Retained;
use objc2_core_audio as ca;
use objc2_core_audio_types as cat;
use objc2_foundation::NSString;
use std::ffi::c_void;
use std::mem::{MaybeUninit, offset_of, size_of};
use std::ptr::{NonNull, null};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

mod callback;
mod formats;
mod layout;
mod lease;
mod render;
mod session;
mod sink;
mod unit;
mod watch;

const SYS: ca::AudioObjectID = ca::kAudioObjectSystemObject as ca::AudioObjectID;
const GLOBAL: ca::AudioObjectPropertyScope = ca::kAudioObjectPropertyScopeGlobal;
const OUTPUT: ca::AudioObjectPropertyScope = ca::kAudioObjectPropertyScopeOutput;

fn addr(
    sel: ca::AudioObjectPropertySelector,
    scope: ca::AudioObjectPropertyScope,
) -> ca::AudioObjectPropertyAddress {
    ca::AudioObjectPropertyAddress {
        mSelector: sel,
        mScope: scope,
        mElement: ca::kAudioObjectPropertyElementMain,
    }
}

fn get_prop<T: Copy>(
    obj: ca::AudioObjectID,
    a: ca::AudioObjectPropertyAddress,
) -> Result<T, String> {
    let mut size = size_of::<T>() as u32;
    let mut val = MaybeUninit::<T>::uninit();
    // SAFETY: `a` and `size` point to stack storage and `val` has `size_of::<T>()` writable bytes.
    let s = unsafe {
        ca::AudioObjectGetPropertyData(
            obj,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut val).cast(),
        )
    };
    if s == 0 && size as usize == size_of::<T>() {
        // SAFETY: `AudioObjectGetPropertyData` succeeded and wrote exactly `size_of::<T>()` bytes.
        Ok(unsafe { val.assume_init() })
    } else {
        Err(format!("CoreAudio property error {s}"))
    }
}

fn set_prop<T: Copy>(obj: ca::AudioObjectID, a: ca::AudioObjectPropertyAddress, val: &T) -> i32 {
    // SAFETY: `a` and `val` are valid for `size_of::<T>()` readable bytes during the synchronous call.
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
    // SAFETY: `a` and `size` are valid stack pointers for querying CoreAudio property size.
    let s = unsafe {
        ca::AudioObjectGetPropertyDataSize(
            obj,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
        )
    };
    if s != 0 {
        return Err(format!("CoreAudio size error {s}"));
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
        return Err(format!("CoreAudio vec error {status}"));
    }
    let written = ((actual_bytes as usize) / size_of::<T>()).min(count);
    // SAFETY: CoreAudio initialized the first `written * size_of::<T>()` bytes (`written <= count`).
    Ok(buf
        .into_iter()
        .take(written)
        .map(|slot| unsafe { slot.assume_init() })
        .collect())
}

fn cf_str(obj: ca::AudioObjectID, sel: ca::AudioObjectPropertySelector) -> Option<String> {
    let ptr: *mut c_void = get_prop(obj, addr(sel, GLOBAL)).ok()?;
    if ptr.is_null() {
        return None;
    }
    // SAFETY: CoreAudio CFString property read returns a +1 retained CFString/NSString pointer.
    Some(unsafe { Retained::<NSString>::from_raw(ptr.cast()) }?.to_string())
}

fn buffer_list_has_channels(raw: &[u8], header_size: usize) -> bool {
    if raw.len() < header_size {
        return false;
    }
    let num_buffers = u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let buf_size = size_of::<cat::AudioBuffer>();
    let max_buffers = (raw.len() - header_size) / buf_size;
    for i in 0..(num_buffers as usize).min(max_buffers) {
        // SAFETY: `header_size + (i + 1) * buf_size <= raw.len()` is verified above.
        let buf = unsafe {
            raw.as_ptr()
                .add(header_size + i * buf_size)
                .cast::<cat::AudioBuffer>()
                .read_unaligned()
        };
        if buf.mNumberChannels > 0 {
            return true;
        }
    }
    false
}

fn has_output_channels(dev: ca::AudioObjectID) -> bool {
    let a = addr(ca::kAudioDevicePropertyStreamConfiguration, OUTPUT);
    let mut size = 0_u32;
    // SAFETY: `a` and `size` are valid stack pointers for CoreAudio property size query.
    let s = unsafe {
        ca::AudioObjectGetPropertyDataSize(
            dev,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
        )
    };
    let header_size = offset_of!(cat::AudioBufferList, mBuffers);
    if s != 0 || (size as usize) < header_size {
        return false;
    }
    let elem_size = size_of::<cat::AudioBufferList>();
    let elems = (size as usize).div_ceil(elem_size).max(1);
    let mut storage = vec![MaybeUninit::<cat::AudioBufferList>::uninit(); elems];
    let cap_bytes = elems * elem_size;
    let mut actual_bytes = (size as usize).min(cap_bytes) as u32;
    let Some(ptr) = NonNull::new(storage.as_mut_ptr().cast::<c_void>()) else {
        return false;
    };
    // SAFETY: `storage` is aligned for `AudioBufferList` and `actual_bytes <= cap_bytes`.
    let status = unsafe {
        ca::AudioObjectGetPropertyData(
            dev,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut actual_bytes),
            ptr,
        )
    };
    if status != 0 {
        return false;
    }
    let len = (actual_bytes as usize).min(cap_bytes);
    // SAFETY: `storage` has at least `len` initialized bytes returned by CoreAudio.
    let raw = unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), len) };
    buffer_list_has_channels(raw, header_size)
}

fn hog_scope(dev: ca::AudioObjectID) -> Option<ca::AudioObjectPropertyScope> {
    [OUTPUT, GLOBAL].into_iter().find(|&scope| {
        let (a, mut settable) = (addr(ca::kAudioDevicePropertyHogMode, scope), 0_u8);
        // SAFETY: `a` is a valid stack address descriptor.
        let has_prop = unsafe { ca::AudioObjectHasProperty(dev, NonNull::from(&a)) };
        has_prop
            // SAFETY: `a` and `settable` are valid stack pointers.
            && unsafe {
                ca::AudioObjectIsPropertySettable(
                    dev,
                    NonNull::from(&a),
                    NonNull::from(&mut settable),
                )
            } == 0
            && settable != 0
    })
}

pub fn list_audio_devices() -> Result<Vec<AudioDeviceDto>, String> {
    let def: ca::AudioObjectID = get_prop(
        SYS,
        addr(ca::kAudioHardwarePropertyDefaultOutputDevice, GLOBAL),
    )
    .unwrap_or(0);
    let ids: Vec<ca::AudioObjectID> =
        get_prop_vec(SYS, addr(ca::kAudioHardwarePropertyDevices, GLOBAL)).unwrap_or_default();
    Ok(ids
        .into_iter()
        .filter(|&d| has_output_channels(d))
        .map(|dev| {
            let id =
                cf_str(dev, ca::kAudioDevicePropertyDeviceUID).unwrap_or_else(|| dev.to_string());
            let name = cf_str(dev, ca::kAudioObjectPropertyName).unwrap_or_else(|| id.clone());
            AudioDeviceDto {
                id,
                name,
                is_default: dev == def,
                supports_exclusive: hog_scope(dev).is_some(),
            }
        })
        .collect())
}

fn resolve_device(device_id: Option<&str>) -> Result<ca::AudioObjectID, String> {
    match device_id {
        None => get_prop(
            SYS,
            addr(ca::kAudioHardwarePropertyDefaultOutputDevice, GLOBAL),
        ),
        Some(target) => get_prop_vec(SYS, addr(ca::kAudioHardwarePropertyDevices, GLOBAL))?
            .into_iter()
            .find(|&d| {
                has_output_channels(d)
                    && cf_str(d, ca::kAudioDevicePropertyDeviceUID).as_deref() == Some(target)
            })
            .ok_or_else(|| "Selected audio device not found.".into()),
    }
}

pub fn open_output(req: &OutputRequest) -> Result<OpenedOutput, String> {
    let dev = resolve_device(req.device_id.as_deref())?;
    if req.bit_perfect && req.is_lossless {
        let callbacks_stopped = Arc::new(AtomicBool::new(true));
        let error = match session::open_exclusive(dev, req, callbacks_stopped.clone()) {
            Ok(output) => return Ok(output),
            Err(error) if !callbacks_stopped.load(Ordering::Acquire) => {
                return Err(format!(
                    "{error}; shared fallback suppressed because CoreAudio callback stop is unconfirmed."
                ));
            }
            Err(error) => error,
        };
        return open_shared(
            dev,
            req,
            SignalPathMode::FallbackShared,
            Some(format!("{EXCLUSIVE_FALLBACK_REASON} {error}")),
        )
        .map_err(|shared| format!("Exclusive: {error}; shared: {shared}"));
    }
    let (mode, reason) = if req.bit_perfect && !req.is_lossless {
        (
            SignalPathMode::FallbackShared,
            Some(LOSSY_SHARED_REASON.into()),
        )
    } else {
        (SignalPathMode::Shared, None)
    };
    open_shared(dev, req, mode, reason)
}

fn open_shared(
    dev: ca::AudioObjectID,
    req: &OutputRequest,
    mode: SignalPathMode,
    reason: Option<String>,
) -> Result<OpenedOutput, String> {
    let ch = u32::from(req.channels);
    let nominal_rate: f64 = get_prop(dev, addr(ca::kAudioDevicePropertyNominalSampleRate, GLOBAL))?;
    let native = OutputRequest {
        sample_rate: nominal_rate.round() as u32,
        ..req.clone()
    };
    let asbd = cat::AudioStreamBasicDescription {
        mSampleRate: nominal_rate,
        mFormatID: cat::kAudioFormatLinearPCM,
        mFormatFlags: cat::kAudioFormatFlagIsFloat | cat::kAudioFormatFlagIsPacked,
        mBytesPerPacket: ch * 4,
        mFramesPerPacket: 1,
        mBytesPerFrame: ch * 4,
        mChannelsPerFrame: ch,
        mBitsPerChannel: 32,
        mReserved: 0,
    };
    let mut sink = unit::build(dev, asbd, PcmTarget::F32Le, &native, false, None)?;
    sink.install_listeners(None, None);
    let mut path = signal_path(req, mode, reason);
    let mut format = unit::describe_client(dev, &sink.client_format)?;
    if !sink.client_layout_verified {
        format.channel_layout = None;
        format.layout_evidence = FormatEvidence::Unknown;
    }
    super::negotiation::accepted(
        &mut path,
        req,
        cf_str(dev, ca::kAudioDevicePropertyDeviceUID)
            .ok_or("CoreAudio device UID readback failed")?,
        format,
    );
    let mut boxed: Box<dyn super::AudioSink> = Box::new(sink);
    if native.sample_rate != req.sample_rate {
        boxed = super::conversion::ConvertedSink::wrap(
            boxed,
            req.sample_rate,
            native.sample_rate,
            req.channels,
        )?;
    }
    Ok(OpenedOutput {
        sink: boxed,
        signal_path: path,
        volume_control: None,
    })
}
