use super::{OUTPUT, addr, get_prop_vec};
use crate::player::dto::FormatEvidence;
use objc2_core_audio as ca;
use objc2_core_audio_types as cat;
use std::mem::size_of;

pub(super) fn preferred_layout(dev: ca::AudioObjectID, channels: u32) -> Option<Vec<String>> {
    let bytes = get_prop_vec::<u8>(
        dev,
        addr(ca::kAudioDevicePropertyPreferredChannelLayout, OUTPUT),
    )
    .ok()?;
    parse_channel_layout(&bytes, channels)
}

/// Resolve the channel layout for a Core Audio HAL stream, falling back to canonical
/// mono/stereo labels with `Inferred` evidence when the driver omits `PreferredChannelLayout`.
pub(super) fn channel_layout_for_stream(
    dev: ca::AudioObjectID,
    channels: u32,
) -> (Option<Vec<String>>, FormatEvidence) {
    if let Some(labels) = preferred_layout(dev, channels) {
        return (Some(labels), FormatEvidence::Observed);
    }
    match channels {
        1 => (Some(vec!["front_center".into()]), FormatEvidence::Inferred),
        2 => (
            Some(vec!["front_left".into(), "front_right".into()]),
            FormatEvidence::Inferred,
        ),
        _ => (None, FormatEvidence::Unknown),
    }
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
