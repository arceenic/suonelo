use super::{OUTPUT, addr, ca, get_prop_vec};
use crate::player::output::{OutputRequest, source_format};
use objc2_audio_toolbox as at;
use objc2_core_audio_types as cat;
use std::mem::{MaybeUninit, size_of};
use std::ptr::NonNull;

#[repr(C)]
struct ClientLayout {
    tag: u32,
    bitmap: u32,
    count: u32,
    descriptions: [cat::AudioChannelDescription; 8],
}

fn build_client_layout(labels: &[String]) -> Option<(ClientLayout, u32)> {
    if labels.len() > 8 {
        return None;
    }
    // SAFETY: `ClientLayout` is a `#[repr(C)]` POD struct of integer/float fields where all-zeros is valid.
    let mut layout = unsafe { MaybeUninit::<ClientLayout>::zeroed().assume_init() };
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
            _ => return None,
        };
    }
    let bytes = 12 + layout.count * size_of::<cat::AudioChannelDescription>() as u32;
    Some((layout, bytes))
}

/// Establish the client speaker order explicitly and read it back. A driver
/// without layout readback remains usable, but cannot earn an exact badge.
pub(super) fn configure(unit: at::AudioUnit, req: &OutputRequest) -> bool {
    let Some(labels) = source_format(req).channel_layout else {
        return false;
    };
    let Some((layout, bytes)) = build_client_layout(&labels) else {
        return false;
    };
    // SAFETY: `unit` is a valid AudioUnit and `&layout` is readable for `bytes` bytes.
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
    verify_client_layout(unit, &layout, bytes)
}

fn verify_client_layout(unit: at::AudioUnit, expected: &ClientLayout, bytes: u32) -> bool {
    let mut actual_buf = MaybeUninit::<ClientLayout>::zeroed();
    let mut size = size_of::<ClientLayout>() as u32;
    // SAFETY: `unit` is valid and `actual_buf` has `size_of::<ClientLayout>()` writable bytes.
    let status = unsafe {
        at::AudioUnitGetProperty(
            unit,
            at::kAudioUnitProperty_AudioChannelLayout,
            at::kAudioUnitScope_Input,
            0,
            NonNull::from(&mut actual_buf).cast(),
            NonNull::from(&mut size),
        )
    };
    if status != 0 || size < bytes {
        return false;
    }
    // SAFETY: `actual_buf` was zero-initialized as POD and filled by `AudioUnitGetProperty`.
    let actual = unsafe { actual_buf.assume_init() };
    actual.tag == expected.tag
        && actual.count == expected.count
        && actual
            .descriptions
            .iter()
            .zip(expected.descriptions)
            .take(expected.count as usize)
            .all(|(a, b)| a.mChannelLabel == b.mChannelLabel)
}

pub(super) fn preferred_layout(dev: ca::AudioObjectID, channels: u32) -> Option<Vec<String>> {
    let bytes = get_prop_vec::<u8>(
        dev,
        addr(ca::kAudioDevicePropertyPreferredChannelLayout, OUTPUT),
    )
    .ok()?;
    parse_channel_layout(&bytes, channels)
}

fn parse_channel_layout(bytes: &[u8], channels: u32) -> Option<Vec<String>> {
    let word = |offset: usize| {
        bytes
            .get(offset..offset + 4)
            .and_then(|slice| slice.try_into().ok())
            .map(u32::from_ne_bytes)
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
    map_channel_labels(&labels, channels)
}

fn map_channel_labels(labels: &[u32], channels: u32) -> Option<Vec<String>> {
    if labels.len() != channels as usize {
        return None;
    }
    labels
        .iter()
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
