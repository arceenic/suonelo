use super::{SinkMode, WasapiSink};
use crate::player::output::{AudioFrames, GainPolicy, int_sample_to_f32, write_pcm_bytes};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

impl WasapiSink {
    pub(super) fn write_frames(
        &mut self,
        frames: AudioFrames<'_>,
        volume: &AtomicU32,
        cancel: &AtomicBool,
    ) -> Result<usize, String> {
        if cancel.load(Ordering::Acquire) {
            return Ok(0);
        }
        self.apply_session_gain()?;
        self.detect_underrun();
        if let SinkMode::ExclusiveEvent { event } = self.mode {
            return self.write_event(frames, volume, cancel, event);
        }
        self.write_buffered(frames, volume, cancel)
    }

    fn detect_underrun(&mut self) {
        let starved = if matches!(self.mode, SinkMode::ExclusiveEvent { .. }) {
            self.last_device_end > 0
                && self.clock_position().is_some_and(|position| {
                    position
                        > self
                            .last_device_end
                            .saturating_add(u64::from(self.period_frames))
                })
        } else {
            // SAFETY: `self.client` is an active initialized `IAudioClient`.
            unsafe { self.client.GetCurrentPadding() }.is_ok_and(|frames| frames == 0)
        };
        if self.running
            && self.submitted > 0
            && self.silence_tail == 0
            && starved
            && !self.starvation_observed
        {
            self.underruns += 1;
            self.starvation_observed = true;
        }
    }

    fn write_buffered(
        &mut self,
        frames: AudioFrames<'_>,
        volume: &AtomicU32,
        cancel: &AtomicBool,
    ) -> Result<usize, String> {
        let channels = usize::from(self.channels);
        let total = frames.frame_count(channels);
        let stride = self.target.bytes_per_sample() * channels;
        let mut accepted = 0;
        while accepted < total && !cancel.load(Ordering::Acquire) {
            // SAFETY: `self.client` is an initialized `IAudioClient`.
            let padding = unsafe { self.client.GetCurrentPadding() }.map_err(|e| e.to_string())?;
            let high = self.buffer_frames.min(self.period_frames.saturating_mul(2));
            let available = high.saturating_sub(padding) as usize;
            if available == 0 {
                let event = match self.mode {
                    SinkMode::Shared { event } => Some(event),
                    SinkMode::ExclusivePull | SinkMode::ExclusiveEvent { .. } => None,
                };
                if !self.ready(event, cancel)? {
                    break;
                }
                continue;
            }
            let count = available
                .min(total - accepted)
                .min(self.period_frames as usize);
            let slice = slice_frames(frames, accepted * channels);
            self.render_frames(count as u32, stride, slice, volume)?;
            self.record_submission(count as u64, u64::from(padding))?;
            accepted += count;
            self.submitted += count as u64;
            self.start()?;
        }
        Ok(accepted)
    }

    fn write_event(
        &mut self,
        frames: AudioFrames<'_>,
        volume: &AtomicU32,
        cancel: &AtomicBool,
        event: windows::Win32::Foundation::HANDLE,
    ) -> Result<usize, String> {
        let channels = usize::from(self.channels);
        let total = frames.frame_count(channels);
        let stride = self.target.bytes_per_sample() * channels;
        if self.staged_frames == self.buffer_frames as usize {
            if !self.running || self.ready(Some(event), cancel)? {
                self.submit_staging(self.buffer_frames as usize)?;
            } else {
                return Ok(0);
            }
        }
        let count = total.min(self.buffer_frames as usize - self.staged_frames);
        let start = self.staged_frames * stride;
        if self.preserve {
            write_pcm_bytes(
                &mut self.staging[start..start + count * stride],
                frames,
                0,
                count,
                channels,
                self.target,
                GainPolicy::Preserve.with_target(volume),
            );
        } else {
            let dst = &mut self.float_staging
                [self.staged_frames * channels..(self.staged_frames + count) * channels];
            match frames {
                AudioFrames::I32 {
                    samples,
                    bits_per_sample,
                } => {
                    for (slot, &s) in dst.iter_mut().zip(&samples[..count * channels]) {
                        *slot = int_sample_to_f32(s, bits_per_sample);
                    }
                }
                AudioFrames::F32 { samples } => dst.copy_from_slice(&samples[..count * channels]),
            }
        }
        self.staged_frames += count;
        self.submitted += count as u64;
        if self.staged_frames == self.buffer_frames as usize
            && (!self.running || self.ready(Some(event), cancel)?)
        {
            self.submit_staging(self.buffer_frames as usize)?;
        }
        Ok(count)
    }
}

fn slice_frames(frames: AudioFrames<'_>, start_sample: usize) -> AudioFrames<'_> {
    match frames {
        AudioFrames::I32 {
            samples,
            bits_per_sample,
        } => AudioFrames::I32 {
            samples: &samples[start_sample..],
            bits_per_sample,
        },
        AudioFrames::F32 { samples } => AudioFrames::F32 {
            samples: &samples[start_sample..],
        },
    }
}
