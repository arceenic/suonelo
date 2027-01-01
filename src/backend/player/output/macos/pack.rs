use super::format::{Endianness, PcmFormatDesc, SamplePacking, SampleType};
use crate::player::output::AudioFrames;

const GAIN_RAMP_STEP_PER_FRAME: f32 = 1.0 / 256.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GainMode {
    /// Bit-perfect exclusive mode: 0 dBFS unity passthrough, zero software DSP.
    UnityPreserve,
    /// Shared mode: smooth real-time software gain ramping and fade-out envelope.
    SoftwareShared,
}

#[derive(Clone, Copy)]
struct FrameLayout {
    src_ch: usize,
    n_frames: usize,
    dst_sample_bytes: usize,
}

#[inline]
pub(super) fn i16_to_f32_exact(s: i16) -> f32 {
    f32::from(s) * (1.0 / 32_768.0)
}

#[inline]
pub(super) fn i24_to_f32_exact(s: i32) -> f32 {
    (s as f32) * (1.0 / 8_388_608.0)
}

#[inline]
pub(super) fn i32_to_i24_le(s: i32) -> [u8; 3] {
    let u = s as u32;
    [
        (u & 0xFF) as u8,
        ((u >> 8) & 0xFF) as u8,
        ((u >> 16) & 0xFF) as u8,
    ]
}

#[inline]
pub(super) fn i24_le_to_i32(bytes: [u8; 3]) -> i32 {
    let raw = i32::from(bytes[0]) | (i32::from(bytes[1]) << 8) | (i32::from(bytes[2]) << 16);
    (raw << 8) >> 8
}

/// Pack decoded `AudioFrames` into interleaved wire bytes matching `io_format`.
///
/// - `GainMode::UnityPreserve` (Exclusive mode): strictly bit-exact, zero DSP, refuses `i32 -> f32`.
/// - `GainMode::SoftwareShared` (Shared mode): allows `i32 -> f32` for 32-bit float shared mixer.
/// - Handles mono (`src_channels == 1`) duplicated unchanged (`L == R`) onto ch 0..2 and zeros ch >= 2.
pub(super) fn pack_frames_to_interleaved(
    frames: AudioFrames<'_>,
    src_channels: usize,
    io_format: &PcmFormatDesc,
    gain_mode: GainMode,
    out: &mut Vec<u8>,
) -> Result<usize, String> {
    if src_channels == 0 || io_format.channels == 0 {
        return Err("PCM packer requires nonzero source and destination channels.".into());
    }
    let dst_ch = io_format.channels as usize;
    let dst_sample_bytes = io_format.sample_bytes();
    let dst_bpf = dst_sample_bytes * dst_ch;
    if dst_sample_bytes == 0 || dst_bpf == 0 {
        return Err("Invalid Core Audio destination bytes-per-frame.".into());
    }
    let n_frames = frames.frame_count(src_channels);
    let layout = FrameLayout {
        src_ch: src_channels,
        n_frames,
        dst_sample_bytes,
    };
    out.clear();
    out.reserve(n_frames * dst_bpf);

    match frames {
        AudioFrames::I32 {
            samples,
            bits_per_sample,
        } => {
            pack_i32_frames(
                samples,
                u32::from(bits_per_sample),
                layout,
                io_format,
                gain_mode,
                out,
            )?;
        }
        AudioFrames::F32 { samples } => {
            pack_f32_frames(samples, layout, io_format, out)?;
        }
    }
    Ok(n_frames)
}

#[inline]
fn source_channel_for_dest(src_ch: usize, dch: usize) -> Option<usize> {
    if src_ch == 1 {
        (dch < 2).then_some(0)
    } else if dch < src_ch {
        Some(dch)
    } else {
        None
    }
}

fn pack_i32_frames(
    samples: &[i32],
    src_bits: u32,
    layout: FrameLayout,
    dst: &PcmFormatDesc,
    gain_mode: GainMode,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let dst_ch = dst.channels as usize;
    // Fast path: 16/24-bit integer -> 32-bit LE float (Apple Silicon built-in DACs).
    if dst.sample_type == SampleType::Float
        && dst.bits_per_channel == 32
        && dst.endianness == Endianness::Little
        && matches!(src_bits, 16 | 24)
    {
        for frame in 0..layout.n_frames {
            let base = frame * layout.src_ch;
            for dch in 0..dst_ch {
                let f = match source_channel_for_dest(layout.src_ch, dch) {
                    Some(sch) => {
                        let s = samples[base + sch];
                        if src_bits == 16 {
                            i16_to_f32_exact(s as i16)
                        } else {
                            i24_to_f32_exact(s)
                        }
                    }
                    None => 0.0_f32,
                };
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
        return Ok(());
    }

    for frame in 0..layout.n_frames {
        let base = frame * layout.src_ch;
        for dch in 0..dst_ch {
            match source_channel_for_dest(layout.src_ch, dch) {
                Some(sch) => {
                    let s = samples[base + sch];
                    write_int_sample(out, s, src_bits, dst, layout.dst_sample_bytes, gain_mode)?;
                }
                None => out.extend(std::iter::repeat_n(0_u8, layout.dst_sample_bytes)),
            }
        }
    }
    Ok(())
}

fn write_int_sample(
    out: &mut Vec<u8>,
    sample_i32: i32,
    src_bits: u32,
    dst: &PcmFormatDesc,
    dst_sample_bytes: usize,
    gain_mode: GainMode,
) -> Result<(), String> {
    match dst.sample_type {
        SampleType::Float => {
            if dst.bits_per_channel != 32 {
                return Err(format!(
                    "Unsupported float bit depth {}.",
                    dst.bits_per_channel
                ));
            }
            let f = match src_bits {
                16 => i16_to_f32_exact(sample_i32 as i16),
                24 => i24_to_f32_exact(sample_i32),
                32 if gain_mode == GainMode::SoftwareShared => {
                    (f64::from(sample_i32) / 2_147_483_648.0) as f32
                }
                _ => {
                    return Err(format!(
                        "Refusing lossy {src_bits}-bit integer to float32 conversion in exclusive mode."
                    ));
                }
            };
            let bytes = match dst.endianness {
                Endianness::Big => f.to_be_bytes(),
                Endianness::Little => f.to_le_bytes(),
            };
            out.extend_from_slice(&bytes);
        }
        SampleType::SignedInt => {
            if dst.bits_per_channel < src_bits {
                return Err(format!(
                    "Target integer depth {}-bit is narrower than source {src_bits}-bit.",
                    dst.bits_per_channel
                ));
            }
            let shift_to_dst = dst.bits_per_channel - src_bits;
            let val = sample_i32.wrapping_shl(shift_to_dst);
            encode_signed_int_word(out, val, dst, dst_sample_bytes)?;
        }
    }
    Ok(())
}

fn pack_f32_frames(
    samples: &[f32],
    layout: FrameLayout,
    dst: &PcmFormatDesc,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let dst_ch = dst.channels as usize;
    for frame in 0..layout.n_frames {
        let base = frame * layout.src_ch;
        for dch in 0..dst_ch {
            let Some(sch) = source_channel_for_dest(layout.src_ch, dch) else {
                out.extend(std::iter::repeat_n(0_u8, layout.dst_sample_bytes));
                continue;
            };
            let v = samples[base + sch];
            match dst.sample_type {
                SampleType::Float => {
                    let bytes = match dst.endianness {
                        Endianness::Big => v.to_be_bytes(),
                        Endianness::Little => v.to_le_bytes(),
                    };
                    out.extend_from_slice(&bytes);
                }
                SampleType::SignedInt => {
                    let clamped = f64::from(v.clamp(-1.0, 1.0));
                    let quantized = match dst.bits_per_channel {
                        16 => (clamped * 32_768.0)
                            .round()
                            .clamp(f64::from(i16::MIN), f64::from(i16::MAX))
                            as i32,
                        24 => (clamped * 8_388_608.0)
                            .round()
                            .clamp(-8_388_608.0, 8_388_607.0) as i32,
                        32 => (clamped * 2_147_483_648.0)
                            .round()
                            .clamp(f64::from(i32::MIN), f64::from(i32::MAX))
                            as i32,
                        other => {
                            return Err(format!("Unsupported target integer bit depth {other}."));
                        }
                    };
                    encode_signed_int_word(out, quantized, dst, layout.dst_sample_bytes)?;
                }
            }
        }
    }
    Ok(())
}

fn encode_signed_int_word(
    out: &mut Vec<u8>,
    val_at_dst_bits: i32,
    dst: &PcmFormatDesc,
    dst_sample_bytes: usize,
) -> Result<(), String> {
    match dst_sample_bytes {
        2 => {
            let v = val_at_dst_bits as i16;
            let bytes = match dst.endianness {
                Endianness::Big => v.to_be_bytes(),
                Endianness::Little => v.to_le_bytes(),
            };
            out.extend_from_slice(&bytes);
        }
        3 => {
            let b = i32_to_i24_le(val_at_dst_bits);
            match dst.endianness {
                Endianness::Big => out.extend_from_slice(&[b[2], b[1], b[0]]),
                Endianness::Little => out.extend_from_slice(&b),
            }
        }
        4 => {
            let container_shift = if dst.packing == SamplePacking::HighAligned {
                32_u32.saturating_sub(dst.bits_per_channel)
            } else {
                0
            };
            let v = val_at_dst_bits.wrapping_shl(container_shift);
            let bytes = match dst.endianness {
                Endianness::Big => v.to_be_bytes(),
                Endianness::Little => v.to_le_bytes(),
            };
            out.extend_from_slice(&bytes);
        }
        other => {
            return Err(format!(
                "Unsupported integer container width {other} bytes."
            ));
        }
    }
    Ok(())
}

/// Perceptual UI volume (`0.0..=1.0`) -> linear amplitude gain (`0.0..=1.0`) for **Shared Mode**.
#[inline]
pub(super) fn ui_volume_to_linear_gain(level: f32) -> f32 {
    if !level.is_finite() || level <= 0.0 {
        return 0.0;
    }
    if level >= 1.0 {
        return 1.0;
    }
    level * level
}

#[inline]
fn step_gain(current: &mut f32, target: f32) -> f32 {
    let diff = target - *current;
    if diff.abs() <= GAIN_RAMP_STEP_PER_FRAME {
        *current = target;
    } else if diff > 0.0 {
        *current += GAIN_RAMP_STEP_PER_FRAME;
    } else {
        *current -= GAIN_RAMP_STEP_PER_FRAME;
    }
    *current
}

#[inline]
fn scale_sample_bytes(sample: &mut [u8], format: &PcmFormatDesc, gain: f32) {
    match format.sample_type {
        SampleType::Float if sample.len() == 4 => {
            let arr = [sample[0], sample[1], sample[2], sample[3]];
            let v = match format.endianness {
                Endianness::Big => f32::from_be_bytes(arr),
                Endianness::Little => f32::from_le_bytes(arr),
            };
            let scaled = v * gain;
            let out = match format.endianness {
                Endianness::Big => scaled.to_be_bytes(),
                Endianness::Little => scaled.to_le_bytes(),
            };
            sample.copy_from_slice(&out);
        }
        SampleType::SignedInt => scale_signed_int_bytes(sample, format, gain),
        _ => {}
    }
}

#[inline]
fn scale_signed_int_bytes(sample: &mut [u8], format: &PcmFormatDesc, gain: f32) {
    match sample.len() {
        2 => {
            let arr = [sample[0], sample[1]];
            let v = match format.endianness {
                Endianness::Big => i16::from_be_bytes(arr),
                Endianness::Little => i16::from_le_bytes(arr),
            };
            let scaled = (f32::from(v) * gain)
                .round()
                .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
            let out = match format.endianness {
                Endianness::Big => scaled.to_be_bytes(),
                Endianness::Little => scaled.to_le_bytes(),
            };
            sample.copy_from_slice(&out);
        }
        3 => {
            let arr = match format.endianness {
                Endianness::Big => [sample[2], sample[1], sample[0]],
                Endianness::Little => [sample[0], sample[1], sample[2]],
            };
            let scaled = (f64::from(i24_le_to_i32(arr)) * f64::from(gain))
                .round()
                .clamp(-8_388_608.0, 8_388_607.0) as i32;
            let b = i32_to_i24_le(scaled);
            match format.endianness {
                Endianness::Big => sample.copy_from_slice(&[b[2], b[1], b[0]]),
                Endianness::Little => sample.copy_from_slice(&b),
            }
        }
        4 => {
            let arr = [sample[0], sample[1], sample[2], sample[3]];
            let raw = match format.endianness {
                Endianness::Big => i32::from_be_bytes(arr),
                Endianness::Little => i32::from_le_bytes(arr),
            };
            let shift = if format.packing == SamplePacking::HighAligned {
                32_u32.saturating_sub(format.bits_per_channel)
            } else {
                0
            };
            let val = raw >> shift;
            let (min_mag, max_mag) = if format.bits_per_channel == 0 {
                return;
            } else if format.bits_per_channel >= 32 {
                (f64::from(i32::MIN), f64::from(i32::MAX))
            } else {
                let half = (1_i64 << (format.bits_per_channel - 1)) as f64;
                (-half, half - 1.0)
            };
            let scaled = (f64::from(val) * f64::from(gain))
                .round()
                .clamp(min_mag, max_mag) as i32;
            let packed = scaled.wrapping_shl(shift);
            let out = match format.endianness {
                Endianness::Big => packed.to_be_bytes(),
                Endianness::Little => packed.to_le_bytes(),
            };
            sample.copy_from_slice(&out);
        }
        _ => {}
    }
}

/// Real-time, zero-allocation software gain with smooth per-frame ramping for **Shared Mode**
/// interleaved buffers. Never called in Exclusive Mode.
pub(super) fn apply_software_gain_interleaved(
    buf: &mut [u8],
    format: &PcmFormatDesc,
    interleaved_bpf: usize,
    current_gain: &mut f32,
    target_gain: f32,
) {
    if buf.is_empty() || interleaved_bpf == 0 || format.channels == 0 {
        return;
    }
    if (*current_gain - 1.0).abs() < 1e-6 && (target_gain - 1.0).abs() < 1e-6 {
        *current_gain = 1.0;
        return;
    }
    if *current_gain <= 0.0 && target_gain <= 0.0 {
        *current_gain = 0.0;
        buf.fill(0);
        return;
    }
    let sample_bytes = interleaved_bpf / (format.channels as usize);
    if sample_bytes == 0 {
        return;
    }
    if format.sample_type == SampleType::Float
        && format.bits_per_channel == 32
        && format.endianness == Endianness::Little
        && sample_bytes == 4
    {
        for frame in buf.chunks_exact_mut(interleaved_bpf) {
            let g = step_gain(current_gain, target_gain);
            for s in frame.as_chunks_mut::<4>().0 {
                let v = f32::from_le_bytes(*s) * g;
                *s = v.to_le_bytes();
            }
        }
        return;
    }
    for frame in buf.chunks_exact_mut(interleaved_bpf) {
        let g = step_gain(current_gain, target_gain);
        for s in frame.chunks_exact_mut(sample_bytes) {
            scale_sample_bytes(s, format, g);
        }
    }
}

/// Real-time, zero-allocation software gain with smooth per-frame ramping for **Shared Mode**
/// non-interleaved per-channel buffers. Never called in Exclusive Mode.
pub(super) fn apply_software_gain_non_interleaved(
    channels: &mut [&mut [u8]],
    frames: usize,
    format: &PcmFormatDesc,
    sample_bytes: usize,
    current_gain: &mut f32,
    target_gain: f32,
) {
    if frames == 0 || sample_bytes == 0 || channels.is_empty() {
        return;
    }
    if (*current_gain - 1.0).abs() < 1e-6 && (target_gain - 1.0).abs() < 1e-6 {
        *current_gain = 1.0;
        return;
    }
    if *current_gain <= 0.0 && target_gain <= 0.0 {
        *current_gain = 0.0;
        for ch_buf in channels.iter_mut() {
            let len = (frames * sample_bytes).min(ch_buf.len());
            ch_buf[..len].fill(0);
        }
        return;
    }
    for f in 0..frames {
        let g = step_gain(current_gain, target_gain);
        let off = f * sample_bytes;
        let end = off + sample_bytes;
        for ch_buf in channels.iter_mut() {
            if end <= ch_buf.len() {
                scale_sample_bytes(&mut ch_buf[off..end], format, g);
            }
        }
    }
}
