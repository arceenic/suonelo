use super::{describe, exclusive_candidates, make_extensible};
use crate::player::dto::{FormatEvidence, PcmAlignment, PcmRepresentation};
use crate::player::output::windows::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WaveFormatSpec};
use crate::player::output::{OutputRequest, PcmTarget};
use windows::Win32::Media::KernelStreaming::KSDATAFORMAT_SUBTYPE_PCM;

#[test]
fn every_exclusive_candidate_packer_matches_native_valid_bits_container_and_alignment() {
    let request = OutputRequest {
        device_id: None,
        bit_perfect: true,
        sample_rate: 44_100,
        channels: 2,
        bits_per_sample: 24,
        is_lossless: true,
        is_preview: false,
    };
    for (spec, target) in exclusive_candidates(&request) {
        let format = describe(spec);
        assert_eq!(target.valid_bits(), format.valid_bits);
        assert_eq!(
            target.bytes_per_sample() * 8,
            usize::from(format.container_bits)
        );
        if format.valid_bits < format.container_bits {
            assert_eq!(format.alignment, PcmAlignment::Msb);
            assert_eq!(
                target.alignment_shift(),
                format.container_bits - format.valid_bits
            );
        }
    }
    let spec = WaveFormatSpec::Extensible(make_extensible(
        48_000,
        2,
        32,
        16,
        KSDATAFORMAT_SUBTYPE_PCM,
        3,
    ));
    assert_eq!(
        super::super::super::packing::target_for_format(&describe(spec)),
        Some(PcmTarget::S16In32MsbLe)
    );
}

#[test]
fn initialized_float_stream_is_not_mislabeled_as_integer_or_physical_readback() {
    let spec = WaveFormatSpec::Extensible(make_extensible(
        48_000,
        2,
        32,
        32,
        KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
        3,
    ));
    let format = describe(spec);
    assert_eq!(format.representation, PcmRepresentation::Float);
    assert_eq!(
        format.channel_layout,
        Some(vec!["front_left".into(), "front_right".into()])
    );
    assert_eq!(format.layout_evidence, FormatEvidence::Observed);
}
