use super::callback::CallbackState;
use super::render::CoreAudioSink;
use super::{GLOBAL, OUTPUT, addr, ca, cat, get_prop, get_prop_vec};
use crate::player::dto::{FormatEvidence, PcmAlignment, PcmFormatDto, PcmRepresentation};
use crate::player::output::{OutputRequest, PcmTarget};
use objc2_audio_toolbox as at;
use std::mem::{MaybeUninit, size_of};
use std::ptr::{NonNull, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn set<T>(
    unit: at::AudioUnit,
    property: at::AudioUnitPropertyID,
    scope: at::AudioUnitScope,
    value: &T,
) -> Result<(), String> {
    // SAFETY: `value` points to `size_of::<T>()` readable bytes for the synchronous `AudioUnitSetProperty` call.
    let status = unsafe {
        at::AudioUnitSetProperty(
            unit,
            property,
            scope,
            0,
            std::ptr::from_ref(value).cast(),
            size_of::<T>() as u32,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(format!(
            "CoreAudio AudioUnit property {property:#x} scope {scope} element 0 OSStatus {status}"
        ))
    }
}

pub(super) fn get<T: Copy>(
    unit: at::AudioUnit,
    property: at::AudioUnitPropertyID,
    scope: at::AudioUnitScope,
) -> Result<T, String> {
    let mut value = MaybeUninit::<T>::uninit();
    let mut size = size_of::<T>() as u32;
    // SAFETY: `value` provides `size_of::<T>()` writable bytes and `size` points to valid stack storage.
    let status = unsafe {
        at::AudioUnitGetProperty(
            unit,
            property,
            scope,
            0,
            NonNull::from(&mut value).cast(),
            NonNull::from(&mut size),
        )
    };
    if status == 0 && size as usize == size_of::<T>() {
        // SAFETY: `AudioUnitGetProperty` succeeded and reported writing `size_of::<T>()` initialized bytes.
        Ok(unsafe { value.assume_init() })
    } else {
        Err(format!(
            "CoreAudio AudioUnit read property {property:#x} scope {scope} element 0 OSStatus {status}"
        ))
    }
}

pub(super) fn describe_with_layout(
    format: &cat::AudioStreamBasicDescription,
    channel_layout: Option<Vec<String>>,
) -> Result<PcmFormatDto, String> {
    if format.mChannelsPerFrame == 0 || format.mBytesPerFrame == 0 {
        return Err("CoreAudio returned an empty client format".into());
    }
    Ok(PcmFormatDto {
        sample_rate: format.mSampleRate.round() as u32,
        channels: format.mChannelsPerFrame as u16,
        layout_evidence: if channel_layout.is_some() {
            FormatEvidence::Observed
        } else {
            FormatEvidence::Unknown
        },
        channel_layout,
        valid_bits: format.mBitsPerChannel as u8,
        container_bits: (format.mBytesPerFrame / format.mChannelsPerFrame * 8) as u8,
        representation: if format.mFormatFlags & cat::kAudioFormatFlagIsFloat != 0 {
            PcmRepresentation::Float
        } else {
            PcmRepresentation::SignedInteger
        },
        alignment: if format.mFormatFlags & cat::kAudioFormatFlagIsAlignedHigh != 0 {
            PcmAlignment::Msb
        } else if format.mFormatFlags & cat::kAudioFormatFlagIsPacked != 0 {
            PcmAlignment::Packed
        } else {
            PcmAlignment::Lsb
        },
    })
}

pub(super) fn describe_client(
    dev: ca::AudioObjectID,
    format: &cat::AudioStreamBasicDescription,
) -> Result<PcmFormatDto, String> {
    let channel_layout = super::layout::preferred_layout(dev, format.mChannelsPerFrame);
    describe_with_layout(format, channel_layout)
}

fn configure_client(
    unit: at::AudioUnit,
    dev: ca::AudioObjectID,
    format: &cat::AudioStreamBasicDescription,
) -> Result<(), String> {
    set(
        unit,
        at::kAudioOutputUnitProperty_CurrentDevice,
        at::kAudioUnitScope_Global,
        &dev,
    )?;
    let selected: ca::AudioObjectID = get(
        unit,
        at::kAudioOutputUnitProperty_CurrentDevice,
        at::kAudioUnitScope_Global,
    )?;
    if selected != dev {
        return Err(format!(
            "CoreAudio selected device readback {selected} differs from {dev}"
        ));
    }
    set(
        unit,
        at::kAudioUnitProperty_StreamFormat,
        at::kAudioUnitScope_Input,
        format,
    )?;
    let client: cat::AudioStreamBasicDescription = get(
        unit,
        at::kAudioUnitProperty_StreamFormat,
        at::kAudioUnitScope_Input,
    )?;
    if client.mSampleRate != format.mSampleRate
        || client.mChannelsPerFrame != format.mChannelsPerFrame
        || client.mBitsPerChannel != format.mBitsPerChannel
        || client.mBytesPerFrame != format.mBytesPerFrame
        || client.mFormatFlags != format.mFormatFlags
    {
        return Err(
            "CoreAudio client format readback differs from requested initialized format".into(),
        );
    }
    Ok(())
}

fn create_hal_unit() -> Result<at::AudioUnit, String> {
    let desc = at::AudioComponentDescription {
        componentType: at::kAudioUnitType_Output,
        componentSubType: at::kAudioUnitSubType_HALOutput,
        componentManufacturer: at::kAudioUnitManufacturer_Apple,
        componentFlags: 0,
        componentFlagsMask: 0,
    };
    // SAFETY: `desc` points to a valid `AudioComponentDescription` for HAL lookup.
    let comp = unsafe { at::AudioComponentFindNext(null_mut(), NonNull::from(&desc)) };
    if comp.is_null() {
        return Err("CoreAudio HAL output component is unavailable".into());
    }
    let mut unit: at::AudioUnit = null_mut();
    // SAFETY: `comp` is non-null from `AudioComponentFindNext` and `unit` points to stack storage.
    let status = unsafe { at::AudioComponentInstanceNew(comp, NonNull::from(&mut unit)) };
    if status != 0 || unit.is_null() {
        return Err(format!("CoreAudio instance create OSStatus {status}"));
    }
    Ok(unit)
}

pub(super) fn build(
    dev: ca::AudioObjectID,
    format: cat::AudioStreamBasicDescription,
    target: PcmTarget,
    req: &OutputRequest,
    preserve: bool,
    stop_evidence: Option<Arc<AtomicBool>>,
) -> Result<CoreAudioSink, String> {
    let unit = create_hal_unit()?;
    let mut sink = CoreAudioSink::empty(unit, dev, format, target, preserve);
    if let Some(evidence) = stop_evidence {
        sink.callbacks_stopped = evidence;
    }
    configure_client(unit, dev, &format)?;
    sink.client_format = format;
    sink.client_layout_verified = super::layout::configure(unit, req);
    let period: u32 = get_prop(dev, addr(ca::kAudioDevicePropertyBufferFrameSize, GLOBAL))?;
    let max_frames: u32 = get(
        unit,
        at::kAudioUnitProperty_MaximumFramesPerSlice,
        at::kAudioUnitScope_Global,
    )?;
    if period == 0 || max_frames < period {
        return Err("CoreAudio invalid callback period/maximum frames".into());
    }
    let latency = downstream_latency(dev)?;
    let (cb_state, producer) = CallbackState::new(
        req.sample_rate,
        req.channels,
        target,
        preserve,
        period,
        max_frames,
        latency,
    );
    sink.install_state(cb_state, producer);
    let callback = at::AURenderCallbackStruct {
        inputProc: Some(super::callback::render_cb),
        inputProcRefCon: sink.context.cast(),
    };
    set(
        unit,
        at::kAudioUnitProperty_SetRenderCallback,
        at::kAudioUnitScope_Input,
        &callback,
    )?;
    start_and_verify(&mut sink, unit, dev, &format)?;
    Ok(sink)
}

fn start_and_verify(
    sink: &mut CoreAudioSink,
    unit: at::AudioUnit,
    dev: ca::AudioObjectID,
    format: &cat::AudioStreamBasicDescription,
) -> Result<(), String> {
    // SAFETY: `unit` is a configured `AudioUnit` owned by `sink`.
    let status = unsafe { at::AudioUnitInitialize(unit) };
    if status != 0 {
        return Err(format!("CoreAudio initialize OSStatus {status}"));
    }
    sink.initialized = true;
    sink.callbacks_stopped.store(false, Ordering::Release);
    // SAFETY: `unit` was just initialized and has a valid `CallbackState` context pointer.
    let status = unsafe { at::AudioOutputUnitStart(unit) };
    if status != 0 {
        return Err(format!("CoreAudio start OSStatus {status}"));
    }
    sink.running = true;
    verify_started_endpoint(unit, dev, format)?;
    // The canonical gain/control bindings are installed before the first real
    // playback callback. Stop the validation-only silent callback first.
    // SAFETY: `unit` was successfully started and must be stopped before returning to caller.
    let status = unsafe { at::AudioOutputUnitStop(unit) };
    if status != 0 {
        return Err(format!("CoreAudio validation stop OSStatus {status}"));
    }
    sink.running = false;
    sink.callbacks_stopped.store(true, Ordering::Release);
    // SAFETY: Audio callbacks have stopped, so `sink.context` is valid and quiescent.
    if let Some(context) = unsafe { sink.context.as_mut() } {
        context.device_position.store(0, Ordering::Release);
    }
    Ok(())
}

fn verify_started_endpoint(
    unit: at::AudioUnit,
    dev: ca::AudioObjectID,
    format: &cat::AudioStreamBasicDescription,
) -> Result<(), String> {
    // Establish device-side and endpoint readback after start, before publication.
    let device_side: cat::AudioStreamBasicDescription = get(
        unit,
        at::kAudioUnitProperty_StreamFormat,
        at::kAudioUnitScope_Output,
    )?;
    let selected: ca::AudioObjectID = get(
        unit,
        at::kAudioOutputUnitProperty_CurrentDevice,
        at::kAudioUnitScope_Global,
    )?;
    if selected != dev
        || (device_side.mSampleRate - format.mSampleRate).abs() > 0.5
        || device_side.mChannelsPerFrame < format.mChannelsPerFrame
    {
        return Err("CoreAudio post-start device/client format or endpoint changed".into());
    }
    Ok(())
}

fn downstream_latency(dev: ca::AudioObjectID) -> Result<u32, String> {
    let device: u32 = get_prop(dev, addr(ca::kAudioDevicePropertyLatency, OUTPUT))?;
    let safety: u32 = get_prop(dev, addr(ca::kAudioDevicePropertySafetyOffset, OUTPUT))?;
    let streams =
        get_prop_vec::<ca::AudioObjectID>(dev, addr(ca::kAudioDevicePropertyStreams, OUTPUT))?;
    let mut stream_latency = 0_u32;
    for stream in streams {
        let latency: u32 = get_prop(stream, addr(ca::kAudioStreamPropertyLatency, GLOBAL))?;
        stream_latency = stream_latency.max(latency);
    }
    Ok(device.saturating_add(safety).saturating_add(stream_latency))
}
