use super::{ComGuard, PcmTarget, wa};
use crate::player::control::ControlSignal;
use crate::player::output::measurement::ContentTimeline;
use crate::player::output::processing::RenderProcessor;
use crate::player::output::{AudioFrames, AudioSink, SinkMeasurement, load_volume};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::WaitForSingleObject;

pub(super) use buffer::SinkMode;
use buffer::{PackSpan, RenderBuffer, pack_pcm_span};

fn is_device_gone_or_uninitialized(err: &windows::core::Error) -> bool {
    let code = err.code();
    code == wa::AUDCLNT_E_DEVICE_INVALIDATED
        || code == wa::AUDCLNT_E_SERVICE_NOT_RUNNING
        || code == wa::AUDCLNT_E_NOT_INITIALIZED
}

pub(super) struct WasapiSink {
    client: wa::IAudioClient,
    render: wa::IAudioRenderClient,
    clock: Option<wa::IAudioClock>,
    mode: SinkMode,
    buffer_frames: u32,
    period_frames: u32,
    channels: u16,
    sample_rate: u32,
    target: PcmTarget,
    running: bool,
    started: bool,
    preserve: bool,
    staging: Vec<u8>,
    float_staging: Vec<f32>,
    staged_frames: usize,
    submitted: u64,
    control: Option<Arc<ControlSignal>>,
    processor: RenderProcessor,
    hw_volume: Option<wa::ISimpleAudioVolume>,
    last_hw_gain_bits: Option<u32>,
    gain: Arc<AtomicU32>,
    timeline: ContentTimeline,
    timeline_valid: bool,
    last_device_end: u64,
    starvation_observed: bool,
    silence_tail: u64,
    underruns: u64,
    fade: Vec<u8>,
    _com: ComGuard,
}

impl WasapiSink {
    fn clock_position(&self) -> Option<u64> {
        let clock = self.clock.as_ref()?;
        // SAFETY: `clock` is a valid `IAudioClock` interface bound to this `IAudioClient`.
        let frequency = unsafe { clock.GetFrequency() }.ok()?;
        let mut position = 0_u64;
        // SAFETY: `position` is a valid aligned stack `u64` out-parameter.
        unsafe { clock.GetPosition(&mut position, None) }.ok()?;
        Some(
            (u128::from(position) * u128::from(self.sample_rate) / u128::from(frequency.max(1)))
                .min(u128::from(u64::MAX)) as u64,
        )
    }

    fn record_submission(&mut self, frames: u64, padding: u64) -> Result<(), String> {
        let position = self
            .clock_position()
            .or_else(|| (!self.started).then_some(0));
        if position.is_none() {
            self.timeline_valid = false;
        }
        if let Some(position) = position
            && !self
                .timeline
                .submit(position, position.saturating_add(padding), frames)
        {
            return Err("WASAPI content timeline overflow; reopen selected endpoint.".into());
        }
        if let Some(position) = position {
            self.last_device_end = position.saturating_add(padding).saturating_add(frames);
        }
        self.starvation_observed = false;
        Ok(())
    }

    fn submit_staging(&mut self, content_frames: usize) -> Result<(), String> {
        let stride = self.target.bytes_per_sample() * usize::from(self.channels);
        let mut buffer = RenderBuffer::acquire(&self.render, self.buffer_frames, stride)?;
        let destination = buffer.slice_mut();
        let bytes = content_frames * stride;
        if self.preserve {
            destination[..bytes].copy_from_slice(&self.staging[..bytes]);
        } else {
            self.processor.pack(
                &mut destination[..bytes],
                AudioFrames::F32 {
                    samples: &self.float_staging[..content_frames * usize::from(self.channels)],
                },
                usize::from(self.channels),
                self.target,
                load_volume(&self.gain),
            );
        }
        destination[bytes..].fill(0);
        buffer.release()?;
        self.record_submission(content_frames as u64, 0)?;
        self.silence_tail = u64::from(self.buffer_frames).saturating_sub(content_frames as u64);
        self.staged_frames = 0;
        self.start()
    }

    pub(super) fn ready(&self, event: Option<HANDLE>, cancel: &AtomicBool) -> Result<bool, String> {
        if cancel.load(Ordering::Acquire) {
            return Ok(false);
        }
        let control = self
            .control
            .as_ref()
            .ok_or("WASAPI control wake is not attached")?;
        if let Some(device) = event {
            return ready::wait(control, device, cancel);
        }
        // Pull-only clients have no readiness event. Schedule their accepted
        // native period, with the same immediately interruptible control wait.
        control.wait(Duration::from_secs_f64(
            f64::from(self.period_frames) / f64::from(self.sample_rate.max(1)),
        ));
        Ok(!cancel.load(Ordering::Acquire))
    }

    pub(super) fn render_frames(
        &mut self,
        count: u32,
        stride: usize,
        frames: AudioFrames<'_>,
        volume: &AtomicU32,
    ) -> Result<(), String> {
        let mut buffer = RenderBuffer::acquire(&self.render, count, stride)?;
        pack_pcm_span(
            PackSpan {
                preserve: self.preserve,
                has_hw_volume: self.hw_volume.is_some(),
                channels: self.channels,
                target: self.target,
            },
            &mut self.processor,
            buffer.slice_mut(),
            frames,
            volume,
        );
        buffer.release()
    }

    fn apply_session_gain(&mut self) -> Result<(), String> {
        if let Some(volume) = &self.hw_volume {
            let level = load_volume(&self.gain);
            let bits = level.to_bits();
            if self.last_hw_gain_bits != Some(bits) {
                // SAFETY: `volume` is a valid `ISimpleAudioVolume` and `level` is clamped in [0.0, 1.0].
                unsafe { volume.SetMasterVolume(level, std::ptr::null()) }
                    .map_err(|e| e.to_string())?;
                self.last_hw_gain_bits = Some(bits);
            }
        }
        Ok(())
    }

    fn start(&mut self) -> Result<(), String> {
        if !self.running {
            // SAFETY: `self.client` is an initialized `IAudioClient`.
            unsafe { self.client.Start() }.map_err(|e| e.to_string())?;
            self.running = true;
            self.started = true;
        }
        Ok(())
    }

    fn fade_wait(&self) {
        match self.mode {
            SinkMode::Shared { event } | SinkMode::ExclusiveEvent { event } => {
                // SAFETY: `event` is a valid Win32 event handle owned by `self.mode`.
                unsafe {
                    let _ = WaitForSingleObject(event, 5);
                }
            }
            SinkMode::ExclusivePull => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

// SAFETY: `WasapiSink` and its COM interfaces are created under MTA (`COINIT_MULTITHREADED`) and
// accessed exclusively by the owning `OutputOwner` thread once constructed.
unsafe impl Send for WasapiSink {}

mod buffer;
mod create;
mod fade;
mod ready;
mod write;

impl AudioSink for WasapiSink {
    fn write(
        &mut self,
        frames: AudioFrames<'_>,
        volume: &AtomicU32,
        cancel: &AtomicBool,
    ) -> Result<usize, String> {
        self.write_frames(frames, volume, cancel)
    }

    fn fade_out(&mut self) -> Result<(), String> {
        self.fade_before_flush()
    }

    fn attach_control(&mut self, control: Arc<ControlSignal>) {
        self.control = Some(control);
    }

    fn attach_gain(&mut self, gain: Arc<AtomicU32>) {
        self.gain = gain;
        self.last_hw_gain_bits = None;
    }

    fn measurement(&self) -> SinkMeasurement {
        let device_position_frames = self.clock_position();
        let padding = device_position_frames
            .filter(|_| self.timeline_valid)
            .map(|position| {
                self.submitted
                    .saturating_sub(self.timeline.presented(position))
            })
            .or_else(|| {
                // SAFETY: `self.client` is an initialized `IAudioClient`.
                unsafe { self.client.GetCurrentPadding() }.ok().map(|n| {
                    u64::from(n).saturating_sub(self.silence_tail) + self.staged_frames as u64
                })
            });
        SinkMeasurement {
            submitted_frames: self.submitted,
            downstream_queue_frames: padding,
            device_position_frames,
            period_frames: self.period_frames,
            converter_delay_frames: 0,
            converter_lookahead_frames: 0,
            converter_block_frames: 0,
            underruns: self.underruns,
            low_watermark_frames: self.period_frames.min(self.buffer_frames),
            high_watermark_frames: self.period_frames.saturating_mul(2).min(self.buffer_frames),
        }
    }

    fn pause(&mut self) -> Result<(), String> {
        if self.running {
            // SAFETY: `self.client` is an initialized `IAudioClient`.
            if let Err(err) = unsafe { self.client.Stop() }
                && !is_device_gone_or_uninitialized(&err)
            {
                return Err(err.to_string());
            }
            self.running = false;
        }
        Ok(())
    }

    fn resume(&mut self) -> Result<(), String> {
        self.apply_session_gain()?;
        if self.started {
            self.start()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        self.pause()?;
        // SAFETY: `self.client` is stopped and initialized before calling `Reset`.
        unsafe { self.client.Reset() }.map_err(|e| e.to_string())?;
        self.staged_frames = 0;
        self.submitted = 0;
        self.timeline.reset();
        self.timeline_valid = true;
        self.last_device_end = 0;
        self.starvation_observed = false;
        self.silence_tail = 0;
        self.started = false;
        self.last_hw_gain_bits = None;
        if !self.preserve {
            self.processor.discontinuity();
        }
        Ok(())
    }

    fn drain(&mut self, cancel: &AtomicBool) -> Result<(), String> {
        if let SinkMode::ExclusiveEvent { event } = self.mode
            && self.staged_frames > 0
            && (!self.running || self.ready(Some(event), cancel)?)
        {
            self.submit_staging(self.staged_frames)?;
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        while !cancel.load(Ordering::Acquire) && Instant::now() < deadline {
            if self.measurement().downstream_queue_frames == Some(0) {
                return Ok(());
            }
            let event = match self.mode {
                SinkMode::Shared { event } | SinkMode::ExclusiveEvent { event } => Some(event),
                SinkMode::ExclusivePull => None,
            };
            if !self.ready(event, cancel)? {
                break;
            }
        }
        if cancel.load(Ordering::Acquire) {
            Ok(())
        } else {
            Err("WASAPI content drain timed out or queue measurement is unavailable.".into())
        }
    }
}

impl Drop for WasapiSink {
    fn drop(&mut self) {
        // SAFETY: Best-effort stop before releasing COM interfaces.
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
