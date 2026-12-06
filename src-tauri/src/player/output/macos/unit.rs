use super::callback::CallbackState;
use super::render::CoreAudioSink;
use super::{GLOBAL, OUTPUT, addr, ca, cat, get_prop, get_prop_vec};
use crate::player::dto::{FormatEvidence, PcmAlignment, PcmFormatDto, PcmRepresentation};
use crate::player::output::{OutputRequest, PcmTarget};
use objc2_audio_toolbox as at;
use std::mem::{size_of, zeroed};
use std::ptr::{NonNull, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn set<T>(
    unit: at::AudioUnit,
    property: at::AudioUnitPropertyID,
    scope: at::AudioUnitScope,
    value: &T,
) -> Result<(), String> {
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
    let mut value: T = unsafe { zeroed() };
    let mut size = size_of::<T>() as u32;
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
        Ok(value)
    } else {
        Err(format!(
            "CoreAudio AudioUnit read property {property:#x} scope {scope} element 0 OSStatus {status}"
        ))
    }
}

fn layout(dev: ca::AudioObjectID, channels: u32) -> Option<Vec<String>> {
    let bytes = get_prop_vec::<u8>(
        dev,
        addr(ca::kAudioDevicePropertyPreferredChannelLayout, OUTPUT),
    )
    .ok()?;
    let word = |offset: usize| {
        bytes
            .get(offset..offset + 4)
            .map(|v| u32::from_ne_bytes(v.try_into().expect("word")))
    };
    let tag = word(0)?;
    let labels: Vec<u32> = if tag == cat::kAudioChannelLayoutTag_Mono {
        vec![3]
    } else if tag == cat::kAudioChannelLayoutTag_Stereo {
        vec![1, 2]
    } else if tag == cat::kAudioChannelLayoutTag_UseChannelBitmap {
        let mask = word(4)?;
        (0..18)
            .filter(|bit| mask & (1 << bit) != 0)
            .map(|bit| bit + 1)
            .collect()
    } else if tag == cat::kAudioChannelLayoutTag_UseChannelDescriptions {
        (0..word(8)? as usize)
            .map(|i| word(12 + i * size_of::<cat::AudioChannelDescription>()))
            .collect::<Option<Vec<_>>>()?
    } else {
        return None;
    };
    if labels.len() != channels as usize {
        return None;
    }
    labels
        .into_iter()
        .map(|label| match label {
            1 => Some("front_left".into()),
            2 => Some("front_right".into()),
            3 => Some("front_center".into()),
            4 => Some("lfe".into()),
            5 => Some("back_left".into()),
            6 => Some("back_right".into()),
            9 => Some("back_center".into()),
            10 => Some("side_left".into()),
            11 => Some("side_right".into()),
            _ => None,
        })
        .collect()
}

pub(super) fn describe_client(
    dev: ca::AudioObjectID,
    format: &cat::AudioStreamBasicDescription,
) -> Result<PcmFormatDto, String> {
    if format.mChannelsPerFrame == 0 || format.mBytesPerFrame == 0 {
        return Err("CoreAudio returned an empty client format".into());
    }
    let channel_layout = layout(dev, format.mChannelsPerFrame);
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

pub(super) fn build(
    dev: ca::AudioObjectID,
    format: cat::AudioStreamBasicDescription,
    target: PcmTarget,
    req: &OutputRequest,
    preserve: bool,
    stop_evidence: Option<Arc<AtomicBool>>,
) -> Result<CoreAudioSink, String> {
    let desc = at::AudioComponentDescription {
        componentType: at::kAudioUnitType_Output,
        componentSubType: at::kAudioUnitSubType_HALOutput,
        componentManufacturer: at::kAudioUnitManufacturer_Apple,
        componentFlags: 0,
        componentFlagsMask: 0,
    };
    let comp = unsafe { at::AudioComponentFindNext(null_mut(), NonNull::from(&desc)) };
    let mut unit: at::AudioUnit = null_mut();
    if comp.is_null() {
        return Err("CoreAudio HAL output component is unavailable".into());
    }
    let status = unsafe { at::AudioComponentInstanceNew(comp, NonNull::from(&mut unit)) };
    if status != 0 || unit.is_null() {
        return Err(format!("CoreAudio instance create OSStatus {status}"));
    }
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
    sink.install_state(CallbackState::new(
        req.sample_rate,
        req.channels,
        target,
        preserve,
        period,
        max_frames,
        latency,
    ));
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
    let status = unsafe { at::AudioUnitInitialize(unit) };
    if status != 0 {
        return Err(format!("CoreAudio initialize OSStatus {status}"));
    }
    sink.initialized = true;
    sink.callbacks_stopped.store(false, Ordering::Release);
    let status = unsafe { at::AudioOutputUnitStart(unit) };
    if status != 0 {
        return Err(format!("CoreAudio start OSStatus {status}"));
    }
    sink.running = true;
    verify_started_endpoint(unit, dev, &format)?;
    // The canonical gain/control bindings are installed before the first real
    // playback callback. Stop the validation-only silent callback first.
    let status = unsafe { at::AudioOutputUnitStop(unit) };
    if status != 0 {
        return Err(format!("CoreAudio validation stop OSStatus {status}"));
    }
    sink.running = false;
    sink.callbacks_stopped.store(true, Ordering::Release);
    if let Some(context) = unsafe { sink.context.as_mut() } {
        context.device_position.store(0, Ordering::Release);
    }
    Ok(sink)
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
