use super::{SinkMode, WasapiSink};
use std::time::{Duration, Instant};

impl WasapiSink {
    pub(super) fn fade_before_flush(&mut self) -> Result<(), String> {
        if self.preserve || !self.running {
            return Ok(());
        }
        let epoch = self.control.as_ref().map(|c| c.epoch());
        let superseded = |sink: &Self| sink.control.as_ref().map(|c| c.epoch()) != epoch;
        if let Some(volume) = &self.hw_volume {
            let initial = unsafe { volume.GetMasterVolume() }.map_err(|e| e.to_string())?;
            for step in 1..=5 {
                if superseded(self) {
                    return Ok(());
                }
                unsafe {
                    volume.SetMasterVolume(initial * (1.0 - step as f32 / 5.0), std::ptr::null())
                }
                .map_err(|e| e.to_string())?;
                std::thread::sleep(Duration::from_millis(1));
            }
            return Ok(());
        }
        self.processor
            .fade_to_silence(&mut self.fade, usize::from(self.channels), self.target);
        let stride = self.target.bytes_per_sample() * usize::from(self.channels);
        let total = self.fade.len() / stride;
        let mut offset = 0;
        let deadline = Instant::now() + Duration::from_millis(100);
        while offset < total {
            if superseded(self) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("WASAPI processed fade-out timed out".into());
            }
            let padding = unsafe { self.client.GetCurrentPadding() }.map_err(|e| e.to_string())?;
            let available = self.buffer_frames.saturating_sub(padding) as usize;
            if available == 0 {
                self.fade_wait();
                continue;
            }
            let event_mode = matches!(self.mode, SinkMode::ExclusiveEvent { .. });
            let take = (total - offset).min(available);
            let submit = if event_mode {
                self.buffer_frames as usize
            } else {
                take
            };
            if event_mode
                && self.clock_position().is_some_and(|p| {
                    self.timeline.presented(p)
                        < self.submitted.saturating_sub(self.staged_frames as u64)
                })
            {
                self.fade_wait();
                continue;
            }
            let ptr = unsafe { self.render.GetBuffer(submit as u32) }.map_err(|e| e.to_string())?;
            let output = unsafe { std::slice::from_raw_parts_mut(ptr, submit * stride) };
            output[..take * stride]
                .copy_from_slice(&self.fade[offset * stride..(offset + take) * stride]);
            output[take * stride..].fill(0);
            unsafe { self.render.ReleaseBuffer(submit as u32, 0) }.map_err(|e| e.to_string())?;
            offset += take;
        }
        // No synthetic tail is entered in the source-content timeline.
        let end = self
            .clock_position()
            .map(|p| p + u64::from(self.buffer_frames));
        while Instant::now() < deadline && !superseded(self) {
            if end
                .zip(self.clock_position())
                .is_some_and(|(end, now)| now >= end)
            {
                break;
            }
            if end.is_none() && unsafe { self.client.GetCurrentPadding() }.is_ok_and(|n| n == 0) {
                break;
            }
            self.fade_wait();
        }
        if Instant::now() >= deadline && !superseded(self) {
            Err("WASAPI processed fade presentation timed out".into())
        } else {
            Ok(())
        }
    }
}
