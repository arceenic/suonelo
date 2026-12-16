use super::lease::HogGuard;
use super::{GLOBAL, addr, ca, cat, get_prop_vec};
use crate::player::output::negotiation::{RankKey, rank_with_source};
use crate::player::output::{OutputRequest, PcmTarget};

pub(super) struct Candidate {
    pub stream: ca::AudioObjectID,
    pub format: cat::AudioStreamBasicDescription,
    pub target: PcmTarget,
}

fn target(asbd: &cat::AudioStreamBasicDescription, channels: u16) -> Option<PcmTarget> {
    let bad = cat::kAudioFormatFlagIsFloat
        | cat::kAudioFormatFlagIsBigEndian
        | cat::kAudioFormatFlagIsNonInterleaved;
    if asbd.mFormatID != cat::kAudioFormatLinearPCM
        || asbd.mFormatFlags & bad != 0
        || asbd.mFormatFlags & cat::kAudioFormatFlagIsSignedInteger == 0
        || asbd.mChannelsPerFrame != u32::from(channels)
    {
        return None;
    }
    let high = asbd.mFormatFlags & cat::kAudioFormatFlagIsAlignedHigh != 0;
    match (
        asbd.mBitsPerChannel,
        asbd.mBytesPerFrame.checked_div(asbd.mChannelsPerFrame)?,
    ) {
        (16, 2) => Some(PcmTarget::S16Le),
        (24, 3) => Some(PcmTarget::S24PackedLe),
        (16, 4) => Some(if high {
            PcmTarget::S16In32MsbLe
        } else {
            PcmTarget::S16In32LsbLe
        }),
        (24, 4) => Some(if high {
            PcmTarget::S24In32MsbLe
        } else {
            PcmTarget::S24In32LsbLe
        }),
        (32, 4) => Some(PcmTarget::S32Le),
        _ => None,
    }
}

pub(super) fn candidates(hog: &HogGuard, req: &OutputRequest) -> Result<Vec<Candidate>, String> {
    let mut rates = vec![
        req.sample_rate,
        44_100,
        48_000,
        88_200,
        96_000,
        176_400,
        192_000,
    ];
    rates.sort_unstable();
    rates.dedup();
    let source = super::super::source_format(req);
    let channel_layout = super::layout::preferred_layout(hog.dev, u32::from(req.channels));
    let mut ranked: Vec<(
        RankKey,
        ca::AudioObjectID,
        cat::AudioStreamBasicDescription,
        PcmTarget,
    )> = Vec::new();
    for (stream, _) in &hog.original_streams {
        let available = get_prop_vec::<ca::AudioStreamRangedDescription>(
            *stream,
            addr(ca::kAudioStreamPropertyAvailablePhysicalFormats, GLOBAL),
        )?;
        for range in available {
            let Some(target) = target(&range.mFormat, req.channels) else {
                continue;
            };
            for &rate in &rates {
                if !(range.mSampleRateRange.mMinimum - 0.5..=range.mSampleRateRange.mMaximum + 0.5)
                    .contains(&f64::from(rate))
                {
                    continue;
                }
                let mut fmt = range.mFormat;
                fmt.mSampleRate = f64::from(rate);
                let descriptor = super::unit::describe_with_layout(&fmt, channel_layout.clone())?;
                ranked.push((
                    rank_with_source(req, &source, &descriptor),
                    *stream,
                    fmt,
                    target,
                ));
            }
        }
    }
    ranked.sort_by_key(|(rank, _, _, _)| *rank);
    Ok(ranked
        .into_iter()
        .map(|(_, stream, format, target)| Candidate {
            stream,
            format,
            target,
        })
        .collect())
}
