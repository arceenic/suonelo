use super::layout::channel_layout_for_stream;
use crate::player::dto::{PcmAlignment, PcmFormatDto, PcmRepresentation};
use crate::player::output::OutputRequest;
use objc2_core_audio as ca;
use objc2_core_audio_types as cat;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SampleType {
    SignedInt,
    Float,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SamplePacking {
    Packed,
    HighAligned,
    LowAligned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Endianness {
    Little,
    Big,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChannelLayoutMode {
    Interleaved,
    NonInterleaved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StreamMixability {
    Mixable,
    NonMixable,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct PcmFormatDesc {
    pub sample_rate: f64,
    pub bits_per_channel: u32,
    pub bytes_per_frame: u32,
    pub channels: u32,
    pub sample_type: SampleType,
    pub packing: SamplePacking,
    pub endianness: Endianness,
    pub layout: ChannelLayoutMode,
    pub mixability: StreamMixability,
    pub format_flags: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SourceFormatSpec {
    pub sample_rate: u32,
    pub channels: u32,
    pub bits_per_sample: u32,
    pub is_lossless: bool,
}

impl From<&OutputRequest> for SourceFormatSpec {
    fn from(req: &OutputRequest) -> Self {
        Self {
            sample_rate: req.sample_rate,
            channels: u32::from(req.channels),
            bits_per_sample: u32::from(req.bits_per_sample),
            is_lossless: req.is_lossless,
        }
    }
}

impl SourceFormatSpec {
    pub(super) fn validate_channels(self) -> Result<(), String> {
        if self.channels == 0 {
            return Err("Source file reports 0 audio channels.".into());
        }
        if self.channels > 2 {
            return Err(format!(
                "Source has {} channels; only mono (1 ch) and stereo (2 ch) are supported.",
                self.channels
            ));
        }
        Ok(())
    }

    pub(super) fn requires_true_integer_path(self) -> bool {
        self.is_lossless && self.bits_per_sample > 24
    }

    pub(super) fn required_min_bit_depth(self) -> u32 {
        if self.is_lossless {
            self.bits_per_sample
        } else {
            16
        }
    }
}

impl PcmFormatDesc {
    /// Bytes per single channel sample on the wire.
    pub(super) fn sample_bytes(&self) -> usize {
        if self.channels == 0 {
            return 0;
        }
        if self.layout == ChannelLayoutMode::NonInterleaved {
            self.bytes_per_frame as usize
        } else {
            (self.bytes_per_frame as usize) / (self.channels as usize)
        }
    }

    /// Bytes per interleaved frame (used as ring-buffer stride even when HAL is non-interleaved).
    pub(super) fn interleaved_bytes_per_frame(&self) -> usize {
        self.sample_bytes() * (self.channels as usize)
    }

    /// True if this format can carry `source` without losing integer precision.
    pub(super) fn can_carry_source(&self, source: SourceFormatSpec) -> bool {
        if self.channels < source.channels || self.channels > 2 {
            return false;
        }
        let min_bits = source.required_min_bit_depth();
        match self.sample_type {
            SampleType::SignedInt => self.bits_per_channel >= min_bits,
            SampleType::Float => {
                !source.requires_true_integer_path() && self.bits_per_channel >= 32
            }
        }
    }

    pub(super) fn display_dac_stream(&self) -> String {
        let kind = match self.sample_type {
            SampleType::SignedInt => "integer",
            SampleType::Float => "float",
        };
        let mix = match self.mixability {
            StreamMixability::NonMixable => "non-mixable",
            StreamMixability::Mixable => "mixable",
        };
        format!(
            "{}-bit {} / {} Hz / {} ch / {}",
            self.bits_per_channel,
            kind,
            self.sample_rate.round() as u64,
            self.channels,
            mix
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct PhysicalFormatCandidate {
    pub format: PcmFormatDesc,
    pub min_rate: f64,
    pub max_rate: f64,
}

impl PhysicalFormatCandidate {
    pub(super) fn supports_rate(&self, target_rate: f64) -> bool {
        if self.min_rate > 0.0 && self.max_rate >= self.min_rate {
            target_rate >= self.min_rate - 0.5 && target_rate <= self.max_rate + 0.5
        } else {
            (self.format.sample_rate - target_rate).abs() < 0.5
        }
    }

    pub(super) fn instantiated_at_rate(&self, target_rate: f64) -> Self {
        let mut out = *self;
        out.format.sample_rate = target_rate;
        out
    }
}

pub(super) fn asbd_to_pcm_desc(asbd: &cat::AudioStreamBasicDescription) -> Option<PcmFormatDesc> {
    if asbd.mFormatID != cat::kAudioFormatLinearPCM {
        return None;
    }
    let flags = asbd.mFormatFlags;
    let is_float = (flags & cat::kAudioFormatFlagIsFloat) != 0;
    let is_int = (flags & cat::kAudioFormatFlagIsSignedInteger) != 0;
    let sample_type = match (is_float, is_int) {
        (true, false) => SampleType::Float,
        (false, true) => SampleType::SignedInt,
        _ => return None,
    };
    let packing = if (flags & cat::kAudioFormatFlagIsPacked) != 0 {
        SamplePacking::Packed
    } else if (flags & cat::kAudioFormatFlagIsAlignedHigh) != 0 {
        SamplePacking::HighAligned
    } else {
        SamplePacking::LowAligned
    };
    let endianness = if (flags & cat::kAudioFormatFlagIsBigEndian) != 0 {
        Endianness::Big
    } else {
        Endianness::Little
    };
    let layout = if (flags & cat::kAudioFormatFlagIsNonInterleaved) != 0 {
        ChannelLayoutMode::NonInterleaved
    } else {
        ChannelLayoutMode::Interleaved
    };
    let mixability = if (flags & cat::kAudioFormatFlagIsNonMixable) != 0 {
        StreamMixability::NonMixable
    } else {
        StreamMixability::Mixable
    };
    Some(PcmFormatDesc {
        sample_rate: asbd.mSampleRate,
        bits_per_channel: asbd.mBitsPerChannel,
        bytes_per_frame: asbd.mBytesPerFrame,
        channels: asbd.mChannelsPerFrame,
        sample_type,
        packing,
        endianness,
        layout,
        mixability,
        format_flags: flags,
    })
}

pub(super) fn asbd_matches(
    a: &cat::AudioStreamBasicDescription,
    b: &cat::AudioStreamBasicDescription,
) -> bool {
    (a.mSampleRate - b.mSampleRate).abs() < 0.5
        && a.mFormatID == b.mFormatID
        && a.mFormatFlags == b.mFormatFlags
        && a.mBytesPerPacket == b.mBytesPerPacket
        && a.mFramesPerPacket == b.mFramesPerPacket
        && a.mBytesPerFrame == b.mBytesPerFrame
        && a.mChannelsPerFrame == b.mChannelsPerFrame
        && a.mBitsPerChannel == b.mBitsPerChannel
}

pub(super) fn pcm_desc_to_dto(dev: ca::AudioObjectID, desc: &PcmFormatDesc) -> PcmFormatDto {
    let valid_bits = desc.bits_per_channel.min(u32::from(u8::MAX)) as u8;
    let container_bits = (desc.sample_bytes() * 8)
        .max(usize::from(valid_bits))
        .min(usize::from(u8::MAX)) as u8;
    let alignment = if desc.packing == SamplePacking::Packed || container_bits == valid_bits {
        PcmAlignment::Packed
    } else if desc.packing == SamplePacking::HighAligned {
        PcmAlignment::Msb
    } else {
        PcmAlignment::Lsb
    };
    let (channel_layout, layout_evidence) = channel_layout_for_stream(dev, desc.channels);
    PcmFormatDto {
        sample_rate: desc.sample_rate.round().max(0.0) as u32,
        channels: desc.channels as u16,
        channel_layout,
        layout_evidence,
        valid_bits,
        container_bits,
        representation: match desc.sample_type {
            SampleType::SignedInt => PcmRepresentation::SignedInteger,
            SampleType::Float => PcmRepresentation::Float,
        },
        alignment,
    }
}

/// Select the best bit-perfect physical stream format for `source` without resampling.
///
/// Mirrors `ripples` / `player-common`:
/// - Exact sample rate match only (no resampling).
/// - Compatible 1-2 ch stream (mono may duplicate to stereo; >2 ch refused).
/// - Bit depth >= source depth; 32-bit integer requires a true 32-bit integer path.
/// - 4-tier ranking preferring non-mixable integer > non-mixable float > mixable int > mixable float.
pub(super) fn select_physical_format(
    candidates: &[PhysicalFormatCandidate],
    source: SourceFormatSpec,
) -> Result<PhysicalFormatCandidate, String> {
    source.validate_channels()?;
    let target_rate = f64::from(source.sample_rate);
    let rate_matches: Vec<&PhysicalFormatCandidate> = candidates
        .iter()
        .filter(|c| c.supports_rate(target_rate))
        .collect();
    if rate_matches.is_empty() {
        return Err(missing_rate_error(candidates, source.sample_rate));
    }
    let channel_matches: Vec<&PhysicalFormatCandidate> = rate_matches
        .into_iter()
        .filter(|c| c.format.channels >= source.channels && c.format.channels <= 2)
        .collect();
    if channel_matches.is_empty() {
        return Err(format!(
            "Device offers no 1-2 ch physical stream compatible with {} ch source at {} Hz.",
            source.channels, source.sample_rate
        ));
    }
    let valid: Vec<&PhysicalFormatCandidate> = channel_matches
        .iter()
        .copied()
        .filter(|c| c.format.can_carry_source(source))
        .collect();
    if valid.is_empty() {
        let summary = summarize_candidates(&channel_matches);
        if source.requires_true_integer_path() {
            return Err(format!(
                "{}-bit integer source requires a true {}-bit integer physical path at {} Hz, but device only offers: {summary}",
                source.required_min_bit_depth(),
                source.required_min_bit_depth(),
                source.sample_rate,
            ));
        }
        return Err(format!(
            "Device does not support >= {}-bit physical format at {} Hz (available: {summary}).",
            source.required_min_bit_depth(),
            source.sample_rate,
        ));
    }
    let best = valid
        .into_iter()
        .max_by_key(|c| rank_candidate(c, source))
        .ok_or_else(|| "No matching physical format candidate.".to_string())?;
    Ok(best.instantiated_at_rate(target_rate))
}

fn rank_candidate(c: &PhysicalFormatCandidate, source: SourceFormatSpec) -> (u8, i32, u8, u8, u8) {
    let f = &c.format;
    let tier = match (f.mixability, f.sample_type) {
        (StreamMixability::NonMixable, SampleType::SignedInt) => 4,
        (StreamMixability::NonMixable, SampleType::Float) => 3,
        (StreamMixability::Mixable, SampleType::SignedInt) => 2,
        (StreamMixability::Mixable, SampleType::Float) => 1,
    };
    let depth_score = if source.is_lossless {
        -(f.bits_per_channel as i32)
    } else {
        f.bits_per_channel as i32
    };
    let endian_score = u8::from(f.endianness == Endianness::Little);
    let channel_exact = u8::from(f.channels == source.channels);
    let packed_score = u8::from(f.packing == SamplePacking::Packed);
    (tier, depth_score, endian_score, channel_exact, packed_score)
}

fn missing_rate_error(candidates: &[PhysicalFormatCandidate], sample_rate: u32) -> String {
    let mut rates: Vec<u64> = candidates
        .iter()
        .flat_map(|c| {
            if c.min_rate > 0.0 {
                vec![c.min_rate.round() as u64, c.max_rate.round() as u64]
            } else {
                vec![c.format.sample_rate.round() as u64]
            }
        })
        .filter(|&r| r > 0)
        .collect();
    rates.sort_unstable();
    rates.dedup();
    format!("Device does not support {sample_rate} Hz (available physical rates: {rates:?}).")
}

fn summarize_candidates(candidates: &[&PhysicalFormatCandidate]) -> String {
    candidates
        .iter()
        .map(|c| c.format.display_dac_stream())
        .collect::<Vec<_>>()
        .join(", ")
}
