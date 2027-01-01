use super::{AudioFrames, GainPolicy, PcmGain, PcmTarget, int_sample_to_f32, load_volume};
use crate::player::dto::{PcmAlignment, PcmFormatDto, PcmRepresentation};

#[cfg_attr(not(windows), allow(dead_code))]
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

#[inline]
fn encode_chunks<const N: usize, S: Copy>(
    dst: &mut [u8],
    src: &[S],
    mut encode: impl FnMut(S) -> [u8; N],
) {
    for (slot, &sample) in dst.as_chunks_mut::<N>().0.iter_mut().zip(src) {
        *slot = encode(sample);
    }
}

#[inline]
fn quantize_to_i32(sample: f32, scale: f64, max_val: f64) -> i32 {
    (f64::from(sample.clamp(-1.0, 1.0)) * scale)
        .round()
        .clamp(-scale, max_val) as i32
}

#[inline]
pub(super) fn pack_i24_le(value: i32) -> [u8; 3] {
    let b = value.to_le_bytes();
    [b[0], b[1], b[2]]
}

#[inline]
fn encode_i32_monomorphized(
    dst: &mut [u8],
    src: &[i32],
    target: PcmTarget,
    mut map: impl FnMut(i32) -> i32,
) {
    match target {
        PcmTarget::S16Le => encode_chunks(dst, src, |s| (map(s) as i16).to_le_bytes()),
        PcmTarget::S24PackedLe => encode_chunks(dst, src, |s| pack_i24_le(map(s))),
        PcmTarget::S16In32MsbLe => {
            encode_chunks(dst, src, |s| map(s).wrapping_shl(16).to_le_bytes())
        }
        PcmTarget::S24In32MsbLe => {
            encode_chunks(dst, src, |s| map(s).wrapping_shl(8).to_le_bytes())
        }
        PcmTarget::S16In32LsbLe | PcmTarget::S24In32LsbLe | PcmTarget::S32Le => {
            encode_chunks(dst, src, |s| map(s).to_le_bytes())
        }
        PcmTarget::F32Le => {}
    }
}

fn write_i32_unity(dst: &mut [u8], src: &[i32], source_bits: u8, target: PcmTarget) {
    let valid_bits = target.valid_bits();
    if valid_bits >= source_bits {
        let shift = u32::from(valid_bits - source_bits);
        encode_i32_monomorphized(dst, src, target, |s| s.wrapping_shl(shift));
    } else {
        let shift = u32::from(source_bits - valid_bits);
        encode_i32_monomorphized(dst, src, target, |s| s >> shift);
    }
}

fn write_f32_to_int(dst: &mut [u8], src: &[f32], target: PcmTarget, gain: f32) {
    let scale = (1_u64 << (target.valid_bits() - 1)) as f64;
    let max_val = scale - 1.0;
    let quant = |s: f32| quantize_to_i32(s * gain, scale, max_val);
    match target {
        PcmTarget::S16Le => encode_chunks(dst, src, |s| (quant(s) as i16).to_le_bytes()),
        PcmTarget::S24PackedLe => encode_chunks(dst, src, |s| pack_i24_le(quant(s))),
        PcmTarget::S16In32MsbLe => {
            encode_chunks(dst, src, |s| quant(s).wrapping_shl(16).to_le_bytes())
        }
        PcmTarget::S24In32MsbLe => {
            encode_chunks(dst, src, |s| quant(s).wrapping_shl(8).to_le_bytes())
        }
        PcmTarget::S16In32LsbLe | PcmTarget::S24In32LsbLe | PcmTarget::S32Le => {
            encode_chunks(dst, src, |s| quant(s).to_le_bytes())
        }
        PcmTarget::F32Le => {}
    }
}

fn write_i32_scaled(dst: &mut [u8], src: &[i32], bits: u8, target: PcmTarget, gain: f32) {
    let scale = (1_u64 << (target.valid_bits() - 1)) as f64;
    let max_val = scale - 1.0;
    let shift = bits.saturating_sub(1).min(31);
    let inv_src = 1.0_f32 / (1_u64 << shift) as f32;
    let quant =
        |s: i32| quantize_to_i32((s as f32 * inv_src).clamp(-1.0, 1.0) * gain, scale, max_val);
    encode_i32_monomorphized(dst, src, target, quant);
}

#[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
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
    let dst = &mut dst[..(end - start) * target.bytes_per_sample()];
    let policy = gain.policy;
    let gain = if policy == GainPolicy::Shared {
        load_volume(gain.target)
    } else {
        1.0
    };
    match frames {
        AudioFrames::I32 {
            samples,
            bits_per_sample,
        } => {
            let src = &samples[start..end];
            if target == PcmTarget::F32Le {
                encode_chunks(dst, src, |s| {
                    (int_sample_to_f32(s, bits_per_sample) * gain).to_le_bytes()
                });
            } else if policy == GainPolicy::Preserve || gain == 1.0 {
                write_i32_unity(dst, src, bits_per_sample, target);
            } else {
                write_i32_scaled(dst, src, bits_per_sample, target, gain);
            }
        }
        AudioFrames::F32 { samples } => {
            let src = &samples[start..end];
            if target == PcmTarget::F32Le {
                encode_chunks(dst, src, |s| (s * gain).clamp(-1.0, 1.0).to_le_bytes());
            } else {
                write_f32_to_int(dst, src, target, gain);
            }
        }
    }
}

#[cfg(test)]
#[path = "packing_tests.rs"]
mod tests;
