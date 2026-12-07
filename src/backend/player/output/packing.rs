use super::{AudioFrames, GainPolicy, PcmGain, PcmTarget, int_sample_to_f32, load_volume};
use crate::player::dto::{PcmAlignment, PcmFormatDto, PcmRepresentation};
#[cfg(test)]
use std::sync::atomic::AtomicU32;

pub(super) fn target_for_format(format: &PcmFormatDto) -> Option<PcmTarget> {
    if format.representation == PcmRepresentation::Float {
        return (format.valid_bits == 32 && format.container_bits == 32)
            .then_some(PcmTarget::F32Le);
    }
    match (format.valid_bits, format.container_bits, format.alignment) {
        (16, 16, _) => Some(PcmTarget::S16Le),
        (24, 24, _) => Some(PcmTarget::S24PackedLe),
        (16, 32, PcmAlignment::Msb) => Some(PcmTarget::S16In32MsbLe),
        (16, 32, PcmAlignment::Lsb) => Some(PcmTarget::S16In32LsbLe),
        (24, 32, PcmAlignment::Msb) => Some(PcmTarget::S24In32MsbLe),
        (24, 32, PcmAlignment::Lsb) => Some(PcmTarget::S24In32LsbLe),
        (32, 32, _) => Some(PcmTarget::S32Le),
        _ => None,
    }
}

fn encode_chunks<const N: usize, S: Copy>(
    dst: &mut [u8],
    src: &[S],
    mut encode: impl FnMut(S) -> [u8; N],
) {
    for (slot, &sample) in dst.as_chunks_mut::<N>().0.iter_mut().zip(src) {
        *slot = encode(sample);
    }
}

// First scale valid precision, then align that result in the output container.
fn scale_integer(sample: i32, source_bits: u8, target_bits: u8) -> i32 {
    if target_bits >= source_bits {
        sample.wrapping_shl(u32::from(target_bits - source_bits))
    } else {
        sample >> (source_bits - target_bits)
    }
}

fn quantize(sample: f32, bits: u8) -> i32 {
    let scale = (1_u64 << (bits - 1)) as f64;
    (f64::from(sample.clamp(-1.0, 1.0)) * scale)
        .round()
        .clamp(-scale, scale - 1.0) as i32
}

pub(super) fn encode_integer(slot: &mut [u8], value: i32, target: PcmTarget) {
    let aligned = value
        .wrapping_shl(u32::from(target.alignment_shift()))
        .to_le_bytes();
    slot.copy_from_slice(&aligned[..target.bytes_per_sample()]);
}

pub fn write_pcm_bytes(
    dst: &mut [u8],
    frames: AudioFrames<'_>,
    start_frame: usize,
    take_frames: usize,
    channels: usize,
    target: PcmTarget,
    gain: PcmGain<'_>,
) {
    let start = start_frame * channels;
    let end = start + take_frames * channels;
    let bytes = (end - start) * target.bytes_per_sample();
    let dst = &mut dst[..bytes];
    let policy = gain.policy;
    let gain = if policy == GainPolicy::Shared {
        load_volume(gain.target)
    } else {
        1.0
    };
    if target == PcmTarget::F32Le {
        match frames {
            AudioFrames::I32 {
                samples,
                bits_per_sample,
            } => encode_chunks(dst, &samples[start..end], |s| {
                (int_sample_to_f32(s, bits_per_sample) * gain).to_le_bytes()
            }),
            AudioFrames::F32 { samples } => encode_chunks(dst, &samples[start..end], |s| {
                (s * gain).clamp(-1.0, 1.0).to_le_bytes()
            }),
        }
        return;
    }
    let valid_bits = target.valid_bits();
    let integer = |index: usize| match frames {
        AudioFrames::I32 {
            samples,
            bits_per_sample,
        } if policy == GainPolicy::Preserve || gain == 1.0 => {
            scale_integer(samples[index], bits_per_sample, valid_bits)
        }
        AudioFrames::I32 {
            samples,
            bits_per_sample,
        } => quantize(
            int_sample_to_f32(samples[index], bits_per_sample) * gain,
            valid_bits,
        ),
        AudioFrames::F32 { samples } => quantize(samples[index] * gain, valid_bits),
    };
    for (slot, index) in dst
        .chunks_exact_mut(target.bytes_per_sample())
        .zip(start..end)
    {
        let value = integer(index);
        encode_integer(slot, value, target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(bytes: &[u8], target: PcmTarget) -> i32 {
        match target {
            PcmTarget::S16Le => i32::from(i16::from_le_bytes(bytes.try_into().unwrap())),
            PcmTarget::S24PackedLe => i32::from_le_bytes([
                bytes[0],
                bytes[1],
                bytes[2],
                if bytes[2] & 0x80 != 0 { 0xff } else { 0 },
            ]),
            PcmTarget::S24In32LsbLe | PcmTarget::S32Le => {
                i32::from_le_bytes(bytes.try_into().unwrap())
            }
            PcmTarget::S24In32MsbLe => i32::from_le_bytes(bytes.try_into().unwrap()) >> 8,
            PcmTarget::S16In32MsbLe => i32::from_le_bytes(bytes.try_into().unwrap()) >> 16,
            PcmTarget::S16In32LsbLe => i32::from_le_bytes(bytes.try_into().unwrap()),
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
        assert_eq!(i32::from_le_bytes(out[..4].try_into().unwrap()), 768);
        assert_eq!(i32::from_le_bytes(out[4..8].try_into().unwrap()), -1024);
        assert_eq!(&out[8..], &[0xaa; 4]);
    }
}
