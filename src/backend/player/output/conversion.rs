use super::{AudioFrames, AudioSink, SinkMeasurement, load_volume};
use crate::player::blocks::BlockHeader;
use crate::player::control::ControlSignal;
use rubato::{Resampler, SincFixedIn};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

mod dsp;
use dsp::{
    adaptive_chunk, build_resampler, compute_lookahead, deinterleave_into, interleave_f64_to_f32,
};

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
        let chunk = adaptive_chunk(sink.measurement().period_frames, input_rate, output_rate);
        let resampler = build_resampler(input_rate, output_rate, chunk, channels)?;
        let capacity = resampler.output_frames_max();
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
            lookahead: compute_lookahead(input_rate, output_rate),
        }))
    }

    fn expected_frames(&self) -> u64 {
        (u128::from(self.source_frames) * u128::from(self.output_rate)
            / u128::from(self.input_rate))
        .min(u128::from(u64::MAX)) as u64
    }

    fn convert(&mut self) -> Result<(), String> {
        let (_, output) = self
            .resampler
            .process_into_buffer(&self.input, &mut self.output, None)
            .map_err(|e| e.to_string())?;
        // rubato 0.15 SincFixedIn starts its interpolation cursor at -sinc_len/2.
        // Its first returned sample already corresponds to the source origin;
        // output_delay() describes buffered lookahead, not leading zero samples.
        let content = output.min(self.expected_frames().saturating_sub(self.generated) as usize);
        interleave_f64_to_f32(&self.output, &mut self.interleaved, content, self.channels);
        self.filled = 0;
        self.generated += content as u64;
        self.output_frames = content;
        self.output_offset = 0;
        Ok(())
    }

    fn stage_input(&mut self, frames: AudioFrames<'_>, accepted: usize, count: usize) {
        let ch = self.channels;
        let start = accepted * ch;
        let end = (accepted + count) * ch;
        match frames {
            AudioFrames::I32 {
                samples,
                bits_per_sample,
            } => {
                let inv = 1.0_f64 / (1_u64 << bits_per_sample.saturating_sub(1).min(31)) as f64;
                deinterleave_into(
                    &samples[start..end],
                    &mut self.input,
                    self.filled,
                    count,
                    ch,
                    |s| f64::from(s) * inv,
                );
            }
            AudioFrames::F32 { samples } => {
                deinterleave_into(
                    &samples[start..end],
                    &mut self.input,
                    self.filled,
                    count,
                    ch,
                    f64::from,
                );
            }
        }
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

    fn flush_all(&mut self, gain: &AtomicU32, cancel: &AtomicBool) -> Result<bool, String> {
        let mut zero_writes = 0_u32;
        while self.output_offset < self.output_frames {
            if cancel.load(Ordering::Acquire) {
                return Ok(false);
            }
            let before = self.output_offset;
            if self.flush_output(gain, cancel)? {
                break;
            }
            if self.output_offset == before {
                zero_writes += 1;
                if zero_writes > 2_000 {
                    return Err("Downstream audio sink stalled while draining converter.".into());
                }
                std::thread::yield_now();
            } else {
                zero_writes = 0;
            }
        }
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
            converter_delay_frames: 0,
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
            self.gain
                .store(load_volume(gain).to_bits(), Ordering::Relaxed);
        }
        let mut accepted = 0;
        while accepted < total && !cancel.load(Ordering::Acquire) {
            if !self.flush_output(gain, cancel)? {
                break;
            }
            let count = (self.chunk - self.filled).min(total - accepted);
            self.stage_input(frames, accepted, count);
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
        if !self.flush_all(&gain, cancel)? {
            return Ok(());
        }
        while self.generated < self.expected_frames() && !cancel.load(Ordering::Acquire) {
            for channel in &mut self.input {
                channel[self.filled..].fill(0.0);
            }
            self.convert()?;
            // The final partial block is consumed once. Further iterations supply only
            // zeros until all delayed content, but no padded program frames, is emitted.
            for channel in &mut self.input {
                channel.fill(0.0);
            }
            if !self.flush_all(&gain, cancel)? {
                return Ok(());
            }
        }
        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        self.sink.drain(cancel)
    }
}

#[cfg(test)]
#[path = "conversion_tests.rs"]
mod tests;
