use super::lease::HogGuard;
use super::{GLOBAL, addr, ca, cat, get_prop_vec};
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
    let mut candidates = Vec::new();
    for (stream, _) in &hog.original_streams {
        let available = get_prop_vec::<ca::AudioStreamRangedDescription>(
            *stream,
            addr(ca::kAudioStreamPropertyAvailablePhysicalFormats, GLOBAL),
        )?;
        for range in available {
            if let Some(target) = target(&range.mFormat, req.channels) {
                for rate in [
                    req.sample_rate,
                    44_100,
                    48_000,
                    88_200,
                    96_000,
                    176_400,
                    192_000,
                ] {
                    if !(range.mSampleRateRange.mMinimum - 0.5
                        ..=range.mSampleRateRange.mMaximum + 0.5)
                        .contains(&f64::from(rate))
                    {
                        continue;
                    }
                    let mut fmt = range.mFormat;
                    fmt.mSampleRate = f64::from(rate);
                    let descriptor = super::unit::describe_client(hog.dev, &fmt)?;
                    candidates.push((
                        super::super::negotiation::rank(req, &descriptor),
                        *stream,
                        fmt,
                        target,
                    ));
                }
            }
        }
    }
    candidates.sort_by_key(|(rank, _, _, _)| *rank);
    Ok(candidates
        .into_iter()
        .map(|(_, stream, format, target)| Candidate {
            stream,
            format,
            target,
        })
        .collect())
}
