use super::{GainRamp, RenderProcessor};
use crate::player::output::{AudioFrames, PcmTarget};

#[test]
fn five_ms_ramp_is_monotonic_and_reverses_from_instantaneous_gain() {
    let mut ramp = GainRamp::new(48_000, 1.0);
    ramp.target(0.0);
    let mut previous = 1.0;
    for _ in 0..120 {
        let next = ramp.next();
        assert!(next <= previous);
        previous = next;
    }
    assert!((previous - 0.5).abs() < 0.0001);
    ramp.target(1.0);
    let first = ramp.next();
    assert!(first > previous && first - previous < 0.003);
    for _ in 1..240 {
        let next = ramp.next();
        assert!(next >= previous);
        previous = next;
    }
    assert_eq!(previous, 1.0);
}

#[test]
fn gain_is_coherent_per_frame_and_integer_container_alignment_is_real() {
    let samples = vec![0.5; 480 * 2];
    let mut processor = RenderProcessor::new(48_000, samples.len(), false);
    let mut bytes = vec![0; samples.len() * 4];
    processor.pack(
        &mut bytes,
        AudioFrames::F32 { samples: &samples },
        2,
        PcmTarget::S16In32MsbLe,
        0.0,
    );
    for frame in bytes.as_chunks::<8>().0 {
        assert_eq!(&frame[..4], &frame[4..]);
        assert_eq!(&frame[..2], &[0, 0]);
    }
    assert!(bytes[240 * 8..].iter().all(|byte| *byte == 0));
}

#[test]
fn tpdf_final_quantization_is_unbiased_and_has_expected_noise_power() {
    let count = 131_072;
    let mut processor = RenderProcessor::new(48_000, count, true);
    // A quarter-LSB DC signal tests noise decorrelation and quantizer bias.
    let input = vec![0.25 / 32768.0; count];
    let mut bytes = vec![0; count * 2];
    processor.pack(
        &mut bytes,
        AudioFrames::F32 { samples: &input },
        1,
        PcmTarget::S16Le,
        1.0,
    );
    let values: Vec<_> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| f64::from(i16::from_le_bytes(*b)))
        .collect();
    let mean = values.iter().sum::<f64>() / count as f64;
    let mse = values.iter().map(|v| (v - 0.25).powi(2)).sum::<f64>() / count as f64;
    assert!((mean - 0.25).abs() < 0.01, "mean {mean}");
    assert!(
        (mse - 0.25).abs() < 0.01,
        "TPDF + quantization variance {mse}"
    );
    assert!(values.iter().all(|v| (-1.0..=1.0).contains(v)));
    eprintln!("16-bit TPDF mean {mean:.7} LSB; total error variance {mse:.7} LSB²");
}

#[test]
fn processed_s32_keeps_integer_precision_until_final_quantization() {
    let samples = [16_777_217, -16_777_217, i32::MAX, i32::MIN];
    let mut bytes = [0; 16];
    let mut processor = RenderProcessor::new(48_000, 4, false);
    processor.pack(
        &mut bytes,
        AudioFrames::I32 {
            samples: &samples,
            bits_per_sample: 32,
        },
        1,
        PcmTarget::S32Le,
        1.0,
    );
    let output: Vec<_> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| i32::from_le_bytes(*b))
        .collect();
    assert_eq!(output, samples);
}

#[test]
fn discontinuity_tail_starts_at_current_amplitude_and_reaches_silence() {
    let mut processor = RenderProcessor::new(48_000, 480, false);
    let mut period = vec![0; 480 * 4];
    processor.pack(
        &mut period,
        AudioFrames::F32 {
            samples: &[0.5; 480],
        },
        2,
        PcmTarget::F32Le,
        0.5,
    );
    let mut fade = vec![0; 240 * 2 * 4];
    processor.fade_to_silence(&mut fade, 2, PcmTarget::F32Le);
    let samples: Vec<_> = fade
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    assert!((samples[0] - 0.25).abs() < 1e-6);
    assert_eq!(&samples[samples.len() - 2..], &[0.0, 0.0]);
    for frame in samples.as_chunks::<2>().0 {
        assert_eq!(frame[0], frame[1]);
    }
    assert!(samples.windows(2).all(|pair| pair[1] <= pair[0]));
}

#[test]
fn processed_overshoot_saturates_without_integer_wrap_or_float_overrange() {
    for (target, minimum, maximum) in [
        (PcmTarget::S16Le, -32768_i32, 32767_i32),
        (PcmTarget::S24PackedLe, -8_388_608, 8_388_607),
        (PcmTarget::S32Le, i32::MIN, i32::MAX),
    ] {
        let mut processor = RenderProcessor::new(48_000, 4, false);
        let mut output = vec![0; 4 * target.bytes_per_sample()];
        processor.pack(
            &mut output,
            AudioFrames::F32 {
                samples: &[-1.5, -1.0, 1.0, 1.5],
            },
            1,
            target,
            1.0,
        );
        for (word, expected) in output
            .chunks_exact(target.bytes_per_sample())
            .zip([minimum, minimum, maximum, maximum])
        {
            assert_eq!(word, &expected.to_le_bytes()[..target.bytes_per_sample()]);
        }
    }
    let mut processor = RenderProcessor::new(48_000, 4, false);
    let mut output = [0; 16];
    processor.pack(
        &mut output,
        AudioFrames::F32 {
            samples: &[-1.5, -1.0, 1.0, 1.5],
        },
        1,
        PcmTarget::F32Le,
        1.0,
    );
    assert_eq!(
        output
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| f32::from_le_bytes(*word))
            .collect::<Vec<_>>(),
        [-1.0, -1.0, 1.0, 1.0]
    );
}

#[test]
fn integer_mute_becomes_exact_silence_after_the_ramp_even_with_dither_enabled() {
    let mut processor = RenderProcessor::new(48_000, 960, true);
    let mut output = vec![0; 960 * 2];
    processor.pack(
        &mut output,
        AudioFrames::F32 {
            samples: &[0.5; 960],
        },
        2,
        PcmTarget::S16Le,
        0.0,
    );
    assert!(output[240 * 2 * 2..].iter().all(|byte| *byte == 0));
    processor.pack(
        &mut output,
        AudioFrames::F32 {
            samples: &[0.5; 960],
        },
        2,
        PcmTarget::S16Le,
        0.0,
    );
    assert!(output.iter().all(|byte| *byte == 0));
}

#[test]
fn single_pass_integer_16_24_32_conversion_accuracy_and_bounds() {
    let mut processor = RenderProcessor::new(48_000, 8, false);
    let mut out16 = [0_u8; 8];
    processor.pack(
        &mut out16,
        AudioFrames::I32 {
            samples: &[-8_388_608, 0, 4_194_304, 8_388_607],
            bits_per_sample: 24,
        },
        1,
        PcmTarget::S16Le,
        1.0,
    );
    let s16: Vec<i16> = out16
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect();
    assert_eq!(s16, [-32_768, 0, 16_384, 32_767]);

    let mut out24 = [0_u8; 16];
    processor.pack(
        &mut out24,
        AudioFrames::I32 {
            samples: &[-32_768, 0, 16_384, 32_767],
            bits_per_sample: 16,
        },
        1,
        PcmTarget::S24In32MsbLe,
        1.0,
    );
    let s24: Vec<i32> = out24
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| i32::from_le_bytes(*b) >> 8)
        .collect();
    assert_eq!(s24, [-32_768 << 8, 0, 16_384 << 8, 32_767 << 8]);

    let mut out32 = [0_u8; 16];
    processor.pack(
        &mut out32,
        AudioFrames::F32 {
            samples: &[-1.0, 0.0, 0.5, 1.0],
        },
        1,
        PcmTarget::S32Le,
        1.0,
    );
    let s32: Vec<i32> = out32
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| i32::from_le_bytes(*b))
        .collect();
    assert_eq!(s32, [i32::MIN, 0, 1_073_741_824, i32::MAX]);
}
