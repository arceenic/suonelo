use super::{SinkMode, WasapiSink};
use crate::player::output::{AudioFrames, GainPolicy, write_pcm_bytes};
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
        let starved = if matches!(self.mode, SinkMode::ExclusiveEvent { .. }) {
            self.last_device_end > 0
                && self.clock_position().is_some_and(|position| {
                    position
                        > self
                            .last_device_end
                            .saturating_add(u64::from(self.period_frames))
                })
        } else {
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
        let channels = usize::from(self.channels);
        let total = frames.frame_count(channels);
        let stride = self.target.bytes_per_sample() * channels;
        if let SinkMode::ExclusiveEvent { event } = self.mode {
            return self.write_event(frames, volume, cancel, event);
        }

        let mut accepted = 0;
        while accepted < total && !cancel.load(Ordering::Acquire) {
            let padding = unsafe { self.client.GetCurrentPadding() }.map_err(|e| e.to_string())?;
            // Explicit one/two-period low/high watermarks, bounded by the accepted device buffer.
            let high = self.buffer_frames.min(self.period_frames.saturating_mul(2));
            let available = high.saturating_sub(padding) as usize;
            if available == 0 {
                let event = match self.mode {
                    SinkMode::Shared { event } => Some(event),
                    _ => None,
                };
                if !self.ready(event, cancel)? {
                    break;
                }
                continue;
            }
            let count = available
                .min(total - accepted)
                .min(self.period_frames as usize);
            let pointer =
                unsafe { self.render.GetBuffer(count as u32) }.map_err(|e| e.to_string())?;
            let destination = unsafe { std::slice::from_raw_parts_mut(pointer, count * stride) };
            let slice = match frames {
                AudioFrames::I32 {
                    samples,
                    bits_per_sample,
                } => AudioFrames::I32 {
                    samples: &samples[accepted * channels..],
                    bits_per_sample,
                },
                AudioFrames::F32 { samples } => AudioFrames::F32 {
                    samples: &samples[accepted * channels..],
                },
            };
            self.pack(destination, slice, volume);
            unsafe { self.render.ReleaseBuffer(count as u32, 0) }.map_err(|e| e.to_string())?;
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

        let count = total.min(self.buffer_frames as usize - self.staged_frames);
        let start = self.staged_frames * stride;
        // Stage unity PCM; exact sessions never pass through processing.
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
            for (index, sample) in self.float_staging
                [self.staged_frames * channels..(self.staged_frames + count) * channels]
                .iter_mut()
                .enumerate()
            {
                *sample = match frames {
                    AudioFrames::I32 {
                        samples,
                        bits_per_sample,
                    } => crate::player::output::int_sample_to_f32(samples[index], bits_per_sample),
                    AudioFrames::F32 { samples } => samples[index],
                };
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
