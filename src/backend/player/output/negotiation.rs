use super::OutputRequest;
use crate::player::dto::{
    FormatEvidence, OutputAccess, PcmAlignment, PcmFormatDto, PcmRepresentation, SessionOutcome,
    SignalPathDto, SignalPathMode,
};

pub(super) type RankKey = (u8, u8, u8, u32, u8, u8);

/// Prefer native rate without quantization, then bandwidth-preserving conversion
/// with all source bits. Losing eight bits raises the quantization floor by 48 dB;
/// it is never an arbitrary price paid merely to avoid filtered resampling.
/// Same-family rates break ties only after precision and required bandwidth.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn rank(req: &OutputRequest, format: &PcmFormatDto) -> RankKey {
    let source = super::source_format(req);
    rank_with_source(req, &source, format)
}

/// Pre-sourced variant for sorting many candidates without re-allocating channel layouts.
#[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
pub(super) fn rank_with_source(
    req: &OutputRequest,
    source: &PcmFormatDto,
    format: &PcmFormatDto,
) -> RankKey {
    let loss = req.bits_per_sample.saturating_sub(format.valid_bits);
    let same_rate = req.sample_rate == format.sample_rate;
    let layout = if matching_layout(source, format) {
        0
    } else if format.channel_layout.is_none() && req.channels == format.channels {
        1
    } else {
        2
    };
    let class = if same_rate && loss == 0 {
        0
    } else if loss == 0 && format.sample_rate >= req.sample_rate {
        1
    } else if format.sample_rate >= req.sample_rate {
        2
    } else {
        3
    };
    let family = u8::from(
        req.sample_rate.is_multiple_of(44_100) != format.sample_rate.is_multiple_of(44_100),
    );
    (
        layout,
        class,
        loss,
        format.sample_rate.abs_diff(req.sample_rate),
        format.valid_bits.saturating_sub(req.bits_per_sample),
        family,
    )
}

fn format_carries_source_bits(req: &OutputRequest, format: &PcmFormatDto) -> bool {
    match format.representation {
        PcmRepresentation::SignedInteger => format.valid_bits >= req.bits_per_sample,
        // IEEE-754 float32 carries 16-bit and 24-bit signed integers with zero rounding error.
        PcmRepresentation::Float => format.valid_bits >= 32 && req.bits_per_sample <= 24,
    }
}

fn channels_compatible(source: &PcmFormatDto, target: &PcmFormatDto) -> bool {
    source.channels == target.channels || (source.channels == 1 && target.channels == 2)
}

fn matching_layout(source: &PcmFormatDto, target: &PcmFormatDto) -> bool {
    if source.layout_evidence == FormatEvidence::Unknown
        || target.layout_evidence == FormatEvidence::Unknown
        || source.channel_layout.is_none()
    {
        return false;
    }
    if source.channels == target.channels {
        return source.channel_layout == target.channel_layout;
    }
    // Mono duplicated unchanged (L == R) onto a stereo output stream.
    source.channels == 1
        && target.channels == 2
        && target
            .channel_layout
            .as_deref()
            .is_some_and(|l| l == ["front_left", "front_right"])
}

pub(in crate::player) fn accepted(
    path: &mut SignalPathDto,
    req: &OutputRequest,
    device: String,
    format: PcmFormatDto,
) {
    let Some(session) = path.session.as_mut() else {
        return;
    };
    session.device_id = Some(device);
    let source = super::source_format(req);
    let unchanged = session.decoder_exact_capable
        && format.sample_rate == source.sample_rate
        && channels_compatible(&source, &format)
        && format_carries_source_bits(req, &format);
    let exact = unchanged && matching_layout(&source, &format);
    if session.access == OutputAccess::Exclusive {
        apply_exclusive_outcome(&mut path.mode, session, req, &format, unchanged, exact);
    }
    session.accepted_format = Some(format);
    // Successful native initialization establishes the client format. Shared engine and
    // physical hardware formats are deliberately not inferred from this descriptor.
    session.format_evidence = FormatEvidence::Observed;
}

fn apply_exclusive_outcome(
    mode: &mut SignalPathMode,
    session: &mut crate::player::dto::OutputSessionDto,
    req: &OutputRequest,
    format: &PcmFormatDto,
    unchanged: bool,
    exact: bool,
) {
    session.outcome = if exact {
        SessionOutcome::Exact
    } else if unchanged {
        SessionOutcome::Unverified
    } else {
        SessionOutcome::Converted
    };
    *mode = if exact {
        SignalPathMode::BitPerfect
    } else if unchanged {
        SignalPathMode::ExclusiveUnverified
    } else {
        SignalPathMode::ConvertedExclusive
    };
    session.unity_gain = unchanged;
    if format.sample_rate != req.sample_rate {
        session.processing.push("sample_rate_conversion".into());
    }
    if format.valid_bits < req.bits_per_sample {
        session.processing.push("precision_reduction_tpdf".into());
    }
    if !unchanged {
        session.processing.push("gain".into());
    }
}

#[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
pub(super) fn integer_format(
    rate: u32,
    channels: u16,
    valid_bits: u8,
    container_bits: u8,
    alignment: PcmAlignment,
) -> PcmFormatDto {
    PcmFormatDto {
        sample_rate: rate,
        channels,
        valid_bits,
        container_bits,
        alignment,
        representation: PcmRepresentation::SignedInteger,
        channel_layout: None,
        layout_evidence: FormatEvidence::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::output::signal_path;

    fn request() -> OutputRequest {
        OutputRequest {
            device_id: None,
            bit_perfect: true,
            sample_rate: 44_100,
            channels: 2,
            bits_per_sample: 24,
            is_lossless: true,
            is_preview: false,
        }
    }

    fn format(rate: u32, bits: u8) -> PcmFormatDto {
        let req = request();
        let mut fmt = integer_format(rate, 2, bits, 32, PcmAlignment::Msb);
        fmt.channel_layout = super::super::source_format(&req).channel_layout;
        fmt.layout_evidence = FormatEvidence::Observed;
        fmt
    }

    #[test]
    fn ranking_preserves_precision_then_native_rate_then_rate_family() {
        let req = request();
        assert!(rank(&req, &format(48_000, 24)) < rank(&req, &format(44_100, 16)));
        assert!(rank(&req, &format(44_100, 24)) < rank(&req, &format(44_100, 32)));
        assert!(rank(&req, &format(44_100, 32)) < rank(&req, &format(48_000, 24)));
        assert!(rank(&req, &format(48_000, 24)) < rank(&req, &format(88_200, 24)));
        assert!(rank(&req, &format(48_000, 32)) < rank(&req, &format(192_000, 24)));
        assert!(rank(&req, &format(48_000, 24)) < rank(&req, &format(22_050, 24)));
    }

    #[test]
    fn exact_requires_known_equal_order_and_proven_decoder_precision() {
        let mut req = request();
        let mut path = signal_path(&req, SignalPathMode::BitPerfect, None);
        let mut fmt = format(44_100, 24);
        fmt.channel_layout = None;
        fmt.layout_evidence = FormatEvidence::Unknown;
        accepted(&mut path, &req, "device".into(), fmt);
        assert_eq!(
            path.session.expect("output session").outcome,
            SessionOutcome::Unverified
        );
        let mut path = signal_path(&req, SignalPathMode::BitPerfect, None);
        accepted(&mut path, &req, "device".into(), format(44_100, 24));
        assert_eq!(
            path.session.expect("output session").outcome,
            SessionOutcome::Exact
        );
        req.bits_per_sample = 32;
        let mut path = signal_path(&req, SignalPathMode::BitPerfect, None);
        accepted(&mut path, &req, "device".into(), format(44_100, 32));
        assert_ne!(
            path.session.expect("output session").outcome,
            SessionOutcome::Exact
        );
    }
}
