use super::{AudioFrames, AudioSink, SinkMeasurement, load_volume};
use crate::player::blocks::BlockHeader;
use crate::player::control::ControlSignal;
use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32};

const MAX_INPUT: usize = 512;
const SINC_LEN: usize = 256;

/// One bandlimited f64 conversion stage. Exact streams never construct this wrapper.
pub(super) struct ConvertedSink {
    sink: Box<dyn AudioSink>,
    resampler: SincFixedIn<f64>,
    input: Vec<Vec<f64>>,
    output: Vec<Vec<f64>>,
    interleaved: Vec<f32>,
    filled: usize,
    output_frames: usize,
    output_offset: usize,
    source_frames: u64,
    input_rate: u32,
    output_rate: u32,
    channels: usize,
    generated: u64,
    draining: bool,
    gain: Arc<AtomicU32>,
    gain_attached: bool,
    chunk: usize,
    lookahead: u64,
}

impl ConvertedSink {
    pub fn wrap(
        sink: Box<dyn AudioSink>,
        input_rate: u32,
        output_rate: u32,
        channels: u16,
    ) -> Result<Box<dyn AudioSink>, String> {
        let channels = usize::from(channels);
        if input_rate == 0 || output_rate == 0 || channels == 0 {
            return Err("Converter requires nonzero rates and channels.".into());
        }
        let period = sink.measurement().period_frames;
        let chunk = if period == 0 {
            MAX_INPUT
        } else {
            u64::from(period)
                .saturating_mul(u64::from(input_rate))
                .div_ceil(u64::from(output_rate))
                .clamp(1, MAX_INPUT as u64) as usize
        };
        let resampler = SincFixedIn::<f64>::new(
            f64::from(output_rate) / f64::from(input_rate),
            1.0,
            SincInterpolationParameters {
                sinc_len: SINC_LEN,
                f_cutoff: 0.95,
                interpolation: SincInterpolationType::Cubic,
                oversampling_factor: 256,
                window: WindowFunction::BlackmanHarris2,
            },
            chunk,
            channels,
        )
        .map_err(|e| e.to_string())?;
        let capacity = resampler.output_frames_max();
        // rubato 0.15 also retains the cubic interpolation neighborhood:
        // end_idx = chunk - (sinc_len + 1) - ceil(input/output). Report that
        // complete intrinsic bound, not only its nominal half-filter delay.
        let lookahead_source =
            SINC_LEN as u64 / 2 + 1 + u64::from(input_rate).div_ceil(u64::from(output_rate));
        let lookahead = (lookahead_source * u64::from(output_rate)).div_ceil(u64::from(input_rate));
        Ok(Box::new(Self {
            sink,
            input: vec![vec![0.0; chunk]; channels],
            output: vec![vec![0.0; capacity]; channels],
            interleaved: vec![0.0; capacity * channels],
            resampler,
            filled: 0,
            output_frames: 0,
            output_offset: 0,
            source_frames: 0,
            input_rate,
            output_rate,
            channels,
            generated: 0,
            draining: false,
            gain: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            gain_attached: false,
            chunk,
            lookahead,
        }))
    }

    fn expected_frames(&self) -> u64 {
        self.source_frames
            .saturating_mul(u64::from(self.output_rate))
            / u64::from(self.input_rate)
    }

    fn convert(&mut self) -> Result<(), String> {
        let (_, output) = self
            .resampler
            .process_into_buffer(&self.input, &mut self.output, None)
            .map_err(|e| e.to_string())?;
        // rubato 0.15 SincFixedIn starts its interpolation cursor at -sinc_len/2.
        // Its first returned sample already corresponds to the source origin;
        // output_delay() describes buffered lookahead, not leading zero samples.
        // Removing it here would discard real source frames (impulse regression).
        let content = output.min(self.expected_frames().saturating_sub(self.generated) as usize);
        for frame in 0..content {
            for channel in 0..self.channels {
                self.interleaved[frame * self.channels + channel] =
                    self.output[channel][frame] as f32;
            }
        }
        self.filled = 0;
        self.generated += content as u64;
        self.output_frames = content;
        self.output_offset = 0;
        Ok(())
    }

    fn flush_output(&mut self, gain: &AtomicU32, cancel: &AtomicBool) -> Result<bool, String> {
        if self.output_offset == self.output_frames {
            return Ok(true);
        }
        let samples = &self.interleaved
            [self.output_offset * self.channels..self.output_frames * self.channels];
        let count = self
            .sink
            .write(AudioFrames::F32 { samples }, gain, cancel)?;
        self.output_offset += count;
        Ok(self.output_offset == self.output_frames)
    }
}

impl AudioSink for ConvertedSink {
    fn attach_control(&mut self, control: Arc<ControlSignal>) {
        self.sink.attach_control(control);
    }
    fn attach_gain(&mut self, gain: Arc<AtomicU32>) {
        self.sink.attach_gain(gain.clone());
        self.gain = gain;
        self.gain_attached = true;
    }
    fn set_context(&mut self, header: BlockHeader) {
        self.sink.set_context(header);
    }
    fn measurement(&self) -> SinkMeasurement {
        let native = self.sink.measurement();
        let submitted = self.expected_frames();
        SinkMeasurement {
            submitted_frames: submitted,
            downstream_queue_frames: native
                .downstream_queue_frames
                .map(|q| q + submitted.saturating_sub(native.submitted_frames)),
            // Lookahead/pending input is already included in the queue above.
            converter_delay_frames: 0,
            // These diagnostics describe intrinsic filter history and transfer
            // granularity. Both are already included in the queue above.
            converter_lookahead_frames: self.lookahead,
            converter_block_frames: (self.chunk as u64 * u64::from(self.output_rate))
                .div_ceil(u64::from(self.input_rate)) as u32,
            ..native
        }
    }
    fn write(
        &mut self,
        frames: AudioFrames<'_>,
        gain: &AtomicU32,
        cancel: &AtomicBool,
    ) -> Result<usize, String> {
        let total = frames.frame_count(self.channels);
        if self.draining {
            return Err("Cannot append PCM after converter EOF; flush before reuse.".into());
        }
        if !self.gain_attached {
            self.gain.store(
                load_volume(gain).to_bits(),
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        let mut accepted = 0;
        while accepted < total && !cancel.load(std::sync::atomic::Ordering::Acquire) {
            if !self.flush_output(gain, cancel)? {
                break;
            }
            let count = (self.chunk - self.filled).min(total - accepted);
            for channel in 0..self.channels {
                for offset in 0..count {
                    let index = (accepted + offset) * self.channels + channel;
                    self.input[channel][self.filled + offset] = match frames {
                        AudioFrames::I32 {
                            samples,
                            bits_per_sample,
                        } => {
                            f64::from(samples[index])
                                / (1_u64 << bits_per_sample.saturating_sub(1).min(31)) as f64
                        }
                        AudioFrames::F32 { samples } => f64::from(samples[index]),
                    };
                }
            }
            self.filled += count;
            accepted += count;
            self.source_frames += count as u64;
            if self.filled == self.chunk {
                self.convert()?;
            }
        }
        Ok(accepted)
    }
    fn pause(&mut self) -> Result<(), String> {
        self.sink.pause()
    }
    fn close(&mut self) -> Result<(), String> {
        self.sink.close()
    }
    fn fade_out(&mut self) -> Result<(), String> {
        self.sink.fade_out()
    }
    fn resume(&mut self) -> Result<(), String> {
        self.sink.resume()
    }
    fn flush(&mut self) -> Result<(), String> {
        self.resampler.reset();
        self.filled = 0;
        self.output_frames = 0;
        self.output_offset = 0;
        self.source_frames = 0;
        self.draining = false;
        self.generated = 0;
        self.sink.flush()
    }
    fn drain(&mut self, cancel: &AtomicBool) -> Result<(), String> {
        self.draining = true;
        let gain = self.gain.clone();
        if !self.flush_output(&gain, cancel)? {
            return Ok(());
        }
        while self.generated < self.expected_frames()
            && !cancel.load(std::sync::atomic::Ordering::Acquire)
        {
            for channel in &mut self.input {
                channel[self.filled..].fill(0.0);
            }
            self.convert()?;
            // The final partial block is consumed once. Further iterations supply only
            // zeros until all delayed content, but no padded program frames, is emitted.
            for channel in &mut self.input {
                channel.fill(0.0);
            }
            if !self.flush_output(&gain, cancel)? {
                return Ok(());
            }
        }
        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(());
        }
        self.sink.drain(cancel)
    }
}

#[cfg(test)]
#[path = "conversion_tests.rs"]
mod tests;
