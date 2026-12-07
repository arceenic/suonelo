use super::{
    EXCLUSIVE_FALLBACK_REASON, LOSSY_SHARED_REASON, OpenedOutput, OutputRequest, PcmTarget,
    signal_path,
};
use crate::player::dto::{AudioDeviceDto, SignalPathMode};
use objc2::rc::Retained;
use objc2_core_audio as ca;
use objc2_core_audio_types as cat;
use objc2_foundation::NSString;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{NonNull, null};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
mod callback;
mod formats;
mod layout;
mod lease;
mod render;
mod session;
mod unit;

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
    let mut val: T = unsafe { zeroed() };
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
    if s == 0 {
        Ok(val)
    } else {
        Err(format!("CoreAudio property error {s}"))
    }
}

fn set_prop<T: Copy>(obj: ca::AudioObjectID, a: ca::AudioObjectPropertyAddress, val: &T) -> i32 {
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
    let mut size = 0_u32;
    let s = unsafe {
        ca::AudioObjectGetPropertyDataSize(
            obj,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
        )
    };
    if s != 0 || size == 0 {
        return if s == 0 {
            Ok(Vec::new())
        } else {
            Err(format!("CoreAudio size error {s}"))
        };
    }
    let mut buf = vec![unsafe { zeroed::<T>() }; (size as usize) / size_of::<T>()];
    let Some(ptr) = NonNull::new(buf.as_mut_ptr().cast::<c_void>()) else {
        return Ok(Vec::new());
    };
    if unsafe {
        ca::AudioObjectGetPropertyData(
            obj,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
            ptr,
        )
    } == 0
    {
        buf.truncate((size as usize) / size_of::<T>());
        Ok(buf)
    } else {
        Err("CoreAudio vec error".into())
    }
}

fn cf_str(obj: ca::AudioObjectID, sel: ca::AudioObjectPropertySelector) -> Option<String> {
    let ptr: *mut c_void = get_prop(obj, addr(sel, GLOBAL)).ok()?;
    Some(unsafe { Retained::<NSString>::from_raw(ptr.cast()) }?.to_string())
}

fn has_output_channels(dev: ca::AudioObjectID) -> bool {
    let a = addr(ca::kAudioDevicePropertyStreamConfiguration, OUTPUT);
    let mut size = 0_u32;
    if unsafe {
        ca::AudioObjectGetPropertyDataSize(
            dev,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
        )
    } != 0
        || size < size_of::<cat::AudioBufferList>() as u32
    {
        return false;
    }
    let mut raw = vec![0_u8; size as usize];
    let Some(ptr) = NonNull::new(raw.as_mut_ptr().cast::<c_void>()) else {
        return false;
    };
    if unsafe {
        ca::AudioObjectGetPropertyData(
            dev,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
            ptr,
        )
    } != 0
    {
        return false;
    }
    let list = unsafe { &*(raw.as_ptr().cast::<cat::AudioBufferList>()) };
    unsafe { std::slice::from_raw_parts(list.mBuffers.as_ptr(), list.mNumberBuffers as usize) }
        .iter()
        .any(|b| b.mNumberChannels > 0)
}

fn hog_scope(dev: ca::AudioObjectID) -> Option<ca::AudioObjectPropertyScope> {
    [OUTPUT, GLOBAL].into_iter().find(|&scope| {
        let (a, mut settable) = (addr(ca::kAudioDevicePropertyHogMode, scope), 0_u8);
        let has_prop = unsafe { ca::AudioObjectHasProperty(dev, NonNull::from(&a)) };
        has_prop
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
    let sink = unit::build(dev, asbd, PcmTarget::F32Le, &native, false, None)?;
    let mut path = signal_path(req, mode, reason);
    let mut format = unit::describe_client(dev, &sink.client_format)?;
    if !sink.client_layout_verified {
        format.channel_layout = None;
        format.layout_evidence = crate::player::dto::FormatEvidence::Unknown;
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
