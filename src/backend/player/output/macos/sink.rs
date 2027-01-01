use super::callback::{CallbackState, MAX_HAL_CHANNELS, MAX_HAL_FRAME_BYTES, hal_io_proc};
use super::format::PcmFormatDesc;
use super::lease::{HalLease, nominal_sample_rate};
use super::pack::{GainMode, pack_frames_to_interleaved};
use super::watch::PropertyWatch;
use super::{GLOBAL, addr, get_prop};
use crate::player::blocks::ByteRingProducer;
use crate::player::control::ControlSignal;
use crate::player::output::{AudioFrames, AudioSink, SinkMeasurement};
use objc2_core_audio as ca;
use std::ffi::c_void;
use std::ptr::{NonNull, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub(super) struct CoreAudioSinkConfig {
    pub device_id: ca::AudioObjectID,
    pub stream_id: ca::AudioObjectID,
    pub io_format: PcmFormatDesc,
    pub src_channels: u16,
    pub gain_mode: GainMode,
    pub period: u32,
    pub latency: u32,
    pub callbacks_stopped: Arc<AtomicBool>,
    pub session_open: Arc<AtomicBool>,
    pub volume_dirty: Arc<AtomicBool>,
    pub watch_volume: bool,
    pub lease: Option<HalLease>,
}

pub(super) struct CoreAudioSink {
    device_id: ca::AudioObjectID,
    stream_id: ca::AudioObjectID,
    proc_id: ca::AudioDeviceIOProcID,
    io_format: PcmFormatDesc,
    src_channels: usize,
    gain_mode: GainMode,
    shared_expected_rate: f64,
    running: bool,
    closed: bool,
    callbacks_stopped: Arc<AtomicBool>,
    session_open: Arc<AtomicBool>,
    context: *mut CallbackState,
    ring_tx: Option<ByteRingProducer>,
    staging: Vec<u8>,
    listeners: PropertyWatch,
    lease: Option<HalLease>,
}

// SAFETY: `CoreAudioSink` is moved once into `OutputOwner` and exclusively owned on that thread.
// `context` is only accessed mutably when the HAL IOProc is stopped (`callbacks_stopped == true`).
unsafe impl Send for CoreAudioSink {}

/// Core Audio OSStatus codes indicating the target device object no longer exists.
pub(super) fn is_device_gone(status: i32) -> bool {
    status == ca::kAudioHardwareBadObjectError || status == ca::kAudioHardwareBadDeviceError
}

/// Core Audio OSStatus codes indicating an IOProc is already stopped or its device vanished.
pub(super) fn is_device_gone_or_stopped(status: i32) -> bool {
    is_device_gone(status) || status == ca::kAudioHardwareNotRunningError
}

pub(super) fn validate_hal_io_format(io_format: &PcmFormatDesc) -> Result<(), String> {
    let channels = io_format.channels as usize;
    if channels == 0 || channels > MAX_HAL_CHANNELS {
        return Err(format!(
            "Core Audio output channel count {channels} is unsupported (expected 1..={MAX_HAL_CHANNELS})."
        ));
    }
    let sample_bytes = io_format.sample_bytes();
    let bpf = io_format.interleaved_bytes_per_frame();
    if sample_bytes == 0 || bpf == 0 || bpf > MAX_HAL_FRAME_BYTES {
        return Err(format!(
            "Core Audio output frame stride {bpf} bytes ({channels} ch, {sample_bytes} B/sample) exceeds supported bounds (1..={MAX_HAL_FRAME_BYTES})."
        ));
    }
    Ok(())
}

impl CoreAudioSink {
    pub(super) fn new(cfg: CoreAudioSinkConfig) -> Result<Self, String> {
        validate_hal_io_format(&cfg.io_format)?;
        let (state, producer) =
            CallbackState::new(cfg.io_format, cfg.gain_mode, cfg.period, cfg.latency);
        let context = Box::into_raw(Box::new(state));
        let mut proc_id: ca::AudioDeviceIOProcID = None;
        // SAFETY: `context` stays valid until `AudioDeviceDestroyIOProcID` succeeds in `close()`.
        let status = unsafe {
            ca::AudioDeviceCreateIOProcID(
                cfg.device_id,
                Some(hal_io_proc),
                context.cast::<c_void>(),
                NonNull::from(&mut proc_id),
            )
        };
        if status != 0 || proc_id.is_none() {
            // SAFETY: IOProc creation failed, so no callback can reference `context`.
            unsafe {
                drop(Box::from_raw(context));
            }
            return Err(format!(
                "AudioDeviceCreateIOProcID failed on device {} (OSStatus {status}).",
                cfg.device_id
            ));
        }

        let hog_scope = cfg.lease.as_ref().map(|l| l.hog_scope);
        let mut listeners = PropertyWatch::new(cfg.volume_dirty);
        listeners.install(cfg.device_id, cfg.stream_id, hog_scope, cfg.watch_volume);

        Ok(Self {
            device_id: cfg.device_id,
            stream_id: cfg.stream_id,
            proc_id,
            io_format: cfg.io_format,
            src_channels: usize::from(cfg.src_channels),
            gain_mode: cfg.gain_mode,
            shared_expected_rate: cfg.io_format.sample_rate,
            running: false,
            closed: false,
            callbacks_stopped: cfg.callbacks_stopped,
            session_open: cfg.session_open,
            context,
            ring_tx: Some(producer),
            staging: Vec::with_capacity(
                cfg.period as usize * cfg.io_format.interleaved_bytes_per_frame(),
            ),
            listeners,
            lease: cfg.lease,
        })
    }

    fn state(&self) -> Result<&CallbackState, String> {
        if self.context.is_null() {
            return Err("Core Audio callback state is not attached.".into());
        }
        // SAFETY: `self.context` is live until `close()` completes after IOProc destruction.
        Ok(unsafe { &*self.context })
    }

    fn start_if_stopped(&mut self) -> Result<(), String> {
        if self.running {
            return Ok(());
        }
        if self.closed || self.proc_id.is_none() {
            return Err("Core Audio HAL IOProc is closed.".into());
        }
        let state = self.state()?;
        state.stop_requested.store(false, Ordering::Release);
        state.paused.store(false, Ordering::Release);
        self.callbacks_stopped.store(false, Ordering::Release);
        // SAFETY: `self.proc_id` was created on `self.device_id` and `self.context` is live.
        let status = unsafe { ca::AudioDeviceStart(self.device_id, self.proc_id) };
        if status != 0 {
            self.callbacks_stopped.store(true, Ordering::Release);
            return Err(format!("AudioDeviceStart failed (OSStatus {status})."));
        }
        self.running = true;
        Ok(())
    }

    fn validate(&self) -> Result<(), String> {
        if self.state()?.fault.load(Ordering::Acquire) {
            return Err("Core Audio HAL render callback faulted.".into());
        }
        if !self.listeners.take_device_dirty() {
            return Ok(());
        }
        if let Some(lease) = &self.lease {
            return lease.verify_active();
        }
        let alive = get_prop::<u32>(
            self.device_id,
            addr(ca::kAudioDevicePropertyDeviceIsAlive, GLOBAL),
        )
        .unwrap_or(0);
        if alive == 0 {
            return Err("Core Audio output device disconnected.".into());
        }
        let rate = nominal_sample_rate(self.device_id)?;
        if (rate - self.shared_expected_rate).abs() >= 0.5 {
            return Err("Core Audio shared output sample rate changed.".into());
        }
        Ok(())
    }

    fn wait(&self, cancel: &AtomicBool) -> Result<bool, String> {
        if cancel.load(Ordering::Acquire) {
            return Ok(false);
        }
        let state = self.state()?;
        let Some(control) = &state.control else {
            std::thread::sleep(Duration::from_millis(2));
            return Ok(!cancel.load(Ordering::Acquire));
        };
        let mut descriptors = [libc::pollfd {
            fd: control.readiness_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        // SAFETY: `descriptors` is a valid 1-element stack `pollfd` array for `libc::poll`.
        unsafe {
            libc::poll(descriptors.as_mut_ptr(), 1, 20);
        }
        control.consume_readiness();
        Ok(!cancel.load(Ordering::Acquire))
    }
}

impl AudioSink for CoreAudioSink {
    fn attach_control(&mut self, control: Arc<ControlSignal>) {
        if !self.running && !self.context.is_null() {
            // SAFETY: IOProc is stopped (`!self.running`), giving exclusive access to `context`.
            unsafe { &mut *self.context }.control = Some(control);
        }
    }

    fn attach_gain(&mut self, gain: Arc<AtomicU32>) {
        if !self.running && !self.context.is_null() {
            // SAFETY: IOProc is stopped (`!self.running`), giving exclusive access to `context`.
            unsafe { &mut *self.context }.gain = gain;
        }
    }

    fn measurement(&self) -> SinkMeasurement {
        let Ok(state) = self.state() else {
            return SinkMeasurement::default();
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
            high_watermark_frames: state.period.saturating_mul(8).clamp(8_192, 32_768),
        }
    }

    fn write(
        &mut self,
        frames: AudioFrames<'_>,
        _volume: &AtomicU32,
        cancel: &AtomicBool,
    ) -> Result<usize, String> {
        self.validate()?;
        let stride = self.io_format.interleaved_bytes_per_frame();
        if stride == 0 {
            return Err("Core Audio frame stride is zero.".into());
        }
        let packed_frames = pack_frames_to_interleaved(
            frames,
            self.src_channels,
            &self.io_format,
            self.gain_mode,
            &mut self.staging,
        )?;
        let bytes = packed_frames * stride;
        let mut offset = 0_usize;
        while offset < bytes && !cancel.load(Ordering::Acquire) {
            let written = self
                .ring_tx
                .as_mut()
                .ok_or("Core Audio ring producer is not attached.")?
                .write(&self.staging[offset..bytes]);
            offset += written;
            if written > 0 {
                let state = self.state()?;
                state
                    .submitted
                    .fetch_add((written / stride) as u64, Ordering::Release);
                state.active.store(true, Ordering::Release);
                self.start_if_stopped()?;
            } else {
                self.validate()?;
                if !self.wait(cancel)? {
                    break;
                }
            }
        }
        Ok(offset / stride)
    }

    fn pause(&mut self) -> Result<(), String> {
        if let Ok(state) = self.state() {
            state.paused.store(true, Ordering::Release);
        }
        if self.running || !self.callbacks_stopped.load(Ordering::Acquire) {
            // SAFETY: `self.proc_id` is a valid registered IOProc on `self.device_id`.
            let status = unsafe { ca::AudioDeviceStop(self.device_id, self.proc_id) };
            if status != 0 && !is_device_gone_or_stopped(status) {
                return Err(format!("AudioDeviceStop failed (OSStatus {status})."));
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
            return Err("Core Audio callback state is not attached.".into());
        }
        // SAFETY: `pause()` stopped callbacks (`callbacks_stopped == true`), giving exclusive
        // mutable access to `consumer`, `timeline`, and `current_gain`.
        let state = unsafe { &mut *self.context };
        state.consumer.get_mut().clear();
        state.submitted.store(0, Ordering::Release);
        state.presented.store(0, Ordering::Release);
        state.device_position.store(0, Ordering::Release);
        state.active.store(false, Ordering::Release);
        state.fade_out.store(false, Ordering::Release);
        state.faded_at.store(u64::MAX, Ordering::Release);
        state.timeline.get_mut().reset();
        *state.current_gain.get_mut() = match self.gain_mode {
            GainMode::UnityPreserve => 1.0,
            GainMode::SoftwareShared => 0.0,
        };
        Ok(())
    }

    fn fade_out(&mut self) -> Result<(), String> {
        if self.gain_mode == GainMode::UnityPreserve || !self.running {
            return Ok(());
        }
        let state = self.state()?;
        let control = state
            .control
            .as_ref()
            .ok_or("Core Audio control signal is not attached.")?;
        let epoch = control.epoch();
        state.faded_at.store(u64::MAX, Ordering::Release);
        state.fade_out.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_millis(120);
        let mut descriptors = [libc::pollfd {
            fd: control.readiness_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        while state.device_position.load(Ordering::Acquire) < state.faded_at.load(Ordering::Acquire)
        {
            if control.epoch() != epoch || Instant::now() >= deadline {
                return Ok(());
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
        let deadline = Instant::now() + Duration::from_secs(4);
        while self.measurement().downstream_queue_frames != Some(0)
            && !cancel.load(Ordering::Acquire)
        {
            self.validate()?;
            if Instant::now() >= deadline {
                return Err("Core Audio HAL drain timed out.".into());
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
        self.session_open.store(false, Ordering::Release);
        if let Ok(state) = self.state() {
            state.stop_requested.store(true, Ordering::Release);
        }
        self.pause()?;
        if self.proc_id.is_some() {
            // SAFETY: `self.proc_id` was created on `self.device_id` and stopped by `pause()`.
            let status = unsafe { ca::AudioDeviceDestroyIOProcID(self.device_id, self.proc_id) };
            if status != 0 && !is_device_gone(status) {
                return Err(format!(
                    "AudioDeviceDestroyIOProcID failed (OSStatus {status})."
                ));
            }
            self.proc_id = None;
        }
        self.listeners.unregister();
        self.closed = true;
        self.callbacks_stopped.store(true, Ordering::Release);
        if !self.context.is_null() {
            // SAFETY: `AudioDeviceDestroyIOProcID` succeeded so no callback can touch `context`.
            unsafe {
                drop(Box::from_raw(self.context));
            }
            self.context = null_mut();
        }
        if let Some(lease) = &mut self.lease {
            lease.release()?;
        }
        let _ = self.stream_id;
        Ok(())
    }
}

impl Drop for CoreAudioSink {
    fn drop(&mut self) {
        if let Err(error) = self.close() {
            // If `AudioDeviceStop` / `AudioDeviceDestroyIOProcID` failed, callbacks may still be
            // active; intentionally leak `lease` rather than restoring DAC format/hog state
            // concurrently with a live IOProc.
            #[cfg(debug_assertions)]
            eprintln!("CoreAudio close during drop: {error}");
            #[cfg(not(debug_assertions))]
            let _ = error;
            if !self.closed
                && let Some(lease) = self.lease.take()
            {
                std::mem::forget(lease);
            }
        }
    }
}
