use super::callback::CallbackState;
use super::lease::HogGuard;
use super::{GLOBAL, addr, ca, cat, get_prop};
use crate::player::control::ControlSignal;
use crate::player::output::{
    AudioFrames, AudioSink, GainPolicy, PcmTarget, SinkMeasurement, int_sample_to_f32, load_volume,
    write_pcm_bytes,
};
use objc2_audio_toolbox as at;
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub(super) struct CoreAudioSink {
    unit: at::AudioUnit,
    dev: ca::AudioObjectID,
    pub context: *mut CallbackState,
    pub hog: Option<HogGuard>,
    pub client_format: cat::AudioStreamBasicDescription,
    pub client_layout_verified: bool,
    target: PcmTarget,
    preserve: bool,
    staging: Vec<u8>,
    pub initialized: bool,
    pub running: bool,
    closed: bool,
    pub(super) callbacks_stopped: Arc<AtomicBool>,
}
unsafe impl Send for CoreAudioSink {}
impl CoreAudioSink {
    pub(super) fn empty(
        unit: at::AudioUnit,
        dev: ca::AudioObjectID,
        client_format: cat::AudioStreamBasicDescription,
        target: PcmTarget,
        preserve: bool,
    ) -> Self {
        Self {
            unit,
            dev,
            context: null_mut(),
            hog: None,
            client_format,
            client_layout_verified: false,
            target,
            preserve,
            staging: Vec::new(),
            initialized: false,
            running: false,
            closed: false,
            callbacks_stopped: Arc::new(AtomicBool::new(true)),
        }
    }
    pub(super) fn install_state(&mut self, state: CallbackState) {
        self.staging = vec![0; state.period as usize * state.ring.stride];
        self.context = Box::into_raw(Box::new(state));
    }
    fn wait(&self, cancel: &AtomicBool) -> Result<bool, String> {
        let state = unsafe { &*self.context };
        let control = state
            .control
            .as_ref()
            .ok_or("CoreAudio readiness control is not attached")?;
        let mut descriptors = [libc::pollfd {
            fd: control.readiness_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        if !cancel.load(Ordering::Acquire) {
            unsafe {
                libc::poll(descriptors.as_mut_ptr(), 1, 1000);
            }
        }
        control.consume_readiness();
        Ok(!cancel.load(Ordering::Acquire))
    }
    fn validate(&self) -> Result<(), String> {
        if let Some(hog) = &self.hog {
            hog.verify_current()?;
        }
        let alive: u32 = get_prop(
            self.dev,
            addr(ca::kAudioDevicePropertyDeviceIsAlive, GLOBAL),
        )?;
        if alive == 0 || unsafe { &*self.context }.fault.load(Ordering::Acquire) {
            return Err("CoreAudio device lost or callback format changed".into());
        }
        if self.hog.is_some() {
            let rate: f64 = get_prop(
                self.dev,
                addr(ca::kAudioDevicePropertyNominalSampleRate, GLOBAL),
            )?;
            if (rate - self.client_format.mSampleRate).abs() > 0.5 {
                return Err("CoreAudio exclusive nominal rate changed".into());
            }
        }
        Ok(())
    }
}

impl AudioSink for CoreAudioSink {
    fn attach_control(&mut self, control: Arc<ControlSignal>) {
        assert!(!self.running);
        unsafe { &mut *self.context }.control = Some(control);
    }
    fn attach_gain(&mut self, gain: Arc<AtomicU32>) {
        assert!(!self.running);
        unsafe { &mut *self.context }.gain = gain;
    }
    fn measurement(&self) -> SinkMeasurement {
        let state = unsafe { &*self.context };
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
        let state = unsafe { &*self.context };
        let count = frames
            .frame_count(state.channels)
            .min(state.period as usize);
        let bytes = count * state.ring.stride;
        if self.preserve {
            write_pcm_bytes(
                &mut self.staging[..bytes],
                frames,
                0,
                count,
                state.channels,
                self.target,
                GainPolicy::Preserve.with_target(volume),
            );
        } else {
            for (index, word) in self.staging[..bytes].chunks_exact_mut(4).enumerate() {
                let sample = match frames {
                    AudioFrames::F32 { samples } => samples[index],
                    AudioFrames::I32 {
                        samples,
                        bits_per_sample,
                    } => int_sample_to_f32(samples[index], bits_per_sample),
                };
                word.copy_from_slice(&sample.to_le_bytes());
            }
        }
        let mut offset = 0;
        while offset < bytes && !cancel.load(Ordering::Acquire) {
            let written = state.ring.transfer(&mut self.staging[offset..bytes], true);
            offset += written;
            state
                .submitted
                .fetch_add((written / state.ring.stride) as u64, Ordering::Release);
            if written > 0 {
                state.active.store(true, Ordering::Release);
                if !self.running {
                    // Start can partially activate callbacks even when it fails.
                    self.callbacks_stopped.store(false, Ordering::Release);
                    let status = unsafe { at::AudioOutputUnitStart(self.unit) };
                    if status != 0 {
                        return Err(format!("CoreAudio resume start OSStatus {status}"));
                    }
                    self.running = true;
                }
            } else if !self.wait(cancel)? {
                break;
            }
        }
        Ok(offset / state.ring.stride)
    }
    fn pause(&mut self) -> Result<(), String> {
        if self.running || !self.callbacks_stopped.load(Ordering::Acquire) {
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
        if !self.running {
            self.callbacks_stopped.store(false, Ordering::Release);
            let status = unsafe { at::AudioOutputUnitStart(self.unit) };
            if status != 0 {
                return Err(format!("CoreAudio start OSStatus {status}"));
            }
            self.running = true;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<(), String> {
        self.pause()?;
        let state = unsafe { &mut *self.context };
        state.ring.clear();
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
        let state = unsafe { &*self.context };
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
            unsafe {
                libc::poll(descriptors.as_mut_ptr(), 1, 10);
            }
            control.consume_readiness();
        }
        Ok(())
    }
    fn drain(&mut self, cancel: &AtomicBool) -> Result<(), String> {
        unsafe { &*self.context }
            .active
            .store(false, Ordering::Release);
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
        if self.initialized {
            let status = unsafe { at::AudioUnitUninitialize(self.unit) };
            if status != 0 {
                return Err(format!("CoreAudio uninitialize OSStatus {status}"));
            }
            self.initialized = false;
        }
        let status = unsafe { at::AudioComponentInstanceDispose(self.unit) };
        if status != 0 {
            return Err(format!("CoreAudio dispose OSStatus {status}"));
        }
        self.closed = true;
        self.callbacks_stopped.store(true, Ordering::Release);
        // No callback can reference the ring/gain/control after successful disposal.
        if !self.context.is_null() {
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
            if !self.closed {
                if let Some(hog) = self.hog.take() {
                    std::mem::forget(hog);
                }
            }
        }
    }
}
