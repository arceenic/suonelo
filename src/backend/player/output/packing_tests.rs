use super::*;
use std::sync::atomic::AtomicU32;

fn decode(bytes: &[u8], target: PcmTarget) -> i32 {
    match target {
        PcmTarget::S16Le => i32::from(i16::from_le_bytes(
            bytes.try_into().expect("2-byte S16Le slice"),
        )),
        PcmTarget::S24PackedLe => i32::from_le_bytes([
            bytes[0],
            bytes[1],
            bytes[2],
            if bytes[2] & 0x80 != 0 { 0xff } else { 0 },
        ]),
        PcmTarget::S24In32LsbLe | PcmTarget::S32Le => {
            i32::from_le_bytes(bytes.try_into().expect("4-byte PCM slice"))
        }
        PcmTarget::S24In32MsbLe => {
            i32::from_le_bytes(bytes.try_into().expect("4-byte MSB PCM slice")) >> 8
        }
        PcmTarget::S16In32MsbLe => {
            i32::from_le_bytes(bytes.try_into().expect("4-byte MSB S16 slice")) >> 16
        }
        PcmTarget::S16In32LsbLe => {
            i32::from_le_bytes(bytes.try_into().expect("4-byte LSB S16 slice"))
        }
        PcmTarget::F32Le => panic!("integer target required"),
    }
}

#[test]
fn regression_low_aligned_widening_and_native_precision() {
    let volume = AtomicU32::new(0.25_f32.to_bits());
    let targets = [
        PcmTarget::S16Le,
        PcmTarget::S24PackedLe,
        PcmTarget::S24In32LsbLe,
        PcmTarget::S24In32MsbLe,
        PcmTarget::S16In32MsbLe,
        PcmTarget::S16In32LsbLe,
        PcmTarget::S32Le,
    ];
    for bits in [16, 24] {
        let max = (1_i32 << (bits - 1)) - 1;
        let min = -(1_i32 << (bits - 1));
        let mut samples = vec![1, -1, max, min, 0];
        for bit in 0..bits - 1 {
            samples.extend([1 << bit, -(1 << bit)]);
        }
        for target in targets {
            let valid = target.valid_bits();
            let mut out = vec![0; samples.len() * target.bytes_per_sample()];
            write_pcm_bytes(
                &mut out,
                AudioFrames::I32 {
                    samples: &samples,
                    bits_per_sample: bits,
                },
                0,
                samples.len(),
                1,
                target,
                GainPolicy::Preserve.with_target(&volume),
            );
            for (&source, word) in samples
                .iter()
                .zip(out.chunks_exact(target.bytes_per_sample()))
            {
                let expected = if valid >= bits {
                    (i64::from(source) * (1_i64 << (valid - bits))) as i32
                } else {
                    source >> (bits - valid)
                };
                assert_eq!(
                    decode(word, target),
                    expected,
                    "{bits}-bit {target:?} source {source}"
                );
            }
        }
    }
}

#[test]
fn shared_gain_applies_to_every_integer_target_and_float_input() {
    let volume = AtomicU32::new(0.5_f32.to_bits());
    for target in [
        PcmTarget::S16Le,
        PcmTarget::S24PackedLe,
        PcmTarget::S24In32LsbLe,
        PcmTarget::S24In32MsbLe,
    ] {
        let bits = if target == PcmTarget::S16Le { 16 } else { 24 };
        let mut out = vec![0; 2 * target.bytes_per_sample()];
        write_pcm_bytes(
            &mut out,
            AudioFrames::I32 {
                samples: &[16384, -16384],
                bits_per_sample: 16,
            },
            0,
            2,
            1,
            target,
            GainPolicy::Shared.with_target(&volume),
        );
        let decoded: Vec<_> = out
            .chunks_exact(target.bytes_per_sample())
            .map(|b| decode(b, target))
            .collect();
        assert_eq!(decoded, [1 << (bits - 3), -(1 << (bits - 3))]);
        write_pcm_bytes(
            &mut out,
            AudioFrames::F32 {
                samples: &[0.5, -0.5],
            },
            0,
            2,
            1,
            target,
            GainPolicy::Shared.with_target(&volume),
        );
        assert_eq!(
            decoded,
            out.chunks_exact(target.bytes_per_sample())
                .map(|b| decode(b, target))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn interleaved_slice_preserves_channel_order_and_output_tail() {
    let mut out = [0xaa; 12];
    write_pcm_bytes(
        &mut out,
        AudioFrames::I32 {
            samples: &[1, 2, 3, -4, 5, 6],
            bits_per_sample: 16,
        },
        1,
        1,
        2,
        PcmTarget::S24In32LsbLe,
        GainPolicy::Preserve.with_target(&AtomicU32::new(0.0_f32.to_bits())),
    );
    assert_eq!(
        i32::from_le_bytes(out[..4].try_into().expect("4-byte prefix")),
        768
    );
    assert_eq!(
        i32::from_le_bytes(out[4..8].try_into().expect("4-byte middle")),
        -1024
    );
    assert_eq!(&out[8..], &[0xaa; 4]);
}

#[test]
fn bit_depth_16_24_32_and_float_clipping_bounds_are_exact() {
    let vol = AtomicU32::new(1.0_f32.to_bits());
    let extreme = [-2.0_f32, -1.0, 0.0, 1.0, 2.0];
    let mut out = vec![0_u8; extreme.len() * 4];

    write_pcm_bytes(
        &mut out,
        AudioFrames::F32 { samples: &extreme },
        0,
        extreme.len(),
        1,
        PcmTarget::S16Le,
        GainPolicy::Shared.with_target(&vol),
    );
    let s16: Vec<i16> = out[..extreme.len() * 2]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect();
    assert_eq!(s16, [i16::MIN, i16::MIN, 0, i16::MAX, i16::MAX]);

    write_pcm_bytes(
        &mut out,
        AudioFrames::F32 { samples: &extreme },
        0,
        extreme.len(),
        1,
        PcmTarget::S24PackedLe,
        GainPolicy::Shared.with_target(&vol),
    );
    let s24: Vec<i32> = out[..extreme.len() * 3]
        .as_chunks::<3>()
        .0
        .iter()
        .map(|b| decode(b, PcmTarget::S24PackedLe))
        .collect();
    assert_eq!(s24, [-8_388_608, -8_388_608, 0, 8_388_607, 8_388_607]);

    write_pcm_bytes(
        &mut out,
        AudioFrames::F32 { samples: &extreme },
        0,
        extreme.len(),
        1,
        PcmTarget::S32Le,
        GainPolicy::Shared.with_target(&vol),
    );
    let s32: Vec<i32> = out
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| i32::from_le_bytes(*b))
        .collect();
    assert_eq!(s32, [i32::MIN, i32::MIN, 0, i32::MAX, i32::MAX]);

    write_pcm_bytes(
        &mut out,
        AudioFrames::F32 { samples: &extreme },
        0,
        extreme.len(),
        1,
        PcmTarget::F32Le,
        GainPolicy::Shared.with_target(&vol),
    );
    let f32s: Vec<f32> = out
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    assert_eq!(f32s, [-1.0, -1.0, 0.0, 1.0, 1.0]);
}
