use super::packing::encode_integer;
use super::{AudioFrames, PcmTarget};

pub(super) struct GainRamp {
    current: f32,
    target: f32,
    step: f32,
    remaining: u32,
    length: u32,
}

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

/// One final gain/quantization owner. Reserved once at open; no render allocation.
pub(super) struct RenderProcessor {
    ramp: GainRamp,
    scratch: Vec<f64>,
    random: u64,
    dither: bool,
    used: usize,
}

impl RenderProcessor {
    pub fn new(rate: u32, capacity_samples: usize, dither: bool) -> Self {
        Self {
            ramp: GainRamp::new(rate, 1.0),
            scratch: vec![0.0; capacity_samples],
            random: 0x7a9b_1284_eb03_4d21,
            dither,
            used: 0,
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
        let count = dst.len() / target.bytes_per_sample();
        self.used = count;
        self.ramp.target(gain);
        let mut mute_from = usize::MAX;
        for (frame_index, output) in self.scratch[..count].chunks_exact_mut(channels).enumerate() {
            let gain = self.ramp.next();
            if gain == 0.0 {
                mute_from = mute_from.min(frame_index);
            }
            for (channel, sample) in output.iter_mut().enumerate() {
                let index = frame_index * channels + channel;
                *sample = match frames {
                    AudioFrames::I32 {
                        samples,
                        bits_per_sample,
                    } => {
                        f64::from(samples[index])
                            / (1_u64 << bits_per_sample.saturating_sub(1).min(31)) as f64
                    }
                    AudioFrames::F32 { samples } => f64::from(samples[index]),
                } * f64::from(gain);
            }
        }
        if target == PcmTarget::F32Le {
            for (word, sample) in dst
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(&self.scratch[..count])
            {
                word.copy_from_slice(&(*sample as f32).clamp(-1.0, 1.0).to_le_bytes());
            }
            return;
        }
        let bits = target.valid_bits();
        let scale = (1_u64 << (bits - 1)) as f64;
        for (index, word) in dst.chunks_exact_mut(target.bytes_per_sample()).enumerate() {
            let noise = if self.dither && index / channels < mute_from {
                self.uniform() - self.uniform()
            } else {
                0.0
            };
            let integer = (self.scratch[index].clamp(-1.0, 1.0) * scale + noise)
                .round()
                .clamp(-scale, scale - 1.0) as i32;
            encode_integer(word, integer, target);
        }
    }

    /// A bounded discontinuity tail begins at the last submitted instantaneous
    /// sample and reaches zero. It is synthetic and never accepted source audio.
    pub fn fade_to_silence(&mut self, dst: &mut [u8], channels: usize, target: PcmTarget) {
        if self.silent() {
            dst.fill(0);
            return;
        }
        assert!(channels <= 32);
        let mut last = [0.0; 32];
        if self.used >= channels {
            last[..channels].copy_from_slice(&self.scratch[self.used - channels..self.used]);
        }
        let frames = dst.len() / target.bytes_per_sample() / channels;
        let scale = (1_u64 << (target.valid_bits() - 1)) as f64;
        for (index, word) in dst.chunks_exact_mut(target.bytes_per_sample()).enumerate() {
            let frame = index / channels;
            let envelope = 1.0 - frame as f64 / frames.saturating_sub(1).max(1) as f64;
            let sample = last[index % channels] * envelope;
            if target == PcmTarget::F32Le {
                word.copy_from_slice(&(sample as f32).to_le_bytes());
            } else {
                let noise = if self.dither && envelope > 0.0 {
                    self.uniform() - self.uniform()
                } else {
                    0.0
                };
                let integer = (sample.clamp(-1.0, 1.0) * scale + noise)
                    .round()
                    .clamp(-scale, scale - 1.0) as i32;
                encode_integer(word, integer, target);
            }
        }
    }

    fn uniform(&mut self) -> f64 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        (self.random >> 11) as f64 / (1_u64 << 53) as f64
    }
}

#[cfg(test)]
#[path = "processing_tests.rs"]
mod tests;
