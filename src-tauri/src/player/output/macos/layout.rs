use crate::player::output::{OutputRequest, source_format};
use objc2_audio_toolbox as at;
use objc2_core_audio_types as cat;
use std::mem::{size_of, zeroed};
use std::ptr::NonNull;

#[repr(C)]
struct ClientLayout {
    tag: u32,
    bitmap: u32,
    count: u32,
    descriptions: [cat::AudioChannelDescription; 8],
}

/// Establish the client speaker order explicitly and read it back. A driver
/// without layout readback remains usable, but cannot earn an exact badge.
pub(super) fn configure(unit: at::AudioUnit, req: &OutputRequest) -> bool {
    let Some(labels) = source_format(req).channel_layout else {
        return false;
    };
    if labels.len() > 8 {
        return false;
    }
    let mut layout: ClientLayout = unsafe { zeroed() };
    layout.tag = cat::kAudioChannelLayoutTag_UseChannelDescriptions;
    layout.count = labels.len() as u32;
    for (description, label) in layout.descriptions.iter_mut().zip(labels) {
        description.mChannelLabel = match label.as_str() {
            "front_left" => 1,
            "front_right" => 2,
            "front_center" => 3,
            "lfe" => 4,
            "back_left" => 5,
            "back_right" => 6,
            "back_center" => 9,
            "side_left" => 10,
            "side_right" => 11,
            _ => return false,
        };
    }
    let bytes = 12 + layout.count * size_of::<cat::AudioChannelDescription>() as u32;
    let status = unsafe {
        at::AudioUnitSetProperty(
            unit,
            at::kAudioUnitProperty_AudioChannelLayout,
            at::kAudioUnitScope_Input,
            0,
            std::ptr::from_ref(&layout).cast(),
            bytes,
        )
    };
    if status != 0 {
        return false;
    }
    let mut actual: ClientLayout = unsafe { zeroed() };
    let mut size = size_of::<ClientLayout>() as u32;
    let status = unsafe {
        at::AudioUnitGetProperty(
            unit,
            at::kAudioUnitProperty_AudioChannelLayout,
            at::kAudioUnitScope_Input,
            0,
            NonNull::from(&mut actual).cast(),
            NonNull::from(&mut size),
        )
    };
    status == 0
        && actual.tag == layout.tag
        && actual.count == layout.count
        && size >= bytes
        && actual
            .descriptions
            .iter()
            .zip(layout.descriptions)
            .take(layout.count as usize)
            .all(|(a, b)| a.mChannelLabel == b.mChannelLabel)
}
