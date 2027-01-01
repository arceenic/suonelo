use super::packing::pack_i24_le;
use super::{AudioFrames, PcmTarget};

const MAX_TRACKED_CHANNELS: usize = 32;
const INV_TWO_POW_53: f64 = 1.0 / ((1_u64 << 53) as f64);

#[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
pub(super) struct GainRamp {
    current: f32,
    target: f32,
    step: f32,
    remaining: u32,
    length: u32,
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
impl GainRamp {
    pub fn new(rate: u32, gain: f32) -> Self {
        Self {
            current: gain,
            target: gain,
            step: 0.0,
            remaining: 0,
            length: (rate / 200).max(1),
        }
    }

    pub fn target(&mut self, value: f32) {
        if value == self.target {
            return;
        }
        self.target = value;
        self.remaining = self.length;
        self.step = (value - self.current) / self.length as f32;
    }

    #[inline]
    pub fn next(&mut self) -> f32 {
        if self.remaining > 0 {
            self.current += self.step;
            self.remaining -= 1;
            if self.remaining == 0 {
                self.current = self.target;
            }
        }
        self.current
    }

    pub fn restart(&mut self) {
        self.current = 0.0;
        self.remaining = self.length;
        self.step = self.target / self.length as f32;
    }
}

#[inline]
fn next_tpdf(random: &mut u64) -> f64 {
    let mut next_uniform = || {
        *random ^= *random << 13;
        *random ^= *random >> 7;
        *random ^= *random << 17;
        (*random >> 11) as f64 * INV_TWO_POW_53
    };
    next_uniform() - next_uniform()
}

#[inline]
fn encode_int_word<const N: usize>(word: &mut [u8], val: i32, shift: u32) {
    match N {
        2 => word.copy_from_slice(&(val as i16).to_le_bytes()),
        3 => word.copy_from_slice(&pack_i24_le(val)),
        4 => word.copy_from_slice(&val.wrapping_shl(shift).to_le_bytes()),
        _ => {}
    }
}

/// One final single-pass gain/dither/quantization owner with zero heap scratch.
#[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
pub(super) struct RenderProcessor {
    ramp: GainRamp,
    last_frame: [f64; MAX_TRACKED_CHANNELS],
    last_channels: usize,
    random: u64,
    dither: bool,
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
impl RenderProcessor {
    pub fn new(rate: u32, _capacity_samples: usize, dither: bool) -> Self {
        Self {
            ramp: GainRamp::new(rate, 1.0),
            last_frame: [0.0; MAX_TRACKED_CHANNELS],
            last_channels: 0,
            random: 0x7a9b_1284_eb03_4d21,
            dither,
        }
    }

    pub fn discontinuity(&mut self) {
        self.ramp.restart();
    }

    pub fn silent(&self) -> bool {
        self.ramp.current == 0.0 && self.ramp.remaining == 0
    }

    pub fn pack(
        &mut self,
        dst: &mut [u8],
        frames: AudioFrames<'_>,
        channels: usize,
        target: PcmTarget,
        gain: f32,
    ) {
        if channels == 0 {
            return;
        }
        let bps = target.bytes_per_sample();
        let frame_count = dst.len() / (bps * channels);
        self.ramp.target(gain);
        if frame_count == 0 {
            return;
        }
        let saved_ch = channels.min(MAX_TRACKED_CHANNELS);
        self.last_channels = saved_ch;
        if self.silent() {
            dst.fill(0);
            self.last_frame[..saved_ch].fill(0.0);
            return;
        }
        let dst = &mut dst[..frame_count * channels * bps];
        match frames {
            AudioFrames::I32 {
                samples,
                bits_per_sample,
            } => {
                let inv_src = 1.0_f64 / (1_u64 << bits_per_sample.saturating_sub(1).min(31)) as f64;
                self.pack_typed(dst, samples, channels, target, |s| f64::from(s) * inv_src);
            }
            AudioFrames::F32 { samples } => {
                self.pack_typed(dst, samples, channels, target, f64::from);
            }
        }
    }

    fn pack_typed<S: Copy>(
        &mut self,
        dst: &mut [u8],
        src: &[S],
        channels: usize,
        target: PcmTarget,
        to_f64: impl Fn(S) -> f64,
    ) {
        if target == PcmTarget::F32Le {
            self.pack_f32_frames(dst, src, channels, to_f64);
            return;
        }
        match target.bytes_per_sample() {
            2 => self.pack_int_frames::<2, S>(dst, src, channels, target, to_f64),
            3 => self.pack_int_frames::<3, S>(dst, src, channels, target, to_f64),
            _ => self.pack_int_frames::<4, S>(dst, src, channels, target, to_f64),
        }
    }

    fn pack_f32_frames<S: Copy>(
        &mut self,
        dst: &mut [u8],
        src: &[S],
        channels: usize,
        to_f64: impl Fn(S) -> f64,
    ) {
        let mut last_g = 0.0_f64;
        let frame_count = dst.len() / (4 * channels);
        for (dst_frame, src_frame) in dst
            .chunks_exact_mut(channels * 4)
            .zip(src.chunks_exact(channels))
        {
            last_g = f64::from(self.ramp.next());
            for (word, &s) in dst_frame.as_chunks_mut::<4>().0.iter_mut().zip(src_frame) {
                let val = (to_f64(s) * last_g).clamp(-1.0, 1.0) as f32;
                *word = val.to_le_bytes();
            }
        }
        self.save_last_frame(src, frame_count, channels, last_g, to_f64);
    }

    fn pack_int_frames<const N: usize, S: Copy>(
        &mut self,
        dst: &mut [u8],
        src: &[S],
        channels: usize,
        target: PcmTarget,
        to_f64: impl Fn(S) -> f64,
    ) {
        let scale = (1_u64 << (target.valid_bits() - 1)) as f64;
        let max_val = scale - 1.0;
        let shift = u32::from(target.alignment_shift());
        let dither = self.dither;
        let mut random = self.random;
        let mut last_g = 0.0_f64;
        let frame_count = dst.len() / (N * channels);
        for (dst_frame, src_frame) in dst
            .chunks_exact_mut(channels * N)
            .zip(src.chunks_exact(channels))
        {
            let gain = self.ramp.next();
            last_g = f64::from(gain);
            let add_noise = dither && gain != 0.0;
            for (word, &s) in dst_frame.as_chunks_mut::<N>().0.iter_mut().zip(src_frame) {
                let noise = if add_noise {
                    next_tpdf(&mut random)
                } else {
                    0.0
                };
                let scaled = (to_f64(s) * last_g).clamp(-1.0, 1.0) * scale + noise;
                let int = scaled.round().clamp(-scale, max_val) as i32;
                encode_int_word::<N>(word, int, shift);
            }
        }
        self.random = random;
        self.save_last_frame(src, frame_count, channels, last_g, to_f64);
    }

    fn save_last_frame<S: Copy>(
        &mut self,
        src: &[S],
        frame_count: usize,
        channels: usize,
        last_g: f64,
        to_f64: impl Fn(S) -> f64,
    ) {
        let start = (frame_count - 1) * channels;
        for (slot, &s) in self.last_frame[..self.last_channels]
            .iter_mut()
            .zip(&src[start..start + self.last_channels])
        {
            *slot = to_f64(s) * last_g;
        }
    }

    /// A bounded discontinuity tail begins at the last submitted instantaneous
    /// sample and reaches zero. It is synthetic and never accepted source audio.
    pub fn fade_to_silence(&mut self, dst: &mut [u8], channels: usize, target: PcmTarget) {
        if self.silent() || channels == 0 {
            dst.fill(0);
            return;
        }
        assert!(channels <= MAX_TRACKED_CHANNELS);
        let last = if self.last_channels == channels {
            self.last_frame
        } else {
            [0.0; MAX_TRACKED_CHANNELS]
        };
        let bps = target.bytes_per_sample();
        let frames = dst.len() / (bps * channels);
        let denom = frames.saturating_sub(1).max(1) as f64;
        if target == PcmTarget::F32Le {
            for (frame_idx, frame) in dst.chunks_exact_mut(channels * 4).enumerate() {
                let env = 1.0 - frame_idx as f64 / denom;
                for (ch, word) in frame.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    *word = ((last[ch] * env) as f32).to_le_bytes();
                }
            }
            return;
        }
        let scale = (1_u64 << (target.valid_bits() - 1)) as f64;
        let max_val = scale - 1.0;
        let shift = u32::from(target.alignment_shift());
        let mut random = self.random;
        for (frame_idx, frame) in dst.chunks_exact_mut(channels * bps).enumerate() {
            let env = 1.0 - frame_idx as f64 / denom;
            let add_noise = self.dither && env > 0.0;
            for (ch, word) in frame.chunks_exact_mut(bps).enumerate() {
                let noise = if add_noise {
                    next_tpdf(&mut random)
                } else {
                    0.0
                };
                let int = ((last[ch] * env).clamp(-1.0, 1.0) * scale + noise)
                    .round()
                    .clamp(-scale, max_val) as i32;
                let aligned = int.wrapping_shl(shift).to_le_bytes();
                word.copy_from_slice(&aligned[..bps]);
            }
        }
        self.random = random;
    }
}

#[cfg(test)]
#[path = "processing_tests.rs"]
mod tests;
