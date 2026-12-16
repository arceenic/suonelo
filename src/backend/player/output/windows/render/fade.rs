use super::{RenderBuffer, SinkMode, WasapiSink};
use std::time::{Duration, Instant};

impl WasapiSink {
    pub(super) fn fade_before_flush(&mut self) -> Result<(), String> {
        if self.preserve || !self.running {
            return Ok(());
        }
        let epoch = self.control.as_ref().map(|c| c.epoch());
        if self.hw_volume.is_some() {
            return self.fade_hw_volume(epoch);
        }
        self.processor
            .fade_to_silence(&mut self.fade, usize::from(self.channels), self.target);
        let stride = self.target.bytes_per_sample() * usize::from(self.channels);
        let total = self.fade.len() / stride;
        let buffer_ms =
            (u128::from(self.buffer_frames) * 3_000 / u128::from(self.sample_rate.max(1))) as u64;
        let deadline = Instant::now() + Duration::from_millis(buffer_ms.max(100));
        let last_submit = self.write_fade_tail(stride, total, epoch, deadline)?;
        if let Some((start_pos, fade_frames)) = last_submit {
            self.wait_fade_completion(start_pos, fade_frames, epoch, deadline)?;
        }
        Ok(())
    }

    fn fade_hw_volume(&mut self, epoch: Option<u64>) -> Result<(), String> {
        let Some(volume) = &self.hw_volume else {
            return Ok(());
        };
        // SAFETY: `volume` is a valid `ISimpleAudioVolume` COM interface.
        let initial = unsafe { volume.GetMasterVolume() }.map_err(|e| e.to_string())?;
        self.last_hw_gain_bits = None;
        for step in 1..=5 {
            if self.control.as_ref().map(|c| c.epoch()) != epoch {
                return Ok(());
            }
            // SAFETY: `volume` is valid and the scaled level remains in [0.0, 1.0].
            unsafe {
                volume.SetMasterVolume(initial * (1.0 - step as f32 / 5.0), std::ptr::null())
            }
            .map_err(|e| e.to_string())?;
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    fn write_fade_tail(
        &mut self,
        stride: usize,
        total: usize,
        epoch: Option<u64>,
        deadline: Instant,
    ) -> Result<Option<(Option<u64>, u64)>, String> {
        let event_mode = matches!(self.mode, SinkMode::ExclusiveEvent { .. });
        let mut offset = 0_usize;
        let mut last_submit = None;
        while offset < total {
            if self.control.as_ref().map(|c| c.epoch()) != epoch {
                return Ok(None);
            }
            if Instant::now() >= deadline {
                return Err("WASAPI processed fade-out timed out".into());
            }
            // SAFETY: `self.client` is an active initialized `IAudioClient`.
            let padding = unsafe { self.client.GetCurrentPadding() }.map_err(|e| e.to_string())?;
            let available = self.buffer_frames.saturating_sub(padding) as usize;
            let need = if event_mode {
                self.buffer_frames as usize
            } else {
                1
            };
            if available < need {
                self.fade_wait();
                continue;
            }
            if event_mode
                && self.clock_position().is_some_and(|p| {
                    self.timeline.presented(p)
                        < self.submitted.saturating_sub(self.staged_frames as u64)
                })
            {
                self.fade_wait();
                continue;
            }
            let take = (total - offset).min(available);
            let submit = if event_mode {
                self.buffer_frames as usize
            } else {
                take
            };
            let start_pos = self.clock_position();
            let mut buffer = RenderBuffer::acquire(&self.render, submit as u32, stride)?;
            let output = buffer.slice_mut();
            output[..take * stride]
                .copy_from_slice(&self.fade[offset * stride..(offset + take) * stride]);
            output[take * stride..].fill(0);
            buffer.release()?;
            last_submit = Some((start_pos, u64::from(padding).saturating_add(submit as u64)));
            offset += take;
        }
        Ok(last_submit)
    }

    fn wait_fade_completion(
        &self,
        start_pos: Option<u64>,
        fade_frames: u64,
        epoch: Option<u64>,
        deadline: Instant,
    ) -> Result<(), String> {
        let end = start_pos.map(|p| p.saturating_add(fade_frames));
        while Instant::now() < deadline && self.control.as_ref().map(|c| c.epoch()) == epoch {
            if end
                .zip(self.clock_position())
                .is_some_and(|(end, now)| now >= end)
            {
                return Ok(());
            }
            // SAFETY: `self.client` is an initialized `IAudioClient`.
            if end.is_none() && unsafe { self.client.GetCurrentPadding() }.is_ok_and(|n| n == 0) {
                return Ok(());
            }
            self.fade_wait();
        }
        if self.control.as_ref().map(|c| c.epoch()) != epoch {
            Ok(())
        } else {
            Err("WASAPI processed fade presentation timed out".into())
        }
    }
}
