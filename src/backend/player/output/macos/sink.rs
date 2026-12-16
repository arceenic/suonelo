use super::render::CoreAudioSink;
use crate::player::control::ControlSignal;
use crate::player::output::{AudioFrames, AudioSink, SinkMeasurement};
use objc2_audio_toolbox as at;
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

impl AudioSink for CoreAudioSink {
    fn attach_control(&mut self, control: Arc<ControlSignal>) {
        assert!(!self.running);
        assert!(!self.context.is_null());
        // SAFETY: `self.running` is false and `self.context` is exclusively owned while stopped.
        unsafe { &mut *self.context }.control = Some(control);
    }

    fn attach_gain(&mut self, gain: Arc<AtomicU32>) {
        assert!(!self.running);
        assert!(!self.context.is_null());
        // SAFETY: `self.running` is false and `self.context` is exclusively owned while stopped.
        unsafe { &mut *self.context }.gain = gain;
    }

    fn measurement(&self) -> SinkMeasurement {
        let Ok(state) = self.state() else {
            return SinkMeasurement {
                submitted_frames: 0,
                downstream_queue_frames: Some(0),
                device_position_frames: Some(0),
                period_frames: 0,
                converter_delay_frames: 0,
                converter_lookahead_frames: 0,
                converter_block_frames: 0,
                underruns: 0,
                low_watermark_frames: 0,
                high_watermark_frames: 0,
            };
        };
        let submitted = state.submitted.load(Ordering::Acquire);
        SinkMeasurement {
            submitted_frames: submitted,
            downstream_queue_frames: (!state.fault.load(Ordering::Acquire))
                .then(|| submitted.saturating_sub(state.presented.load(Ordering::Acquire))),
            device_position_frames: Some(state.device_position.load(Ordering::Acquire)),
            period_frames: state.period,
            converter_delay_frames: 0,
            converter_lookahead_frames: 0,
            converter_block_frames: 0,
            underruns: state.underruns.load(Ordering::Relaxed),
            low_watermark_frames: state.period,
            high_watermark_frames: state.period * 2,
        }
    }

    fn write(
        &mut self,
        frames: AudioFrames<'_>,
        volume: &AtomicU32,
        cancel: &AtomicBool,
    ) -> Result<usize, String> {
        self.validate()?;
        let (channels, period, stride) = {
            let state = self.state()?;
            (state.channels, state.period as usize, state.ring_stride)
        };
        let count = frames.frame_count(channels).min(period);
        let bytes = count * stride;
        self.stage_samples(frames, count, channels, bytes, volume);
        let mut offset = 0;
        while offset < bytes && !cancel.load(Ordering::Acquire) {
            let written = self
                .ring_tx
                .as_mut()
                .ok_or("CoreAudio ring producer is not attached")?
                .write(&self.staging[offset..bytes]);
            offset += written;
            self.state()?
                .submitted
                .fetch_add((written / stride) as u64, Ordering::Release);
            if written > 0 {
                self.state()?.active.store(true, Ordering::Release);
                self.start_if_stopped()?;
            } else if !self.wait(cancel)? {
                break;
            }
        }
        Ok(offset / stride)
    }

    fn pause(&mut self) -> Result<(), String> {
        if self.running || !self.callbacks_stopped.load(Ordering::Acquire) {
            // SAFETY: `self.unit` is an initialized AudioUnit that may currently be running.
            let status = unsafe { at::AudioOutputUnitStop(self.unit) };
            if status != 0 {
                return Err(format!("CoreAudio stop OSStatus {status}"));
            }
            self.running = false;
            self.callbacks_stopped.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn resume(&mut self) -> Result<(), String> {
        self.start_if_stopped()
    }

    fn flush(&mut self) -> Result<(), String> {
        self.pause()?;
        if self.context.is_null() {
            return Err("CoreAudio callback state is not attached".into());
        }
        // SAFETY: `self.pause()` stopped callbacks (`callbacks_stopped == true`), so the owner holds
        // exclusive mutable access to `consumer`, `timeline`, and `processor`.
        let state = unsafe { &mut *self.context };
        state.consumer.get_mut().clear();
        state.submitted.store(0, Ordering::Release);
        state.presented.store(0, Ordering::Release);
        state.device_position.store(0, Ordering::Release);
        state.active.store(false, Ordering::Release);
        state.fade_out.store(false, Ordering::Release);
        state.faded_at.store(u64::MAX, Ordering::Release);
        state.timeline.get_mut().reset();
        if !self.preserve {
            state.processor.get_mut().discontinuity();
        }
        Ok(())
    }

    fn fade_out(&mut self) -> Result<(), String> {
        if self.preserve || !self.running {
            return Ok(());
        }
        let state = self.state()?;
        let control = state
            .control
            .as_ref()
            .ok_or("CoreAudio control is not attached")?;
        let epoch = control.epoch();
        state.faded_at.store(u64::MAX, Ordering::Release);
        state.fade_out.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_millis(100);
        let mut descriptors = [libc::pollfd {
            fd: control.readiness_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        while state.device_position.load(Ordering::Acquire) < state.faded_at.load(Ordering::Acquire)
        {
            if control.epoch() != epoch {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("CoreAudio processed fade-out timed out".into());
            }
            // SAFETY: `descriptors` is a valid 1-element stack `pollfd` array for `libc::poll`.
            unsafe {
                libc::poll(descriptors.as_mut_ptr(), 1, 10);
            }
            control.consume_readiness();
        }
        Ok(())
    }

    fn drain(&mut self, cancel: &AtomicBool) -> Result<(), String> {
        self.state()?.active.store(false, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.measurement().downstream_queue_frames != Some(0)
            && !cancel.load(Ordering::Acquire)
        {
            self.validate()?;
            if Instant::now() >= deadline {
                return Err("CoreAudio drain timed out".into());
            }
            if !self.wait(cancel)? {
                break;
            }
        }
        Ok(())
    }

    fn close(&mut self) -> Result<(), String> {
        if self.closed {
            return Ok(());
        }
        self.pause()?;
        self.listeners.unregister();
        if self.initialized {
            // SAFETY: `self.unit` is initialized and paused before uninitialization.
            let status = unsafe { at::AudioUnitUninitialize(self.unit) };
            if status != 0 {
                return Err(format!("CoreAudio uninitialize OSStatus {status}"));
            }
            self.initialized = false;
        }
        // SAFETY: `self.unit` is uninitialized and exclusively owned by `self`.
        let status = unsafe { at::AudioComponentInstanceDispose(self.unit) };
        if status != 0 {
            return Err(format!("CoreAudio dispose OSStatus {status}"));
        }
        self.closed = true;
        self.callbacks_stopped.store(true, Ordering::Release);
        // No callback can reference the ring/gain/control after successful disposal.
        if !self.context.is_null() {
            // SAFETY: `self.context` was created via `Box::into_raw` and AudioUnit disposal succeeded.
            unsafe {
                drop(Box::from_raw(self.context));
            }
            self.context = null_mut();
        }
        if let Some(hog) = &mut self.hog {
            hog.release()?;
        }
        Ok(())
    }
}

impl Drop for CoreAudioSink {
    fn drop(&mut self) {
        if let Err(error) = self.close() {
            eprintln!("CoreAudio close: {error}");
            // If the driver cannot stop/dispose callbacks, retain their context
            // and ownership guard rather than restoring beneath a live callback.
            if !self.closed
                && let Some(hog) = self.hog.take()
            {
                std::mem::forget(hog);
            }
        }
    }
}
